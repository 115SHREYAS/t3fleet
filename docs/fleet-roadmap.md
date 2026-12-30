# T3 Fleet infrastructure roadmap

T3 Code chooses the agents, defines their tasks and dependencies, checks access, and accepts their results. T3 Fleet supplies the environments, prepares the requested source, accounts for usage and retires temporary resources safely.

The [Windows preview plan](implementation-plan.md) and [release evidence](milestones.md) still apply to the existing wake workflow. This roadmap starts with the existing Rust coordinator, SQLite registry, MCP bridge and two provider adapters. Its phases describe planned work. A successful wake proves power state only.

## Target workflow

> Create three temporary environments for this feature. Have one agent implement the backend, another implement the frontend, and a third independently test both. Release the environments when everything is complete.

1. T3 Code supplies a feature ID, a pinned base revision, three job IDs, environment requirements and a budget. Fleet checks capacity and maximum cost before reserving resources. It reports partial allocation explicitly.
2. Fleet prepares separate writable environments for the two implementers from the same base. T3 Code verifies each destination and delegates the two jobs. Each produces a durable, immutable change set outside the temporary machine.
3. T3 Code selects the exact integration revision containing both outputs. A conflict or missing output blocks testing. Fleet prepares the third environment from that revision. The independent tester verifies the revision before testing. The third machine can stay unstarted until its inputs are available.
4. T3 Code collects the results and confirms the work has ended. Fleet releases each lease, reconciles actual provider state and reports runtime, cost and any resources still requiring attention. Failure and cancellation use the same accounting and cleanup path.

The end-to-end test must demonstrate three distinct destinations, two parallel writers, one test of the combined result, recoverable outputs and an auditable disposition for every resource.

## Ownership and safety

- A wake ticket tracks one wait for power. A **lease** records one job's use of a specific resource beyond that wait. Multiple jobs can hold separate leases on an existing machine. A lease does not prove a T3 login, source readiness or permission to stop anything.
- Bind each lease to a stable job request ID, origin, project, provider, account, immutable resource ID and T3 destination. Never resolve a release by machine name. Persist intent before an external mutation. After a lost reply, reconcile by stable identity before trying again.
- Existing machines are user-managed. Only machines demonstrably created by Fleet for the authorized run can ever enter automatic cleanup. Expiry, a disconnected client or a missing heartbeat calls for reconciliation. None proves the job ended.
- Keep passive views local. Exclude credentials, task prompts and source contents from the registry and logs. Preserve the existing manual wake, paid-resume and runtime checks. Validate T3 permissions separately for every job.

## Phases and commit order

Each numbered item below is a proposed independently testable commit, in order. Include focused tests with the implementation. Keep the existing workflow usable between commits. Start with Phase 1. Later phases build on its durable identities and must pass their gates before enabling the next capability.

### Phase 1 — Durable leases on existing machines

1. `feat(core): model job leases on mapped environments` — Define validated acquisition, inspection and release for a stable job UUID, project scope, exact target and bounded duration. Use an explicit time in tests. Exact retries return the original lease without extending it. Reject conflicting reuse. An overdue lease remains outstanding until reconciled or explicitly released.
2. `feat(local): persist job leases across restarts` — Add a transactional SQLite ledger alongside the registry, independent of the 256 wake tickets. Keep released identities for replay protection. Validate new acquisitions against the configured mapping. Serialize competing claims and persist before acknowledging. Expose a Rust API only in this phase.

**Gate.** Two jobs on one machine survive a restart. Releasing either twice leaves the other outstanding. Replaying a released ID cannot reopen it. Test invalid identities, changed targets, storage failure, concurrent acquisition, overdue leases and upgrade from the existing registry. Acquire, inspect and release make zero provider calls. No scheduling, source changes or power actions.

### Phase 2 — Integrate the coordinator and T3 Code

1. `feat(coordinator): bind leases to verified job destinations` — Route operations through the coordinator. Check current policy and mapping on acquisition, protect in-use destinations from reassignment, and permit scoped release during a pause. Keep lease state out of passive machine listings.
2. `feat(mcp): expose lease operations for explicit jobs` — Add typed acquire, status and release operations and update the shared skill. Preserve existing tool contracts. T3 Code records the lease before dispatch and reconciles ambiguous submission by client request ID. Cancellation of a wake waiter and release of a job are separate actions.
3. `feat(desktop): show outstanding leases and recovery actions` — Show owner, project, target, age and reason for review. Explain the effect of release and require confirmation for manual reconciliation.

**Gate.** Two real bridge clients share one simulated wake, delegate independently and release separately. Cover an already-running machine, wrong owner, missing lease, failed dispatch, lost acknowledgement, restart and pause. Opening the UI makes zero provider requests.

### Phase 3 — Cost limits and usage accounting

