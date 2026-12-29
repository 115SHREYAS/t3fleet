use rusqlite::Connection;
use std::sync::{Arc, Barrier};
use t3fleet_core::{
    Call, Coordinator, Filter, LeaseOwner, LeaseRequest, LeaseScope, LeaseStatus, Machine, Mapping,
    Observation, Provider, Reason, Reply, Source, State, Store,
};
use t3fleet_local::Database;
use uuid::Uuid;

fn fixture() -> (State, LeaseRequest) {
    let mut state = State::defaults();
    let m = &mut state.machines[0].machine;
    m.key.account = "owner".into();
    m.key.resource = "box1".into();
    m.environment = "env1".into();
    m.enabled = true;
    m.service = true;
    m.linked = true;
    m.login = true;
    m.stable = true;
    m.cli = "fixture".into();
    let request = LeaseRequest {
        job_id: Uuid::from_u128(1),
        mapping: Mapping {
            machine: m.name.clone(),
            origin: "local".into(),
            project: "project".into(),
            remote: "remote".into(),
            path: "/workspace".into(),
            source: Source::Git,
        },
        key: m.key.clone(),
        environment: m.environment.clone(),
        duration_secs: 60,
    };
    state.mappings.push(request.mapping.clone());
    (state, request)
}

#[test]
fn jobs_share_a_machine_but_survive_restart_and_release_independently() {
    let tmp = tempfile::tempdir().unwrap();
    let open = || Database::open(&tmp.path().join("fleet.sqlite")).unwrap();
    let db = open();
    let (state, first) = fixture();
    db.save(&state).unwrap();
    let second = LeaseRequest {
        job_id: Uuid::from_u128(2),
        ..first.clone()
    };
    let a = db.acquire_lease(first.clone(), 10).unwrap();
    let b = db.acquire_lease(second.clone(), 50).unwrap();
    drop(db);

    let db = open();
    assert_eq!(db.outstanding_leases().unwrap(), [a.clone(), b.clone()]);
    assert_eq!(db.acquire_lease(first.clone(), 80), Ok(a));
    assert_eq!(
        db.inspect_lease(first.scope()).unwrap().status(80),
        LeaseStatus::Overdue
    );
    assert_eq!(
        db.inspect_lease(second.scope()).unwrap().status(80),
        LeaseStatus::Active
    );
    let released = db.release_lease(second.scope(), 80).unwrap();
    assert_eq!(released.released_at, Some(80));
    drop(db);

    let db = open();
    assert_eq!(db.release_lease(second.scope(), 90), Ok(released.clone()));
    assert_eq!(db.acquire_lease(second.clone(), 100), Ok(released.clone()));
    let mut changed = second.clone();
    changed.duration_secs += 1;
    assert_eq!(db.acquire_lease(changed, 100), Err(Reason::IdConflict));
    assert_eq!(db.inspect_lease(second.scope()), Ok(released));
    let remaining = db.outstanding_leases().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].request, first);
    assert_eq!(remaining[0].status(100), LeaseStatus::Overdue);
    let done = db.release_lease(first.scope(), 120).unwrap();
    assert_eq!(db.release_lease(first.scope(), 130), Ok(done));
    assert!(db.outstanding_leases().unwrap().is_empty());
}

struct NoCalls;
#[async_trait::async_trait]
impl Provider for NoCalls {
    async fn inspect(&self, _: &Machine) -> Result<Observation, Reason> {
        panic!("lease operations must not inspect power")
    }
    async fn wake(&self, _: &Machine) -> Result<(), Reason> {
        panic!("lease operations must not wake")
    }
}

