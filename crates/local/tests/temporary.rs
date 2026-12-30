mod common;
use common::idle;
use rusqlite::Connection;
use std::sync::Arc;
use t3fleet_core::{
    AllocationState, BudgetEvent, Change, Cost, Kind, Money, Rate, Reason, ReservationRequest,
    RunBudget, RunOwner, Store,
};
use t3fleet_core::{Coordinator, Machine, Observation, Provider};
use t3fleet_local::{
    Database,
    temporary::{SimulatedFleet, Status::*},
};
use uuid::Uuid;

fn usd(micros: u64) -> Money {
    Money {
        currency: "USD".into(),
        micros,
    }
}

fn request() -> ReservationRequest {
    ReservationRequest {
        provider: Kind::Boat,
        account: "account".into(),
        duration_secs: 120,
        rate: Some(Rate {
            price: usd(10),
            unit_secs: 60,
        }),
    }
}

fn open(db: &Database) -> RunOwner {
    let owner = RunOwner {
        run_id: Uuid::from_u128(10),
        origin: "local".into(),
        project: "fleet".into(),
    };
    let budget = RunBudget {
        owner: owner.clone(),
        max_resources: 3,
        duration_secs: 300,
        limit: usd(60),
    };
    assert_eq!(db.open_run(budget, 10), Ok(Change::Applied));
    owner
}

fn simulate(db: &Database) -> SimulatedFleet<'_> {
    SimulatedFleet::new(db, Kind::Boat, "account").unwrap()
}

fn count(sql: &Connection) -> u32 {
    sql.query_row("SELECT count(*) FROM simulated_resources", [], |row| {
        row.get(0)
    })
    .unwrap()
}

#[test]
fn third_refused_keeps_two_distinct_obligations_and_settles_only_confirmed_cleanup() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = Database::open(&path).unwrap();
    let owner = open(&db);
    let sql = Connection::open(&path).unwrap();
    sql.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON simulated_resources
         WHEN (SELECT count(*) FROM simulated_resources)=2 BEGIN SELECT RAISE(IGNORE); END;",
    )
    .unwrap();
    let ids = [1, 2, 3].map(Uuid::from_u128);
    let batch = simulate(&db).allocate(&owner, &ids, request(), 20).unwrap();
    assert_eq!(batch.stopped, Some(Reason::ProviderFailed));
    let items = batch.allocations;
    assert_eq!(
        items.iter().map(|a| a.status).collect::<Vec<_>>(),
        [Active, Active, Unused]
    );
    assert!(
        items[0].cleanup_required() && items[1].cleanup_required() && !items[2].cleanup_required()
    );
    let a = &items[0].target;
    let b = &items[1].target;
    assert_ne!(a.key, b.key);
    assert_ne!(a.environment, b.environment);
    assert_eq!(db.load().unwrap().machines.len(), 2);
    let run = db.inspect_run(&owner).unwrap();
    let fleet = simulate(&db);
    assert_eq!(fleet.destination(&owner, ids[0], 10, 21).as_ref(), Ok(a));
    assert_eq!(fleet.destination(&owner, ids[1], 10, 21).as_ref(), Ok(b));
    assert_eq!(
        fleet.destination(&owner, ids[1], 120, 21),
        Err(Reason::Deadline)
    );
    assert_eq!(run.activity(21).occupied, 2);
    assert_eq!(run.activity(21).cost.outstanding, 40);
    assert_eq!(count(&sql), 2);
    drop(db);

    let db = Database::open(&path).unwrap();
    let fleet = simulate(&db);
    assert_eq!(
        fleet
            .allocate(&owner, &ids, request(), 30)
            .unwrap()
            .allocations,
        items
    );
    assert_eq!(fleet.cleanup(a, false, 30), Err(Reason::Declined));
    let mut other = a.clone();
    other.owner.origin = "unknown".into();
    assert_eq!(
        fleet.cleanup(&other, true, 30),
        Err(Reason::IdentityMismatch)
    );
    other = b.clone();
    other.operation = a.operation;
    assert_eq!(
        fleet.cleanup(&other, true, 30),
        Err(Reason::IdentityMismatch)
    );

    // A user-managed machine with the same display name never becomes a target.
    let mut registry = db.load().unwrap();
    registry.machines[0].machine.name = a.key.resource.clone();
    db.save(&registry).unwrap();
    fleet.reconcile(&owner, ids[0], 40).unwrap();
    assert_eq!(db.run_activity(40).unwrap()[0].cost.estimated, 10);
    assert_eq!(fleet.cleanup(a, true, 39), Err(Reason::InvalidInput));
    fleet.observe(a, &idle(a, 50, &[]), false, 50).unwrap();
    assert_eq!(fleet.delete(a, true, 50), Err(Reason::UnknownOutcome));
    let stopped = fleet.cleanup(a, true, 50).unwrap();
    assert_eq!(stopped.status, Stopped);
    assert!(stopped.cleanup_required());
    assert_eq!(fleet.delete(a, true, 50), Err(Reason::InUse));
    fleet.observe(a, &idle(a, 51, &[]), false, 51).unwrap();
    assert_eq!(fleet.delete(a, false, 51), Err(Reason::Declined));
    let retired = fleet.delete(a, true, 51).unwrap();
    assert_eq!(retired.status, Retired);
    assert_eq!(fleet.cleanup(a, true, 90), Ok(retired));
    let activity = db.run_activity(90).unwrap().pop().unwrap();
    assert_eq!(activity.occupied, 1);
    assert_eq!(activity.reservations[0].runtime_secs, 31);
    assert_eq!(activity.reservations[0].state, AllocationState::Settled);
    assert_eq!(
        activity.cost,
        Cost {
            estimated: 10,
            confirmed: 10,
            outstanding: 20
        }
    );
    fleet.observe(b, &idle(b, 90, &[]), false, 90).unwrap();
    fleet.cleanup(b, true, 90).unwrap();
    fleet.observe(b, &idle(b, 91, &[]), false, 91).unwrap();
    fleet.delete(b, true, 91).unwrap();
    assert_eq!(
        db.run_activity(91).unwrap()[0].cost,
        Cost {
            estimated: 30,
            confirmed: 30,
            outstanding: 0
        }
    );
    assert_eq!(
        db.load().unwrap().machines[0].machine,
        registry.machines[0].machine
    );
    let replay = fleet.allocate(&owner, &ids, request(), 110).unwrap();
    assert!(replay.allocations.iter().all(|a| !a.cleanup_required()));
    assert_eq!(count(&sql), 2);
}

