use t3fleet_core::{
    BudgetEvent::*, Change::*, Kind, Money, Rate, Reason, ReservationRequest, Run, RunBudget,
    RunOwner,
};
use uuid::Uuid;

fn budget() -> RunBudget {
    RunBudget {
        owner: RunOwner {
            run_id: Uuid::from_u128(10),
            origin: "local".into(),
            project: "fleet".into(),
        },
        max_resources: 2,
        duration_secs: 300,
        limit: Money {
            currency: "USD".into(),
            micros: 30,
        },
    }
}

fn request(seconds: u32) -> ReservationRequest {
    ReservationRequest {
        provider: Kind::Boat,
        account: "account".into(),
        duration_secs: seconds,
        rate: Some(Rate {
            price: Money {
                currency: "USD".into(),
                micros: 10,
            },
            unit_secs: 60,
        }),
    }
}

#[test]
fn reserves_started_units_and_never_issues_twice() {
    let mut run = Run::open(budget(), 10).unwrap();
    let [a, b, c] = [1, 2, 3].map(Uuid::from_u128);
    assert_eq!(run.apply(a, Reserve(request(61)), 10), Ok(Applied));
    assert_eq!(run.apply(a, Reserve(request(61)), 20), Ok(Replay));
    assert_eq!(
        run.apply(a, Reserve(request(62)), 20),
        Err(Reason::IdConflict)
    );
    assert_eq!(
        run.apply(b, Reserve(request(61)), 20),
        Err(Reason::BudgetExceeded)
    );
    assert_eq!(run.apply(b, Reserve(request(60)), 20), Ok(Applied));
    assert_eq!(run.apply(c, Reserve(request(1)), 20), Err(Reason::Capacity));
    assert_eq!(run.apply(a, Issue, 20), Ok(Applied));
    assert_eq!(run.apply(a, Cancel, 30), Err(Reason::IdConflict));
    assert_eq!(run.apply(a, Issue, 30), Ok(Replay));
    assert_eq!(run.apply(b, Issue, 81), Err(Reason::BudgetReview));
    assert_eq!(run.apply(a, ConfirmUnused, 81), Ok(Applied));
    assert_eq!(run.apply(a, ConfirmUnused, 82), Ok(Replay));
    assert_eq!(run.apply(a, Reserve(request(61)), 83), Ok(Replay));
    assert_eq!(run.apply(a, Issue, 83), Ok(Replay));
    assert_eq!(run.apply(b, Issue, 83), Ok(Applied));
}

#[test]
fn checks_lifetime_again_at_issue_and_rejects_reopening_a_cancelled_hold() {
    let mut run = Run::open(budget(), 10).unwrap();
    let id = Uuid::from_u128(1);
    assert_eq!(
        run.apply(id, Reserve(request(60)), 251),
        Err(Reason::Deadline)
    );
    assert_eq!(run.apply(id, Reserve(request(60)), 250), Ok(Applied));
    assert_eq!(run.apply(id, Issue, 251), Err(Reason::Deadline));
    assert_eq!(run.apply(id, Cancel, 252), Ok(Applied));
    assert_eq!(run.apply(id, Issue, 252), Err(Reason::IdConflict));
}

#[test]
fn invalid_scopes_unknown_prices_currency_mismatch_and_overflow_fail_closed() {
    assert!(Run::open(budget(), u64::MAX).is_err());
    let mut invalid = budget();
    invalid.owner.project.clear();
    assert!(Run::open(invalid, 10).is_err());
    let mut run = Run::open(budget(), 10).unwrap();
    let id = Uuid::from_u128(1);
    let mut reserve = |r| run.apply(id, Reserve(r), 10);
    let mut r = request(61);
    r.rate = None;
    assert_eq!(reserve(r), Err(Reason::UnknownRate));
    let mut r = request(61);
    r.rate.as_mut().unwrap().unit_secs = 0;
    assert_eq!(reserve(r), Err(Reason::InvalidInput));
    let mut r = request(61);
    r.rate.as_mut().unwrap().price.currency = "EUR".into();
    assert_eq!(reserve(r), Err(Reason::InvalidInput));
    let mut r = request(61);
    r.rate.as_mut().unwrap().price.micros = u64::MAX;
    assert_eq!(reserve(r), Err(Reason::BudgetExceeded));
}

#[test]
fn incomplete_billing_cannot_clear_review_or_hide_an_overdue_resource() {
    use t3fleet_core::{Key, Report, Review};
    let mut run = Run::open(budget(), 10).unwrap();
    let id = Uuid::from_u128(1);
    let key = Key {
        provider: Kind::Boat,
        account: "account".into(),
        resource: "one".into(),
    };
    let observe = |report| Observe {
        key: key.clone(),
        report,
    };
    for event in [Reserve(request(120)), Issue, Bind(key.clone())] {
        assert_eq!(run.apply(id, event, 10), Ok(Applied));
    }
    assert_eq!(run.activity(9).review, Some(Review::Clock));
    assert_eq!(run.activity(130).review, Some(Review::Duration));
    assert_eq!(run.activity(131).cost.outstanding, 30);
    let bill = |currency: &str| {
        observe(Report::Bill {
            revision: 1,
            total: Money {
                currency: currency.into(),
                micros: 15,
            },
            final_bill: false,
        })
    };
    assert_eq!(run.apply(id, bill("EUR"), 20), Err(Reason::InvalidInput));
    assert_eq!(run.apply(id, bill("USD"), 20), Ok(Applied));
    assert_eq!(run.activity(90).review, Some(Review::Price));
    assert_eq!(
        run.apply(id, observe(Report::End { at: 90 }), 90),
        Ok(Applied)
    );
    assert_eq!(run.activity(91).review, Some(Review::Price));
    assert_eq!(run.activity(91).cost.committed(), 20);
}
