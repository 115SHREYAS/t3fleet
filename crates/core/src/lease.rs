use crate::{Key, Mapping, Reason, State, valid_id};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A deadline for review, never permission to stop a machine.
pub const MAX_LEASE_SECS: u64 = 24 * 60 * 60;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LeaseRequest {
    /// Stable UUID shared with this job's T3 clientRequestId, distinct from wake tickets.
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub job_id: Uuid,
    pub mapping: Mapping,
    pub key: Key,
    pub environment: String,
    /// Review after this many seconds. Overdue leases remain outstanding.
    #[schemars(range(min = 1, max = MAX_LEASE_SECS))]
    pub duration_secs: u64,
}

/// Inspection and release use the original owner, even after a remap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaseScope<'a> {
    pub job_id: Uuid,
    pub origin: &'a str,
    pub project: &'a str,
}

/// The originating T3 context must supply both IDs for a specific job.
/// Matching them identifies the record, it does not authenticate a T3 caller.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LeaseOwner {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub job_id: Uuid,
    pub origin: String,
    pub project: String,
}

impl LeaseOwner {
    pub fn scope(&self) -> LeaseScope<'_> {
        LeaseScope {
            job_id: self.job_id,
            origin: &self.origin,
            project: &self.project,
        }
    }
}

impl LeaseRequest {
    /// Protect only the recorded target. Allow policy edits, unrelated mappings and
    /// recovery of older registries in which a leased target was already remapped.
    pub fn check_reassignment(&self, old: &State, next: &State) -> Result<(), Reason> {
        let bound = |state: &State| {
            state.entry(&self.mapping.machine).is_ok_and(|e| {
                e.machine.key == self.key && e.machine.environment == self.environment
            })
        };
        if (bound(old) && !bound(next))
            || (old.mappings.contains(&self.mapping) && !next.mappings.contains(&self.mapping))
            || next.machines.iter().any(|e| {
                let m = &e.machine;
                m.name != self.mapping.machine
                    && m.environment == self.environment
                    && !old
                        .entry(&m.name)
                        .is_ok_and(|e| e.machine.environment == self.environment)
            })
        {
            return Err(Reason::InUse);
        }
        Ok(())
    }

