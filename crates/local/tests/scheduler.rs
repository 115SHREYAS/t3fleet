mod common;
use common::idle;
use std::{path::Path, sync::Barrier, thread};
use t3fleet_core::{
    Isolation, Kind, Money, Pin, PlacementState as State, Rate, Reason, Requirements,
    ReservationRequest, RunBudget, RunOwner, ScheduleAction as Action, ScheduleRequest, Source,
};
use t3fleet_local::{
    Database,
    scheduler::SimulationPolicy,
    source::{Input, Job, Snapshot, SourceHost, snapshot_digest},
    temporary::SimulatedFleet,
};
use uuid::Uuid;

fn policy() -> SimulationPolicy {
    SimulationPolicy {
        owner: RunOwner {
            run_id: Uuid::from_u128(1),
            origin: "local".into(),
            project: "fleet".into(),
        },
        provider: Kind::Boat,
        account: "test".into(),
        source: Source::Copy,
    }
}

fn open(path: &Path) -> Database {
    Database::open(path)
        .unwrap()
        .with_simulated_scheduler(policy())
}

fn request(id: u128, action: Action) -> ScheduleRequest {
    ScheduleRequest {
        job_id: Uuid::from_u128(id),
        owner: policy().owner,
        action,
    }
}

fn job(id: u128) -> ScheduleRequest {
    request(
        id,
        Action::Place {
            requirements: Requirements {
                provider: policy().provider,
                account: policy().account,
                isolation: Isolation::Exclusive,
                duration_secs: 20,
                pin: Pin::Snapshot(snapshot_digest(&files())),
            },
        },
    )
}

fn files() -> Snapshot {
    Snapshot::from([("base".into(), b"test".to_vec())])
}

fn allocate(db: &Database) {
    let owner = policy().owner;
    let price = Money {
        currency: "USD".into(),
        micros: 10,
    };
    let _ = db
        .open_run(
            RunBudget {
                owner: owner.clone(),
                max_resources: 1,
                duration_secs: 100,
                limit: price.clone(),
            },
            10,
        )
        .unwrap();
    let fleet = SimulatedFleet::new(db, Kind::Boat, "test").unwrap();
    assert!(
        fleet
            .allocate(
                &owner,
                &[Uuid::from_u128(2)],
                ReservationRequest {
                    provider: Kind::Boat,
                    account: "test".into(),
                    duration_secs: 50,
                    rate: Some(Rate {
                        price,
                        unit_secs: 60
                    }),
                },
                10
            )
            .unwrap()
            .stopped
            .is_none()
    );
}

#[test]
fn explicit_policy_lifetime_and_failed_writes_guard_the_whole_placement() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = open(&path);
    allocate(&db);
    assert_eq!(
        Database::open(&path)
            .unwrap()
            .schedule(job(3), 10)
            .unwrap_err(),
        Reason::SetupRequired
    );
    let mut other = job(3);
    other.owner.project = "another".into();
    assert_eq!(
        db.schedule(other, 10).unwrap_err(),
        Reason::IdentityMismatch
    );
    let changes: &[fn(&mut Requirements)] = &[
        |r| r.account = "other".into(),
        |r| r.provider = Kind::Instabox,
        |r| r.pin = Pin::Git("a".repeat(40)),
    ];
    for change in changes {
        let mut other = job(3);
        let Action::Place { requirements } = &mut other.action else {
            unreachable!()
        };
        change(requirements);
        assert_eq!(db.schedule(other, 10).unwrap_err(), Reason::SetupRequired);
    }
    rusqlite::Connection::open(&path).unwrap().execute_batch(
        "CREATE TRIGGER fail BEFORE INSERT ON scheduled_jobs BEGIN SELECT RAISE(ABORT,'full'); END;"
    ).unwrap();
    assert_eq!(db.schedule(job(3), 10).unwrap_err(), Reason::Storage);
    assert!(db.outstanding_leases().unwrap().is_empty());
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DROP TRIGGER fail")
        .unwrap();
    assert_eq!(
        db.schedule(job(3), 41).unwrap().placement.state,
        State::Queued(Reason::Deadline)
    );
    assert!(db.outstanding_leases().unwrap().is_empty());
    let fleet = SimulatedFleet::new(&db, Kind::Boat, "test").unwrap();
    let target = &fleet.inventory(&policy().owner, 59).unwrap()[0].target;
    assert_eq!(
        fleet.observe(target, &idle(target, 59, &[]), false, 59),
        Err(Reason::InUse)
    );
    assert_eq!(
        db.schedule(job(3), 60).unwrap().placement.state,
        State::Queued(Reason::BudgetReview)
    );
    db.schedule(request(3, Action::Cancel), 60).unwrap();
    fleet
        .observe(target, &idle(target, 60, &[]), false, 60)
        .unwrap();
    fleet.cleanup(target, true, 60).unwrap();
    // Stopped resources still occupy capacity and can overrun the quote.
    assert_eq!(
        db.schedule(job(4), 91).unwrap().placement.state,
        State::Queued(Reason::BudgetReview)
    );
    db.schedule(request(4, Action::Cancel), 91).unwrap();
    fleet
        .observe(target, &idle(target, 92, &[]), false, 92)
        .unwrap();
    fleet.delete(target, true, 92).unwrap();
    assert_eq!(
        db.schedule(job(5), 93).unwrap().placement.state,
        State::Queued(Reason::BudgetReview)
    );
}

