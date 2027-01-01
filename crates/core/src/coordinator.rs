use super::*;
use std::sync::{Arc, Mutex};
use tokio::time::{Duration, Instant, sleep, timeout};

pub struct Coordinator {
    state: Mutex<State>,
    pub(crate) verification: Mutex<Option<Verification>>,
    store: Arc<dyn Store>,
    provider: Arc<dyn Provider>,
}

fn change(ticket: &mut Ticket, phase: Phase) {
    ticket.phase = phase;
    ticket.updated = now();
}
fn budget(t: &Ticket, machine: &Machine, obs: Observation) -> Result<(), Reason> {
    if machine.key.provider == Kind::Boat {
        if t.runtime_secs == 0 {
            return Err(Reason::RuntimeUnknown);
        }
        let until = obs.expires.ok_or(Reason::RuntimeUnknown)?;
        if until.saturating_sub(now()) < t.runtime_secs.saturating_add(60) {
            return Err(Reason::InsufficientRuntime);
        }
    }
    Ok(())
}
impl Coordinator {
    pub fn open(store: Arc<dyn Store>, provider: Arc<dyn Provider>) -> Result<Arc<Self>, Reason> {
        let mut state = store.load()?;
        // A lost acknowledgement never licenses another mutation.
        for t in &mut state.journal {
            if t.phase.active() {
                change(
                    t,
                    Phase::Blocked(if t.issued {
                        Reason::UnknownOutcome
                    } else {
                        Reason::Restarted
                    }),
                );
            }
        }
        store.save(&state)?;
        Ok(Arc::new(Self {
            state: Mutex::new(state),
            verification: Mutex::new(None),
            store,
            provider,
        }))
    }