    pub fn scope(&self) -> LeaseScope<'_> {
        LeaseScope {
            job_id: self.job_id,
            origin: &self.mapping.origin,
            project: &self.mapping.project,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseStatus {
    Active,
    Overdue,
    Released,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    pub request: LeaseRequest,
    pub acquired_at: u64,
    pub released_at: Option<u64>,
}

impl Lease {
    /// Admit a new job against the current registry. Times are Unix seconds.
    pub fn acquire(request: LeaseRequest, state: &State, now: u64) -> Result<Self, Reason> {
        let lease = Self {
            request,
            acquired_at: now,
            released_at: None,
        };
        lease.validate()?;
        let request = &lease.request;
        let machine = &state.entry(&request.mapping.machine)?.machine;
        if !machine.ready() {
            return Err(Reason::SetupRequired);
        }
        if machine.key != request.key || machine.environment != request.environment {
            return Err(Reason::IdentityMismatch);
        }
        if !state.mappings.contains(&request.mapping) {
            return Err(Reason::Unmapped);
        }
        Ok(lease)
    }

    /// Also validate records restored without consulting today's registry.
    pub fn validate(&self) -> Result<(), Reason> {
        let r = &self.request;
        if r.job_id.is_nil()
            || !r.mapping.valid()
            || !valid_id(&r.key.account)
            || !valid_id(&r.key.resource)
            || !valid_id(&r.environment)
            || !(1..=MAX_LEASE_SECS).contains(&r.duration_secs)
            || self.acquired_at.checked_add(r.duration_secs).is_none()
            || self.released_at.is_some_and(|at| at < self.acquired_at)
        {
            return Err(Reason::InvalidInput);
        }
        Ok(())
    }

    /// Resolve a retry before checking current admission policy or mappings.
    pub fn replay(self, request: &LeaseRequest) -> Result<Self, Reason> {
        if self.request != *request {
            return Err(Reason::IdConflict);
        }
        Ok(self)
    }

    pub fn check_scope(&self, scope: LeaseScope<'_>) -> Result<(), Reason> {
        if self.request.scope() != scope {
            return Err(Reason::IdentityMismatch);
        }
        Ok(())
    }

    pub fn status(&self, now: u64) -> LeaseStatus {
        if self.released_at.is_some() {
            LeaseStatus::Released
        } else if now.saturating_sub(self.acquired_at) >= self.request.duration_secs {
            LeaseStatus::Overdue
        } else {
            LeaseStatus::Active
        }
    }

    pub fn release(&mut self, scope: LeaseScope<'_>, now: u64) -> Result<(), Reason> {
        self.check_scope(scope)?;
        // A wall-clock correction must not strand the job or invert its interval.
        self.released_at.get_or_insert(now.max(self.acquired_at));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Kind, Source};

    fn fixture() -> (State, LeaseRequest) {
        let mut state = State::defaults();
        let m = &mut state.machines[0].machine;
        m.key.account = "owner".into();
        m.key.resource = "box1".into();
        m.environment = "env1".into();
        m.enabled = true;
        m.service = true;
        m.linked = true;
        m.login = true;
        m.stable = true;
        m.cli = "fixture".into();
        let request = LeaseRequest {
            job_id: Uuid::from_u128(1),
            mapping: Mapping {
                machine: m.name.clone(),
                origin: "local".into(),
                project: "project".into(),
                remote: "remote".into(),
                path: "/workspace".into(),
                source: Source::Git,
            },
            key: m.key.clone(),
            environment: m.environment.clone(),
            duration_secs: 60,
        };
        state.mappings.push(request.mapping.clone());
        (state, request)
    }

    #[test]
    fn rejects_invalid_identities_and_unbounded_times() {
        let (state, mut request) = fixture();
        let invalid: &[fn(&mut LeaseRequest)] = &[
            |r| r.job_id = Uuid::nil(),
            |r| r.mapping.machine.clear(),
            |r| r.mapping.origin = "other/origin".into(),
            |r| r.mapping.project.clear(),
            |r| r.mapping.remote = "x".repeat(129),
            |r| r.mapping.path = "/src/../other".into(),
            |r| r.key.account.clear(),
            |r| r.key.resource = "two words".into(),
            |r| r.environment.clear(),
            |r| r.duration_secs = 0,
            |r| r.duration_secs = MAX_LEASE_SECS + 1,
        ];
        for change in invalid {
            let mut bad = request.clone();
            change(&mut bad);
            assert_eq!(Lease::acquire(bad, &state, 10), Err(Reason::InvalidInput));
        }
        request.duration_secs = MAX_LEASE_SECS;
        assert!(Lease::acquire(request.clone(), &state, 0).is_ok());
        assert_eq!(
            Lease::acquire(request, &state, u64::MAX),
            Err(Reason::InvalidInput)
        );
    }

    #[test]
    fn binds_the_entire_request_on_admission_and_replay() {
        let (state, request) = fixture();
        let lease = Lease::acquire(request.clone(), &state, 10).unwrap();
        let changes: &[fn(&mut LeaseRequest)] = &[
            |r| r.mapping.machine = "boat".into(),
            |r| r.mapping.origin = "elsewhere".into(),
            |r| r.mapping.project = "another".into(),
            |r| r.mapping.remote = "remote2".into(),
            |r| r.mapping.path = "/other".into(),
            |r| r.mapping.source = Source::Copy,
            |r| r.key.provider = Kind::Boat,
            |r| r.key.account = "someone".into(),
            |r| r.key.resource = "box2".into(),
            |r| r.environment = "env2".into(),
        ];
        for change in changes {
            let mut other = request.clone();
            change(&mut other);
            assert!(Lease::acquire(other.clone(), &state, 10).is_err());
            assert_eq!(lease.clone().replay(&other), Err(Reason::IdConflict));
        }
        let mut longer = request;
        longer.duration_secs += 1;
        assert_eq!(lease.replay(&longer), Err(Reason::IdConflict));
    }

    #[test]
    fn only_the_original_scope_can_release_an_overdue_job() {
        let (state, request) = fixture();
        let scope = request.scope();
        let mut lease = Lease::acquire(request.clone(), &state, 10).unwrap();
        assert_eq!(lease.status(69), LeaseStatus::Active);
        assert_eq!(lease.status(70), LeaseStatus::Overdue);
        assert_eq!(lease.clone().replay(&request), Ok(lease.clone()));
        for wrong in [
            LeaseScope {
                job_id: Uuid::from_u128(2),
                ..scope
            },
            LeaseScope {
                origin: "other",
                ..scope
            },
            LeaseScope {
                project: "other",
                ..scope
            },
        ] {
            assert_eq!(lease.release(wrong, 80), Err(Reason::IdentityMismatch));
        }
        assert_eq!(lease.status(100), LeaseStatus::Overdue);
        lease.release(scope, 100).unwrap();
        lease.release(scope, 200).unwrap();
        assert_eq!(lease.released_at, Some(100));
        assert_eq!(lease.status(200), LeaseStatus::Released);
        assert_eq!(lease.clone().replay(&request), Ok(lease));
    }

    #[test]
    fn release_survives_a_backward_clock_adjustment() {
        let (state, request) = fixture();
        let mut lease = Lease::acquire(request.clone(), &state, 10).unwrap();
        lease.release(request.scope(), 9).unwrap();
        lease.release(request.scope(), 12).unwrap();
        assert_eq!(lease.released_at, Some(10));
        assert_eq!(lease.validate(), Ok(()));
    }
}
