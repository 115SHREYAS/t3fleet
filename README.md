<img src="apps/desktop/icons/icon.png" width="60" height="60" alt="">

# T3 Fleet

T3 Fleet is a Windows tray companion for managing ephemeral sandboxes in T3 Code. Map projects to InstaBox and Boat machines and wake them on demand. The Windows app shares one coordinator across projects. The initiating T3 agent owns access checks, source verification, delegation and results.

**Developer preview.** The two default machines start disabled with no resource IDs. Opening the window, checking the tray or calling `sandbox_list` reads local data. Enabling a machine and testing the provider use the signed-in CLI. A live T3 connection can itself wake a sandbox. See the [milestone checklist](docs/milestones.md) for actual build evidence and outstanding checks.

## Windows setup

1. Install for the current Windows user or keep `t3fleet.exe`, `t3fleet-mcp.exe` and the supplied `WebView2Loader.dll` together. WebView2 is required. Smart App Control blocked the unsigned preview on the Windows test host. See the [release checks](docs/milestones.md) before installing.
2. Open Machines and enter your own resource ID in setup. InstaBox uses Ubuntu and an absolute `/home/<user>/.local/bin/instabox` path. Boat uses `%USERPROFILE%\.ascii\bin\boat.exe`. The provider connection check resolves the account and resource identifiers. Do not put tokens or secrets in fields.
3. Separately verify the remote T3 service, environment ID, link, login and address after resume. Confirm only the checks you have performed. An enabled machine requests approval by default. Automatic mode grants wake access to all local callers able to reach the bridge. Boat snapshot resume is a separate paid-use choice.
4. Map the origin environment ID, local project ID, remote project ID and exact absolute remote path. Choose Git checkout or source copy. Changing the resource, account or destination invalidates existing mappings. The wake workflow does not copy files or alter repositories.
5. When authorized, register the absolute installed path of `t3fleet-mcp.exe` as a stdio server named `t3fleet` at T3 environment scope using `t3_mcp_server_update`. Use no arguments or credentials. Install [the shared skill](skills/t3fleet/SKILL.md) and its agents directory under the originating runtime's user skills directory. Verify tool and skill visibility in two unrelated projects. Avoid overlapping wake owners with an existing preflight.

Closing the window hides it. Quit from the tray to exit the coordinator. Neither action stops a VM. A later MCP call can launch the coordinator in the background. Registry and redacted logs live under the Windows user's local app data directory for `dev.t3fleet.desktop`. The journal retains 256 tickets. Preserve it during recovery. A missed acknowledgement remains uncertain until a fresh provider observation confirms running. Reconcile T3 task IDs with the initiating agent before repeating work.

## Moving from T3 Wake

Quit the earlier app from its tray menu before launching T3 Fleet. Closing its window leaves it running. Disable the earlier sign-in entry if you used it. Install T3 Fleet separately, then re-enable launch at sign-in in Fleet if desired.

On first launch, Fleet copies the previous registry into `dev.t3fleet.desktop/fleet.sqlite` under local app data. The copy includes machine settings, automatic wake permissions, mappings and outstanding requests. The earlier database stays in place. Changes made in either version after migration do not sync. Review the imported settings before connecting agents. Keep the old files until you have verified the new setup.

Replace the previous MCP registration and skill with `t3fleet` as described above. For a headless host, stop the old coordinator, reuse its private state directory and set `T3FLEET_SOCKET_DIR` for Linux clients. Fleet reserves the earlier endpoint to prevent simultaneous coordination. Update the bridge, coordinator and skill together. Every `sandbox_prepare` call requires `expected_key` and `expected_environment` from the original `sandbox_list` machine. Use `action: "poll"` to observe a ticket. A missing ticket requires manual reconciliation.

## Job leases

After verifying T3 access for each job, record its exact target with `sandbox_lease_acquire` before delegation. Use the same UUID for the job and T3 client request, separate from any wake waiter. Check `sandbox_lease_status` and call `sandbox_lease_release` with that UUID, original origin and local project after confirming the task ended or never started. These IDs select a record within the local account. T3 remains responsible for authorization and task state.

An outstanding lease protects the machine identity and project mapping from reassignment. A review deadline never stops a machine or releases a job. Pausing wakes still allows recording work on an available machine. Preserve the registry and reconcile uncertain submissions in T3 by client request ID before releasing or retrying. For manual recovery, open Activity, select Review lease and confirm the job ended or never started. Release affects only that job’s lease.

## Temporary run budgets

The local Rust API supports simulated runs. Existing wakes and job leases do not open runs or incur ledger charges. Activity reads the ledger locally. Live creation and deletion remain disabled.

Use one stable reservation UUID per temporary resource, shared across jobs. Times are Unix seconds. Given an immutable run budget, a priced request and a simulated provider identity, the [executable example](crates/local/tests/budget.rs) follows this sequence.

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

