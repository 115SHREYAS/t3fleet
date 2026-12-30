use std::sync::{Arc, Barrier};
use t3fleet_core::{
    AllocationState, BudgetEvent::*, Change::*, Cost, Key, Kind, Money, Rate, Reason, Report,
    ReservationRequest, Review, RunBudget, RunOwner,
};
use t3fleet_local::Database;
use uuid::Uuid;

fn usd(micros: u64) -> Money {
    Money {
        currency: "USD".into(),
        micros,
    }
}

fn budget() -> RunBudget {
    RunBudget {
        owner: RunOwner {
            run_id: Uuid::from_u128(10),
            origin: "local".into(),
            project: "fleet".into(),
        },
        max_resources: 3,
        duration_secs: 300,
        limit: usd(30),
    }
}

fn request(seconds: u32) -> ReservationRequest {
    ReservationRequest {
        provider: Kind::Boat,
        account: "account".into(),
        duration_secs: seconds,
        rate: Some(Rate {
            price: usd(10),
            unit_secs: 60,
        }),
    }
}

#[test]
fn parallel_admission_and_issue_have_exactly_one_winner_across_connections() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let open = || Database::open(&path).unwrap();
    let owner = budget().owner;
    assert_eq!(open().open_run(budget(), 10), Ok(Applied));

    let race = |events: [_; 2]| {
        let barrier = Arc::new(Barrier::new(2));
        let threads = events.map(|(id, event)| {
            let (db, barrier, owner) = (open(), barrier.clone(), owner.clone());
            std::thread::spawn(move || {
                barrier.wait();
                db.record_run(&owner, id, event, 20)
            })
        });
        threads.map(|thread| thread.join().unwrap())
    };
    let [a, b] = [1, 2].map(Uuid::from_u128);
    let results = race([(a, Reserve(request(61))), (b, Reserve(request(61)))]);
    assert!(results.contains(&Err(Reason::BudgetExceeded)));
    assert!(results.contains(&Ok(Applied)));
    let id = if results[0].is_ok() { a } else { b };
    let results = race([(id, Issue), (id, Issue)]);
    assert!(results.contains(&Ok(Applied)));
    assert!(results.contains(&Ok(Replay)));

    let db = open();
    assert_eq!(db.open_run(budget(), 90), Ok(Replay));
    assert_eq!(db.inspect_run(&owner).unwrap().deadline(), 310);
    assert_eq!(db.record_run(&owner, id, Issue, 90), Ok(Replay));
    assert_eq!(
        db.record_run(&owner, Uuid::from_u128(3), Reserve(request(1)), 90),
        Err(Reason::BudgetReview)
    );
}

#[test]
fn scopes_claims_and_failed_writes_survive_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = Database::open(&path).unwrap();
    let owner = budget().owner;
    let id = Uuid::from_u128(1);
    assert_eq!(db.open_run(budget(), 10), Ok(Applied));
    let mut other = budget();
    other.owner.project = "other".into();
    assert_eq!(db.open_run(other.clone(), 20), Err(Reason::IdConflict));
    assert_eq!(
        db.record_run(&other.owner, id, Reserve(request(60)), 20),
        Err(Reason::IdentityMismatch)
    );
    other.owner.run_id = Uuid::from_u128(11);
    assert_eq!(db.open_run(other.clone(), 20), Ok(Applied));
    assert_eq!(
        db.record_run(&owner, id, Reserve(request(60)), 20),
        Ok(Applied)
    );
    assert_eq!(
        db.record_run(&other.owner, id, Reserve(request(60)), 20),
        Err(Reason::IdConflict)
    );
    let sql = rusqlite::Connection::open(&path).unwrap();
    sql.execute_batch(
        "CREATE TRIGGER fail BEFORE INSERT ON run_events BEGIN SELECT RAISE(ABORT, 'full'); END;",
    )
    .unwrap();
    assert_eq!(db.record_run(&owner, id, Issue, 30), Err(Reason::Storage));
    drop(db);
    sql.execute_batch("DROP TRIGGER fail;").unwrap();
    let db = Database::open(&path).unwrap();
    assert_eq!(db.record_run(&owner, id, Issue, 31), Ok(Applied));
}

fn key(resource: &str) -> Key {
    Key {
        provider: Kind::Boat,
        account: "account".into(),
        resource: resource.into(),
    }
}

fn interval(start: u64, end: u64, billable: bool) -> Report {
    Report::Interval {
        start,
        end,
        billable,
    }
}

