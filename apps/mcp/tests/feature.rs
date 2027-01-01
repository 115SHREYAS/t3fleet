//! A trusted local host and simulated T3 clients. All scheduling and lease
//! operations cross real MCP stdio and the coordinator's private Unix socket.
#![cfg(target_os = "linux")]

use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Barrier},
    thread,
    time::Duration,
};
use t3fleet_core::{
    AllocationState, Coordinator, Kind, Machine, Money, Observation, PlacementState as State,
    Provider, Rate, Reason, ReservationRequest, RunBudget, RunOwner, ScheduleReply, Source, now,
};
use t3fleet_local::{
    Database,
    scheduler::SimulationPolicy,
    socket::Listener,
    source::{Input, Job, SourceHost, Workspace},
    temporary::{Evidence, SimulatedFleet, Status, Target, Watch},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdout},
    task::JoinHandle,
};
use uuid::Uuid;

struct NoWake;
#[async_trait::async_trait]
impl Provider for NoWake {
    async fn inspect(&self, _: &Machine) -> Result<Observation, Reason> {
        panic!("no CLI inspection")
    }
    async fn wake(&self, _: &Machine) -> Result<(), Reason> {
        panic!("no wake")
    }
}

async fn start(dir: &Path, owner: &RunOwner) -> (Arc<Database>, JoinHandle<std::io::Result<()>>) {
    let listener = Listener::bind(dir).await.unwrap();
    let db = Database::open_registry(dir, dir)
        .unwrap()
        .with_simulated_scheduler(SimulationPolicy {
            owner: owner.clone(),
            provider: Kind::Boat,
            account: "test".into(),
            source: Source::Git,
        });
    let db = Arc::new(db);
    let coordinator = Coordinator::open(db.clone(), Arc::new(NoWake)).unwrap();
    (db, tokio::spawn(listener.serve(coordinator)))
}

// T3's per-job authorization and link probe are separate from Fleet power state.
struct Login<'a> {
    job_id: Uuid,
    target: &'a Target,
    reachable: bool,
}

struct Client {
    child: Child,
    replies: Lines<BufReader<ChildStdout>>,
    owner: RunOwner,
    id: Uuid,
}

