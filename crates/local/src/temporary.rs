//! Explicit, local-only temporary resources. No CLI or wake adapter participates.
mod provider;
mod watchdog;
pub use watchdog::{Evidence, Watch};

use crate::{
    Database,
    budget::{record, scoped},
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use t3fleet_core::{
    BudgetEvent::*, Change, Key, Kind, Money, Reason, Report, ReservationRequest, Run, RunOwner,
    State, valid_id,
};
use uuid::Uuid;

/// The exact identity to present for cleanup. Neither names nor registry mappings
/// are part of the simulator's identity space.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub owner: RunOwner,
    pub operation: Uuid,
    pub key: Key,
    pub environment: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Reserved,
    Creating,
    Active,
    Retiring,
    Retired,
    Unused,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Allocation {
    pub target: Target,
    pub status: Status,
}

impl Allocation {
    pub fn cleanup_required(&self) -> bool {
        matches!(
            self.status,
            Status::Creating | Status::Active | Status::Retiring
        )
    }
}

/// A simulation may act only in its selected provider account. Live adapters
/// have no temporary resource capability.
pub struct SimulatedFleet<'a> {
    db: &'a Database,
    provider: Kind,
    account: &'a str,
}

impl<'a> SimulatedFleet<'a> {
    pub fn new(db: &'a Database, provider: Kind, account: &'a str) -> Result<Self, Reason> {
        if !valid_id(account) {
            return Err(Reason::InvalidInput);
        }
        Ok(Self {
            db,
            provider,
            account,
        })
    }

    pub fn supports(&self, request: &ReservationRequest) -> bool {
        self.provider == request.provider && self.account == request.account
    }
}

fn storage<T>(_: T) -> Reason {
    Reason::Storage
}

pub(super) fn init(db: &Connection) -> rusqlite::Result<()> {
    // The operation is also the global reservation UUID. The run ledger owns
    // pricing, issue, binding and end. Keep the cleanup intent through restart.
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS temporary_operations(
            operation TEXT PRIMARY KEY NOT NULL,
            run_id TEXT NOT NULL REFERENCES run_budgets(run_id),
            resource TEXT UNIQUE NOT NULL,
            environment TEXT UNIQUE NOT NULL,
            retiring INTEGER NOT NULL DEFAULT 0
        ) STRICT;
        CREATE INDEX IF NOT EXISTS temporary_run ON temporary_operations(run_id);
        CREATE TABLE IF NOT EXISTS retirement_watch(
            operation TEXT PRIMARY KEY NOT NULL REFERENCES temporary_operations(operation),
            observed_at INTEGER NOT NULL,
            observation TEXT
        ) STRICT;
        CREATE TABLE IF NOT EXISTS simulated_resources(
            operation TEXT PRIMARY KEY NOT NULL REFERENCES temporary_operations(operation),
            target TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            retired_at INTEGER CHECK(retired_at >= created_at)
        ) STRICT;",
    )
}

/// Reserve both synthetic IDs even while a reply is outstanding. Do not let a
/// user-managed machine alias either end of a temporary destination.
pub(super) fn check_registry(db: &Connection, state: &State) -> Result<(), Reason> {
    for entry in &state.machines {
        let machine = &entry.machine;
        let taken: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM temporary_operations WHERE resource=?1 OR environment=?2)",
            params![machine.key.resource, machine.environment],
            |r| r.get(0),
        ).map_err(storage)?;
        if taken {
            return Err(Reason::IdConflict);
        }
    }
    Ok(())
}

impl SimulatedFleet<'_> {
    // The simulator accepts client-generated resource IDs. Assign them once,
    // before create, so the exact destination is known even on a lost reply.
    fn journal(
        &self,
        db: &Connection,
        owner: &RunOwner,
        operation: Uuid,
    ) -> Result<Target, Reason> {
        let id = Uuid::new_v4();
        let target = Target {
            owner: owner.clone(),
            operation,
            key: Key {
                provider: self.provider,
                account: self.account.into(),
                resource: format!("sim-resource-{id}"),
            },
            environment: format!("sim-environment-{id}"),
        };
        let changed = db
            .execute(
                "INSERT INTO temporary_operations(operation, run_id, resource, environment)
             VALUES(?1, ?2, ?3, ?4)",
                params![
                    operation.to_string(),
                    owner.run_id.to_string(),
                    target.key.resource,
                    target.environment
                ],
            )
            .map_err(storage)?;
        if changed != 1 {
            return Err(Reason::Storage);
        }
        check_registry(db, &Database::load_registry(db)?)?;
        Ok(target)
    }
}