#[test]
fn only_new_jobs_need_a_current_enabled_mapping() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = Database::open(&path).unwrap();
    let (state, first) = fixture();
    db.save(&state).unwrap();
    let core =
        Coordinator::open(Arc::new(Database::open(&path).unwrap()), Arc::new(NoCalls)).unwrap();
    let original = db.acquire_lease(first.clone(), 10).unwrap();
    let mut next = LeaseRequest {
        job_id: Uuid::from_u128(2),
        ..first.clone()
    };

    let mut machine = state.machines[0].machine.clone();
    machine.enabled = false;
    core.save_machine(machine.clone()).unwrap();
    assert_eq!(
        db.acquire_lease(next.clone(), 11),
        Err(Reason::SetupRequired)
    );
    machine.enabled = true;
    machine.key.resource = "replacement".into();
    assert_eq!(core.save_machine(machine.clone()), Err(Reason::InUse));
    core.pause(true).unwrap();

    assert_eq!(db.acquire_lease(first.clone(), 20), Ok(original.clone()));
    assert_eq!(db.inspect_lease(first.scope()), Ok(original));
    let wrong = LeaseScope {
        origin: "other",
        ..first.scope()
    };
    assert_eq!(db.inspect_lease(wrong), Err(Reason::IdentityMismatch));
    assert_eq!(db.release_lease(wrong, 21), Err(Reason::IdentityMismatch));
    assert_eq!(
        db.release_lease(next.scope(), 21),
        Err(Reason::InvalidInput)
    );
    let released = db.release_lease(first.scope(), 22).unwrap();
    assert_eq!(released.request, first);
    assert_eq!(db.release_lease(first.scope(), 23), Ok(released));
    assert_eq!(db.release_lease(wrong, 24), Err(Reason::IdentityMismatch));
    core.save_machine(machine.clone()).unwrap();
    assert_eq!(
        db.acquire_lease(next.clone(), 11),
        Err(Reason::IdentityMismatch)
    );
    next.key = machine.key;
    assert_eq!(db.acquire_lease(next.clone(), 11), Err(Reason::Unmapped));
    let mut replacement = next.mapping.clone();
    replacement.path = "/replacement".into();
    core.map(replacement.clone(), false).unwrap();
    assert_eq!(db.acquire_lease(next.clone(), 11), Err(Reason::Unmapped));
    next.mapping = replacement;
    let retargeted = LeaseRequest {
        job_id: first.job_id,
        ..next.clone()
    };
    assert_eq!(db.acquire_lease(retargeted, 20), Err(Reason::IdConflict));
    assert_eq!(
        db.inspect_lease(first.scope()).unwrap().released_at,
        Some(22)
    );
    // Pausing wakes must still allow recording jobs on an available machine.
    assert_eq!(db.acquire_lease(next.clone(), 25).unwrap().request, next);
}

#[test]
fn coordinator_keeps_overdue_and_shared_jobs_bound_until_scoped_release() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let (state, first) = fixture();
    let db = Database::open(&path).unwrap();
    db.save(&state).unwrap();
    let core =
        Coordinator::open(Arc::new(Database::open(&path).unwrap()), Arc::new(NoCalls)).unwrap();
    let owner = |id| LeaseOwner {
        job_id: Uuid::from_u128(id),
        origin: "local".into(),
        project: "project".into(),
    };
    core.pause(true).unwrap();
    db.acquire_lease(first.clone(), 1).unwrap();
    assert!(matches!(
        core.call(Call::LeaseStatus(owner(1))),
        Reply::Lease {
            status: LeaseStatus::Overdue,
            ..
        }
    ));
    let second = LeaseRequest {
        job_id: owner(2).job_id,
        ..first.clone()
    };
    assert!(matches!(
        core.call(Call::LeaseAcquire(second)),
        Reply::Lease {
            status: LeaseStatus::Active,
            ..
        }
    ));
    let mut machine = state.machines[0].machine.clone();
    machine.environment = "replacement".into();
    assert_eq!(core.save_machine(machine.clone()), Err(Reason::InUse));
    let mut alias = state.machines[0].machine.clone();
    alias.name = "alias".into();
    alias.key.resource = "other".into();
    assert_eq!(core.save_machine(alias), Err(Reason::InUse));
    let mut mapping = first.mapping.clone();
    mapping.remote = "other".into();
    assert_eq!(core.map(mapping.clone(), false), Err(Reason::InUse));
    assert_eq!(core.map(first.mapping.clone(), true), Err(Reason::InUse));
    mapping.project = "another".into();
    core.map(mapping, false).unwrap();
    let wrong = LeaseOwner {
        project: "another".into(),
        ..owner(1)
    };
    assert!(matches!(
        core.call(Call::LeaseRelease(wrong)),
        Reply::Blocked(Reason::IdentityMismatch)
    ));
    assert_eq!(core.outstanding_leases().unwrap().len(), 2);
    assert!(db.run_activity(10).unwrap().is_empty());
    assert!(matches!(
        core.call(Call::LeaseRelease(owner(2))),
        Reply::Lease {
            status: LeaseStatus::Released,
            ..
        }
    ));
    assert_eq!(core.map(first.mapping.clone(), true), Err(Reason::InUse));
    let Reply::Cached(cached) = core.call(Call::List(Filter::default())) else {
        panic!()
    };
    assert!(cached.paused && cached.journal.is_empty());
    assert_eq!(cached.machines[0].machine.environment, first.environment);
    assert!(cached.mappings.contains(&first.mapping));
    assert_eq!(core.outstanding_leases().unwrap().len(), 1);
    core.release_lease(owner(1)).unwrap();
    core.map(first.mapping, true).unwrap();
    core.save_machine(machine).unwrap();
}