#[test]
fn one_slot_across_connections_and_restart_including_cancellation_and_replay() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    allocate(&open(&path));
    let barrier = Barrier::new(2);
    let [a, b] = thread::scope(|s| {
        [3, 4]
            .map(|id| {
                s.spawn({
                    let db = open(&path);
                    let start = &barrier;
                    move || {
                        start.wait();
                        db.schedule(job(id), 11).unwrap()
                    }
                })
            })
            .map(|t| t.join().unwrap())
    });
    let (placed, queued) = if a.lease.is_some() { (a, b) } else { (b, a) };
    let db = open(&path);
    let lease = placed.lease.unwrap();
    let winner = lease.request.job_id.as_u128();
    let waiter = queued.placement.job_id.as_u128();
    assert_eq!(queued.placement.state, State::Queued(Reason::Capacity));
    assert!(queued.lease.is_none());
    assert_eq!(
        db.outstanding_leases().unwrap(),
        std::slice::from_ref(&lease)
    );
    assert_eq!(
        db.schedule(job(winner), 12).unwrap().lease.as_ref(),
        Some(&lease)
    );
    let mut fresh = job(waiter);
    let Action::Place { requirements } = &mut fresh.action else {
        unreachable!()
    };
    requirements.isolation = Isolation::Fresh;
    assert_eq!(
        db.schedule(fresh.clone(), 12).unwrap_err(),
        Reason::IdConflict
    );
    let _ = db.schedule(job(5), 12).unwrap();
    db.schedule(request(5, Action::Cancel), 12).unwrap();
    db.schedule(request(winner, Action::Unreachable), 12)
        .unwrap();
    assert_eq!(
        db.schedule(job(waiter), 13).unwrap().placement,
        queued.placement
    );
    db.release_lease(lease.request.scope(), 13).unwrap();
    assert_eq!(
        db.schedule(job(5), 13).unwrap().placement.state,
        State::Cancelled
    );
    assert_eq!(
        db.schedule(job(winner), 13)
            .unwrap()
            .lease
            .unwrap()
            .released_at,
        Some(13)
    );
    fresh.job_id = Uuid::from_u128(6);
    assert_eq!(
        db.schedule(fresh.clone(), 13).unwrap().placement.state,
        State::Queued(Reason::Capacity)
    );
    assert_eq!(
        db.schedule(job(waiter), 13).unwrap().placement.state,
        State::Placed
    );
    assert_eq!(
        db.inspect_run(&policy().owner)
            .unwrap()
            .activity(13)
            .cost
            .outstanding,
        10
    );
    assert_eq!(
        db.schedule(fresh, 110).unwrap().placement.state,
        State::Queued(Reason::BudgetReview)
    );
}