impl Client {
    async fn connect(dir: &Path, owner: &RunOwner, id: Uuid) -> Self {
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_t3fleet-mcp"))
            .arg("--simulate-scheduling")
            .env_clear()
            .env("T3FLEET_SOCKET_DIR", dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let replies = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut client = Self {
            child,
            replies,
            owner: owner.clone(),
            id,
        };
        client
            .rpc(
                "initialize",
                json!({"protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"simulated-t3","version":"1"}}),
            )
            .await;
        client.rpc("notifications/initialized", json!({})).await;
        client
    }

    async fn rpc(&mut self, method: &str, params: Value) -> Value {
        let mut msg = json!({"jsonrpc":"2.0", "method":method, "params":params});
        let notify = method == "notifications/initialized";
        if !notify {
            msg["id"] = json!(Uuid::new_v4());
        }
        self.child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(format!("{msg}\n").as_bytes())
            .await
            .unwrap();
        if notify {
            return Value::Null;
        }
        let line = tokio::time::timeout(Duration::from_secs(8), self.replies.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], msg["id"]);
        assert!(reply.get("result").is_some(), "{reply}");
        reply["result"].clone()
    }

    async fn call(&mut self, name: &str, arguments: Value) -> Value {
        self.rpc("tools/call", json!({"name":name,"arguments":arguments}))
            .await["structuredContent"]
            .clone()
    }

    async fn schedule(&mut self, action: Value) -> ScheduleReply {
        let args = json!({"owner":self.owner,"job_id":self.id,"action":action});
        let result = self.call("sandbox_schedule", args).await;
        assert_eq!(result["result"], "scheduled", "{result}");
        let reply: ScheduleReply = serde_json::from_value(result["data"].clone()).unwrap();
        assert_eq!(reply.placement.job_id, self.id);
        assert_eq!(reply.placement.owner, self.owner);
        reply
    }

    async fn place(&mut self, pin: &str, isolation: &str) -> ScheduleReply {
        self.schedule(
            json!({"kind":"place","requirements":{"provider":"boat","account":"test",
            "duration_secs":120,"isolation":isolation,"pin":{"git":pin}}}),
        )
        .await
    }

    async fn action(&mut self, kind: &str) -> ScheduleReply {
        self.schedule(json!({"kind":kind})).await
    }

    async fn lease(&mut self, name: &str) -> Value {
        let args =
            json!({"origin":self.owner.origin, "project":self.owner.project, "job_id":self.id});
        self.call(name, args).await
    }

    async fn release(&mut self) {
        let result = self.lease("sandbox_lease_release").await;
        assert_eq!(result["data"]["status"], "released", "{result}");
        assert!(
            self.action("status")
                .await
                .lease
                .unwrap()
                .released_at
                .is_some()
        );
    }

    async fn prepare(
        &mut self,
        host: &SourceHost<'_>,
        revision: &str,
        isolation: &str,
        input: Input<'_>,
    ) -> Workspace {
        let reply = self.place(revision, isolation).await;
        assert_eq!(reply.placement.state, State::Placed);
        let lease = reply.lease.unwrap();
        assert_eq!(
            self.place(revision, isolation).await.lease.as_ref(),
            Some(&lease)
        );
        let job = Job {
            job_id: self.id,
            duration_secs: reply.placement.requirements.duration_secs,
            target: Target {
                owner: self.owner.clone(),
                operation: reply.placement.operation.unwrap(),
                key: lease.request.key,
                environment: lease.request.environment,
            },
        };
        let workspace = host.prepare(&job, input, now()).unwrap();
        assert_eq!(workspace.revision, revision);
        workspace
    }

    // Only the simulated T3 side can check access and submit. The task receipt
    // lives outside Fleet, keyed by the original clientRequestId.
    async fn submit(
        &mut self,
        t3: &Path,
        login: Login<'_>,
        host: &SourceHost<'_>,
        w: &Workspace,
        lose_reply: bool,
    ) {
        assert_eq!(login.job_id, self.id);
        assert_eq!(login.target, &w.job.target);
        if !login.reachable {
            self.action("unreachable").await;
            return;
        }
        let status = self.lease("sandbox_lease_status").await;
        assert_eq!(status["data"]["status"], "active");
        assert_eq!(
            status["data"]["request"]["environment"],
            login.target.environment
        );
        assert_eq!(
            status["data"]["request"]["mapping"]["remote"],
            self.id.to_string()
        );
        assert_eq!(host.verify(&w.job).unwrap(), *w);
        assert_eq!(git(&w.directory, &["rev-parse", "HEAD"]), w.revision);
        let permit = self.action("begin_submission").await;
        assert!(permit.dispatch_permit);
        assert_eq!(permit.placement.operation, Some(login.target.operation));
        let mut file = fs::File::create_new(t3.join(self.id.to_string())).unwrap();
        file.write_all(&serde_json::to_vec(&w.job).unwrap())
            .unwrap();
        file.sync_all().unwrap();
        if !lose_reply {
            self.action("submitted").await;
        }
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn commit(dir: &Path, file: &str, data: &str) -> String {
    fs::write(dir.join(file), data).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-qm", file]);
    git(dir, &["rev-parse", "HEAD"])
}

fn source<'a>(dir: &Path, db: &'a Database, owner: &'a RunOwner) -> SourceHost<'a> {
    SourceHost::new(
        db,
        owner,
        Some(&dir.join("origin")),
        &dir.join("work"),
        &dir.join("outputs"),
    )
    .unwrap()
}

#[tokio::test]
async fn desktop_challenge_round_trip_with_a_simulated_t3_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    let listener = Listener::bind(dir).await.unwrap();
    let core = Coordinator::open(
        Arc::new(Database::open_registry(dir, dir).unwrap()),
        Arc::new(NoWake),
    )
    .unwrap();
    let server = tokio::spawn(listener.serve(core.clone()));
    let mut machine = core.snapshot().unwrap().machines.remove(0).machine;
    machine.key.account = "test".into();
    machine.key.resource = "box".into();
    machine.environment = "there".into();
    core.save_machine(machine.clone()).unwrap();
    let owner = RunOwner {
        run_id: Uuid::new_v4(),
        origin: "here".into(),
        project: "local".into(),
    };
    let v = core
        .begin_verification(t3fleet_core::ReadinessTarget {
            machine: machine.name.clone(),
            key: machine.key.clone(),
            environment: machine.environment.clone(),
            origin: owner.origin.clone(),
        })
        .unwrap();
    let mut client = Client::connect(dir, &owner, Uuid::new_v4()).await;
    let mut args = json!({"id":v.id,"origin":owner.origin});
    assert_eq!(
        client.call("sandbox_readiness", args.clone()).await["data"],
        "declined"
    );
    core.allow_link_read(v.id, "here").unwrap();
    let first = client.call("sandbox_readiness", args.clone()).await;
    assert_eq!(first, json!({"result":"readiness","data":v.target}));
    args["report"] =
        json!({"target":first["data"],"observation":{"answered":{"environment":"there"}}});
    let result = client.call("sandbox_readiness", args.clone()).await;
    assert_eq!(result, json!({"result":"recorded"}));
    assert_eq!(
        client.call("sandbox_readiness", args).await["result"],
        "blocked"
    );
    assert!(matches!(
        core.verification(v.id, "here").unwrap().link,
        Some(t3fleet_core::LinkObservation::Answered { .. })
    ));
    assert_eq!(
        core.snapshot()
            .unwrap()
            .entry(&machine.name)
            .unwrap()
            .machine,
        machine
    );
    server.abort();
}

#[tokio::test]
async fn three_destinations_two_parallel_writers_and_one_independent_test() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    let [origin, _, _, t3, tasks] = ["origin", "work", "outputs", "t3", "tasks"].map(|name| {
        let path = dir.join(name);
        fs::create_dir(&path).unwrap();
        path
    });
    // T3's current task states are separate from immutable dispatch receipts.
    let record_task = |job: &Job, state: &str| {
        let path = tasks.join(job.job_id.to_string());
        fs::write(path, serde_json::to_vec(&(job, state)).unwrap()).unwrap();
    };
    git(&origin, &["init", "-q"]);
    let base = commit(&origin, "base", "base\n");
    let owner = RunOwner {
        run_id: Uuid::new_v4(),
        origin: "local".into(),
        project: "feature".into(),
    };
    let usd = |micros| Money {
        currency: "USD".into(),
        micros,
    };
    let (db, server) = start(dir, &owner).await;
    // Include setup time in the fake provider interval even on fast machines.
    let at = now() - 5;
    let _ = db
        .open_run(
            RunBudget {
                owner: owner.clone(),
                max_resources: 3,
                duration_secs: 600,
                limit: usd(150),
            },
            at,
        )
        .unwrap();
    let fleet = SimulatedFleet::new(&db, Kind::Boat, "test").unwrap();
    let quote = ReservationRequest {
        provider: Kind::Boat,
        account: "test".into(),
        duration_secs: 300,
        rate: Some(Rate {
            price: usd(10),
            unit_secs: 60,
        }),
    };
    let batch = fleet
        .allocate(&owner, &[Uuid::new_v4(), Uuid::new_v4()], quote.clone(), at)
        .unwrap();
    assert!(batch.stopped.is_none());
    let host = source(dir, &db, &owner);
    let [left, right, tester, cancelled, unreachable] = std::array::from_fn(|_| Uuid::new_v4());
    let connect = |id| Client::connect(dir, &owner, id);
    let (mut a, mut b) = tokio::join!(connect(left), connect(right));
    let (backend, frontend) = tokio::join!(
        a.prepare(&host, &base, "fresh", Input::Git(&base)),
        b.prepare(&host, &base, "fresh", Input::Git(&base)),
    );
    assert_ne!(backend.directory, frontend.directory);
    assert_ne!(
        backend.job.target.environment,
        frontend.job.target.environment
    );
    let mut extra = connect(cancelled).await;
    assert_eq!(
        extra.place(&base, "exclusive").await.placement.state,
        State::Queued(Reason::Capacity)
    );
    assert!(extra.action("cancel").await.lease.is_none());
    let login = |job_id, operation, reachable| Login {
        job_id,
        reachable,
        target: &batch
            .allocations
            .iter()
            .find(|a| a.target.operation == operation)
            .unwrap()
            .target,
    };
    tokio::join!(
        a.submit(
            &t3,
            login(left, backend.job.target.operation, true),
            &host,
            &backend,
            false
        ),
        b.submit(
            &t3,
            login(right, frontend.job.target.operation, true),
            &host,
            &frontend,
            true
        ),
    );
    let barrier = Barrier::new(2);
    let [first, second] = thread::scope(|s| {
        [
            (&backend, "backend.py", "def greeting(): return 'ready'\n"),
            (
                &frontend,
                "frontend.py",
                "from backend import greeting\ndef render(): return '[' + greeting() + ']'\n",
            ),
        ]
        .map(|(w, file, data)| {
            let ready = &barrier;
            s.spawn(move || {
                record_task(&w.job, "running");
                ready.wait();
                let head = commit(&w.directory, file, data);
                record_task(&w.job, "finished");
                head
            })
        })
        .map(|t| t.join().unwrap())
    });
    assert!(!backend.directory.join("frontend.py").exists());
    assert!(!frontend.directory.join("backend.py").exists());
    assert_eq!(b.lease("sandbox_lease_release").await["data"], "in_use");

    // Lose the frontend acknowledgement, both clients and the coordinator.
    drop((a, b, extra));
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    drop(db);
    let (db, server) = start(dir, &owner).await;
    let host = source(dir, &db, &owner);
    let fleet = SimulatedFleet::new(&db, Kind::Boat, "test").unwrap();
    let (mut a, mut b) = tokio::join!(connect(left), connect(right));
    assert_eq!(
        connect(cancelled)
            .await
            .place(&base, "exclusive")
            .await
            .placement
            .state,
        State::Cancelled
    );
    let pending = b.action("begin_submission").await;
    assert!(!pending.dispatch_permit);
    assert_eq!(pending.placement.state, State::Submitting);
    let receipt: Job =
        serde_json::from_slice(&fs::read(t3.join(right.to_string())).unwrap()).unwrap();
    assert_eq!(receipt, frontend.job);
    b.action("submitted").await;
    for (client, w, head) in [(&mut a, &backend, &first), (&mut b, &frontend, &second)] {
        let record = client.action("status").await;
        assert_eq!(record.placement.state, State::Submitted);
        assert_eq!(record.placement.operation, Some(w.job.target.operation));
        assert!(!client.action("begin_submission").await.dispatch_permit);
        assert!(host.export(&w.job, head).unwrap().verified);
        client.release().await;
        fs::remove_dir_all(&w.directory).unwrap();
        assert_eq!(
            host.read_output(&w.job).unwrap(),
            fs::read(&w.artifact).unwrap()
        );
        let imported = Command::new("git")
            .current_dir(&origin)
            .env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["index-pack", "--stdin"])
            .stdin(fs::File::open(&w.artifact).unwrap())
            .output()
            .unwrap();
        assert!(imported.status.success());
    }
    // A valid allocation without a reachable T3 link receives no dispatch.
    let mut offline = connect(unreachable).await;
    let held = offline
        .prepare(&host, &base, "exclusive", Input::Git(&base))
        .await;
    offline
        .submit(
            &t3,
            login(unreachable, held.job.target.operation, false),
            &host,
            &held,
            false,
        )
        .await;
    assert!(!offline.action("begin_submission").await.dispatch_permit);
    assert!(!t3.join(unreachable.to_string()).exists());
    record_task(&held.job, "never_started");
    host.export(&held.job, &base).unwrap();
    offline.release().await;
    assert_eq!(
        connect(unreachable)
            .await
            .action("status")
            .await
            .placement
            .state,
        State::Unreachable
    );

    // T3 chooses the exact merge of the retained writer outputs.
    git(&origin, &["checkout", "--detach", &first]);
    git(&origin, &["merge", "--no-ff", "-m", "integration", &second]);
    let revision = git(&origin, &["rev-parse", "HEAD"]);
    let third = fleet
        .allocate(&owner, &[Uuid::new_v4()], quote, now())
        .unwrap();
    assert!(third.stopped.is_none());
    let mut c = connect(tester).await;
    let test = c
        .prepare(
            &host,
            &revision,
            "fresh",
            Input::Integration {
                base: &base,
                writers: [&backend.job, &frontend.job],
                revision: &revision,
            },
        )
        .await;
    assert_eq!(test.writers, Some([left, right]));
    c.submit(
        &t3,
        Login {
            job_id: tester,
            target: &third.allocations[0].target,
            reachable: true,
        },
        &host,
        &test,
        false,
    )
    .await;
    record_task(&test.job, "accepted");
    let sample = |target: &Target, at, last_activity| {
        let mut sample = Evidence {
            target: target.clone(),
            verified: true,
            activity_at: at,
            tasks_at: at,
            last_activity,
            connections: 0,
            running: 0,
            pending: 0,
            finished_jobs: Default::default(),
            expires: Some(last_activity + 300),
        };
        for file in fs::read_dir(&tasks).unwrap() {
            let bytes = fs::read(file.unwrap().path()).unwrap();
            let (job, state): (Job, &str) = serde_json::from_slice(&bytes).unwrap();
            if job.target != *target {
                continue;
            }
            match state {
                "accepted" => sample.pending += 1,
                "running" => sample.running += 1,
                "finished" | "never_started" => {
                    sample.finished_jobs.insert(job.job_id);
                }
                _ => panic!("unknown T3 state"),
            }
        }
        sample
    };
    let target = &test.job.target;
    let accepted_at = now();
    let accepted = sample(target, accepted_at, accepted_at);
    assert_eq!(accepted.pending, 1);
    assert!(accepted.finished_jobs.is_empty());
    record_task(&test.job, "running");
    let status = Command::new("python3")
        .env_clear()
        .current_dir(&test.directory)
        .args([
            "-B",
            "-c",
            "from frontend import render; assert render() == '[ready]'",
        ])
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(fs::read_dir(&t3).unwrap().count(), 3);
    host.export(&test.job, &revision).unwrap();
    c.release().await;
    assert!(db.outstanding_leases().unwrap().is_empty());
    let inventory = fleet.inventory(&owner, now()).unwrap();
    assert_eq!(inventory.len(), 3);
    // Drive the local Boat pilot with a deterministic clock. Collect both
    // activity and T3 end evidence for each exact destination every 15s.
    let finished = now();
    // Withhold the terminal T3 update even after the test exits and Fleet
    // releases its lease. The independent task record still vetoes stop.
    let sample = |target: &Target, at| sample(target, at, finished);
    let running = sample(target, finished);
    assert_eq!(running.running, 1);
    assert!(running.finished_jobs.is_empty());
    assert_eq!(
        fleet.observe(target, &running, false, finished),
        Err(Reason::InUse)
    );
    assert_eq!(fleet.cleanup(target, true, finished), Err(Reason::InUse));
    record_task(&test.job, "finished");
    let stop = finished + 90;
    for at in [finished + 60, finished + 75, stop] {
        for item in &inventory {
            let t = &item.target;
            let decision = fleet.observe(t, &sample(t, at), true, at).unwrap();
            if at < stop {
                assert_eq!(decision, Watch::Grace { until: stop });
                assert_eq!(fleet.stop_if_idle(t, at), Err(Reason::InUse));
            } else {
                assert_eq!(decision, Watch::Ready);
                let stopped = fleet.stop_if_idle(t, at).unwrap();
                assert_eq!(stopped.status, Status::Stopped);
                assert!(stopped.cleanup_required());
                assert_eq!(stopped.stopped_at, Some(stop));
                assert_eq!(fleet.delete(t, true, at), Err(Reason::InUse));
            }
        }
    }
    let held_cost = db.inspect_run(&owner).unwrap().activity(stop);
    assert_eq!(held_cost.occupied, 3);
    assert!(held_cost.cost.outstanding > 0);
    let delete = stop + 60;
    for item in &inventory {
        let t = &item.target;
        let kept = fleet.reconcile(&owner, t.operation, delete).unwrap();
        assert_eq!(kept.residual_micros, 10);
        fleet.observe(t, &sample(t, delete), false, delete).unwrap();
        assert_eq!(fleet.delete(t, false, delete), Err(Reason::Declined));
        let retired = fleet.delete(t, true, delete).unwrap();
        assert_eq!(retired.status, Status::Retired);
        assert!(!retired.cleanup_required());
        assert_eq!(retired.residual_micros, 10);
    }
    for w in [&backend, &frontend, &test, &held] {
        assert_eq!(
            host.read_output(&w.job).unwrap(),
            fs::read(&w.artifact).unwrap()
        );
    }
    let report = db.inspect_run(&owner).unwrap().activity(delete);
    assert_eq!(report.cost.confirmed, held_cost.cost.confirmed + 30);
    assert_eq!(report.occupied, 0);
    assert_eq!(report.cost.outstanding, 0);
    assert!(report.cost.confirmed > 0);
    assert_eq!(report.cost.estimated, report.cost.confirmed);
    assert!(
        report
            .reservations
            .iter()
            .all(|r| r.state == AllocationState::Settled && r.unknown_secs == 0)
    );
    server.abort();
}
