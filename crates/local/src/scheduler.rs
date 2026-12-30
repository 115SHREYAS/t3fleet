//! Placement on already reserved simulated resources. No background dispatcher.
use crate::{
    Database, budget, lease,
    source::{self, Job, Workspace},
    temporary::{self, SimulatedFleet, Status},
};
use rusqlite::{Connection, OptionalExtension, params};
use t3fleet_core::{
    Isolation, Kind, Lease, LeaseStatus, MAX_LEASE_SECS, Pin, Placement, PlacementState as State,
    Reason, Requirements, RunOwner, ScheduleAction as Action, ScheduleReply, ScheduleRequest,
    Source,
};
use uuid::Uuid;

/// Trusted host configuration, never supplied by a bridge request.
#[derive(Clone, Debug)]
pub struct SimulationPolicy {
    pub owner: RunOwner,
    pub provider: Kind,
    pub account: String,
    pub source: Source,
}

pub(super) fn init(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS scheduled_jobs(
            job_id TEXT PRIMARY KEY NOT NULL,
            placement TEXT NOT NULL,
            operation TEXT GENERATED ALWAYS AS (json_extract(placement,'$.operation'))
                REFERENCES temporary_operations(operation)
        ) STRICT;
        CREATE INDEX IF NOT EXISTS scheduled_target ON scheduled_jobs(operation);",
    )
}

fn storage<T>(_: T) -> Reason {
    Reason::Storage
}

pub(super) fn lookup(db: &Connection, id: Uuid) -> Result<Option<Placement>, Reason> {
    let json: Option<String> = db
        .query_row(
            "SELECT placement FROM scheduled_jobs WHERE job_id=?1",
            [id.to_string()],
            |r| r.get(0),
        )
        .optional()
        .map_err(storage)?;
    let Some(json) = json else { return Ok(None) };
    let p: Placement = serde_json::from_str(&json).map_err(storage)?;
    if p.job_id != id {
        return Err(Reason::Storage);
    }
    Ok(Some(p))
}

fn source(pin: &Pin) -> Result<Source, Reason> {
    match pin {
        Pin::Git(revision) => {
            source::git::oid(revision)?;
            Ok(Source::Git)
        }
        Pin::Snapshot(_) => Ok(Source::Copy),
    }
}

impl SimulationPolicy {
    fn supports(&self, req: &Requirements) -> Result<Source, Reason> {
        let source = source(&req.pin)?;
        if req.provider != self.provider || req.account != self.account || source != self.source {
            return Err(Reason::SetupRequired);
        }
        if !(1..=MAX_LEASE_SECS).contains(&u64::from(req.duration_secs)) {
            return Err(Reason::InvalidInput);
        }
        Ok(source)
    }
}

impl Database {
    /// Opt in for this host process only. Reopening the ledger defaults to disabled.
    pub fn with_simulated_scheduler(mut self, policy: SimulationPolicy) -> Self {
        self.simulation = Some(policy);
        self
    }