#[test]
fn concurrent_claims_on_independent_connections_have_one_durable_winner() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let (state, request) = fixture();
    Database::open(&path).unwrap().save(&state).unwrap();
    let barrier = Arc::new(Barrier::new(4));
    let threads = [60, 120, 60, 120].map(|duration_secs| {
        let barrier = barrier.clone();
        let db = Database::open(&path).unwrap();
        let claim = LeaseRequest {
            duration_secs,
            ..request.clone()
        };
        std::thread::spawn(move || {
            barrier.wait();
            db.acquire_lease(claim, duration_secs)
        })
    });
    let results = threads.map(|thread| thread.join().unwrap());
    let db = Database::open(&path).unwrap();
    let winner = db.inspect_lease(request.scope()).unwrap();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 2);
    for result in results {
        match result {
            Ok(lease) => assert_eq!(lease, winner),
            Err(reason) => assert_eq!(reason, Reason::IdConflict),
        }
    }
    assert_eq!(db.outstanding_leases().unwrap(), [winner]);
}

#[test]
fn failed_commits_never_acknowledge_or_partially_apply_a_change() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = Database::open(&path).unwrap();
    let (state, request) = fixture();
    db.save(&state).unwrap();
    // A deferred constraint lets each statement succeed and fails COMMIT itself.
    let sql = Connection::open(&path).unwrap();
    sql.execute_batch(
        "CREATE TABLE fault(id INTEGER REFERENCES registry(id) DEFERRABLE INITIALLY DEFERRED);
         CREATE TRIGGER fail_insert AFTER INSERT ON job_leases
            BEGIN INSERT INTO fault VALUES(2); END;
         CREATE TRIGGER fail_update AFTER UPDATE ON job_leases
            BEGIN INSERT INTO fault VALUES(2); END;",
    )
    .unwrap();
    assert_eq!(db.acquire_lease(request.clone(), 10), Err(Reason::Storage));
    assert!(db.outstanding_leases().unwrap().is_empty());
    sql.execute_batch("DROP TRIGGER fail_insert").unwrap();
    let original = db.acquire_lease(request.clone(), 20).unwrap();
    assert_eq!(original.acquired_at, 20);
    assert_eq!(db.release_lease(request.scope(), 30), Err(Reason::Storage));
    drop(db);
    let db = Database::open(&path).unwrap();
    assert_eq!(db.inspect_lease(request.scope()), Ok(original));
    sql.execute_batch("DROP TRIGGER fail_update").unwrap();
    assert_eq!(
        db.release_lease(request.scope(), 40).unwrap().released_at,
        Some(40)
    );
}

#[test]
fn upgrading_a_v1_registry_preserves_the_snapshot_and_keeps_leases_outside_it() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let (state, mut request) = fixture();
    let snapshot = serde_json::to_string(&state).unwrap();
    let old = Connection::open(&path).unwrap();
    old.execute_batch(
        "CREATE TABLE registry(id INTEGER PRIMARY KEY CHECK(id=1), snapshot TEXT NOT NULL);
         PRAGMA user_version=1;",
    )
    .unwrap();
    old.execute("INSERT INTO registry VALUES(1, ?1)", [&snapshot])
        .unwrap();
    drop(old);

    let db = Database::open(&path).unwrap();
    assert!(db.outstanding_leases().unwrap().is_empty());
    for id in 1..=257 {
        request.job_id = Uuid::from_u128(id);
        db.acquire_lease(request.clone(), 10).unwrap();
    }
    let old = Connection::open(&path).unwrap();
    let version: u32 = old
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap();
    let stored: String = old
        .query_row("SELECT snapshot FROM registry WHERE id=1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(version, 1);
    assert_eq!(stored, snapshot);
    assert_eq!(db.save(&State::defaults()), Err(Reason::InUse));
    db.save(&State {
        paused: true,
        ..state
    })
    .unwrap();
    drop(db);
    let db = Database::open(&path).unwrap();
    assert_eq!(db.outstanding_leases().unwrap().len(), 257);
}

#[test]
fn corrupted_rows_do_not_get_replaced_or_hide_outstanding_jobs() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = Database::open(&path).unwrap();
    let (state, mut request) = fixture();
    db.save(&state).unwrap();
    db.acquire_lease(request.clone(), 1).unwrap();
    request.job_id = Uuid::from_u128(2);
    Connection::open(&path)
        .unwrap()
        .execute(
            "UPDATE job_leases SET job_id=?1",
            [request.job_id.to_string()],
        )
        .unwrap();
    assert_eq!(db.outstanding_leases(), Err(Reason::Storage));
    assert_eq!(db.release_lease(request.scope(), 2), Err(Reason::Storage));
    assert_eq!(db.acquire_lease(request, 3), Err(Reason::Storage));
}