struct NoPower;
#[async_trait::async_trait]
impl Provider for NoPower {
    async fn inspect(&self, _: &Machine) -> Result<Observation, Reason> {
        panic!("no power inspection")
    }
    async fn wake(&self, _: &Machine) -> Result<(), Reason> {
        panic!("no wake")
    }
}

#[test]
fn lost_create_and_retire_replies_recover_without_a_second_mutation() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = Arc::new(Database::open(&path).unwrap());
    let core = Coordinator::open(db.clone(), Arc::new(NoPower)).unwrap();
    let owner = open(&db);
    let sql = Connection::open(&path).unwrap();
    let ids = [1, 2, 3].map(Uuid::from_u128);
    // The second resource exists, but Fleet cannot record the reply.
    sql.execute_batch(
        "CREATE TRIGGER lost BEFORE INSERT ON run_events
         WHEN (SELECT count(*) FROM simulated_resources)=2 AND json_type(NEW.event,'$.Bind') IS NOT NULL
         BEGIN SELECT RAISE(ABORT,'lost'); END;"
    ).unwrap();
    let batch = simulate(&db).allocate(&owner, &ids, request(), 20).unwrap();
    assert_eq!(batch.stopped, Some(Reason::Storage));
    assert_eq!(
        batch
            .allocations
            .iter()
            .map(|a| a.status)
            .collect::<Vec<_>>(),
        [Active, Creating, Unused]
    );
    assert!(batch.allocations[1].cleanup_required());
    let pending = &batch.allocations[1].target;
    assert_eq!(count(&sql), 2);
    let activity = db.run_activity(30).unwrap().pop().unwrap();
    assert_eq!(activity.occupied, 2);
    assert_eq!(activity.reservations[1].state, AllocationState::Pending);
    assert_eq!(activity.reservations[2].issued_at, None);
    assert_eq!(activity.cost.outstanding, 40);
    assert_eq!(
        db.record_run(&owner, ids[1], BudgetEvent::ConfirmUnused, 30),
        Err(Reason::IdConflict)
    );
    drop(core);
    drop(db);

    sql.execute_batch("DROP TRIGGER lost;").unwrap();
    let db = Arc::new(Database::open(&path).unwrap());
    let core = Coordinator::open(db.clone(), Arc::new(NoPower)).unwrap();
    assert_eq!(core.snapshot().unwrap().machines.len(), 2);
    drop(core);
    let fleet = simulate(&db);
    assert_eq!(fleet.inventory(&owner, 30).unwrap(), batch.allocations);
    assert_eq!(
        fleet
            .allocate(&owner, &ids, request(), 30)
            .unwrap()
            .allocations,
        batch.allocations
    );
    assert_eq!(
        fleet.cleanup(pending, true, 30),
        Err(Reason::UnknownOutcome)
    );
    let found = fleet.reconcile(&owner, ids[1], 30).unwrap();
    assert_eq!(&found.target, pending);
    assert_eq!(found.status, Active);
    assert_eq!(fleet.reconcile(&owner, ids[1], 30), Ok(found));
    assert_eq!(count(&sql), 2);
    sql.execute_batch(
        "CREATE TRIGGER lost BEFORE INSERT ON run_events
         WHEN json_type(NEW.event,'$.Observe.report.Bill') IS NOT NULL
         BEGIN SELECT RAISE(ABORT,'lost'); END;",
    )
    .unwrap();
    fleet
        .observe(pending, &idle(pending, 45, &[]), false, 45)
        .unwrap();
    assert_eq!(fleet.cleanup(pending, true, 45), Err(Reason::Storage));
    assert_eq!(fleet.inventory(&owner, 45).unwrap()[1].status, Retiring);
    assert_eq!(db.run_activity(45).unwrap()[0].occupied, 2);
    assert_eq!(
        fleet.destination(&owner, ids[1], 1, 45),
        Err(Reason::NotRunning)
    );
    drop(db);

    sql.execute_batch("DROP TRIGGER lost;").unwrap();
    let db = Database::open(&path).unwrap();
    let fleet = simulate(&db);
    let stopped = fleet.reconcile(&owner, ids[1], 100).unwrap();
    assert_eq!(stopped.status, Stopped);
    assert_eq!(stopped.stopped_at, Some(45));
    assert!(stopped.cleanup_required());
    assert_eq!(stopped.residual_micros, 10);
    assert_eq!(fleet.cleanup(pending, true, 100), Ok(stopped));
    assert_eq!(db.run_activity(100).unwrap()[0].occupied, 2);
    assert_eq!(
        fleet.destination(&owner, ids[1], 1, 100),
        Err(Reason::NotRunning)
    );
    assert_eq!(fleet.delete(pending, true, 100), Err(Reason::InUse));
    fleet
        .observe(pending, &idle(pending, 101, &[]), false, 101)
        .unwrap();
    sql.execute_batch(
        "CREATE TRIGGER lost BEFORE INSERT ON run_events
         WHEN json_type(NEW.event,'$.Observe.report.End') IS NOT NULL
         BEGIN SELECT RAISE(ABORT,'lost'); END;",
    )
    .unwrap();
    assert_eq!(fleet.delete(pending, true, 101), Err(Reason::Storage));
    assert_eq!(fleet.inventory(&owner, 101).unwrap()[1].status, Deleting);
    assert_eq!(
        fleet.delete(pending, true, 102),
        Err(Reason::UnknownOutcome)
    );
    assert_eq!(db.run_activity(102).unwrap()[0].occupied, 2);
    drop(db);
    sql.execute_batch("DROP TRIGGER lost;").unwrap();
    let db = Database::open(&path).unwrap();
    let fleet = simulate(&db);
    let recovered = fleet.reconcile(&owner, ids[1], 105).unwrap();
    assert_eq!(recovered.status, Retired);
    assert!(!recovered.cleanup_required());
    assert_eq!(recovered.stopped_at, Some(45));
    assert_eq!(recovered.residual_micros, 10);
    assert_eq!(fleet.delete(pending, true, 106), Ok(recovered));
    let activity = db.run_activity(106).unwrap().pop().unwrap();
    assert_eq!(activity.reservations[1].runtime_secs, 81);
    assert_eq!(activity.reservations[1].ended_at, Some(101));
    assert_eq!(activity.reservations[1].unknown_secs, 0);
    assert_eq!(
        activity.cost,
        Cost {
            estimated: 20,
            confirmed: 20,
            outstanding: 20
        }
    );
    assert_eq!(count(&sql), 2);
}