/// Check each status, including on replay. A concurrent caller can see the
/// original attempt in progress.
#[derive(Debug)]
#[must_use]
pub struct Batch {
    pub allocations: Vec<Allocation>,
    /// What interrupted this invocation. Retries only read the inventory.
    pub stopped: Option<Reason>,
}

pub(super) fn inventory(db: &Connection, run: &Run, now: u64) -> Result<Vec<Allocation>, Reason> {
    use t3fleet_core::AllocationState;
    let activity = run.activity(now);
    let mut stmt = db
        .prepare(
            "SELECT operation, resource, environment, retiring FROM temporary_operations
         WHERE run_id=?1 ORDER BY rowid",
        )
        .map_err(storage)?;
    let mut rows = stmt
        .query([activity.owner.run_id.to_string()])
        .map_err(storage)?;
    let mut items = Vec::new();
    while let Some(row) = rows.next().map_err(storage)? {
        let operation =
            Uuid::parse_str(&row.get::<_, String>(0).map_err(storage)?).map_err(storage)?;
        let resource = row.get(1).map_err(storage)?;
        let retiring: bool = row.get(3).map_err(storage)?;
        let r = activity
            .reservations
            .iter()
            .find(|r| r.id == operation)
            .ok_or(Reason::Storage)?;
        if r.resource.as_ref().is_some_and(|key| key != &resource) {
            return Err(Reason::IdentityMismatch);
        }
        let status = match r.state {
            AllocationState::Reserved => Status::Reserved,
            AllocationState::Pending => Status::Creating,
            AllocationState::Active if retiring => Status::Retiring,
            AllocationState::Active => Status::Active,
            AllocationState::Unused => Status::Unused,
            AllocationState::Ended | AllocationState::Settled => Status::Retired,
        };
        items.push(Allocation {
            target: Target {
                owner: activity.owner.clone(),
                operation,
                key: Key {
                    provider: r.provider,
                    account: r.account.clone(),
                    resource,
                },
                environment: row.get(2).map_err(storage)?,
            },
            status,
        });
    }
    Ok(items)
}

fn find(db: &Connection, run: &Run, id: Uuid, now: u64) -> Result<Allocation, Reason> {
    inventory(db, run, now)?
        .into_iter()
        .find(|a| a.target.operation == id)
        .ok_or(Reason::InvalidInput)
}

