//! Trusted, local simulation inputs only. No timer, polling or remote commands.
use super::*;
use rusqlite::OptionalExtension;
use std::collections::BTreeSet;

const MAX_AGE: u64 = 15;
const IDLE: u64 = 60;
const GRACE: u64 = 30;

/// T3 confirms the exact set of quiesced workspaces, including jobs that
/// never dispatched. A release or accepted submission alone proves no such thing.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Evidence {
    pub target: Target,
    pub verified: bool,
    pub activity_at: u64,
    pub tasks_at: u64,
    pub last_activity: u64,
    pub connections: u32,
    pub running: u32,
    pub pending: u32,
    pub finished_jobs: BTreeSet<Uuid>,
    /// Independently observed provider timer for automatic Boat shutdown.
    pub expires: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Watch {
    Manual,
    Grace { until: u64 },
    Ready,
}

#[derive(Serialize, Deserialize)]
struct Observation {
    sample: Evidence,
    until: Option<u64>,
    token: Uuid,
}

impl Observation {
    fn state(&self) -> Watch {
        match self.until {
            None => Watch::Manual,
            Some(until) if self.sample.activity_at.min(self.sample.tasks_at) >= until => {
                Watch::Ready
            }
            Some(until) => Watch::Grace { until },
        }
    }
}