#[test]
fn admission_is_atomic_and_never_adopts_an_existing_reservation() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = Database::open(&path).unwrap();
    let owner = open(&db);
    let fleet = simulate(&db);
    let ids = [1, 2, 3, 4].map(Uuid::from_u128);
    let reject = |ops: &[Uuid], quote| fleet.allocate(&owner, ops, quote, 20).unwrap_err();
    let mut quote = request();
    quote.rate = None;
    assert_eq!(reject(&ids, quote), Reason::UnknownRate);
    quote = request();
    quote.duration_secs = 121;
    assert_eq!(reject(&ids[..3], quote), Reason::BudgetExceeded);
    assert_eq!(reject(&ids, request()), Reason::Capacity);
    assert_eq!(reject(&[ids[0]; 2], request()), Reason::InvalidInput);
    quote = request();
    quote.provider = Kind::Instabox;
    assert!(!fleet.supports(&quote));
    assert_eq!(reject(&ids, quote), Reason::SetupRequired);
    assert!(db.run_activity(20).unwrap()[0].reservations.is_empty());
    assert_eq!(
        db.record_run(&owner, ids[0], BudgetEvent::Reserve(request()), 20),
        Ok(Change::Applied)
    );
    assert_eq!(reject(&ids[..1], request()), Reason::IdConflict);
    assert!(fleet.inventory(&owner, 20).unwrap().is_empty());
    assert_eq!(count(&Connection::open(path).unwrap()), 0);
}