fn bill(revision: u64, micros: u64, final_bill: bool) -> Report {
    Report::Bill {
        revision,
        total: usd(micros),
        final_bill,
    }
}

#[test]
fn shared_jobs_use_one_allocation_and_reconcile_missing_seconds_even_after_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = Database::open(&path).unwrap();
    let owner = budget().owner;
    let id = Uuid::from_u128(1);
    let box_id = key("box-1");
    assert_eq!(db.open_run(budget(), 10), Ok(Applied));
    assert_eq!(
        db.record_run(&owner, id, Reserve(request(120)), 10),
        Ok(Applied)
    );
    assert_eq!(db.record_run(&owner, id, Issue, 20), Ok(Applied));
    // Simulate one create. A lost acknowledgement must be reconciled by ID.
    assert_eq!(
        db.record_run(&owner, id, Bind(box_id.clone()), 21),
        Ok(Applied)
    );
    let run = db.inspect_run(&owner).unwrap();
    assert_eq!(run.check_placement(id, 50, 25), Ok(&box_id));
    assert_eq!(run.check_placement(id, 80, 40), Ok(&box_id));
    assert_eq!(run.check_placement(id, 101, 40), Err(Reason::Deadline));

    let record = |db: &Database, report, now| {
        db.record_run(
            &owner,
            id,
            Observe {
                key: box_id.clone(),
                report,
            },
            now,
        )
    };
    assert_eq!(record(&db, interval(20, 50, true), 50), Ok(Applied));
    assert_eq!(record(&db, interval(30, 60, true), 60), Ok(Applied));
    assert_eq!(record(&db, interval(30, 60, true), 60), Ok(Replay));
    assert_eq!(
        record(&db, interval(50, 70, false), 70),
        Err(Reason::IdConflict)
    );
    assert_eq!(record(&db, interval(70, 90, true), 90), Ok(Applied));
    assert_eq!(
        record(&db, bill(1, 10, true), 90),
        Err(Reason::InvalidInput)
    );
    assert_eq!(
        record(&db, Report::End { at: 89 }, 90),
        Err(Reason::InvalidInput)
    );
    assert_eq!(record(&db, Report::End { at: 100 }, 100), Ok(Applied));
    assert_eq!(
        db.record_run(&owner, id, ConfirmUnused, 100),
        Err(Reason::IdConflict)
    );
    let run = db.inspect_run(&owner).unwrap();
    assert!(run.check_placement(id, 1, 100).is_err());
    let activity = run.activity(100);
    assert_eq!(activity.occupied, 0);
    assert_eq!(activity.reservations[0].runtime_secs, 60);
    assert_eq!(activity.reservations[0].unknown_secs, 20);
    assert_eq!(
        activity.cost,
        Cost {
            estimated: 10,
            confirmed: 0,
            outstanding: 20
        }
    );
    drop(db);

    let db = Database::open(&path).unwrap();
    assert_eq!(record(&db, interval(90, 100, false), 110), Ok(Applied));
    assert_eq!(record(&db, interval(60, 70, true), 110), Ok(Applied));
    assert_eq!(
        record(&db, interval(19, 61, true), 110),
        Err(Reason::InvalidInput)
    );
    let activity = db.run_activity(110).unwrap().pop().unwrap();
    assert_eq!(activity.owner, owner);
    assert_eq!(activity.reservations[0].runtime_secs, 70);
    assert_eq!(activity.reservations[0].unknown_secs, 0);
    assert_eq!(activity.cost.estimated, 20);
    assert_eq!(activity.reservations[0].state, AllocationState::Ended);
}