    pub fn schedule(&self, request: ScheduleRequest, now: u64) -> Result<ScheduleReply, Reason> {
        let policy = self.simulation.as_ref().ok_or(Reason::SetupRequired)?;
        let ScheduleRequest {
            owner,
            job_id,
            action,
        } = request;
        if owner != policy.owner {
            return Err(Reason::IdentityMismatch);
        }
        if job_id.is_nil() {
            return Err(Reason::InvalidInput);
        }
        let fleet = SimulatedFleet::new(self, policy.provider, &policy.account)?;
        self.transaction(|db| {
            let prior = lookup(db, job_id)?;
            let mut lease = lease::lookup(db, job_id)?;
            let mut p = match &prior {
                Some(p) if p.owner != owner => return Err(Reason::IdentityMismatch),
                Some(p) if p.operation.is_some() != lease.is_some() => return Err(Reason::Storage),
                Some(p) => p.clone(),
                None if lease.is_some() => return Err(Reason::IdConflict),
                None => {
                    let Action::Place { requirements } = &action else {
                        return Err(Reason::InvalidInput);
                    };
                    Placement {
                        owner,
                        job_id,
                        requirements: requirements.clone(),
                        state: State::Queued(Reason::Capacity),
                        operation: None,
                    }
                }
            };
            let mut dispatch_permit = false;
            match action {
                Action::Place { requirements } => {
                    if p.requirements != requirements {
                        return Err(Reason::IdConflict);
                    }
                    if matches!(p.state, State::Queued(_)) {
                        let source = policy.supports(&requirements)?;
                        lease = place(db, &fleet, &mut p, source, now)?;
                    }
                }
                Action::Status => {}
                Action::Cancel
                    if matches!(p.state, State::Queued(_) | State::Placed | State::Cancelled) =>
                {
                    p.state = State::Cancelled;
                }
                Action::Unreachable if matches!(p.state, State::Placed | State::Unreachable) => {
                    p.state = State::Unreachable;
                }
                Action::BeginSubmission if p.state == State::Placed => {
                    policy.supports(&p.requirements)?;
                    let l = lease.as_ref().ok_or(Reason::Storage)?;
                    if l.status(now) != LeaseStatus::Active || now < l.acquired_at {
                        return Err(Reason::Deadline);
                    }
                    let op = p.operation.ok_or(Reason::Storage)?;
                    let target = fleet.checked_destination(
                        db,
                        &p.owner,
                        op,
                        p.requirements.duration_secs,
                        now,
                    )?;
                    let job = Job {
                        job_id,
                        target,
                        duration_secs: p.requirements.duration_secs,
                    };
                    let workspace = source::lookup(db, job_id)?.ok_or(Reason::SetupRequired)?;
                    check_workspace(&p, l, &workspace)?;
                    if workspace.job != job {
                        return Err(Reason::IdentityMismatch);
                    }
                    p.state = State::Submitting;
                    dispatch_permit = true;
                }
                // A retry only reads the outcome. Never issue a second permit.
                Action::BeginSubmission => {}
                Action::Submitted if matches!(p.state, State::Submitting | State::Submitted) => {
                    p.state = State::Submitted;
                }
                Action::Refused if matches!(p.state, State::Submitting | State::Refused) => {
                    p.state = State::Refused;
                }
                _ => return Err(Reason::InUse),
            }
            if prior.as_ref() != Some(&p) {
                if matches!(p.state, State::Queued(_)) {
                    db.execute(
                        "UPDATE retirement_watch SET observation=NULL WHERE operation IN
                        (SELECT operation FROM temporary_operations WHERE run_id=?1)",
                        [p.owner.run_id.to_string()],
                    )
                    .map_err(storage)?;
                }
                let changed = db
                    .execute(
                        "INSERT INTO scheduled_jobs(job_id, placement) VALUES(?1, ?2)
                     ON CONFLICT(job_id) DO UPDATE SET placement=excluded.placement",
                        params![
                            job_id.to_string(),
                            serde_json::to_string(&p).map_err(storage)?
                        ],
                    )
                    .map_err(storage)?;
                if changed != 1 {
                    return Err(Reason::Storage);
                }
            }
            Ok(ScheduleReply {
                placement: p,
                lease,
                dispatch_permit,
            })
        })
    }
}

