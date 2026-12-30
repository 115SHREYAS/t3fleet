use super::*;
use provider::Receipt;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    ManualStop,
    IdleStop,
    Delete,
}

impl SimulatedFleet<'_> {
    /// Manual cleanup stops only. It never authorizes destruction.
    pub fn cleanup(
        &self,
        target: &Target,
        confirmed: bool,
        now: u64,
    ) -> Result<Allocation, Reason> {
        if !confirmed {
            return Err(Reason::Declined);
        }
        self.transition(target, Action::ManualStop, now)
    }

    /// The host must opt in on every observation through the entire grace period.
    pub fn stop_if_idle(&self, target: &Target, now: u64) -> Result<Allocation, Reason> {
        self.transition(target, Action::IdleStop, now)
    }

    /// Requires a separate confirmation and manual evidence after a reconciled stop.
    pub fn delete(&self, target: &Target, confirmed: bool, now: u64) -> Result<Allocation, Reason> {
        if !confirmed {
            return Err(Reason::Declined);
        }
        self.transition(target, Action::Delete, now)
    }

    fn transition(&self, target: &Target, action: Action, now: u64) -> Result<Allocation, Reason> {
        let id = target.operation;
        let delete = action == Action::Delete;
        let (before, pending, intent) = if delete {
            (
                Status::Stopped,
                Status::Deleting,
                "UPDATE temporary_stops SET deleting=1 WHERE operation=?1",
            )
        } else {
            (
                Status::Active,
                Status::Retiring,
                "UPDATE temporary_operations SET retiring=1 WHERE operation=?1",
            )
        };
        let validate = |db: &Connection, item: &Allocation, receipt: &Receipt| {
            if item.stopped_at != receipt.stopped_at
                || receipt.retired_at.is_some()
                || delete != receipt.stopped_at.is_some()
            {
                return Err(Reason::UnknownOutcome);
            }
            watchdog::authorize(
                db,
                target,
                receipt.created_at,
                action == Action::IdleStop,
                now,
            )
        };
        let token = self.db.transaction(|db| {
            let (item, receipt) = self.exact(db, target, now)?;
            if item.status == Status::Retired || (!delete && item.status == Status::Stopped) {
                return Ok(None);
            }
            if item.status != before {
                return Err(Reason::UnknownOutcome);
            }
            let token = validate(db, &item, &receipt)?;
            if db.execute(intent, [id.to_string()]).map_err(storage)? != 1 {
                return Err(Reason::Storage);
            }
            Ok(Some(token))
        })?;
        if let Some(token) = token {
            // The fake mutation shares the final immediate transaction with
            // validation. Reconciliation or cancellation can fence out this caller.
            self.db.transaction(|db| {
                let (item, receipt) = self.exact(db, target, now)?;
                if item.status != pending || validate(db, &item, &receipt)? != token {
                    return Err(Reason::Cancelled);
                }
                if delete {
                    self.retire(db, target, now)
                } else {
                    self.stop(db, target, now)
                }
            })?;
        }
        let result = self.reconcile(&target.owner, id, now)?;
        if result.status == Status::Retired || (!delete && result.status == Status::Stopped) {
            Ok(result)
        } else {
            Err(Reason::UnknownOutcome)
        }
    }
}

/// A missing mutation is authoritative only because the simulator shares this
/// write transaction. Disarm the interrupted caller before lifting its fence.
pub(super) fn confirm(
    db: &Connection,
    item: &Allocation,
    receipt: &Receipt,
    now: u64,
) -> Result<(), Reason> {
    let id = item.target.operation;
    if item.stopped_at != receipt.stopped_at && item.status != Status::Retiring {
        return Err(Reason::UnknownOutcome);
    }
    let changed = match item.status {
        Status::Retiring if receipt.stopped_at.is_some() && receipt.retired_at.is_some() => {
            return Err(Reason::UnknownOutcome);
        }
        Status::Retiring => {
            watchdog::invalidate(db, id, now)?;
            if let Some(stop) = receipt.stopped_at {
                db.execute(
                    "INSERT INTO temporary_stops(operation, stopped_at) VALUES(?1,?2)",
                    params![id.to_string(), stop],
                )
            } else if receipt.retired_at.is_some() {
                // A Phase 4 retirement committed before upgrade.
                return Ok(());
            } else {
                db.execute(
                    "UPDATE temporary_operations SET retiring=0 WHERE operation=?1",
                    [id.to_string()],
                )
            }
        }
        Status::Deleting => {
            watchdog::invalidate(db, id, now)?;
            db.execute(
                "UPDATE temporary_stops SET deleting=0 WHERE operation=?1",
                [id.to_string()],
            )
        }
        Status::Retired => return Ok(()),
        Status::Creating | Status::Active | Status::Stopped if receipt.retired_at.is_none() => {
            return Ok(());
        }
        _ => return Err(Reason::UnknownOutcome),
    }
    .map_err(storage)?;
    if changed != 1 {
        return Err(Reason::Storage);
    }
    Ok(())
}
