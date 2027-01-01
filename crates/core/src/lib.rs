//! Portable machine policy. Only the initiating T3 agent can verify a destination.
mod budget;
mod coordinator;
mod lease;
mod readiness;
mod scheduler;
use async_trait::async_trait;
pub use budget::*;
pub use coordinator::*;
pub use lease::*;
pub use readiness::*;
pub use scheduler::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use uuid::Uuid;

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub fn valid_id(s: &str) -> bool {
    s.len() <= 128
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-:@".contains(&b))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Instabox,
    Boat,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Key {
    pub provider: Kind,
    pub account: String,
    pub resource: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Machine {
    pub name: String,
    pub key: Key,
    pub environment: String,
    pub enabled: bool,
    pub automatic: bool,
    pub cli: String,
    pub service: bool,
    pub linked: bool,
    pub login: bool,
    pub stable: bool,
    pub allow_snapshot: bool,
}
impl Machine {
    pub fn configured(&self) -> bool {
        self.service
            && self.linked
            && self.login
            && self.stable
            && valid_id(&self.environment)
            && valid_id(&self.key.resource)
            && valid_id(&self.key.account)
            && !self.cli.is_empty()
    }
    pub fn ready(&self) -> bool {
        self.enabled && self.configured()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Git,
    Copy,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Mapping {
    pub machine: String,
    pub origin: String,
    pub project: String,
    pub remote: String,
    pub path: String,
    pub source: Source,
}
impl Mapping {
    pub fn valid(&self) -> bool {
        [&self.machine, &self.origin, &self.project, &self.remote]
            .iter()
            .all(|s| valid_id(s))
            && self.path.starts_with('/')
            && self.path.len() <= 1024
            && self.path.len() > 1
            && !self.path.chars().any(char::is_control)
            && !self
                .path
                .split('/')
                .skip(1)
                .any(|p| matches!(p, "" | "." | ".."))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Power {
    Running,
    Starting,
    AutoPaused,
    Snapshot,
    Stopped,
    Cooldown,
    Unknown,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Observation {
    pub power: Power,
    pub at: u64,
    pub expires: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub machine: Machine,
    pub observed: Option<Observation>,
    pub connected: Option<u64>,
    pub uncertain: bool,
    pub cooldown: u64,
}

#[derive(thiserror::Error, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[error("{self:?}")]
pub enum Reason {
    InvalidInput,
    IdConflict,
    Unmapped,
    SetupRequired,
    Paused,
    Declined,
    Cancelled,
    Deadline,
    SignedOut,
    MissingCli,
    InvalidMetadata,
    IdentityMismatch,
    ProviderFailed,
    UnknownOutcome,
    MissingTicket,
    Stopped,
    Cooldown,
    RuntimeUnknown,
    InsufficientRuntime,
    Storage,
    Busy,
    Capacity,
    BudgetExceeded,
    BudgetReview,
    UnknownRate,
    InUse,
    Restarted,
    WrongVersion,
    LocalUnavailable,
    NotRunning,
}
#[async_trait]
pub trait Provider: Send + Sync + 'static {
    async fn inspect(&self, machine: &Machine) -> Result<Observation, Reason>;
    async fn wake(&self, machine: &Machine) -> Result<(), Reason>;
}

#[derive(Deserialize, Serialize, JsonSchema, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    pub project: Option<String>,
    pub origin: Option<String>,
}

#[derive(Deserialize, Serialize, JsonSchema, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Only after a valid link was confirmed unreachable.
    #[default]
    Prepare,
    /// Read an existing ticket. Never starts an operation.
    Poll,
    /// Detach this waiter.
    Cancel,
    /// For a reachable Boat destination, inspect the timer without waking.
    Runtime,
    /// Record a caller-reported T3 connection for an existing mapping. Never wakes.
    Connected,
}
#[derive(Deserialize, Serialize, JsonSchema, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub machine: String,
    pub project: String,
    pub origin: String,
    /// Copy the exact machine key and environment from the initial sandbox_list.
    pub expected_key: Key,
    pub expected_environment: String,
    /// Stable UUID for this operation, unique per waiter.
    pub request_id: String,
    #[serde(default)]
    pub action: Action,
    /// Required job duration in seconds for Boat. Omission blocks Boat.
    #[serde(default)]
    pub runtime_secs: u64,
}
impl Request {
    pub fn matches(&self, map: &Mapping) -> bool {
        self.machine == map.machine && self.origin == map.origin && self.project == map.project
    }
}
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(
    tag = "method",
    content = "params",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Call {
    List(Filter),
    Readiness(ReadinessRequest),
    Prepare(Request),
    LeaseAcquire(LeaseRequest),
    LeaseStatus(LeaseOwner),
    LeaseRelease(LeaseOwner),
    Schedule(ScheduleRequest),
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", content = "reason", rename_all = "snake_case")]
pub enum Phase {
    Inspecting,
    Approval,
    Waking,
    Starting,
    Running,
    Blocked(Reason),
}
impl Phase {
    pub fn active(self) -> bool {
        !matches!(self, Self::Running | Self::Blocked(_))
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ticket {
    pub id: Uuid,
    pub operation: Uuid,
    pub machine: String,
    pub origin: String,
    pub project: String,
    pub runtime_secs: u64,
    pub action: Action,
    pub phase: Phase,
    pub shared: bool,
    pub issued: bool,
    pub started: u64,
    pub deadline: u64,
    pub updated: u64,
    pub expires: Option<u64>,
}
#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct State {
    pub machines: Vec<Entry>,
    pub mappings: Vec<Mapping>,
    pub paused: bool,
    pub journal: VecDeque<Ticket>,
}
impl State {
    pub fn defaults() -> Self {
        let mut state = Self::default();
        for (name, provider) in [("instabox", Kind::Instabox), ("boat", Kind::Boat)] {
            state.machines.push(Entry {
                machine: Machine {
                    name: name.into(),
                    key: Key {
                        provider,
                        account: String::new(),
                        resource: String::new(),
                    },
                    environment: String::new(),
                    enabled: false,
                    automatic: false,
                    cli: String::new(),
                    service: false,
                    linked: false,
                    login: false,
                    stable: false,
                    allow_snapshot: false,
                },
                observed: None,
                connected: None,
                uncertain: false,
                cooldown: 0,
            });
        }
        state
    }
    pub fn entry(&self, name: &str) -> Result<&Entry, Reason> {
        self.machines
            .iter()
            .find(|e| e.machine.name == name)
            .ok_or(Reason::SetupRequired)
    }
    pub fn entry_mut(&mut self, name: &str) -> Result<&mut Entry, Reason> {
        self.machines
            .iter_mut()
            .find(|e| e.machine.name == name)
            .ok_or(Reason::SetupRequired)
    }
}
pub trait Store: Send + Sync + 'static {
    fn load(&self) -> Result<State, Reason>;
    /// Serialize destination changes with lease admission. Never reassign an in-use target.
    fn save(&self, state: &State) -> Result<(), Reason>;
    fn acquire_lease(&self, request: LeaseRequest, now: u64) -> Result<Lease, Reason>;
    fn inspect_lease(&self, scope: LeaseScope<'_>) -> Result<Lease, Reason>;
    fn release_lease(&self, scope: LeaseScope<'_>, now: u64) -> Result<Lease, Reason>;
    fn outstanding_leases(&self) -> Result<Vec<Lease>, Reason>;
    fn schedule(&self, _request: ScheduleRequest, _now: u64) -> Result<ScheduleReply, Reason> {
        Err(Reason::SetupRequired)
    }
}
#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(tag = "result", content = "data", rename_all = "snake_case")]
pub enum Reply {
    Cached(State),
    Readiness(ReadinessTarget),
    Ticket(Ticket),
    Lease {
        #[serde(flatten)]
        lease: Lease,
        status: LeaseStatus,
    },
    Scheduled(Box<ScheduleReply>),
    Blocked(Reason),
    Recorded,
}