/// Search, check the exact provider receipt and claim the slot under one
/// immediate transaction. The allocation already holds its full quoted cost.
fn place(
    db: &Connection,
    fleet: &SimulatedFleet<'_>,
    p: &mut Placement,
    source: Source,
    now: u64,
) -> Result<Option<Lease>, Reason> {
    let run = budget::scoped(db, &p.owner)?;
    let req = &p.requirements;
    if let Err(reason) = run.check_job(req.duration_secs, now) {
        p.state = State::Queued(reason);
        return Ok(None);
    }
    let active = Database::outstanding(db)?;
    let mut reason = Reason::Capacity;
    for item in temporary::inventory(db, &run, now)? {
        let t = item.target;
        if item.status != Status::Active
            || t.key.provider != req.provider
            || t.key.account != req.account
            || active
                .iter()
                .any(|l| l.request.key == t.key || l.request.environment == t.environment)
        {
            continue;
        }
        if req.isolation == Isolation::Fresh {
            let used: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM source_jobs WHERE operation=?1
                    UNION ALL SELECT 1 FROM scheduled_jobs WHERE operation=?1)",
                    [t.operation.to_string()],
                    |r| r.get(0),
                )
                .map_err(storage)?;
            if used {
                continue;
            }
        }
        let target =
            match fleet.checked_destination(db, &p.owner, t.operation, req.duration_secs, now) {
                Ok(target) => target,
                Err(e @ (Reason::Deadline | Reason::UnknownOutcome | Reason::NotRunning)) => {
                    reason = e;
                    continue;
                }
                Err(e) => return Err(e),
            };
        let job = Job {
            job_id: p.job_id,
            target,
            duration_secs: req.duration_secs,
        };
        let lease = Lease {
            request: job.request(source),
            acquired_at: now,
            released_at: None,
        };
        lease.validate()?;
        lease::insert(db, &lease)?;
        p.operation = Some(t.operation);
        p.state = State::Placed;
        return Ok(Some(lease));
    }
    p.state = State::Queued(reason);
    Ok(None)
}

pub(super) fn check_workspace(p: &Placement, lease: &Lease, w: &Workspace) -> Result<(), Reason> {
    let pin = if let Some(digest) = w.snapshot_digest {
        Pin::Snapshot(digest)
    } else {
        Pin::Git(w.revision.clone())
    };
    if p.state != State::Placed
        || p.operation != Some(w.job.target.operation)
        || p.requirements.pin != pin
        || lease.request != w.job.request(source(&pin)?)
    {
        return Err(Reason::IdentityMismatch);
    }
    Ok(())
}

// Cancellation of a queued request needs no release. After placement the host
// must explicitly release, retaining any prepared workspace until verified export.
pub(super) fn check_finished(db: &Connection, id: Uuid) -> Result<(), Reason> {
    if lookup(db, id)?.is_some_and(|p| matches!(p.state, State::Placed | State::Submitting)) {
        return Err(Reason::InUse);
    }
    Ok(())
}

/// Ready, unassigned work in this run may still need the slot. A submitted
/// job additionally needs its workspace, verified pack and T3 end evidence.
pub(super) fn check_retirement(
    db: &Connection,
    target: &temporary::Target,
    idle_since: u64,
) -> Result<(), Reason> {
    let mut stmt = db
        .prepare("SELECT placement FROM scheduled_jobs WHERE operation=?1 OR operation IS NULL")
        .map_err(storage)?;
    let rows = stmt
        .query_map([target.operation.to_string()], |r| r.get::<_, String>(0))
        .map_err(storage)?;
    for row in rows {
        let p: Placement = serde_json::from_str(&row.map_err(storage)?).map_err(storage)?;
        if p.operation.is_none() {
            if p.owner == target.owner && matches!(p.state, State::Queued(_)) {
                return Err(Reason::InUse);
            }
            continue;
        }
        let lease = lease::lookup(db, p.job_id)?.ok_or(Reason::Storage)?;
        if lease.request.key != target.key
            || lease.request.environment != target.environment
            || lease.released_at.is_none_or(|at| at > idle_since)
            || p.owner != target.owner
            || matches!(
                p.state,
                State::Placed | State::Submitting | State::Queued(_)
            )
            || (p.state == State::Submitted
                && source::lookup(db, p.job_id)?.is_none_or(|w| w.job.target != *target))
        {
            return Err(Reason::InUse);
        }
    }
    Ok(())
}