#[test]
fn partial_failure_retains_the_unknown_attempt_and_blocks_duplicate_resource_attribution() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = Database::open(&path).unwrap();
    let owner = budget().owner;
    let [a, b, c] = [1, 2, 3].map(Uuid::from_u128);
    assert_eq!(db.open_run(budget(), 10), Ok(Applied));
    for id in [a, b, c] {
        assert_eq!(
            db.record_run(&owner, id, Reserve(request(60)), 10),
            Ok(Applied)
        );
    }
    for id in [a, b] {
        assert_eq!(db.record_run(&owner, id, Issue, 10), Ok(Applied));
    }
    assert_eq!(db.record_run(&owner, a, Bind(key("box")), 11), Ok(Applied));
    assert_eq!(
        db.record_run(&owner, b, Cancel, 11),
        Err(Reason::IdConflict)
    );
    assert_eq!(db.record_run(&owner, c, Cancel, 11), Ok(Applied));
    drop(db);

    let db = Database::open(&path).unwrap();
    let activity = db.run_activity(30).unwrap().pop().unwrap();
    assert_eq!(activity.occupied, 2);
    assert_eq!(activity.cost.outstanding, 20);
    assert_eq!(activity.reservations[1].state, AllocationState::Pending);
    assert_eq!(activity.reservations[1].unknown_secs, 20);
    assert_eq!(
        db.record_run(&owner, b, Bind(key("box")), 30),
        Err(Reason::IdConflict)
    );
    assert_eq!(db.record_run(&owner, b, ConfirmUnused, 31), Ok(Applied));
    assert_eq!(db.record_run(&owner, b, Issue, 32), Ok(Replay));
    assert_eq!(
        db.record_run(&owner, b, Bind(key("late")), 32),
        Err(Reason::IdConflict)
    );
    let mut other = budget();
    other.owner.run_id = Uuid::from_u128(12);
    other.owner.project = "another".into();
    let d = Uuid::from_u128(4);
    assert_eq!(db.open_run(other.clone(), 32), Ok(Applied));
    assert_eq!(
        db.record_run(&other.owner, d, Reserve(request(60)), 32),
        Ok(Applied)
    );
    assert_eq!(db.record_run(&other.owner, d, Issue, 32), Ok(Applied));
    assert_eq!(
        db.record_run(&other.owner, d, Bind(key("box")), 32),
        Err(Reason::IdConflict)
    );
    let runs = db.run_activity(32).unwrap();
    assert_eq!(runs[0].owner, other.owner);
    assert_eq!(runs[1].cost.outstanding, 10);
}

#[test]
fn delayed_cumulative_bills_replace_holds_and_overruns_block_all_new_work() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let db = Database::open(&path).unwrap();
    let owner = budget().owner;
    let [a, b, c] = [1, 2, 3].map(Uuid::from_u128);
    assert_eq!(db.open_run(budget(), 10), Ok(Applied));
    let report = |db: &Database, report, at| {
        db.record_run(
            &owner,
            a,
            Observe {
                key: key("box"),
                report,
            },
            at,
        )
    };
    for event in [Reserve(request(120)), Issue, Bind(key("box"))] {
        assert_eq!(db.record_run(&owner, a, event, 10), Ok(Applied));
    }
    assert_eq!(report(&db, interval(10, 40, true), 40), Ok(Applied));
    assert_eq!(report(&db, Report::End { at: 40 }, 40), Ok(Applied));
    assert_eq!(report(&db, bill(2, 8, false), 50), Ok(Applied));
    assert_eq!(report(&db, bill(2, 8, false), 51), Ok(Replay));
    assert_eq!(report(&db, bill(2, 9, false), 52), Err(Reason::IdConflict));
    assert_eq!(
        db.run_activity(52).unwrap()[0].cost,
        Cost {
            estimated: 10,
            confirmed: 8,
            outstanding: 12
        }
    );
    assert_eq!(
        db.record_run(&owner, b, Reserve(request(120)), 53),
        Err(Reason::BudgetExceeded)
    );
    drop(db);
    let db = Database::open(&path).unwrap();
    assert_eq!(report(&db, bill(3, 10, true), 60), Ok(Applied));
    assert_eq!(report(&db, bill(1, 5, false), 61), Ok(Applied));
    assert_eq!(report(&db, bill(4, 9, true), 61), Err(Reason::IdConflict));
    let run = db.run_activity(61).unwrap().pop().unwrap();
    assert_eq!(
        run.cost,
        Cost {
            estimated: 10,
            confirmed: 10,
            outstanding: 0
        }
    );
    assert_eq!(run.reservations[0].state, AllocationState::Settled);

    for event in [Reserve(request(60)), Issue, Bind(key("another"))] {
        assert_eq!(db.record_run(&owner, b, event, 62), Ok(Applied));
    }
    assert_eq!(
        db.record_run(&owner, c, Reserve(request(60)), 62),
        Ok(Applied)
    );
    assert_eq!(report(&db, bill(4, 15, true), 63), Ok(Applied));
    let run = db.inspect_run(&owner).unwrap();
    assert_eq!(run.activity(63).review, Some(Review::Spend));
    assert_eq!(run.check_placement(b, 5, 63), Err(Reason::BudgetReview));
    assert_eq!(
        db.record_run(&owner, c, Issue, 63),
        Err(Reason::BudgetReview)
    );
    assert_eq!(
        db.record_run(&owner, Uuid::from_u128(4), Reserve(request(1)), 63),
        Err(Reason::BudgetReview)
    );
    assert_eq!(db.record_run(&owner, c, Cancel, 64), Ok(Applied));
    assert_eq!(report(&db, bill(5, u64::MAX, true), 65), Ok(Applied));
    let json = serde_json::to_value(db.run_activity(65).unwrap()).unwrap();
    assert_eq!(json[0]["cost"]["confirmed"], u64::MAX.to_string());
}

