//! Explicit, local-only temporary resources. No CLI or wake adapter participates.
mod provider;

use crate::Database;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use t3fleet_core::{Key, Kind, Reason, ReservationRequest, RunOwner, State, valid_id};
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
