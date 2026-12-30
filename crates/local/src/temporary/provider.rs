//! Durable fake provider. Its receipts commit independently of Fleet's budget
//! events so losing an acknowledgement is recoverable even after process exit.
use super::*;
use rusqlite::OptionalExtension;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Receipt {
    pub created_at: u64,
    pub stopped_at: Option<u64>,
    pub retired_at: Option<u64>,
}

impl SimulatedFleet<'_> {
    pub(super) fn inspect(
        &self,
        db: &Connection,
        target: &Target,
    ) -> Result<Option<Receipt>, Reason> {
        if target.key.provider != self.provider || target.key.account != self.account {
            return Err(Reason::IdentityMismatch);
        }
        let row: Option<(String, Receipt)> = db
            .query_row(
                "SELECT target, created_at, stopped_at, retired_at FROM simulated_resources
                 LEFT JOIN simulated_stops USING(operation) WHERE operation=?1",
                [target.operation.to_string()],
                |r| {
                    Ok((
                        r.get(0)?,
                        Receipt {
                            created_at: r.get(1)?,
                            stopped_at: r.get(2)?,
                            retired_at: r.get(3)?,
                        },
                    ))
                },
            )
            .optional()
            .map_err(storage)?;
        let Some((saved, receipt)) = row else {
            return Ok(None);
        };
        if serde_json::from_str::<Target>(&saved).map_err(storage)? != *target {
            return Err(Reason::IdentityMismatch);
        }
        if receipt.stopped_at.is_some_and(|stop| {
            stop < receipt.created_at || receipt.retired_at.is_some_and(|end| end < stop)
        }) {
            return Err(Reason::InvalidMetadata);
        }
        Ok(Some(receipt))
    }

    pub(super) fn create(&self, db: &Connection, target: &Target, now: u64) -> Result<(), Reason> {
        if self.inspect(db, target)?.is_some() {
            return Err(Reason::IdConflict);
        }
        let changed = db
            .execute(
                "INSERT INTO simulated_resources(operation, target, created_at) VALUES(?1, ?2, ?3)",
                params![
                    target.operation.to_string(),
                    serde_json::to_string(target).map_err(storage)?,
                    now
                ],
            )
            .map_err(storage)?;
        if changed != 1 {
            return Err(Reason::ProviderFailed);
        }
        Ok(())
    }

    pub(super) fn stop(&self, db: &Connection, target: &Target, now: u64) -> Result<(), Reason> {
        let receipt = self.inspect(db, target)?.ok_or(Reason::UnknownOutcome)?;
        if receipt.retired_at.is_some() || receipt.stopped_at.is_some() || now < receipt.created_at
        {
            return Err(Reason::NotRunning);
        }
        if db
            .execute(
                "INSERT INTO simulated_stops(operation, stopped_at) VALUES(?1,?2)",
                params![target.operation.to_string(), now],
            )
            .map_err(storage)?
            != 1
        {
            return Err(Reason::UnknownOutcome);
        }
        Ok(())
    }

    pub(super) fn retire(&self, db: &Connection, target: &Target, now: u64) -> Result<(), Reason> {
        let receipt = self.inspect(db, target)?.ok_or(Reason::UnknownOutcome)?;
        if receipt.retired_at.is_some() {
            return Ok(());
        }
        if receipt.stopped_at.is_none_or(|stop| now < stop) {
            return Err(Reason::InUse);
        }
        let changed = db.execute(
            "UPDATE simulated_resources SET retired_at=?2 WHERE operation=?1 AND retired_at IS NULL",
            params![target.operation.to_string(), now],
        ).map_err(storage)?;
        if changed != 1 {
            return Err(Reason::UnknownOutcome);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use t3fleet_core::{Money, RunBudget, Store};

    #[test]
    fn provider_receipts_survive_restart_and_require_the_exact_owner_and_destination() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("fleet.sqlite");
        let db = Database::open(&path).unwrap();
        let owner = RunOwner {
            run_id: Uuid::new_v4(),
            origin: "local".into(),
            project: "fleet".into(),
        };
        let _ = db
            .open_run(
                RunBudget {
                    owner: owner.clone(),
                    max_resources: 1,
                    duration_secs: 30,
                    limit: Money {
                        currency: "USD".into(),
                        micros: 10,
                    },
                },
                10,
            )
            .unwrap();
        let fleet = SimulatedFleet::new(&db, Kind::Boat, "account").unwrap();
        let target = fleet
            .db
            .transaction(|sql| fleet.journal(sql, &owner, Uuid::new_v4()))
            .unwrap();
        let create = || db.transaction(|sql| fleet.create(sql, &target, 10));
        create().unwrap();
        assert_eq!(create(), Err(Reason::IdConflict));
        drop(db);

        let db = Database::open(&path).unwrap();
        let fleet = SimulatedFleet::new(&db, Kind::Boat, "account").unwrap();
        let retire = |who: &Target, now| db.transaction(|sql| fleet.retire(sql, who, now));
        let mutations: &[fn(&mut Target)] = &[
            |t| t.owner.run_id = Uuid::new_v4(),
            |t| t.owner.project = "other".into(),
            |t| t.key.account = "other".into(),
            |t| t.key.provider = Kind::Instabox,
            |t| t.key.resource = "boat".into(),
            |t| t.environment = "another".into(),
        ];
        for mutate in mutations {
            let mut other = target.clone();
            mutate(&mut other);
            assert_eq!(retire(&other, 20), Err(Reason::IdentityMismatch));
        }
        let mut state = db.load().unwrap();
        state.machines[0].machine.environment = target.environment.clone();
        assert_eq!(db.save(&state), Err(Reason::IdConflict));
        state.machines[0].machine.environment.clear();
        state.machines[0].machine.key = target.key.clone();
        assert_eq!(db.save(&state), Err(Reason::IdConflict));
        assert_eq!(retire(&target, 20), Err(Reason::InUse));
        db.transaction(|sql| fleet.stop(sql, &target, 20)).unwrap();
        retire(&target, 21).unwrap();
        retire(&target, 22).unwrap();
        assert_eq!(
            db.transaction(|sql| fleet.inspect(sql, &target)),
            Ok(Some(Receipt {
                created_at: 10,
                stopped_at: Some(20),
                retired_at: Some(21)
            }))
        );
    }
}