#[test]
fn pin_and_submission_intent_survive_reopen_and_block_early_release() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = open(&path);
    allocate(&db);
    let reply = db.schedule(job(3), 11).unwrap();
    let lease = reply.lease.unwrap();
    let begin = || request(3, Action::BeginSubmission);
    assert_eq!(db.schedule(begin(), 11).unwrap_err(), Reason::SetupRequired);
    let owner = policy().owner;
    let job = Job {
        job_id: lease.request.job_id,
        duration_secs: 20,
        target: SimulatedFleet::new(&db, Kind::Boat, "test")
            .unwrap()
            .destination(&owner, reply.placement.operation.unwrap(), 20, 11)
            .unwrap(),
    };
    let [work, artifacts] = ["work", "artifacts"].map(|name| {
        let p = tmp.path().join(name);
        std::fs::create_dir(&p).unwrap();
        p
    });
    let host = SourceHost::new(&db, &owner, None, &work, &artifacts).unwrap();
    let prepare = |files: &Snapshot| {
        host.prepare(
            &job,
            Input::Snapshot {
                files,
                digest: snapshot_digest(files),
            },
            12,
        )
    };
    assert_eq!(
        prepare(&Snapshot::from([("base".into(), vec![1])])),
        Err(Reason::IdentityMismatch)
    );
    let w = prepare(&files()).unwrap();
    assert_eq!(db.schedule(begin(), 31).unwrap_err(), Reason::Deadline);
    let second = open(&path);
    let permits = thread::scope(|s| {
        [&db, &second]
            .map(|conn| s.spawn(move || conn.schedule(begin(), 13).unwrap().dispatch_permit))
            .map(|t| t.join().unwrap())
    });
    assert_ne!(permits[0], permits[1]);
    let reopened = open(&path);
    let result = reopened.schedule(begin(), 14).unwrap();
    assert_eq!(result.placement.state, State::Submitting);
    assert!(!result.dispatch_permit);
    assert_eq!(
        reopened
            .schedule(request(3, Action::Cancel), 15)
            .unwrap_err(),
        Reason::InUse
    );
    let fleet = SimulatedFleet::new(&reopened, Kind::Boat, "test").unwrap();
    let t = &job.target;
    assert_eq!(
        fleet.observe(t, &idle(t, 15, &[job.job_id]), false, 15),
        Err(Reason::InUse)
    );
    assert_eq!(fleet.cleanup(t, true, 15), Err(Reason::InUse));
    assert_eq!(host.export(&job, &w.revision), Err(Reason::InUse));
    assert_eq!(
        reopened.release_lease(lease.request.scope(), 15),
        Err(Reason::InUse)
    );
    reopened.schedule(request(3, Action::Refused), 16).unwrap();
    assert_eq!(
        reopened
            .schedule(request(3, Action::Submitted), 16)
            .unwrap_err(),
        Reason::InUse
    );
    assert_eq!(
        reopened.release_lease(lease.request.scope(), 16),
        Err(Reason::InUse)
    );
    host.export(&job, &w.revision).unwrap();
    reopened.release_lease(lease.request.scope(), 17).unwrap();
    assert!(!reopened.schedule(begin(), 18).unwrap().dispatch_permit);
}

#[test]
fn even_a_brief_lease_during_grace_requires_a_new_idle_window() {
    use t3fleet_local::temporary::Watch;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = open(&path);
    let owner = policy().owner;
    let price = Money {
        currency: "USD".into(),
        micros: 10,
    };
    let _ = db
        .open_run(
            RunBudget {
                owner: owner.clone(),
                max_resources: 1,
                duration_secs: 300,
                limit: price.clone(),
            },
            10,
        )
        .unwrap();
    let fleet = SimulatedFleet::new(&db, Kind::Boat, "test").unwrap();
    let target = &fleet
        .allocate(
            &owner,
            &[Uuid::new_v4()],
            ReservationRequest {
                provider: Kind::Boat,
                account: "test".into(),
                duration_secs: 300,
                rate: Some(Rate {
                    price,
                    unit_secs: 300,
                }),
            },
            10,
        )
        .unwrap()
        .allocations[0]
        .target;
    let observe = |at, last| {
        let mut sample = idle(target, at, &[]);
        sample.last_activity = last;
        fleet.observe(target, &sample, true, at)
    };
    assert_eq!(observe(70, 10), Ok(Watch::Grace { until: 100 }));
    assert_eq!(observe(85, 10), Ok(Watch::Grace { until: 100 }));
    let other = open(&path);
    let lease = other.schedule(job(3), 86).unwrap().lease.unwrap();
    assert_eq!(fleet.stop_if_idle(target, 100), Err(Reason::InUse));
    other.schedule(request(3, Action::Cancel), 101).unwrap();
    other.release_lease(lease.request.scope(), 101).unwrap();
    assert_eq!(observe(102, 10), Err(Reason::InUse));
    assert_eq!(observe(161, 101), Ok(Watch::Grace { until: 191 }));
}
