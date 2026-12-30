use t3fleet_local::temporary::{Evidence, Target};
use uuid::Uuid;

pub fn idle(target: &Target, at: u64, jobs: &[Uuid]) -> Evidence {
    Evidence {
        target: target.clone(),
        verified: true,
        activity_at: at,
        tasks_at: at,
        last_activity: at,
        connections: 0,
        running: 0,
        pending: 0,
        finished_jobs: jobs.iter().copied().collect(),
        expires: Some(500),
    }
}
