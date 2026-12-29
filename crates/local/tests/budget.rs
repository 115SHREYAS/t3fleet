use std::sync::{Arc, Barrier};
use t3fleet_core::{
    BudgetEvent::*, Change::*, Kind, Money, Rate, Reason, ReservationRequest, RunBudget, RunOwner,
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
