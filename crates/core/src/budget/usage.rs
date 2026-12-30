use super::*;
use serde::Serializer;

/// Evidence for one allocation attempt or its bound resource. Intervals are half-open.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Report {
    Interval {
        start: u64,
        end: u64,
        billable: bool,
    },
    /// Confirmed end of liability for further runtime. Never infer from silence.
    End { at: u64 },
    /// Monotone cumulative totals, never invoice deltas. Only an authoritative
    /// final total after End can release the unbilled balance.
    Bill {
        revision: u64,
        total: Money,
        final_bill: bool,
    },
}

#[derive(Debug)]
struct Interval {
    start: u64,
    end: u64,
    billable: bool,
}

#[derive(Debug)]
struct Bill {
    micros: u64,
    final_bill: bool,
    received_at: u64,
}

#[derive(Debug, Default)]
pub(super) struct Usage {
    pub key: Option<Key>,
    pub ended_at: Option<u64>,
    intervals: Vec<Interval>,
    bills: BTreeMap<u64, Bill>,
}

impl Usage {
    // Recheck each receipt against what could have been billed by then.
    // Later billable time cannot explain an earlier charge, and delayed
    // nonbillable observations may narrow the bound retroactively.
    fn unexpected_price(&self, issued: u64, rate: &Rate) -> bool {
        self.bills.values().any(|bill| {
            let at = bill.received_at.min(self.ended_at.unwrap_or(u64::MAX));
            let free: u64 = self
                .intervals
                .iter()
                .filter(|i| !i.billable)
                .map(|i| i.end.min(at).saturating_sub(i.start))
                .sum();
            u128::from(bill.micros) > rate.cost(at.saturating_sub(issued) - free)
        })
    }

    pub fn record(
        &mut self,
        issued: u64,
        now: u64,
        rate: &Rate,
        report: Report,
    ) -> Result<Change, Reason> {
        match report {
            Report::Interval {
                mut start,
                mut end,
                billable,
            } => {
                if start < issued
                    || start >= end
                    || end > now
                    || self.ended_at.is_some_and(|at| end > at)
                {
                    return Err(Reason::InvalidInput);
                }
                // Validate before changing the union. Two jobs may report the
                // same runtime. Only uncovered seconds can change the estimate.
                for i in &self.intervals {
                    if i.billable != billable && i.start < end && start < i.end {
                        return Err(Reason::IdConflict);
                    }
                    if i.billable == billable && i.start <= start && end <= i.end {
                        return Ok(Change::Replay);
                    }
                }
                self.intervals.retain(|i| {
                    if i.billable == billable && i.start <= end && start <= i.end {
                        start = start.min(i.start);
                        end = end.max(i.end);
                        false
                    } else {
                        true
                    }
                });
                self.intervals.push(Interval {
                    start,
                    end,
                    billable,
                });
            }
            Report::End { at } => {
                if let Some(old) = self.ended_at {
                    return if at == old {
                        Ok(Change::Replay)
                    } else {
                        Err(Reason::IdConflict)
                    };
                }
                if at < issued || at > now || self.intervals.iter().any(|i| i.end > at) {
                    return Err(Reason::InvalidInput);
                }
                self.ended_at = Some(at);
            }
            Report::Bill {
                revision,
                total,
                final_bill,
            } => {
                if total.currency != rate.price.currency || (final_bill && self.ended_at.is_none())
                {
                    return Err(Reason::InvalidInput);
                }
                if let Some(old) = self.bills.get(&revision) {
                    return if old.micros == total.micros && old.final_bill == final_bill {
                        Ok(Change::Replay)
                    } else {
                        Err(Reason::IdConflict)
                    };
                }
                // Late delivery is fine. A revision cannot rewind either
                // cumulative spend or finality, including across restart.
                if self
                    .bills
                    .range(..revision)
                    .next_back()
                    .is_some_and(|(_, prev)| {
                        prev.micros > total.micros || (prev.final_bill && !final_bill)
                    })
                    || self
                        .bills
                        .range(revision..)
                        .next()
                        .is_some_and(|(_, next)| {
                            next.micros < total.micros || (final_bill && !next.final_bill)
                        })
                {
                    return Err(Reason::IdConflict);
                }
                self.bills.insert(
                    revision,
                    Bill {
                        micros: total.micros,
                        final_bill,
                        received_at: now,
                    },
                );
            }
        }
        Ok(Change::Applied)
    }
}

