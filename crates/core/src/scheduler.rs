//! Fleet records placement and submission evidence. T3 owns dependencies,
//! access checks, delegation, task status and completion.
use crate::{Kind, Lease, Reason, RunOwner};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Isolation {
    /// One outstanding job per destination. Every checkout is private.
    Exclusive,
    /// Also exclude destinations previously assigned to another job.
    Fresh,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Pin {
    Git(String),
    Snapshot([u8; 32]),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Requirements {
    pub provider: Kind,
    pub account: String,
    pub isolation: Isolation,
    pub pin: Pin,
    pub duration_secs: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScheduleAction {
    /// Submit a ready job or retry a queued placement with identical requirements.
    Place {
        requirements: Requirements,
    },
    Status,
    Cancel,
    Unreachable,
    /// After T3 verifies the prepared destination. Only a fresh permit allows dispatch.
    BeginSubmission,
    /// T3 confirmed acceptance by client request ID.
    Submitted,
    /// T3 confirmed definitive refusal. Never infer from an absent reply.
    Refused,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScheduleRequest {
    pub owner: RunOwner,
    #[schemars(with = "String", extend("format" = "uuid"))]
    pub job_id: Uuid,
    pub action: ScheduleAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacementState {
    Queued(Reason),
    Placed,
    Cancelled,
    Unreachable,
    Submitting,
    Submitted,
    Refused,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
    pub owner: RunOwner,
    pub job_id: Uuid,
    pub requirements: Requirements,
    pub state: PlacementState,
    /// The original allocation and budget reservation, including after release.
    pub operation: Option<Uuid>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScheduleReply {
    pub placement: Placement,
    pub lease: Option<Lease>,
    /// Never replayed. A submitting record requires reconciliation in T3.
    pub dispatch_permit: bool,
}