#[test]
fn concurrent_replay_creates_once_and_cannot_change_the_quote_or_grow_the_batch() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = Database::open(&path).unwrap();
    let owner = open(&db);
    let id = Uuid::new_v4();
    let barrier = std::sync::Barrier::new(2);
    let attempt = || {
        let connection = Database::open(&path).unwrap();
        barrier.wait();
        let batch = simulate(&connection)
            .allocate(&owner, &[id], request(), 20)
            .unwrap();
        assert_eq!(batch.stopped, None);
        batch.allocations[0].target.clone()
    };
    std::thread::scope(|s| {
        let a = s.spawn(attempt);
        let b = s.spawn(attempt);
        assert_eq!(a.join().unwrap(), b.join().unwrap());
    });
    let fleet = simulate(&db);
    let mut quote = request();
    quote.duration_secs -= 1;
    assert_eq!(
        fleet.allocate(&owner, &[id], quote, 30).unwrap_err(),
        Reason::IdConflict
    );
    assert_eq!(
        fleet
            .allocate(&owner, &[Uuid::new_v4(), id], request(), 30)
            .unwrap_err(),
        Reason::IdConflict
    );
    assert_eq!(fleet.inventory(&owner, 30).unwrap()[0].status, Active);
    assert_eq!(db.run_activity(30).unwrap()[0].occupied, 1);
    assert_eq!(count(&Connection::open(path).unwrap()), 1);
}

#[test]
fn restart_before_create_needs_explicit_recovery_of_both_kinds_of_hold() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = Database::open(&path).unwrap();
    let owner = open(&db);
    let ids = [1, 2].map(Uuid::from_u128);
    let sql = Connection::open(&path).unwrap();
    sql.execute_batch(
        "CREATE TRIGGER interrupt BEFORE INSERT ON simulated_resources
         BEGIN SELECT RAISE(ABORT,'interrupted'); END;
         CREATE TRIGGER no_cancel BEFORE INSERT ON run_events WHEN NEW.event='\"Cancel\"'
         BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    )
    .unwrap();
    assert_eq!(
        simulate(&db)
            .allocate(&owner, &ids, request(), 20)
            .unwrap_err(),
        Reason::Storage
    );
    drop(db);
    sql.execute_batch("DROP TRIGGER interrupt; DROP TRIGGER no_cancel;")
        .unwrap();
    let db = Database::open(&path).unwrap();
    let fleet = simulate(&db);
    let items = fleet.inventory(&owner, 40).unwrap();
    assert_eq!([items[0].status, items[1].status], [Creating, Reserved]);
    assert_eq!(db.run_activity(40).unwrap()[0].cost.outstanding, 40);
    let wrong = SimulatedFleet::new(&db, Kind::Boat, "other").unwrap();
    assert_eq!(
        wrong.reconcile(&owner, ids[0], 40),
        Err(Reason::IdentityMismatch)
    );
    for id in ids {
        assert_eq!(fleet.reconcile(&owner, id, 40).unwrap().status, Unused);
    }
    assert_eq!(db.run_activity(40).unwrap()[0].cost.committed(), 0);
    assert_eq!(count(&sql), 0);
}