    // Commit the new snapshot before making it visible. Never hold the lock across provider I/O.
    fn commit<R>(&self, f: impl FnOnce(&mut State) -> Result<R, Reason>) -> Result<R, Reason> {
        let mut guard = self.state.lock().map_err(|_| Reason::Storage)?;
        let mut next = guard.clone();
        let r = f(&mut next)?;
        while next.journal.len() > 256 {
            let i = next
                .journal
                .iter()
                .rposition(|t| !t.phase.active())
                .ok_or(Reason::Busy)?;
            if i == 0 {
                return Err(Reason::Busy);
            }
            next.journal.remove(i);
        }
        self.store.save(&next)?;
        // A saved reassignment, even if later reversed, ends the desktop challenge.
        if let Ok(mut pending) = self.verification.lock()
            && pending.as_ref().is_some_and(|v| !v.target.matches(&next))
        {
            *pending = None;
        }
        for t in &next.journal {
            if !guard
                .journal
                .iter()
                .any(|old| old.id == t.id && old.phase == t.phase)
            {
                tracing::info!(request=%t.id, operation=%t.operation, phase=?t.phase, elapsed=t.updated.saturating_sub(t.started), shared=t.shared);
            }
        }
        *guard = next;
        Ok(r)
    }
    pub fn snapshot(&self) -> Result<State, Reason> {
        Ok(self.state.lock().map_err(|_| Reason::Storage)?.clone())
    }
    pub fn begin_verification(&self, target: ReadinessTarget) -> Result<Verification, Reason> {
        let state = self.state.lock().map_err(|_| Reason::Storage)?;
        if !target.matches(&state) {
            return Err(Reason::IdentityMismatch);
        }
        let check = Verification::new(target)?;
        *self.verification.lock().map_err(|_| Reason::Storage)? = Some(check.clone());
        Ok(check)
    }
    /// Desktop recovery only. Passive listings never load the ledger.
    pub fn outstanding_leases(&self) -> Result<Vec<Lease>, Reason> {
        self.store.outstanding_leases()
    }
    pub fn release_lease(&self, owner: LeaseOwner) -> Result<Lease, Reason> {
        self.store.release_lease(owner.scope(), now())
    }
    pub fn pause(&self, paused: bool) -> Result<(), Reason> {
        self.commit(|s| {
            s.paused = paused;
            Ok(())
        })
    }
    /// A desktop metadata check can resolve a lost acknowledgement only with positive evidence.
    pub fn observe(&self, name: &str, key: &Key, obs: Observation) -> Result<(), Reason> {
        self.commit(|s| {
            if s.journal
                .iter()
                .any(|t| t.machine == name && t.phase.active())
            {
                return Err(Reason::Busy);
            }
            let e = s.entry_mut(name)?;
            if &e.machine.key != key {
                return Err(Reason::IdentityMismatch);
            }
            e.observed = Some(obs);
            if obs.power == Power::Running {
                e.uncertain = false
            }
            Ok(())
        })
    }
    pub fn save_machine(&self, m: Machine) -> Result<(), Reason> {
        self.commit(|s| {
            if !valid_id(&m.name)
                || (!m.key.resource.is_empty() && !valid_id(&m.key.resource))
                || (!m.key.account.is_empty() && !valid_id(&m.key.account))
                || (m.enabled && !m.configured())
                || (m.automatic && !m.enabled)
            {
                return Err(Reason::InvalidInput);
            }
            // One canonical entry per resource. Aliases cannot evade a lock or a manual approval.
            if s.machines.iter().any(|e| {
                e.machine.name != m.name
                    && e.machine.key.provider == m.key.provider
                    && !m.key.resource.is_empty()
                    && e.machine.key.resource == m.key.resource
            }) {
                return Err(Reason::IdConflict);
            }
            if s.journal
                .iter()
                .any(|t| t.machine == m.name && t.phase.active())
            {
                return Err(Reason::Busy);
            }
            if let Ok(e) = s.entry_mut(&m.name) {
                if e.machine.key != m.key || e.machine.environment != m.environment {
                    if e.uncertain {
                        return Err(Reason::UnknownOutcome);
                    }
                    e.observed = None;
                    e.connected = None;
                    s.mappings.retain(|p| p.machine != m.name);
                }
                let entry = s.entry_mut(&m.name)?;
                entry.machine = m;
            } else {
                if s.machines.len() >= 32 {
                    return Err(Reason::Busy);
                }
                s.machines.push(Entry {
                    machine: m,
                    observed: None,
                    connected: None,
                    uncertain: false,
                    cooldown: 0,
                });
            }
            Ok(())
        })
    }
    pub fn map(&self, m: Mapping, remove: bool) -> Result<(), Reason> {
        self.commit(|s| {
            s.entry(&m.machine)?;
            if !m.valid() {
                return Err(Reason::InvalidInput);
            }
            if s.journal
                .iter()
                .any(|t| t.machine == m.machine && t.phase.active())
            {
                return Err(Reason::Busy);
            }
            s.mappings.retain(|p| {
                p.machine != m.machine || p.origin != m.origin || p.project != m.project
            });
            if !remove {
                if s.mappings.len() >= 128 {
                    return Err(Reason::Busy);
                }
                s.mappings.push(m)
            }
            Ok(())
        })
    }
    pub fn detach(&self, id: Uuid) -> Result<(), Reason> {
        self.commit(|s| {
            let t = s
                .journal
                .iter_mut()
                .find(|t| t.id == id)
                .ok_or(Reason::InvalidInput)?;
            if t.phase.active() {
                change(t, Phase::Blocked(Reason::Cancelled))
            }
            Ok(())
        })
    }
    pub fn decide(&self, operation: Uuid, approve: bool) -> Result<(), Reason> {
        self.commit(|s| {
            let mut found = false;
            for t in &mut s.journal {
                if t.operation == operation && t.phase == Phase::Approval {
                    found = true;
                    change(
                        t,
                        if approve {
                            Phase::Inspecting
                        } else {
                            Phase::Blocked(Reason::Declined)
                        },
                    );
                }
            }
            if !found {
                return Err(Reason::InvalidInput);
            }
            Ok(())
        })
    }

