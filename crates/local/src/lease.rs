use crate::Database;
use rusqlite::{Connection, Row, TransactionBehavior, params};
use t3fleet_core::{Lease, LeaseRequest, LeaseScope, Reason};
use uuid::Uuid;

pub(super) fn init(db: &Connection) -> rusqlite::Result<()> {
    // Additive to registry v1. The immutable request survives release and journal eviction.
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS job_leases(
            job_id TEXT PRIMARY KEY NOT NULL,
            request TEXT NOT NULL,
            acquired_at INTEGER NOT NULL CHECK(acquired_at >= 0),
            released_at INTEGER CHECK(released_at >= acquired_at)
        ) STRICT;
        CREATE INDEX IF NOT EXISTS outstanding_job_leases
            ON job_leases(acquired_at, job_id) WHERE released_at IS NULL;",
    )
}

fn storage<T>(_: T) -> Reason {
    Reason::Storage
}

fn decode(row: &Row<'_>) -> Result<Lease, Reason> {
    let id: String = row.get(0).map_err(storage)?;
    let request: String = row.get(1).map_err(storage)?;
    let lease = Lease {
        request: serde_json::from_str(&request).map_err(storage)?,
        acquired_at: row.get(2).map_err(storage)?,
        released_at: row.get(3).map_err(storage)?,
    };
    lease.validate().map_err(storage)?;
    if lease.request.job_id.to_string() != id {
        return Err(Reason::Storage);
    }
    Ok(lease)
}

pub(super) fn lookup(db: &Connection, job_id: Uuid) -> Result<Option<Lease>, Reason> {
    let mut stmt = db
        .prepare("SELECT job_id, request, acquired_at, released_at FROM job_leases WHERE job_id=?1")
        .map_err(storage)?;
    let mut rows = stmt.query([job_id.to_string()]).map_err(storage)?;
    rows.next().map_err(storage)?.map(decode).transpose()
}

pub(super) fn insert(db: &Connection, lease: &Lease) -> Result<(), Reason> {
    let changed = db
        .execute(
            "INSERT INTO job_leases(job_id, request, acquired_at) VALUES(?1, ?2, ?3)",
            params![
                lease.request.job_id.to_string(),
                serde_json::to_string(&lease.request).map_err(storage)?,
                lease.acquired_at
            ],
        )
        .map_err(storage)?;
    if changed != 1 {
        return Err(Reason::Storage);
    }
    // Even a lease acquired and released entirely between samples breaks grace.
    db.execute(
        "UPDATE retirement_watch SET observation=NULL WHERE operation IN
        (SELECT operation FROM temporary_operations WHERE resource=?1 OR environment=?2)",
        params![lease.request.key.resource, lease.request.environment],
    )
    .map_err(storage)?;
    Ok(())
}

impl Database {
    pub(super) fn transaction<T>(
        &self,
        change: impl FnOnce(&Connection) -> Result<T, Reason>,
    ) -> Result<T, Reason> {
        let mut db = self.connection.lock().map_err(storage)?;
        // Serialize the lookup, registry check and write across independent connections.
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(storage)?;
        let result = change(&tx)?;
        tx.commit().map_err(storage)?;
        Ok(result)
    }

    /// Exact retries return the stored lease, even if it has since been released.
    pub fn acquire_lease(&self, request: LeaseRequest, now: u64) -> Result<Lease, Reason> {
        self.transaction(|db| {
            if let Some(lease) = lookup(db, request.job_id)? {
                return lease.replay(&request);
            }
            if crate::scheduler::lookup(db, request.job_id)?.is_some() {
                return Err(Reason::IdConflict);
            }
            let lease = Lease::acquire(request, &Self::load_registry(db)?, now)?;
            insert(db, &lease)?;
            Ok(lease)
        })
    }

    pub fn inspect_lease(&self, scope: LeaseScope<'_>) -> Result<Lease, Reason> {
        let db = self.connection.lock().map_err(storage)?;
        let lease = lookup(&db, scope.job_id)?.ok_or(Reason::InvalidInput)?;
        lease.check_scope(scope)?;
        Ok(lease)
    }

    /// Never resolve the current machine or mapping when releasing a recorded job.
    pub fn release_lease(&self, scope: LeaseScope<'_>, now: u64) -> Result<Lease, Reason> {
        self.transaction(|db| {
            let mut lease = lookup(db, scope.job_id)?.ok_or(Reason::InvalidInput)?;
            let was_released = lease.released_at.is_some();
            lease.release(scope, now)?;
            if !was_released {
                crate::scheduler::check_finished(db, scope.job_id)?;
                crate::source::check_release(db, scope.job_id)?;
                let changed = db
                    .execute(
                        "UPDATE job_leases SET released_at=?2
                         WHERE job_id=?1 AND released_at IS NULL",
                        params![scope.job_id.to_string(), lease.released_at],
                    )
                    .map_err(storage)?;
                if changed != 1 {
                    return Err(Reason::Storage);
                }
            }
            Ok(lease)
        })
    }

    /// All unreleased jobs, including overdue ones, oldest first.
    pub fn outstanding_leases(&self) -> Result<Vec<Lease>, Reason> {
        let db = self.connection.lock().map_err(storage)?;
        Self::outstanding(&db)
    }

    pub(super) fn outstanding(db: &Connection) -> Result<Vec<Lease>, Reason> {
        let mut stmt = db
            .prepare(
                "SELECT job_id, request, acquired_at, released_at FROM job_leases
                 WHERE released_at IS NULL ORDER BY acquired_at, job_id",
            )
            .map_err(storage)?;
        let mut rows = stmt.query([]).map_err(storage)?;
        let mut leases = Vec::new();
        while let Some(row) = rows.next().map_err(storage)? {
            leases.push(decode(row)?);
        }
        Ok(leases)
    }
}