1. `feat(core): reserve run budgets before allocation` — Add per-run ceilings for concurrent resources, duration and money. Use integer amounts with currency and explicit rate units. Reserve the worst-case spend atomically before paid actions. Block unknown pricing under a hard budget.
2. `feat(local): account for resource usage by run and project` — Record provider intervals, estimates and billing observations separately. Attribute shared runtime once, reconcile gaps, and expose outstanding reservations and estimated versus confirmed cost in Activity.

**Gate.** Parallel requests cannot overspend a shared budget. Replay, partial failure, shared runtime, rounding, restart and delayed invoices neither double charge nor silently erase liability. A budget violation blocks new work and requests review of active work.

### Phase 4 — Temporary environment provisioning

1. `feat(providers): add a simulated temporary environment lifecycle` — Introduce capability checks and a fake provider for create, inspect and retire. Store a durable operation ID, run ownership, provider identity and a cleanup obligation for every allocation. Separate temporary resources from onboarded machines.
2. `feat(fleet): allocate temporary environments with recovery` — Reserve capacity and budget, journal creation, reconcile interrupted operations and register the exact destination. On partial failure retain an inventory of everything created and unwind unused reservations. Provide an explicit, confirmed cleanup path for owned resources first.

**Gate.** Simulate failure after the second of three creates, a lost create reply, duplicate requests and coordinator restart. Account for every machine exactly once. Never adopt or retire a machine by matching its name. Keep live creation disabled until cleanup and provider validation pass.

### Phase 5 — Source synchronization and output recovery

1. `feat(source): prepare isolated workspaces from pinned inputs` — Accept an authorized immutable Git revision or explicitly supplied snapshot with a digest. Stage into fresh directories, verify repository, path and revision, and fail closed on dirty destinations, traversal or mismatched content. Never copy implicit local changes or secrets.
2. `feat(source): preserve outputs for independent verification` — Export each job's immutable output and provenance before release. Materialize the integration revision selected by T3 Code in a clean third workspace. Retain recovery information when export fails.

**Gate.** Use disposable local repositories to prove isolation, exact revision checks and recovery after interruption. A missing output, merge conflict or stale base blocks the tester. A failed export prevents automatic retirement.

### Phase 6 — Placement and workload scheduling

1. `feat(scheduler): place ready jobs within capacity and budget` — Accept jobs whose dependencies T3 Code has satisfied. Match provider capabilities, project policy, isolation and remaining lifetime. Reserve a slot and lease atomically. Queue excess demand with an observable reason and support cancellation.
2. `test(workflow): exercise the three-environment feature run` — Drive two writers and an independent tester through the bridge with simulated T3 dispatch and providers. Persist job-to-lease associations and reconcile after restart. T3 Code retains control of prompts, dependencies and task status.

**Gate.** No duplicate dispatch, oversubscription or shared writable checkout. The tester sees both changes. Cancellation, an unreachable destination and a lost dispatch reply leave a recoverable record for each job and reservation.

### Phase 7 — Safe retirement and live rollout

**Local evidence.** The [simulated Boat pilot and recovery guide](retirement.md) covers the three-environment run. The live portion of the gate remains open and requires separate authorization. Live creation, shutdown and deletion remain disabled.

1. `feat(fleet): reconcile idle temporary resources before shutdown` — Extend the advisory watchdog with explicit opt-in, fresh activity and task evidence, verified output retention and a cancellable grace period. Atomically block new placements during retirement and recheck ownership, pending work and leases immediately before acting.
2. `feat(providers): pilot one authorized temporary environment adapter` — Verify one provider's creation, identity, billing, stop and deletion semantics on a disposable account or resource. Keep destructive deletion separately authorized. Record intent, reconcile lost replies, confirm the final provider state and surface residual charges. Add the second adapter only after the same checks pass.

**Gate.** Stale telemetry, a new lease during grace, a human connection, uncertain ownership, an outstanding job or an unexported result prevents shutdown. Prove the complete workflow with fakes first. Run a separately authorized, cost-capped live pilot and record provider-specific evidence before enabling automation.

## Delivery discipline

- Use one branch per phase, based on the last accepted phase. Stage only that phase's paths or hunks. Keep refactors and generated artifacts out of feature commits. Record the commit IDs, checks and remaining caveats in the handoff.
- Run focused tests before each commit. At the phase boundary run `cargo fmt --all -- --check`, `cargo test --locked --workspace`, `cargo build --locked --workspace`, `python3 tests/bridge.py target/debug` and `node --test tests/workflow.test.mjs`. For UI changes run `npm ci`, `npm test` and `npm run build` in `apps/desktop`. Verify Windows packaging and lifecycle changes on Windows.
- Run sol-loop on the scoped phase diff after checks. Address confirmed findings with small fixes and regression tests. Record open issues and verification gaps separately from approval. Keep pushes and live provider operations separate from local commits.
- Roll back by disabling new admissions, preserving the ledger and reconciling outstanding work before downgrading. Test registry compatibility on a copy. Never erase outstanding leases, unpaid usage or cleanup obligations during rollback.