    pub fn call(self: &Arc<Self>, call: Call) -> Reply {
        let report = |lease: Lease| Reply::Lease {
            status: lease.status(now()),
            lease,
        };
        let result = match call {
            Call::Readiness(r) => self.report_readiness(r),
            Call::List(f) => self.snapshot().and_then(|mut s| {
                if f.project
                    .iter()
                    .chain(f.origin.iter())
                    .any(|v| !valid_id(v))
                {
                    return Err(Reason::InvalidInput);
                }
                s.mappings.retain(|p| {
                    f.project.as_ref().is_none_or(|v| *v == p.project)
                        && f.origin.as_ref().is_none_or(|v| *v == p.origin)
                });
                for e in &mut s.machines {
                    e.machine.cli.clear();
                }
                s.journal.clear();
                Ok(Reply::Cached(s))
            }),
            Call::Prepare(r) => self.request(r),
            Call::Schedule(r) => self
                .store
                .schedule(r, now())
                .map(|r| Reply::Scheduled(Box::new(r))),
            // The ledger checks the committed registry in the admission transaction.
            // Pausing wakes does not prevent work on an already available destination.
            Call::LeaseAcquire(r) => self.store.acquire_lease(r, now()).map(report),
            Call::LeaseStatus(owner) => self.store.inspect_lease(owner.scope()).map(report),
            Call::LeaseRelease(owner) => self.release_lease(owner).map(report),
        };
        result.unwrap_or_else(Reply::Blocked)
    }
    fn request(self: &Arc<Self>, r: Request) -> Result<Reply, Reason> {
        let id = Uuid::parse_str(&r.request_id).map_err(|_| Reason::InvalidInput)?;
        if id.is_nil()
            || ![&r.machine, &r.origin, &r.project]
                .iter()
                .all(|v| valid_id(v))
        {
            return Err(Reason::InvalidInput);
        }
        if r.action == Action::Poll {
            let state = self.state.lock().map_err(|_| Reason::Storage)?;
            let t = state
                .journal
                .iter()
                .find(|t| t.id == id)
                .ok_or(Reason::MissingTicket)?;
            if t.machine != r.machine || t.project != r.project || t.origin != r.origin {
                return Err(Reason::IdConflict);
            }
            return Ok(Reply::Ticket(t.clone()));
        }
        let mut launch = None;
        let reply = self.commit(|s| {
            if let Some(t) = s.journal.iter_mut().find(|t| t.id == id) {
                if t.machine != r.machine
                    || t.project != r.project
                    || t.origin != r.origin
                    || (r.action != Action::Cancel
                        && (t.action != r.action || t.runtime_secs != r.runtime_secs))
                {
                    return Err(Reason::IdConflict);
                }
                if r.action == Action::Cancel && t.phase.active() {
                    change(t, Phase::Blocked(Reason::Cancelled));
                }
                return Ok(Reply::Ticket(t.clone()));
            }
            if r.action == Action::Cancel {
                return Err(Reason::InvalidInput);
            }
            let entry = s.entry(&r.machine)?;
            if !entry.machine.ready() {
                return Err(Reason::SetupRequired);
            }
            if entry.machine.key != r.expected_key
                || entry.machine.environment != r.expected_environment
            {
                return Err(Reason::IdentityMismatch);
            }
            if !s.mappings.iter().any(|m| r.matches(m)) {
                return Err(Reason::Unmapped);
            }
            if r.action == Action::Connected {
                s.entry_mut(&r.machine)?.connected = Some(now());
                return Ok(Reply::Recorded);
            }
            if entry.machine.key.provider == Kind::Boat && r.runtime_secs == 0 {
                return Err(Reason::RuntimeUnknown);
            }
            let limit = if entry.machine.key.provider == Kind::Boat {
                120
            } else {
                55
            };
            let mut t = Ticket {
                id,
                operation: Uuid::new_v4(),
                machine: r.machine.clone(),
                origin: r.origin,
                project: r.project,
                runtime_secs: r.runtime_secs,
                action: r.action,
                phase: Phase::Inspecting,
                shared: false,
                issued: false,
                started: now(),
                deadline: now() + limit,
                updated: now(),
                expires: None,
            };
            let peer = s
                .journal
                .iter()
                .find(|p| p.machine == t.machine && p.phase.active())
                .cloned();
            if let Some(p) = peer {
                if p.action != t.action {
                    return Err(Reason::Busy);
                }
                t.operation = p.operation;
                t.deadline = t.deadline.min(p.deadline);
                t.issued = p.issued;
                t.phase = p.phase;
                t.shared = true;
                for q in s.journal.iter_mut().filter(|q| q.operation == p.operation) {
                    q.shared = true;
                }
            } else {
                launch = Some((t.operation, entry.machine.clone(), limit));
            }
            s.journal.push_front(t.clone());
            Ok(Reply::Ticket(t))
        })?;
        if let Some((op, m, limit)) = launch {
            let this = self.clone();
            tokio::spawn(async move {
                let outcome = timeout(Duration::from_secs(limit), this.drive(op, &m))
                    .await
                    .unwrap_or(Err(Reason::Deadline));
                if let Err(reason) = outcome {
                    let _ = this.commit(|s| {
                        let uncertain = s.entry(&m.name)?.uncertain;
                        for t in s
                            .journal
                            .iter_mut()
                            .filter(|t| t.operation == op && t.phase.active())
                        {
                            change(
                                t,
                                Phase::Blocked(if uncertain && t.issued {
                                    Reason::UnknownOutcome
                                } else {
                                    reason
                                }),
                            );
                        }
                        Ok(())
                    });
                }
            });
        }
        Ok(reply)
    }
    async fn drive(&self, op: Uuid, m: &Machine) -> Result<(), Reason> {
        let mut approved = false;
        let mut sent = false;
        let mut started = false;
        let clock = Instant::now();
        let wall = now();
        loop {
            // Check wall and monotonic time independently across suspend and clock changes.
            if wall.abs_diff(now()) > clock.elapsed().as_secs() + 5 {
                return Err(Reason::Deadline);
            }
            let Some(peer) = self
                .snapshot()?
                .journal
                .into_iter()
                .find(|t| t.operation == op && t.phase.active())
            else {
                return Ok(());
            };
            if now() >= peer.deadline {
                return Err(Reason::Deadline);
            }
            if peer.phase == Phase::Approval {
                sleep(Duration::from_millis(250)).await;
                continue;
            }
            let obs = timeout(Duration::from_secs(10), self.provider.inspect(m))
                .await
                .map_err(|_| Reason::Deadline)??;
            enum Step {
                Done,
                Ask,
                Wake,
                Wait,
            }
            let step = self.commit(|s| {
                let paused = s.paused;
                let entry = s.entry_mut(&m.name)?;
                if entry.machine != *m || !m.ready() {
                    return Err(Reason::SetupRequired);
                }
                entry.observed = Some(obs);
                let uncertain = entry.uncertain;
                if obs.power == Power::Running {
                    entry.uncertain = false
                }
                let cooling = entry.cooldown > now();
                let mut next = Step::Done;
                for t in s
                    .journal
                    .iter_mut()
                    .filter(|t| t.operation == op && t.phase.active())
                {
                    t.expires = obs.expires;
                    let phase = if now() >= t.deadline
                        || wall.abs_diff(now()) > clock.elapsed().as_secs() + 5
                    {
                        Phase::Blocked(Reason::Deadline)
                    } else if obs.power == Power::Running {
                        budget(t, m, obs)
                            .map(|_| Phase::Running)
                            .unwrap_or_else(Phase::Blocked)
                    } else if obs.power == Power::Starting || sent || started {
                        next = Step::Wait;
                        Phase::Starting
                    } else if uncertain {
                        Phase::Blocked(Reason::UnknownOutcome)
                    } else if t.action == Action::Runtime {
                        Phase::Blocked(Reason::NotRunning)
                    } else if obs.power == Power::Cooldown || cooling {
                        Phase::Blocked(Reason::Cooldown)
                    } else if obs.power == Power::Unknown {
                        Phase::Blocked(Reason::InvalidMetadata)
                    } else if !matches!(
                        (m.key.provider, obs.power),
                        (Kind::Instabox, Power::AutoPaused)
                    ) && !(m.key.provider == Kind::Boat
                        && obs.power == Power::Snapshot
                        && m.allow_snapshot)
                    {
                        Phase::Blocked(Reason::Stopped)
                    } else if let Err(e) = budget(t, m, obs) {
                        Phase::Blocked(e)
                    } else if paused {
                        Phase::Blocked(Reason::Paused)
                    } else if !m.automatic && !approved {
                        next = Step::Ask;
                        Phase::Approval
                    } else {
                        next = Step::Wake;
                        t.issued = true;
                        Phase::Waking
                    };
                    change(t, phase)
                }
                if matches!(next, Step::Wake) {
                    let e = s.entry_mut(&m.name)?;
                    e.uncertain = true;
                    e.cooldown = now() + 60;
                }
                Ok(next)
            })?;
            match step {
                Step::Done => return Ok(()),
                Step::Ask => {
                    approved = true;
                }
                Step::Wake => {
                    sent = true;
                    self.provider.wake(m).await?;
                }
                Step::Wait => {
                    started = true;
                    sleep(Duration::from_secs(5)).await;
                }
            }
        }
    }
}