fn previous(db: &Connection, id: Uuid, now: u64) -> Result<Option<Observation>, Reason> {
    let row: Option<(u64, Option<String>)> = db
        .query_row(
            "SELECT observed_at, observation FROM retirement_watch WHERE operation=?1",
            [id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(storage)?;
    let Some((at, json)) = row else {
        return Ok(None);
    };
    if now < at {
        return Err(Reason::InvalidInput);
    }
    json.map(|s| serde_json::from_str(&s).map_err(storage))
        .transpose()
}

pub(super) fn invalidate(db: &Connection, id: Uuid, now: u64) -> Result<(), Reason> {
    db.execute(
        "INSERT INTO retirement_watch(operation, observed_at)
         SELECT operation, ?2 FROM temporary_operations WHERE operation=?1
         ON CONFLICT(operation) DO UPDATE SET observation=NULL, observed_at=max(observed_at, ?2)",
        params![id.to_string(), now],
    )
    .map_err(storage)?;
    Ok(())
}

impl SimulatedFleet<'_> {
    pub(super) fn exact(
        &self,
        db: &Connection,
        target: &Target,
        now: u64,
    ) -> Result<(Allocation, provider::Receipt), Reason> {
        let run = scoped(db, &target.owner)?;
        let item = find(db, &run, target.operation, now)?;
        if item.target != *target {
            return Err(Reason::IdentityMismatch);
        }
        let receipt = self.inspect(db, target)?.ok_or(Reason::UnknownOutcome)?;
        let activity = run.activity(now);
        let r = activity
            .reservations
            .iter()
            .find(|r| r.id == target.operation)
            .ok_or(Reason::Storage)?;
        if r.issued_at != Some(receipt.created_at)
            || now < receipt.created_at.saturating_add(r.runtime_secs)
        {
            return Err(Reason::InvalidInput);
        }
        Ok((item, receipt))
    }

    /// A rejected observation breaks continuity, including when a prior
    /// ready sample would still have been fresh. Commit that reset on error.
    pub fn observe(
        &self,
        target: &Target,
        sample: &Evidence,
        automatic: bool,
        now: u64,
    ) -> Result<Watch, Reason> {
        self.db.transaction(|db| {
            let id = target.operation;
            let result = (|| {
                let (item, receipt) = self.exact(db, target, now)?;
                if !(item.status == Status::Active || (!automatic && item.status == Status::Stopped))
                    || receipt.retired_at.is_some() || item.stopped_at != receipt.stopped_at {
                    return Err(Reason::NotRunning);
                }
                check(db, target, sample, receipt.created_at, automatic, now)?;
                // Both sources must postdate the last decision, even a veto.
                let before = sample.activity_at.min(sample.tasks_at).saturating_sub(1);
                let prior = previous(db, id, before)?;
                let mut until = None;
                if automatic {
                    until = Some(now.checked_add(GRACE).ok_or(Reason::InvalidInput)?);
                    if let Some(old) = prior {
                        let p = old.sample;
                        let continuous = |at: u64, before| at > before && at - before <= MAX_AGE;
                        if continuous(sample.activity_at, p.activity_at)
                            && continuous(sample.tasks_at, p.tasks_at)
                            && sample.last_activity == p.last_activity
                            && sample.expires == p.expires
                            && sample.finished_jobs == p.finished_jobs
                            && p.target == *target
                            && old.until.is_some()
                        {
                            until = old.until;
                        }
                    }
                }
                Ok(Observation { sample: sample.clone(), until, token: Uuid::new_v4() })
            })();
            let observation = match result {
                Ok(o) => o,
                Err(reason) => {
                    invalidate(db, id, now)?;
                    return Ok(Err(reason));
                }
            };
            let changed = db.execute(
                "INSERT INTO retirement_watch(operation, observed_at, observation) VALUES(?1,?2,?3)
                 ON CONFLICT(operation) DO UPDATE SET observed_at=excluded.observed_at, observation=excluded.observation",
                params![id.to_string(), now, serde_json::to_string(&observation).map_err(storage)?],
            ).map_err(storage)?;
            if changed != 1 {
                return Err(Reason::Storage);
            }
            Ok(Ok(observation.state()))
        })?
    }

    pub fn cancel_watch(&self, target: &Target, now: u64) -> Result<(), Reason> {
        self.db.transaction(|db| {
            self.inspect(db, target)?.ok_or(Reason::UnknownOutcome)?;
            invalidate(db, target.operation, now)
        })
    }
}

fn check(
    db: &Connection,
    target: &Target,
    e: &Evidence,
    created: u64,
    automatic: bool,
    now: u64,
) -> Result<(), Reason> {
    if e.target != *target {
        return Err(Reason::IdentityMismatch);
    }
    let fresh = |at| at <= now && now - at <= MAX_AGE && at >= created;
    if !e.verified
        || !fresh(e.activity_at)
        || !fresh(e.tasks_at)
        || e.last_activity < created
        || e.last_activity > e.activity_at
    {
        return Err(Reason::InvalidMetadata);
    }
    if e.connections != 0 || e.running != 0 || e.pending != 0 {
        return Err(Reason::InUse);
    }
    if automatic {
        if target.key.provider != Kind::Boat {
            return Err(Reason::SetupRequired);
        }
        if e.activity_at - e.last_activity < IDLE {
            return Err(Reason::InUse);
        }
        if e.expires.is_none_or(|at| at <= now.saturating_add(GRACE)) {
            return Err(Reason::InsufficientRuntime);
        }
    }
    check_work(db, target, e)
}

fn check_work(db: &Connection, target: &Target, e: &Evidence) -> Result<(), Reason> {
    check_registry(db, &Database::load_registry(db)?)?;
    if Database::outstanding(db)?
        .iter()
        .any(|l| l.request.key == target.key || l.request.environment == target.environment)
    {
        return Err(Reason::InUse);
    }
    crate::scheduler::check_retirement(db, target, e.last_activity.min(e.tasks_at))?;
    let jobs = crate::source::check_retirement(db, target)?;
    if jobs != e.finished_jobs {
        return Err(Reason::InUse);
    }
    for id in jobs {
        let lease = crate::lease::lookup(db, id)?.ok_or(Reason::Storage)?;
        if lease
            .released_at
            .is_none_or(|at| at > e.tasks_at || at > e.last_activity)
        {
            return Err(Reason::InUse);
        }
    }
    Ok(())
}

pub(super) fn authorize(
    db: &Connection,
    target: &Target,
    created: u64,
    automatic: bool,
    now: u64,
) -> Result<Uuid, Reason> {
    let o = previous(db, target.operation, now)?.ok_or(Reason::InUse)?;
    let required = if automatic {
        Watch::Ready
    } else {
        Watch::Manual
    };
    if o.state() != required {
        return Err(Reason::InUse);
    }
    check(db, target, &o.sample, created, automatic, now)?;
    Ok(o.token)
}
