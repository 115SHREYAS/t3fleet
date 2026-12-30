//! One reservation per temporary resource, independent of job and wake counts.
//! Times are Unix seconds. Callers must durably commit a fresh Issue before acting.
mod usage;
use crate::{Key, Kind, Reason, valid_id};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
pub use usage::*;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunOwner {
    #[schemars(with = "String", extend("format" = "uuid"))]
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
    /// Bind one immutable provider identity after a successful or reconciled attempt.
    Bind(Key),
    Observe {
        key: Key,
        report: Report,
    },
    /// A provider-confirmed End without a resource, then any Bills for
    /// that failed attempt. Unlike ConfirmUnused this preserves the hold.
    NoResource(Report),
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
    usage: Usage,
    issued_at: Option<u64>,
    unused: bool,
}

#[derive(Debug)]
pub struct Run {
    budget: RunBudget,
    opened_at: u64,
    last_recorded: u64,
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
            last_recorded: now,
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
        let run = self.activity(now);
        if run.review.is_some() {
            return Err(Reason::BudgetReview);
        }
        if self.deadline().saturating_sub(now) < duration.into() {
            return Err(Reason::Deadline);
        }
        if let Some(extra) = additional {
            if run.occupied >= run.max_resources {
                return Err(Reason::Capacity);
            }
            if extra > run.limit_micros - run.cost.committed() {
                return Err(Reason::BudgetExceeded);
            }
        }
        Ok(())
    }

    /// Run-wide limits apply even when no destination is currently free.
    pub fn check_job(&self, duration: u32, now: u64) -> Result<(), Reason> {
        if duration == 0 {
            return Err(Reason::InvalidInput);
        }
        self.check(now, duration, None)
    }

    /// Check remaining time on an existing resource without charging a second
    /// reservation. Placement must check in the lease write transaction.
    pub fn check_placement(&self, id: Uuid, duration: u32, now: u64) -> Result<&Key, Reason> {
        self.check_job(duration, now)?;
        let r = self.reservations.get(&id).ok_or(Reason::InvalidInput)?;
        let key = r
            .usage
            .key
            .as_ref()
            .filter(|_| r.usage.ended_at.is_none())
            .ok_or(Reason::InvalidInput)?;
        let expires = r.issued_at.unwrap() + u64::from(r.request.duration_secs);
        if expires.saturating_sub(now) < duration.into() {
            return Err(Reason::Deadline);
        }
        Ok(key)
    }

    /// Apply to a private copy under the ledger write transaction. Only a
    /// committed Change::Applied for Issue authorizes one new attempt.
    pub fn apply(&mut self, id: Uuid, event: BudgetEvent, now: u64) -> Result<Change, Reason> {
        let change = self.update(id, event, now)?;
        if change == Change::Applied {
            self.last_recorded = self.last_recorded.max(now);
        }
        Ok(change)
    }

    fn update(&mut self, id: Uuid, event: BudgetEvent, now: u64) -> Result<Change, Reason> {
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
                    usage: Usage::default(),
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
            ConfirmUnused
                if r.issued_at.is_none() || r.usage.key.is_some() || r.usage.ended_at.is_some() =>
            {
                return Err(Reason::IdConflict);
            }
            ConfirmUnused | Cancel if r.unused => return Ok(Change::Replay),
            Issue if !r.unused => {
                self.check(now, r.request.duration_secs, None)?;
                self.reservations.get_mut(&id).unwrap().issued_at = Some(now);
            }
            ConfirmUnused | Cancel => self.reservations.get_mut(&id).unwrap().unused = true,
            Bind(key) if !r.unused && r.issued_at.is_some() => {
                if r.usage.key.as_ref() == Some(&key) {
                    return Ok(Change::Replay);
                }
                if key.provider != r.request.provider
                    || key.account != r.request.account
                    || !valid_id(&key.resource)
                {
                    return Err(Reason::IdentityMismatch);
                }
                if r.usage.key.is_some()
                    || r.usage.ended_at.is_some()
                    || self
                        .reservations
                        .values()
                        .any(|r| r.usage.key.as_ref() == Some(&key))
                {
                    return Err(Reason::IdConflict);
                }
                self.reservations.get_mut(&id).unwrap().usage.key = Some(key);
            }
            Observe { ref key, .. } if r.usage.key.as_ref() != Some(key) => {
                return Err(Reason::IdentityMismatch);
            }
            NoResource(_) if r.unused || r.usage.key.is_some() => return Err(Reason::IdConflict),
            NoResource(Report::Interval { .. }) => return Err(Reason::InvalidInput),
            NoResource(Report::Bill { .. }) if r.usage.ended_at.is_none() => {
                return Err(Reason::IdConflict);
            }
            Observe { report, .. } | NoResource(report) => {
                let r = self.reservations.get_mut(&id).unwrap();
                return r.usage.record(
                    r.issued_at.ok_or(Reason::InvalidInput)?,
                    now,
                    r.request.rate.as_ref().unwrap(),
                    report,
                );
            }
            _ => return Err(Reason::IdConflict),
        }
        Ok(Change::Applied)
    }
}
