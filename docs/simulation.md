# Local simulation

The simulator uses a private SQLite registry, disposable Git workspaces and real MCP processes. It simulates providers, T3 clients and billing. No cloud account, provider CLI or T3 link is required.

## Run the example

From the repository root on Linux with stable Rust, Git and Python 3, run the [three-environment test](../apps/mcp/tests/feature.rs).

```sh
cargo test --locked -p t3fleet-mcp --test feature
```

![Two writers start at the same commit and a third machine tests the merged revision](../assets/feature-run.svg)

1. The frontend and backend writers start from the same commit and work concurrently. The test drops one submission reply, restarts the clients and coordinator, then recovers the original job by UUID.
2. The test removes both working directories and imports the saved Git packs. A third environment checks that the frontend calls the backend and returns `[ready]`.
3. The test also cancels a queued job, handles an unreachable link and exercises a cancellable shutdown. It confirms each deletion separately and checks residual charges, final bills and remaining holds.

See [retirement and recovery](retirement.md) for the simulated clock, sample budget and decisions at each step.

## Host API

A trusted Rust host controls the run. The stock desktop and headless coordinators leave scheduling disabled.

| Stage | What the host controls |
| --- | --- |
| [Budget](#reserve-a-budget) | Maximum resource count, duration and spend |
| [Allocation](#allocate-temporary-environments) | Resource identity, receipts and recovery after an interrupted create |
| [Source](#prepare-and-verify-source) | Git commits, snapshots, exported changes and integration checks |
| [Scheduling](#schedule-and-dispatch-jobs) | Job placement, queueing, cancellation and submission records |
| [Retirement](retirement.md) | Idle checks, stop, deletion approval and final charges |

### Reserve a budget

Existing machine wakes and job leases do not open runs or incur ledger charges. **Activity → Run budgets** shows occupied slots, deadlines, reserved amounts, runtime estimates and confirmed charges. Expand a reservation to see gaps in observation or unknown costs.

Use one stable reservation UUID per temporary resource, shared across jobs. Times are Unix seconds. Given an immutable run budget, a priced request and a simulated provider identity, the [budget tests](../crates/local/tests/budget.rs) exercise the following sequence.

```rust
let owner = budget.owner.clone();
let _ = db.open_run(budget, now)?;
let _ = db.record_run(&owner, id, Reserve(request), now)?;
if db.record_run(&owner, id, Issue, now)? == Change::Applied {
    // Simulate one create. On a lost reply reconcile by id before binding.
    let _ = db.record_run(&owner, id, Bind(key), now)?;
}
let run = db.inspect_run(&owner)?;
let activity = run.activity(now);
```

| Operation | Effect |
| --- | --- |
| `open_run` | Start the run clock. |
| `Reserve` | Hold a slot and the full quoted lifetime, rounded up to started billing units. Unknown pricing blocks admission. |
| `Issue` | Recheck the remaining time. Only a newly committed issue permits a create attempt. |
| `Bind` | Claim the exact provider, account and immutable resource ID. The scheduler repeats the read-only `check_placement` inside its assignment transaction. |
| `Observe` | Record half-open billable or nonbillable intervals. Gaps stay unknown. |
| `End` | Free capacity on confirmed termination. Expiry alone never stops a resource. |

**Failed attempts.** Use `Cancel` before issue. After issue, a timeout keeps the hold. Use `ConfirmUnused` only with proof that the attempt ended without liability. If no resource was created but charges may apply, record `NoResource(Report::End { at })` and subsequent `NoResource(Report::Bill { … })` events under the same reservation.

**Usage and bills.** Quote an upper bound in millionths of the named currency per started unit. Fleet combines overlapping billable intervals and rounds once per resource. Bills are revisioned, nondecreasing cumulative totals in the same currency. Partial bills count toward the hold. A final bill after `End` replaces it, even with missing runtime observations. Estimates stay separate. Unexpected partial charges or exceeded limits block new work pending review.

### Allocate temporary environments

Opt in with `t3fleet_local::temporary::SimulatedFleet` and an open run. The fake provider stores independent receipts in the same local database. No CLI, cloud account or T3 link is contacted. The [lifecycle tests](../crates/local/tests/temporary.rs) exercise allocation, restart and cleanup.

```rust
let fleet = SimulatedFleet::new(&db, request.provider, &request.account)?;
let batch = fleet.allocate(&owner, &operation_ids, request.clone(), now)?;
let inventory = fleet.inventory(&owner, now)?;
```

1. **Reserve the batch.** Supply one stable UUID per resource. Fleet reserves the whole batch before the first create. Replaying a request reads existing outcomes. Keep new UUIDs separate from retries. Check each allocation's status because `batch.stopped` describes only the current call.
2. **Reconcile interruptions.** Reopen the same registry, inspect the inventory and call `fleet.reconcile(&owner, id, now)` for interrupted operations. This drops unissued holds, checks issued attempts and records observed runtime. Uncertain creations and retirements still need cleanup. Use the lifecycle API for these protected reservations.
3. **Check the destination.** Only `Active` entries qualify. `fleet.destination(&owner, id, duration_secs, now)` checks the remaining budget and returns the simulated key and environment. The scheduler rechecks the receipt when assigning a job. Mapped machines stay separate.
4. **[Retire the resource](retirement.md).** Manual cleanup requires fresh activity and task evidence and can only stop a machine. A stopped allocation still holds capacity and incurs simulated charges. Deletion requires a new observation and separate confirmation. Reconcile a lost reply before retrying.

### Prepare and verify source

The [source tests](../crates/local/tests/source.rs) use disposable Git repositories and simulated allocations. Source operations are a Rust API for a trusted host. The bridge accepts no source paths, file contents or Git commands. Keep the registry and artifact store private and outside the workspaces. Use quiescent directories under the host's control. Separate checkouts isolate edits. They do not sandbox untrusted processes.

1. Authorize the project, repository and exact inputs in T3. Pass the run owner, an absolute repository or linked worktree path (optional for snapshots), and two disjoint private directories to `t3fleet_local::source::SourceHost::new`. Screen authorized commits, messages and snapshots for secrets. Fleet rejects links, submodules, unsafe paths and common credential filenames. It never clones history, local settings or edits.
2. Call `host.prepare(&job, Input::Git(&revision), now)` with a full lowercase commit ID, a fresh job UUID, the exact simulated target and a bounded duration. Alternatively supply `Input::Snapshot` with explicit relative filenames, bytes and a separately pinned SHA-256 from `snapshot_digest`. The returned checkout represents the simulated destination's `/workspace`. Preparation records its lease. Use `host.verify(&job)` to check the original clean checkout after a lost reply. Verify T3 access separately before each dispatch.
3. After work stops, commit the intended changes in a linear history from the prepared base. Export the exact clean HEAD with `host.export(&job, &head)`. Ignored build products stay outside the pack. A no-change job can export its base. Preserve each standalone Git pack and the registry together. Only release the lease after verified export. A missing or damaged pack also blocks confirmed simulator cleanup.
4. After interruption, reopen the same registry and storage roots. The original source repository is optional for recovery. Inspect `host.recovery(&job)` for the workspace, base, artifact path and optional receipt. Without a receipt, preserve the original checkout and retry export after correcting the failure. With a pending receipt, retry the same revision. Fleet checks the pack against the recorded digest and imports it independently before marking it verified. It never replaces an existing pack.
5. Import the verified packs from `host.read_output(&job)` into a disposable integration repository. T3 selects a two-parent merge commit in the authorized repository, or the exact writer head if the other head is the base or identical. Use `Input::Integration { base, writers: [&left, &right], revision }` on a distinct third allocation. Fleet checks both retained outputs and independently recomputes the merge tree before publishing the tester's checkout. Squash merges, conflicts and manual resolutions require new inputs.

On Windows, Fleet normalizes Git paths before comparing the working directory and files. If two writers export identical packs, Fleet checks both receipts and imports the shared pack only once. The [source tests](../crates/local/tests/source.rs) cover unchanged writers and fast-forward integration.

### Schedule and dispatch jobs

- Opt in with `db.with_simulated_scheduler(SimulationPolicy { owner, provider, account, source })` before opening the coordinator, including on restart. The policy authorizes one run, origin, project, provider account and input type. Open the budget and allocate through `SimulatedFleet` as above. Only active, already budgeted simulated allocations qualify.
- Launch `t3fleet-mcp --simulate-scheduling` with that host's private socket directory in `T3FLEET_SOCKET_DIR` to expose `sandbox_schedule`. This flag alone grants no placement permission. The trusted host keeps allocation, source paths, exports and confirmed cleanup outside MCP. T3 owns prompts, dependency choices, access and login checks, client request IDs and task status.
- Send only ready jobs. Use the same `owner` and `job_id` for every action. In this template, replace the run and job placeholders with distinct UUIDs. Supply the authorized origin, project, provider account and full commit ID.

```json
{
  "owner": {"run_id":"<run-uuid>","origin":"local","project":"feature"},
  "job_id":"<job-uuid>",
  "action":{"kind":"place","requirements":{
    "provider":"boat","account":"test","duration_secs":120,"isolation":"fresh",
    "pin":{"git":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}
  }}
}
```

1. Retry `place` unchanged to reconsider a queued request. `status` only reads the persisted decision. Both isolation modes require an exclusive slot and a private checkout. `fresh` also excludes previously assigned resources. Use it for the independent tester. A copy policy takes a `snapshot` pin with the 32 digest bytes instead of `git`.
2. A placed reply includes the reservation operation UUID and exact lease. Prepare the corresponding `Job` with the same pin and duration through `SourceHost`. Use `Input::Integration` for the T3-selected combined revision. Verify the clean checkout, exact destination, project, login and delegation permissions separately for each job.
3. Change only `action` to `{"kind":"begin_submission"}`. Dispatch once, only on `dispatch_permit: true`, using the job UUID as T3's `clientRequestId`. A timeout or `submitting` record requires T3 reconciliation by that ID. Record `submitted` for confirmed acceptance or `refused` for definitive refusal. Without evidence, retain the lease and reservation for review. Fleet never reissues the permit.
4. Use `cancel` before submission or `unreachable` for a failed link check. Neither cancels a T3 task. A queued cancellation has no lease. For every placed job, after T3 confirms the task ended or never started, export any prepared workspace (including an unchanged base), call `sandbox_lease_release`, then reconcile and explicitly clean up the exact target. Preserve the registry and artifacts until all work and charges are reconciled.