#[test]
fn partial_prices_use_billable_time_at_receipt_in_either_delivery_order() {
    for late in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("fleet.sqlite");
        let db = Database::open(&path).unwrap();
        let owner = budget().owner;
        let [a, b, c] = [1, 2, 3].map(Uuid::from_u128);
        assert_eq!(db.open_run(budget(), 10), Ok(Applied));
        for event in [Reserve(request(120)), Issue, Bind(key("box"))] {
            assert_eq!(db.record_run(&owner, a, event, 10), Ok(Applied));
        }
        assert_eq!(
            db.record_run(&owner, b, Reserve(request(60)), 10),
            Ok(Applied)
        );
        let report = |report, now| {
            db.record_run(
                &owner,
                a,
                Observe {
                    key: key("box"),
                    report,
                },
                now,
            )
        };
        let free = interval(10, 70, false);
        if !late {
            assert_eq!(report(free.clone(), 70), Ok(Applied));
        }
        assert_eq!(report(bill(1, 10, false), 70), Ok(Applied));
        if late {
            assert_eq!(db.run_activity(70).unwrap()[0].review, None);
            assert_eq!(report(interval(70, 90, true), 90), Ok(Applied));
            assert_eq!(report(free, 90), Ok(Applied));
        }
        drop(db);
        let db = Database::open(&path).unwrap();
        let run = db.inspect_run(&owner).unwrap();
        assert_eq!(run.activity(90).review, Some(Review::Price));
        assert!(run.activity(90).reservations[0].unknown_liability);
        assert_eq!(run.check_placement(a, 1, 90), Err(Reason::BudgetReview));
        assert_eq!(
            db.record_run(&owner, b, Issue, 90),
            Err(Reason::BudgetReview)
        );
        assert_eq!(
            db.record_run(&owner, c, Reserve(request(1)), 90),
            Err(Reason::BudgetReview)
        );
        let excess = Observe {
            key: key("box"),
            report: bill(2, 31, false),
        };
        assert_eq!(db.record_run(&owner, a, excess, 91), Ok(Applied));
        let activity = db.run_activity(91).unwrap().pop().unwrap();
        assert_eq!(activity.review, Some(Review::Spend));
        assert_eq!(activity.reservations[0].cost.outstanding, 0);
        assert!(activity.reservations[0].unknown_liability);
    }
}

#[test]
fn failed_attempt_without_a_resource_frees_only_capacity_until_settled() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("fleet.sqlite");
    let owner = budget().owner;
    let id = Uuid::from_u128(1);
    let db = Database::open(&path).unwrap();
    assert_eq!(db.open_run(budget(), 10), Ok(Applied));
    let event = |event| db.record_run(&owner, id, event, 20);
    let end = NoResource(Report::End { at: 20 });
    assert_eq!(event(Reserve(request(120))), Ok(Applied));
    assert!(event(end.clone()).is_err());
    assert_eq!(event(Issue), Ok(Applied));
    assert!(event(NoResource(bill(1, 5, true))).is_err());
    assert_eq!(event(end.clone()), Ok(Applied));
    assert_eq!(event(end), Ok(Replay));
    assert!(event(ConfirmUnused).is_err());
    assert!(event(Bind(key("late"))).is_err());
    assert_eq!(event(NoResource(bill(1, 5, false))), Ok(Applied));
    drop(db);
    let db = Database::open(&path).unwrap();
    let run = db.run_activity(30).unwrap().pop().unwrap();
    assert_eq!(run.occupied, 0);
    assert_eq!(run.cost.confirmed, 5);
    assert_eq!(run.cost.outstanding, 15);
    let settle = || db.record_run(&owner, id, NoResource(bill(2, 7, true)), 31);
    assert_eq!(settle(), Ok(Applied));
    assert_eq!(settle(), Ok(Replay));
    assert_eq!(db.run_activity(32).unwrap()[0].cost.committed(), 7);
}