- The run clock starts at open. Reserve holds a slot and the full quoted lifetime, rounded up to started units. Issue checks the remaining run time again. Only a fresh, committed Issue permits an attempt. Cancel applies before issue. ConfirmUnused requires proof the attempt is over and created no liability. A timeout alone keeps the hold. If the provider confirms that an attempt ended without creating a resource but charges may apply, record `NoResource(Report::End { at })` and subsequent `NoResource(Report::Bill { … })` events against the same reservation.
- Bind claims the exact provider, account and immutable resource ID for one allocation. Use `check_placement` for additional jobs within its lifetime. This is a read-only check. The simulated scheduler repeats it in the transaction that assigns work.
- Observe records half-open billable or nonbillable provider intervals. Fleet rounds the union of billable seconds once per resource, at a fixed integer price in millionths of the named currency per started unit. Missing observations stay unknown. Supply a known upper-bound rate covering all charges or leave pricing unknown to block admission.
- End frees capacity on confirmed termination. Bills are revisioned, nondecreasing cumulative totals for that resource in the same currency. Partial bills count toward the hold. A final total after End replaces the hold, even if runtime observations are incomplete. Estimates are independent. Unexpected partial prices and exceeded limits block admissions and call for review. No expiry stops a resource.

## Simulated temporary environments

Opt in with `t3fleet_local::temporary::SimulatedFleet` and an open run. The fake provider stores independent receipts in the same local database. No CLI, cloud account or T3 link is contacted. The [lifecycle tests](crates/local/tests/temporary.rs) exercise allocation, restart and cleanup.

```rust
let fleet = SimulatedFleet::new(&db, request.provider, &request.account)?;
let batch = fleet.allocate(&owner, &operation_ids, request.clone(), now)?;
let inventory = fleet.inventory(&owner, now)?;
```

- Supply one stable UUID per resource. Fleet reserves the whole batch before the first create. Check each allocation’s status even on retry. `batch.stopped` describes an interruption to this call. Replaying a request reads the current outcomes without creating again. Keep new UUIDs separate from retries.
- After an interruption or storage error, reopen the same registry and inspect the run inventory. Call `fleet.reconcile(&owner, id, now)` for interrupted operations. This abandons unissued holds, checks issued attempts against the simulator and records observed runtime. Uncertain creations and retirements retain their cleanup obligations. Use the lifecycle API for these reservations, which are protected from direct ledger edits.
- Only `Active` entries are placement candidates. `fleet.destination(&owner, id, duration_secs, now)` checks the remaining budget and returns the exact simulated key and environment. These stay separate from onboarded machines. The scheduler rechecks the exact receipt inside its assignment transaction.
- Follow the [retirement and recovery guide](docs/retirement.md). Manual cleanup requires fresh activity and task evidence and stops only. A stopped allocation still holds capacity and incurs simulated charges. Deletion requires a new observation and separate confirmation. Reconcile a lost reply before retrying.

## Local source simulation

The [source tests](crates/local/tests/source.rs) use disposable Git repositories and simulated allocations. Source operations are a Rust API for a trusted host. The bridge accepts no source paths, file contents or Git commands. Keep the registry and artifact store private and outside the workspaces. Use quiescent directories under the host's control. Separate checkouts isolate edits. They do not sandbox untrusted processes.

1. Authorize the project, repository and exact inputs in T3. Pass the run owner, an absolute repository or linked worktree path (optional for snapshots), and two disjoint private directories to `t3fleet_local::source::SourceHost::new`. Screen authorized commits, messages and snapshots for secrets. Fleet rejects links, submodules, unsafe paths and common credential filenames. It never clones history, local settings or edits.
2. Call `host.prepare(&job, Input::Git(&revision), now)` with a full lowercase commit ID, a fresh job UUID, the exact simulated target and a bounded duration. Alternatively supply `Input::Snapshot` with explicit relative filenames, bytes and a separately pinned SHA-256 from `snapshot_digest`. The returned checkout represents the simulated destination's `/workspace`. Preparation records its lease. Use `host.verify(&job)` to check the original clean checkout after a lost reply. Verify T3 access separately before each dispatch.
3. After work stops, commit the intended changes in a linear history from the prepared base. Export the exact clean HEAD with `host.export(&job, &head)`. Ignored build products stay outside the pack. A no-change job can export its base. Preserve each standalone Git pack and the registry together. Only release the lease after verified export. A missing or damaged pack also blocks confirmed simulator cleanup.
4. After interruption, reopen the same registry and storage roots. The original source repository is optional for recovery. Inspect `host.recovery(&job)` for the workspace, base, artifact path and optional receipt. Without a receipt, preserve the original checkout and retry export after correcting the failure. With a pending receipt, retry the same revision. Fleet checks the pack against the recorded digest and imports it independently before marking it verified. It never replaces an existing pack.
5. Import the verified packs from `host.read_output(&job)` into a disposable integration repository. T3 selects a two-parent merge commit in the authorized repository, or the exact writer head if the other head is the base or identical. Use `Input::Integration { base, writers: [&left, &right], revision }` on a distinct third allocation. Fleet checks both retained outputs and independently recomputes the merge tree before publishing the tester's checkout. Squash merges, conflicts and manual resolutions require new inputs.

