//! One desktop-initiated, advisory check. Never persisted or offered in sandbox_list.
use super::*;
use std::time::{Duration, Instant};

const WINDOW: u64 = 600;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadinessTarget {
    pub machine: String,
    pub key: Key,
    pub environment: String,
    pub origin: String,
}

impl ReadinessTarget {
    pub(crate) fn matches(&self, state: &State) -> bool {
        state
            .entry(&self.machine)
            .is_ok_and(|e| e.machine.key == self.key && e.machine.environment == self.environment)
            && state
                .mappings
                .iter()
                .all(|m| m.machine != self.machine || m.origin == self.origin)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum LinkObservation {
    /// Exact environmentId returned by the targeted T3 read.
    Answered {
        environment: String,
    },
    Denied,
    Unreachable,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkReport {
    pub target: ReadinessTarget,
    pub observation: LinkObservation,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadinessRequest {
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub id: Uuid,
    /// From a fresh local t3_environment_read, never from the prompt.
    pub origin: String,
    /// Omit to retrieve the target before the one authorized read.
    pub report: Option<LinkReport>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Verification {
    pub id: Uuid,
    pub target: ReadinessTarget,
    pub expires: u64,
    pub link: Option<LinkObservation>,
    pub reported: Option<u64>,
    #[serde(skip)]
    started: Instant,
    #[serde(skip)]
    access: Access,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    Local,
    Allowed,
    Claimed,
}

impl Verification {
    pub(crate) fn new(target: ReadinessTarget) -> Result<Self, Reason> {
        if target.origin == target.environment
            || [
                &target.machine,
                &target.key.account,
                &target.key.resource,
                &target.environment,
                &target.origin,
            ]
            .iter()
            .any(|id| !valid_id(id))
        {
            return Err(Reason::InvalidInput);
        }
        Ok(Self {
            id: Uuid::new_v4(),
            target,
            expires: now() + WINDOW,
            link: None,
            reported: None,
            started: Instant::now(),
            access: Access::Local,
        })
    }

    fn check(&self, id: Uuid, origin: &str, at: u64) -> Result<(), Reason> {
        if self.id != id || self.target.origin != origin {
            return Err(Reason::IdentityMismatch);
        }
        if at >= self.expires
            || at < self.expires - WINDOW
            || self.started.elapsed() >= Duration::from_secs(WINDOW)
        {
            return Err(Reason::Deadline);
        }
        Ok(())
    }

    fn receive(&mut self, request: ReadinessRequest, at: u64) -> Result<Reply, Reason> {
        self.check(request.id, &request.origin, at)?;
        if self.access == Access::Local {
            return Err(Reason::Declined);
        }
        if self.link.is_some() {
            return Err(Reason::IdConflict);
        }
        let Some(report) = request.report else {
            if self.access == Access::Claimed {
                return Err(Reason::IdConflict);
            }
            self.access = Access::Claimed;
            return Ok(Reply::Readiness(self.target.clone()));
        };
        if self.access != Access::Claimed
            || report.target != self.target
            || matches!(&report.observation, LinkObservation::Answered { environment } if *environment != self.target.environment)
        {
            return Err(Reason::IdentityMismatch);
        }
        self.link = Some(report.observation);
        self.reported = Some(at);
        Ok(Reply::Recorded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_expired_or_future_reports_and_unstructured_data() {
        let mut v = Verification::new(ReadinessTarget {
            machine: "m".into(),
            key: Key {
                provider: Kind::Boat,
                account: "a".into(),
                resource: "r".into(),
            },
            environment: "dest".into(),
            origin: "local".into(),
        })
        .unwrap();
        let mut request = ReadinessRequest {
            id: v.id,
            origin: "local".into(),
            report: None,
        };
        let start = v.expires - WINDOW;
        v.access = Access::Allowed;
        assert!(matches!(
            v.receive(request.clone(), start),
            Ok(Reply::Readiness(_))
        ));
        request.report = Some(LinkReport {
            target: v.target.clone(),
            observation: LinkObservation::Unknown,
        });
        for at in [start - 1, v.expires] {
            assert!(matches!(
                v.receive(request.clone(), at),
                Err(Reason::Deadline)
            ));
        }
        assert!(v.link.is_none());
        let mut data = serde_json::to_value(&request).unwrap();
        data["report"]["raw"] = serde_json::json!("untrusted");
        assert!(serde_json::from_value::<ReadinessRequest>(data).is_err());
        assert!(matches!(v.receive(request, start + 1), Ok(Reply::Recorded)));
        assert!(matches!(v.link, Some(LinkObservation::Unknown)));
    }
}

impl Coordinator {
    /// Only the desktop can grant the agent permission to claim this target.
    pub fn allow_link_read(&self, id: Uuid, origin: &str) -> Result<(), Reason> {
        let mut pending = self.verification.lock().map_err(|_| Reason::Storage)?;
        let v = pending.as_mut().ok_or(Reason::MissingTicket)?;
        v.check(id, origin, now())?;
        if v.access != Access::Local {
            return Err(Reason::IdConflict);
        }
        v.access = Access::Allowed;
        Ok(())
    }

    pub fn verification(&self, id: Uuid, origin: &str) -> Result<Verification, Reason> {
        let pending = self.verification.lock().map_err(|_| Reason::Storage)?;
        let v = pending.as_ref().ok_or(Reason::MissingTicket)?;
        v.check(id, origin, now())?;
        Ok(v.clone())
    }

    pub fn end_verification(&self, id: Uuid) -> Result<(), Reason> {
        let mut pending = self.verification.lock().map_err(|_| Reason::Storage)?;
        if pending.as_ref().is_some_and(|v| v.id == id) {
            *pending = None;
        }
        Ok(())
    }

    pub(crate) fn report_readiness(&self, request: ReadinessRequest) -> Result<Reply, Reason> {
        self.verification
            .lock()
            .map_err(|_| Reason::Storage)?
            .as_mut()
            .ok_or(Reason::MissingTicket)?
            .receive(request, now())
    }
}