impl SimulatedFleet<'_> {
    /// Local view of the entire run, including failed attempts and retired targets.
    pub fn inventory(&self, owner: &RunOwner, now: u64) -> Result<Vec<Allocation>, Reason> {
        self.db
            .transaction(|db| inventory(db, &scoped(db, owner)?, now))
    }

    /// Read-only candidate for later placement. A scheduler must repeat these
    /// checks inside the transaction assigning a job.
    pub fn destination(
        &self,
        owner: &RunOwner,
        id: Uuid,
        duration_secs: u32,
        now: u64,
    ) -> Result<Target, Reason> {
        self.db
            .transaction(|db| self.checked_destination(db, owner, id, duration_secs, now))
    }

    pub(super) fn checked_destination(
        &self,
        db: &Connection,
        owner: &RunOwner,
        id: Uuid,
        duration_secs: u32,
        now: u64,
    ) -> Result<Target, Reason> {
        let run = scoped(db, owner)?;
        let item = find(db, &run, id, now)?;
        if item.status != Status::Active {
            return Err(Reason::NotRunning);
        }
        if run.check_placement(id, duration_secs, now)? != &item.target.key {
            return Err(Reason::IdentityMismatch);
        }
        let receipt = self
            .inspect(db, &item.target)?
            .ok_or(Reason::UnknownOutcome)?;
        if receipt.retired_at.is_some() {
            return Err(Reason::NotRunning);
        }
        Ok(item.target)
    }

    /// Reserve all slots and their full quotes before the first create. Operations
    /// are stable individual identities. A retry only reads the prior outcome.
    pub fn allocate(
        &self,
        owner: &RunOwner,
        ids: &[Uuid],
        request: ReservationRequest,
        now: u64,
    ) -> Result<Batch, Reason> {
        if ids.is_empty()
            || ids.iter().collect::<std::collections::BTreeSet<_>>().len() != ids.len()
        {
            return Err(Reason::InvalidInput);
        }
        if !self.supports(&request) {
            return Err(Reason::SetupRequired);
        }
        let fresh = self.db.transaction(|db| {
            let mut run = scoped(db, owner)?;
            let mut fresh = 0;
            for &id in ids {
                if record(db, &mut run, id, Reserve(request.clone()), now)? == Change::Applied {
                    self.journal(db, owner, id)?;
                    fresh += 1;
                }
            }
            if fresh > 0 && fresh != ids.len() {
                return Err(Reason::IdConflict);
            }
            if fresh == 0 {
                let prior = inventory(db, &run, now)?;
                if ids
                    .iter()
                    .any(|id| !prior.iter().any(|a| a.target.operation == *id))
                {
                    return Err(Reason::IdConflict);
                }
            }
            Ok(fresh > 0)
        })?;

        let mut stopped = None;
        if fresh {
            for (i, &id) in ids.iter().enumerate() {
                if let Err(reason) = self.issue(owner, id, now) {
                    stopped = Some(reason);
                    // Never cancel an issued attempt on the strength of an error.
                    self.db.transaction(|db| {
                        let mut run = scoped(db, owner)?;
                        let items = inventory(db, &run, now)?;
                        for item in items {
                            let op = item.target.operation;
                            if ids[i..].contains(&op) && item.status == Status::Reserved {
                                let _ = record(db, &mut run, op, Cancel, now)?;
                            }
                        }
                        Ok(())
                    })?;
                    break;
                }
            }
        }
        let all = self.inventory(owner, now)?;
        let allocations = ids
            .iter()
            .map(|id| {
                all.iter()
                    .find(|a| a.target.operation == *id)
                    .cloned()
                    .ok_or(Reason::Storage)
            })
            .collect::<Result<_, _>>()?;
        Ok(Batch {
            allocations,
            stopped,
        })
    }

    fn issue(&self, owner: &RunOwner, id: Uuid, now: u64) -> Result<(), Reason> {
        self.db.transaction(|db| {
            let mut run = scoped(db, owner)?;
            if record(db, &mut run, id, Issue, now)? != Change::Applied {
                return Err(Reason::IdConflict);
            }
            Ok(())
        })?;
        let created = self.db.transaction(|db| {
            // Serialize the fake mutation with recovery. A reconciler may have
            // fenced off this attempt since the Issue transaction committed.
            let item = find(db, &scoped(db, owner)?, id, now)?;
            if item.status != Status::Creating {
                return Err(Reason::Cancelled);
            }
            self.create(db, &item.target, now)
        });
        // A refusal is definitive. A storage error can leave the outcome unknown.
        if created.is_ok() || created == Err(Reason::ProviderFailed) {
            self.reconcile(owner, id, now)?;
        }
        created
    }

    /// Recover one interrupted operation, or refresh billable usage. Explicit
    /// recovery abandons unissued work. It never submits a new create or retire.
    pub fn reconcile(&self, owner: &RunOwner, id: Uuid, now: u64) -> Result<Allocation, Reason> {
        self.db.transaction(|db| {
            let mut run = scoped(db, owner)?;
            let item = find(db, &run, id, now)?;
            let receipt = self.inspect(db, &item.target)?;
            match (item.status, receipt) {
                (Status::Unused, None) | (Status::Retired, Some(_)) => return Ok(item),
                (Status::Reserved, None) => {
                    let _ = record(db, &mut run, id, Cancel, now)?;
                }
                (Status::Creating, None) => {
                    // This is an authoritative check inside the same immediate
                    // transaction that prevents any later simulator insertion.
                    let _ = record(db, &mut run, id, ConfirmUnused, now)?;
                }
                (Status::Creating | Status::Active | Status::Retiring, Some(receipt)) => {
                    if item.status == Status::Retiring && receipt.retired_at.is_none() {
                        // No provider mutation. Fence out the interrupted caller before reopening.
                        watchdog::invalidate(db, id, now)?;
                        db.execute(
                            "UPDATE temporary_operations SET retiring=0 WHERE operation=?1",
                            [id.to_string()],
                        )
                        .map_err(storage)?;
                    }
                    let key = item.target.key;
                    let _ = record(db, &mut run, id, Bind(key.clone()), now)?;
                    let event = |report| Observe {
                        key: key.clone(),
                        report,
                    };
                    let end = receipt.retired_at.unwrap_or(now);
                    if end < receipt.created_at || end > now {
                        return Err(Reason::InvalidInput);
                    }
                    if end > receipt.created_at {
                        let interval = Report::Interval {
                            start: receipt.created_at,
                            end,
                            billable: true,
                        };
                        let _ = record(db, &mut run, id, event(interval), now)?;
                    }
                    if receipt.retired_at.is_some() {
                        let _ = record(db, &mut run, id, event(Report::End { at: end }), now)?;
                        // The simulator bills exactly the quoted started units.
                        let activity = run.activity(now);
                        let r = activity
                            .reservations
                            .iter()
                            .find(|r| r.id == id)
                            .ok_or(Reason::Storage)?;
                        // If an overrun exceeds the invoice type, retain the
                        // entire outstanding balance for review.
                        if let Ok(micros) = r.cost.estimated.try_into() {
                            let bill = Report::Bill {
                                revision: 1,
                                total: Money {
                                    currency: activity.currency,
                                    micros,
                                },
                                final_bill: true,
                            };
                            let _ = record(db, &mut run, id, event(bill), now)?;
                        }
                    }
                }
                _ => return Err(Reason::UnknownOutcome),
            }
            find(db, &run, id, now)
        })
    }

    /// Manual confirmation requires a fresh, explicit manual observation.
    pub fn cleanup(
        &self,
        target: &Target,
        confirmed: bool,
        now: u64,
    ) -> Result<Allocation, Reason> {
        if !confirmed {
            return Err(Reason::Declined);
        }
        self.shutdown(target, false, now)
    }

    /// A host must opt in on every observation through the entire grace period.
    pub fn stop_if_idle(&self, target: &Target, now: u64) -> Result<Allocation, Reason> {
        self.shutdown(target, true, now)
    }

    fn shutdown(&self, target: &Target, automatic: bool, now: u64) -> Result<Allocation, Reason> {
        let id = target.operation;
        let token = self.db.transaction(|db| {
            let (item, receipt) = self.exact(db, target, now)?;
            if item.status == Status::Retired && receipt.retired_at.is_some() {
                return Ok(None);
            }
            if item.status != Status::Active || receipt.retired_at.is_some() {
                return Err(Reason::UnknownOutcome);
            }
            let token = watchdog::authorize(db, target, receipt.created_at, automatic, now)?;
            if db
                .execute(
                    "UPDATE temporary_operations SET retiring=1 WHERE operation=?1",
                    [id.to_string()],
                )
                .map_err(storage)?
                != 1
            {
                return Err(Reason::Storage);
            }
            Ok(Some(token))
        })?;
        if let Some(token) = token {
            self.db.transaction(|db| {
                let (item, receipt) = self.exact(db, target, now)?;
                if item.status != Status::Retiring
                    || receipt.retired_at.is_some()
                    || watchdog::authorize(db, target, receipt.created_at, automatic, now)? != token
                {
                    return Err(Reason::Cancelled);
                }
                self.retire(db, target, now)
            })?;
        }
        self.reconcile(&target.owner, id, now)
    }
}