## Local scheduling and three-environment run

Run the [end-to-end fixture](apps/mcp/tests/feature.rs) on Linux with stable Rust, Git and Python 3. It uses disposable directories, a private coordinator, real MCP processes and a simulated T3 client. It needs no provider CLI or credentials.

```sh
cargo test --locked -p t3fleet-mcp --test feature
```

The two writers start from the same commit and work concurrently. The fixture loses one submission reply, restarts the clients and coordinator, and reconciles by the original job UUID. It removes the writer checkouts, imports both retained packs and selects a merge commit. The independent tester gets a fresh third destination and runs the frontend against the backend. The test also cancels a queued job, handles an unreachable link, exercises cancellable simulated shutdown, confirms each deletion separately and checks residual charges, final bills and remaining holds.

### Host and T3 responsibilities

- Scheduling is disabled by default. A trusted Rust host opts in with `db.with_simulated_scheduler(SimulationPolicy { owner, provider, account, source })` before opening the coordinator, including on restart. The policy authorizes one run, origin, project, provider account and input type. Open the budget and allocate through `SimulatedFleet` as above. Only active, already budgeted simulated allocations qualify. The stock tray and headless host do not opt in.
- Launch `t3fleet-mcp --simulate-scheduling` with that host's private socket directory in `T3FLEET_SOCKET_DIR` to expose `sandbox_schedule`. This flag alone grants no placement permission. The trusted host keeps allocation, source paths, exports and confirmed cleanup outside MCP. T3 owns prompts, dependency choices, access and login checks, client request IDs and task status.
- Send only ready jobs. Use the same `owner` and `job_id` for every action. For example, replace these sample IDs and pin with the authorized values.

```json
{
  "owner": {"run_id":"10000000-0000-4000-8000-000000000001","origin":"local","project":"feature"},
  "job_id":"20000000-0000-4000-8000-000000000001",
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

## Build

On an Ubuntu 24.04 Boat host, run `bash scripts/boat.sh setup` once and then `bash scripts/boat.sh build`. See [Boat build setup](docs/boat-build.md) for the project-local toolchain, runtime checks and output locations.

Use stable Rust with the Windows MSVC toolchain, Visual C++ build tools and Windows SDK, Node 24, npm and WebView2. From the repository root run `./scripts/package.ps1` in PowerShell. It builds the bridge first, stages the shared skill and optional modules, builds the desktop UI and packages the per-user NSIS installer. Local release files go under `artifacts/`. The [CI workflow](.github/workflows/build.yml) includes separate Windows and portable checks. The [implementation plan](docs/implementation-plan.md) describes the intended verification sequence.

## Verification

From the repository root on Linux, run the portable suites with a stable Rust toolchain, Python 3 and Node 24.

```sh
cargo test --locked --workspace
cargo build --locked --workspace
python3 tests/bridge.py target/debug
node --test tests/workflow.test.mjs
cd apps/desktop
npm ci
npm test
npm run build
```

The bridge test uses two real MCP processes, an isolated home directory, simulated T3 delegation and a simulated provider. It requires no cloud credentials.

## Optional integrations

[Dispatch module](optional/dispatch.mjs) provides opt-in callbacks for a trusted host. The installed T3 tool surface has no confirmed pre-dispatch hook. No transparent interception or proxy is installed.

- Supply a stable lowercase UUID as `clientRequestId`, a review interval in `duration_secs` (defaults to `runtime_secs`) and a per-job `canDelegate` check. Bind `leaseAcquire`, `leaseStatus` and `leaseRelease` to structured MCP replies.
- Implement `claim(id,binding)` as an atomic durable insert or read of the original `{binding,phase}`. Start in `preflight`, which can be retried after interruption. Only `beginSubmission(id)` can atomically move it to `submitting`. Return true only to the winner. Only that caller may use `resetSubmission(id)` to return to preflight if a final policy, lease, cancellation or runtime check fails before calling T3.
- Reconcile uncertain submissions by the original ID. Only return `{submitted:false}` for definitive refusal, never for a pending or unknown outcome. Persist `record(id,taskId)` idempotently, with a null task ID marking the claim `refused` for repeatable release. Call `releaseJob` on confirmed completion or abandonment before submission. The [test host](tests/claims.mjs) simulates this contract in memory.

- [Watchdog module](optional/watchdog.mjs) evaluates timestamped activity and timer observations, then requests review after an uninterrupted grace period. It has no power command or remote deployment.
- `t3fleet --headless <private-absolute-directory>` starts a separate local coordinator for a dedicated authorized host. It requires its own sessions, T3 links and registry. On Windows it shares the per-user pipe namespace with the tray, so use one mode at a time. Linux uses a private mode-0700 directory and `T3FLEET_SOCKET_DIR` for its local bridge. No network listener is exposed. A first-run `bootstrap.json` may contain `machines` and `mappings` matching the Rust model. Only completed, explicitly automatic machines are accepted. Do not run two independent coordinators for the same physical machine.
