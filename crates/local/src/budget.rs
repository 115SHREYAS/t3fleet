use crate::Database;
use rusqlite::{Connection, OptionalExtension, params};
use t3fleet_core::{BudgetEvent, Change, Reason, Run, RunActivity, RunBudget, RunOwner};
use uuid::Uuid;

pub(super) fn init(db: &Connection) -> rusqlite::Result<()> {
    // Append only, outside the bounded wake journal. Keep identities after settlement.
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS run_budgets(
            run_id TEXT PRIMARY KEY NOT NULL,
            budget TEXT NOT NULL,
            opened_at INTEGER NOT NULL CHECK(opened_at >= 0)
        ) STRICT;
        CREATE TABLE IF NOT EXISTS run_events(
            seq INTEGER PRIMARY KEY,
            run_id TEXT NOT NULL REFERENCES run_budgets(run_id),
            reservation_id TEXT NOT NULL,
            event TEXT NOT NULL,
            recorded_at INTEGER NOT NULL CHECK(recorded_at >= 0),
            claim TEXT UNIQUE
        ) STRICT;
        CREATE INDEX IF NOT EXISTS run_history ON run_events(run_id, seq);",
    )
}

fn storage<T>(_: T) -> Reason {
    Reason::Storage
}

fn claim(id: Uuid, event: &BudgetEvent) -> Option<String> {
    match event {
        BudgetEvent::Reserve(_) => Some(id.to_string()),
        BudgetEvent::Bind(key) => Some(serde_json::to_string(key).unwrap()),
        _ => None,
    }
}

fn lookup(db: &Connection, run_id: Uuid) -> Result<Option<Run>, Reason> {
    let saved: Option<(String, u64)> = db
        .query_row(
            "SELECT budget, opened_at FROM run_budgets WHERE run_id=?1",
            [run_id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(storage)?;
    let Some((json, at)) = saved else {
        return Ok(None);
    };
    let budget: RunBudget = serde_json::from_str(&json).map_err(storage)?;
    if budget.owner.run_id != run_id {
        return Err(Reason::Storage);
    }
    let mut run = Run::open(budget, at).map_err(storage)?;
    let mut stmt = db
        .prepare(
            "SELECT reservation_id, event, recorded_at, claim FROM run_events
         WHERE run_id=?1 ORDER BY seq",
        )
        .map_err(storage)?;
    let mut rows = stmt.query([run_id.to_string()]).map_err(storage)?;
    while let Some(row) = rows.next().map_err(storage)? {
        let id = Uuid::parse_str(&row.get::<_, String>(0).map_err(storage)?).map_err(storage)?;
        let event =
            serde_json::from_str(&row.get::<_, String>(1).map_err(storage)?).map_err(storage)?;
        let at = row.get(2).map_err(storage)?;
        if claim(id, &event) != row.get(3).map_err(storage)?
            || run.apply(id, event, at).map_err(storage)? != Change::Applied
        {
            return Err(Reason::Storage);
        }
    }
    Ok(Some(run))
}

pub(super) fn scoped(db: &Connection, owner: &RunOwner) -> Result<Run, Reason> {
    let run = lookup(db, owner.run_id)?.ok_or(Reason::InvalidInput)?;
    if &run.budget().owner != owner {
        return Err(Reason::IdentityMismatch);
    }
    Ok(run)
}

impl Database {
    /// An exact retry cannot extend a run or reset any of its ceilings.
    pub fn open_run(&self, budget: RunBudget, now: u64) -> Result<Change, Reason> {
        self.transaction(|db| {
            if let Some(run) = lookup(db, budget.owner.run_id)? {
                return if run.budget() == &budget {
                    Ok(Change::Replay)
                } else {
                    Err(Reason::IdConflict)
                };
            }
            let run = Run::open(budget, now)?;
            let changed = db
                .execute(
                    "INSERT INTO run_budgets(run_id, budget, opened_at) VALUES(?1, ?2, ?3)",
                    params![
                        run.budget().owner.run_id.to_string(),
                        serde_json::to_string(run.budget()).map_err(storage)?,
                        now
                    ],
                )
                .map_err(storage)?;
            if changed != 1 {
                return Err(Reason::Storage);
            }
            Ok(Change::Applied)
        })
    }

    pub fn inspect_run(&self, owner: &RunOwner) -> Result<Run, Reason> {
        let db = self.connection.lock().map_err(storage)?;
        scoped(&db, owner)
    }

    /// Local Activity view. A single SQLite read snapshot covers all runs.
    pub fn run_activity(&self, now: u64) -> Result<Vec<RunActivity>, Reason> {
        let db = self.connection.lock().map_err(storage)?;
        let mut stmt = db
            .prepare("SELECT run_id FROM run_budgets ORDER BY opened_at DESC, run_id")
            .map_err(storage)?;
        let mut rows = stmt.query([]).map_err(storage)?;
        let mut runs = Vec::new();
        while let Some(row) = rows.next().map_err(storage)? {
            let id =
                Uuid::parse_str(&row.get::<_, String>(0).map_err(storage)?).map_err(storage)?;
            runs.push(lookup(&db, id)?.ok_or(Reason::Storage)?.activity(now));
        }
        Ok(runs)
    }

    /// The same immediate transaction guards replay, run-wide admission and
    /// the durable receipt. Only a fresh Issue may precede a paid operation.
    pub fn record_run(
        &self,
        owner: &RunOwner,
        id: Uuid,
        event: BudgetEvent,
        now: u64,
    ) -> Result<Change, Reason> {
        self.transaction(|db| {
            let mut run = scoped(db, owner)?;
            // Managed reservations can only advance with their simulator receipt.
            let resource = match &event {
                BudgetEvent::Bind(key) => Some(&key.resource),
                _ => None,
            };
            let managed: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM temporary_operations WHERE operation=?1 OR resource=?2)",
                params![id.to_string(), resource], |r| r.get(0),
            ).map_err(storage)?;
            if managed {
                return Err(Reason::IdConflict);
            }
            record(db, &mut run, id, event, now)
        })
    }
}

/// Apply a run event inside the caller's immediate transaction. The caller must
/// discard the private Run and roll back the transaction on error.
pub(super) fn record(
    db: &Connection,
    run: &mut Run,
    id: Uuid,
    event: BudgetEvent,
    now: u64,
) -> Result<Change, Reason> {
    let identity = claim(id, &event);
    let json = serde_json::to_string(&event).map_err(storage)?;
    if run.apply(id, event, now)? == Change::Replay {
        return Ok(Change::Replay);
    }
    let changed = db
        .execute(
            "INSERT INTO run_events(run_id, reservation_id, event, recorded_at, claim)
                 VALUES(?1, ?2, ?3, ?4, ?5) ON CONFLICT(claim) DO NOTHING",
            params![
                run.budget().owner.run_id.to_string(),
                id.to_string(),
                json,
                now,
                identity
            ],
        )
        .map_err(storage)?;
    if changed != 1 {
        return Err(Reason::IdConflict);
    }
    Ok(Change::Applied)
}