#[test]
fn continuous_verified_idle_is_required_and_cancellation_survives_restart() {
    use t3fleet_local::temporary::{Evidence, Watch::*};
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = Database::open(&path).unwrap();
    let owner = open(&db);
    let fleet = simulate(&db);
    let t = &fleet
        .allocate(&owner, &[Uuid::new_v4()], request(), 20)
        .unwrap()
        .allocations[0]
        .target;
    let sample = |at| Evidence {
        last_activity: 20,
        ..idle(t, at, &[])
    };
    assert_eq!(fleet.cleanup(t, true, 80), Err(Reason::InUse));
    assert_eq!(fleet.stop_if_idle(t, 80), Err(Reason::InUse));
    assert_eq!(fleet.observe(t, &sample(80), false, 80), Ok(Manual));
    assert_eq!(fleet.stop_if_idle(t, 80), Err(Reason::InUse));
    assert_eq!(fleet.cleanup(t, true, 96), Err(Reason::InvalidMetadata));
    let problems: &[fn(&mut Evidence)] = &[
        |e| e.activity_at -= 16,
        |e| e.tasks_at -= 16,
        |e| e.tasks_at += 1,
        |e| e.verified = false,
        |e| e.last_activity = e.activity_at,
        |e| e.connections = 1,
        |e| e.pending = 1,
        |e| e.running = 1,
        |e| e.expires = None,
        |e| e.expires = Some(e.activity_at + 30),
        |e| e.target.environment = "another".into(),
        |e| e.target.key.account = "another".into(),
        |e| e.target.owner.origin = "another".into(),
    ];
    let mut at = 100;
    for change in problems {
        let mut bad = sample(at + 1);
        change(&mut bad);
        assert!(matches!(
            fleet.observe(t, &sample(at), true, at),
            Ok(Grace { .. })
        ));
        assert!(fleet.observe(t, &bad, true, at + 1).is_err());
        assert_eq!(fleet.stop_if_idle(t, at + 1), Err(Reason::InUse));
        at += 2;
    }
    let watch = |at| fleet.observe(t, &sample(at), true, at);
    assert_eq!(watch(130), Ok(Grace { until: 160 }));
    assert_eq!(watch(146), Ok(Grace { until: 176 }));
    let changed = Evidence {
        last_activity: 21,
        ..sample(155)
    };
    assert_eq!(
        fleet.observe(t, &changed, true, 155),
        Ok(Grace { until: 185 })
    );
    assert_eq!(watch(160), Ok(Grace { until: 190 }));
    assert_eq!(watch(175), Ok(Grace { until: 190 }));
    assert_eq!(fleet.stop_if_idle(t, 190), Err(Reason::InUse));
    assert_eq!(watch(190), Ok(Ready));
    assert_eq!(fleet.cleanup(t, true, 190), Err(Reason::InUse));
    fleet.cancel_watch(t, 190).unwrap();
    drop(db);
    let db = Database::open(&path).unwrap();
    let fleet = simulate(&db);
    assert_eq!(fleet.stop_if_idle(t, 191), Err(Reason::InUse));
    for at in [200, 215, 230] {
        fleet.observe(t, &sample(at), true, at).unwrap();
    }
    assert_eq!(fleet.stop_if_idle(t, 230).unwrap().status, Stopped);
}