// Money crosses the WebView boundary as decimal integers, including > 2^53.
fn decimal<S: Serializer>(value: &u128, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(value)
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct Cost {
    #[serde(serialize_with = "decimal")]
    pub estimated: u128,
    #[serde(serialize_with = "decimal")]
    pub confirmed: u128,
    /// Unconfirmed part of the worst case, excluding amounts already confirmed.
    #[serde(serialize_with = "decimal")]
    pub outstanding: u128,
}

impl Cost {
    pub fn committed(&self) -> u128 {
        self.confirmed.saturating_add(self.outstanding)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AllocationState {
    Reserved,
    Pending,
    Active,
    Unused,
    Ended,
    Settled,
}

#[derive(Debug, Serialize)]
pub struct ReservationActivity {
    pub id: Uuid,
    pub provider: Kind,
    pub account: String,
    pub resource: Option<String>,
    pub state: AllocationState,
    pub issued_at: Option<u64>,
    pub ended_at: Option<u64>,
    pub duration_secs: u32,
    pub unit_secs: u32,
    #[serde(serialize_with = "decimal")]
    pub unit_micros: u128,
    pub runtime_secs: u64,
    pub unknown_secs: u64,
    pub billed: bool,
    /// The quoted hold no longer bounds outstanding charges.
    pub unknown_liability: bool,
    pub cost: Cost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Review {
    Clock,
    Duration,
    Price,
    Spend,
}

#[derive(Debug, Serialize)]
pub struct RunActivity {
    pub owner: RunOwner,
    pub deadline: u64,
    pub max_resources: u32,
    pub occupied: u32,
    pub currency: String,
    #[serde(serialize_with = "decimal")]
    pub limit_micros: u128,
    pub cost: Cost,
    pub review: Option<Review>,
    pub reservations: Vec<ReservationActivity>,
}

impl Run {
    /// A read-only view. Estimates are derived from recorded intervals and the
    /// immutable quote, never added to bills or used to shrink a hold.
    pub fn activity(&self, now: u64) -> RunActivity {
        use AllocationState::*;
        let mut run = RunActivity {
            owner: self.budget.owner.clone(),
            deadline: self.deadline(),
            max_resources: self.budget.max_resources,
            occupied: 0,
            currency: self.budget.limit.currency.clone(),
            limit_micros: self.budget.limit.micros.into(),
            cost: Cost::default(),
            review: (now < self.last_recorded).then_some(Review::Clock),
            reservations: vec![],
        };
        for (&id, r) in &self.reservations {
            let usage = &r.usage;
            let rate = r.request.rate.as_ref().unwrap();
            let (confirmed, settled) = usage
                .bills
                .values()
                .next_back()
                .map(|bill| (bill.micros, bill.final_bill))
                .unwrap_or_default();
            let state = if r.unused {
                Unused
            } else if settled {
                Settled
            } else if usage.ended_at.is_some() {
                Ended
            } else if usage.key.is_some() {
                Active
            } else if r.issued_at.is_some() {
                Pending
            } else {
                Reserved
            };
            let mut runtime = 0;
            let mut covered = 0;
            for i in &usage.intervals {
                covered += i.end - i.start;
                if i.billable {
                    runtime += i.end - i.start;
                }
            }
            let elapsed = r.issued_at.filter(|_| !r.unused).map_or(0, |at| {
                usage
                    .ended_at
                    .unwrap_or(now.max(self.last_recorded))
                    .saturating_sub(at)
            });
            let duration = u64::from(r.request.duration_secs);
            let held = !r.unused && !settled;
            let worst = if held {
                rate.cost(duration.max(elapsed))
            } else {
                0
            };
            let confirmed = u128::from(confirmed);
            let cost = Cost {
                estimated: rate.cost(runtime),
                confirmed,
                outstanding: worst.saturating_sub(confirmed),
            };
            if matches!(state, Reserved | Pending | Active) {
                run.occupied += 1;
            }
            if elapsed > duration
                || (elapsed == duration && state != Ended && state != Settled)
                || (now >= run.deadline && matches!(state, Reserved | Pending | Active))
            {
                run.review = Some(Review::Duration);
            }
            let unknown_liability = held
                && r.issued_at
                    .is_some_and(|issued| usage.unexpected_price(issued, rate));
            if unknown_liability {
                run.review = Some(Review::Price);
            }
            run.cost.estimated = run.cost.estimated.saturating_add(cost.estimated);
            run.cost.confirmed += confirmed;
            run.cost.outstanding = run.cost.outstanding.saturating_add(cost.outstanding);
            run.reservations.push(ReservationActivity {
                id,
                provider: r.request.provider,
                account: r.request.account.clone(),
                resource: usage.key.as_ref().map(|k| k.resource.clone()),
                state,
                issued_at: r.issued_at,
                ended_at: usage.ended_at,
                duration_secs: r.request.duration_secs,
                unit_secs: rate.unit_secs,
                unit_micros: rate.price.micros.into(),
                runtime_secs: runtime,
                unknown_secs: elapsed.saturating_sub(covered),
                billed: !usage.bills.is_empty(),
                unknown_liability,
                cost,
            });
        }
        if run.cost.committed() > run.limit_micros {
            run.review = Some(Review::Spend);
        }
        run
    }
}
