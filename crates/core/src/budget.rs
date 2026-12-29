//! One reservation per temporary resource, independent of job and wake counts.
//! Times are Unix seconds. Callers must durably commit a fresh Issue before acting.
use crate::{Kind, Reason, valid_id};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunOwner {
    pub run_id: Uuid,
    pub origin: String,
    pub project: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Money {
    /// Three uppercase ASCII letters. No exchange or implicit default currency.
    pub currency: String,
    pub micros: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunBudget {
    pub owner: RunOwner,
    pub max_resources: u32,
    /// Wall time from opening the run, including time between allocations.
    pub duration_secs: u32,
    pub limit: Money,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rate {
    pub price: Money,
    /// Charge once per started unit of aggregate billable time on this resource.
    pub unit_secs: u32,
}

impl Rate {
    fn cost(&self, seconds: u64) -> u128 {
        u128::from(seconds.div_ceil(self.unit_secs.into())) * u128::from(self.price.micros)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReservationRequest {
    pub provider: Kind,
    pub account: String,
    /// Maximum lifetime starting at Issue, including setup and cleanup.
    pub duration_secs: u32,
    /// None means unknown. A known zero price is explicit.
    pub rate: Option<Rate>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BudgetEvent {
    Reserve(ReservationRequest),
    /// Consume the one permission to attempt allocation. Reconcile a lost reply.
    Issue,
    /// Only an unissued hold can be cancelled.
    Cancel,
    /// Positive evidence that the issued attempt is over and incurred no liability.
    ConfirmUnused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum Change {
    Applied,
    Replay,
}

#[derive(Debug)]
struct Reservation {
    request: ReservationRequest,
    reserved_at: u64,
    issued_at: Option<u64>,
    unused: bool,
}

impl Reservation {
    fn commitment(&self, now: u64) -> (u128, bool) {
        let duration = u64::from(self.request.duration_secs);
        let elapsed = self.issued_at.map_or(0, |at| now.saturating_sub(at));
        let rate = self.request.rate.as_ref().unwrap(); // checked at admission
        (
            rate.cost(duration.max(elapsed)),
            self.issued_at.is_some_and(|at| now < at) || elapsed >= duration,
        )
    }
}

#[derive(Debug)]
pub struct Run {
    budget: RunBudget,
    opened_at: u64,
    reservations: BTreeMap<Uuid, Reservation>,
}

impl Run {
    pub fn open(budget: RunBudget, now: u64) -> Result<Self, Reason> {
        let owner = &budget.owner;
        if owner.run_id.is_nil()
            || !valid_id(&owner.origin)
            || !valid_id(&owner.project)
            || budget.max_resources == 0
            || budget.duration_secs == 0
            || now.checked_add(budget.duration_secs.into()).is_none()
            || budget.limit.currency.len() != 3
            || !budget
                .limit
                .currency
                .bytes()
                .all(|b| b.is_ascii_uppercase())
        {
            return Err(Reason::InvalidInput);
        }
        Ok(Self {
            budget,
            opened_at: now,
            reservations: BTreeMap::new(),
        })
    }

    pub fn budget(&self) -> &RunBudget {
        &self.budget
    }

    pub fn deadline(&self) -> u64 {
        self.opened_at + u64::from(self.budget.duration_secs)
    }

    /// Check existing exposure before either reserving or issuing. Expiry never
    /// releases capacity or money, and a rejected proposal is not an overrun.
    fn check(&self, now: u64, duration: u32, additional: Option<u128>) -> Result<(), Reason> {
        let mut active = 0;
        let mut committed = 0u128;
        for r in self.reservations.values().filter(|r| !r.unused) {
            let (amount, review) = r.commitment(now);
            if review || now < r.reserved_at {
                return Err(Reason::BudgetReview);
            }
            active += 1;
            committed = committed.saturating_add(amount);
        }
        let limit = u128::from(self.budget.limit.micros);
        if committed > limit || now < self.opened_at {
            return Err(Reason::BudgetReview);
        }
        if self.deadline().saturating_sub(now) < duration.into() {
            return Err(Reason::Deadline);
        }
        if let Some(extra) = additional {
            if active >= self.budget.max_resources {
                return Err(Reason::Capacity);
            }
            if extra > limit - committed {
                return Err(Reason::BudgetExceeded);
            }
        }
        Ok(())
    }

    /// Apply to a private copy under the ledger write transaction. Only a
    /// committed Change::Applied for Issue authorizes one new attempt.
    pub fn apply(&mut self, id: Uuid, event: BudgetEvent, now: u64) -> Result<Change, Reason> {
        use BudgetEvent::*;
        if id.is_nil() {
            return Err(Reason::InvalidInput);
        }
        if let Reserve(request) = event {
            if let Some(r) = self.reservations.get(&id) {
                return if r.request == request {
                    Ok(Change::Replay)
                } else {
                    Err(Reason::IdConflict)
                };
            }
            let rate = request.rate.as_ref().ok_or(Reason::UnknownRate)?;
            if request.duration_secs == 0
                || !valid_id(&request.account)
                || rate.unit_secs == 0
                || rate.price.currency != self.budget.limit.currency
            {
                return Err(Reason::InvalidInput);
            }
            self.check(
                now,
                request.duration_secs,
                Some(rate.cost(request.duration_secs.into())),
            )?;
            self.reservations.insert(
                id,
                Reservation {
                    request,
                    reserved_at: now,
                    issued_at: None,
                    unused: false,
                },
            );
            return Ok(Change::Applied);
        }
        let r = self.reservations.get(&id).ok_or(Reason::InvalidInput)?;
        match event {
            Issue if r.issued_at.is_some() => return Ok(Change::Replay),
            Cancel if r.issued_at.is_some() => return Err(Reason::IdConflict),
            ConfirmUnused if r.issued_at.is_none() => return Err(Reason::IdConflict),
            ConfirmUnused | Cancel if r.unused => return Ok(Change::Replay),
            Issue if !r.unused => {
                self.check(now, r.request.duration_secs, None)?;
                self.reservations.get_mut(&id).unwrap().issued_at = Some(now);
            }
            ConfirmUnused | Cancel => self.reservations.get_mut(&id).unwrap().unused = true,
            _ => return Err(Reason::IdConflict),
        }
        Ok(Change::Applied)
    }
}