#[test]
fn changed_evidence_after_intent_fences_placement_until_explicit_recovery() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = Database::open(&path).unwrap();
    let owner = open(&db);
    let fleet = simulate(&db);
    let op = Uuid::new_v4();
    let t = &fleet
        .allocate(&owner, &[op], request(), 20)
        .unwrap()
        .allocations[0]
        .target;
    let sql = Connection::open(&path).unwrap();
    sql.execute_batch(
        "CREATE TRIGGER cancel AFTER UPDATE OF retiring ON temporary_operations
        BEGIN UPDATE retirement_watch SET observation=NULL; END;",
    )
    .unwrap();
    fleet.observe(t, &idle(t, 30, &[]), false, 30).unwrap();
    assert_eq!(fleet.cleanup(t, true, 30), Err(Reason::InUse));
    assert_eq!(fleet.inventory(&owner, 30).unwrap()[0].status, Retiring);
    assert_eq!(
        fleet.destination(&owner, op, 1, 31),
        Err(Reason::NotRunning)
    );
    drop(db);
    let db = Database::open(&path).unwrap();
    let fleet = simulate(&db);
    assert_eq!(fleet.reconcile(&owner, op, 31).unwrap().status, Active);
    assert_eq!(fleet.cleanup(t, true, 31), Err(Reason::InUse));
}

#[test]
fn deletion_rechecks_account_ownership_and_stopped_state_after_intent() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = Database::open(&path).unwrap();
    let owner = open(&db);
    let fleet = simulate(&db);
    let id = Uuid::new_v4();
    let t = &fleet
        .allocate(&owner, &[id], request(), 20)
        .unwrap()
        .allocations[0]
        .target;
    let outdated_tasks = |at| {
        let mut sample = idle(t, at, &[]);
        sample.tasks_at -= 2;
        assert_eq!(
            fleet.observe(t, &sample, false, at),
            Err(Reason::InvalidMetadata)
        );
    };
    outdated_tasks(25);
    assert_eq!(fleet.cleanup(t, true, 25), Err(Reason::InUse));
    fleet.observe(t, &idle(t, 26, &[]), false, 26).unwrap();
    fleet.cleanup(t, true, 26).unwrap();
    outdated_tasks(29);
    assert_eq!(fleet.delete(t, true, 29), Err(Reason::InUse));
    fleet.observe(t, &idle(t, 31, &[]), false, 31).unwrap();
    assert_eq!(fleet.delete(t, true, 47), Err(Reason::InvalidMetadata));
    let mut sample = idle(t, 48, &[]);
    sample.connections = 1;
    assert_eq!(fleet.observe(t, &sample, false, 48), Err(Reason::InUse));
    assert_eq!(
        fleet.observe(t, &idle(t, 47, &[]), false, 49),
        Err(Reason::InvalidInput)
    );
    fleet.observe(t, &idle(t, 50, &[]), false, 50).unwrap();
    let wrong = SimulatedFleet::new(&db, Kind::Boat, "wrong").unwrap();
    assert_eq!(wrong.delete(t, true, 50), Err(Reason::IdentityMismatch));
    let sql = Connection::open(&path).unwrap();
    sql.execute_batch(
        "CREATE TRIGGER drift AFTER UPDATE OF deleting ON temporary_stops
        WHEN NEW.deleting=1 BEGIN UPDATE simulated_resources
        SET target=json_set(target,'$.owner.project','another'); END;",
    )
    .unwrap();
    assert_eq!(fleet.delete(t, true, 50), Err(Reason::IdentityMismatch));
    assert_eq!(
        fleet.reconcile(&owner, id, 51),
        Err(Reason::IdentityMismatch)
    );
    assert_eq!(fleet.inventory(&owner, 51).unwrap()[0].status, Deleting);
    assert_eq!(db.run_activity(51).unwrap()[0].occupied, 1);
    drop(db);
    sql.execute_batch(
        "DROP TRIGGER drift;
        UPDATE simulated_resources SET target=json_set(target,'$.owner.project','fleet');
        UPDATE simulated_stops SET stopped_at=31;",
    )
    .unwrap();
    let db = Database::open(&path).unwrap();
    let fleet = simulate(&db);
    assert_eq!(fleet.reconcile(&owner, id, 52), Err(Reason::UnknownOutcome));
    sql.execute_batch("UPDATE simulated_stops SET stopped_at=26")
        .unwrap();
    let recovered = fleet.reconcile(&owner, id, 53).unwrap();
    assert_eq!(recovered.status, Stopped);
    assert_eq!(fleet.delete(t, true, 53), Err(Reason::InUse));
    fleet.observe(t, &idle(t, 54, &[]), false, 54).unwrap();
    assert_eq!(fleet.delete(t, true, 54).unwrap().status, Retired);
}
