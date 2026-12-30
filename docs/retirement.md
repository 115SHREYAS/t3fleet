# Temporary environment retirement

**Local simulation only.** The trusted Rust host drives a SQLite provider with synthetic IDs, telemetry, T3 task receipts, power state, timestamps and invoices. The Boat pilot exercises a proposed contract. It establishes no facts about Boat pricing, timers, API behavior or permissions. Fleet installs no stop service. Live temporary creation, shutdown and deletion remain disabled. The tray, headless host and MCP bridge have no retirement operation. Existing mapped machines are never eligible.

## Reproduce the workflow

On Linux with stable Rust, Git, Python 3 and Node 24, run from the repository root with a local Cargo target directory.

```sh
cargo test --locked -p t3fleet-mcp --test feature
cargo test --locked -p t3fleet-local --test temporary --test scheduler --test source
node --test tests/workflow.test.mjs
```

The [three-environment test](../apps/mcp/tests/feature.rs) uses real local MCP processes, private sockets, an isolated registry and disposable Git repositories. The [host setup](../README.md#local-scheduling-and-three-environment-run) and [source instructions](../README.md#local-source-simulation) describe the APIs. All timestamps below use seconds.

1. Open a run for one origin and project, capped at three allocations, 600 seconds and 150 USD millionths. Reserve two 300-second writer allocations at 10 millionths per started minute. Fleet journals each operation UUID and exact simulated destination before creation.
2. Place two fresh jobs, verify each pin, checkout and simulated login, then submit once per job UUID. The writers run concurrently. Recover the lost frontend reply after coordinator restart using the original T3 request ID. Cancel the queued job. Export, independently import and release each finished writer. The fixture removes both writer checkouts. An unreachable link receives no dispatch and retains a verified unchanged pack before release.
3. Import the packs, select a merge of both outputs, allocate the third destination and verify its combined revision. The independent Python check calls the backend through the frontend. Export the tester's output and release the lease. A released, submitted job without matching T3 end evidence still blocks cleanup.
4. Use the simulated clock to collect quiet samples 60, 75 and 90 seconds after work ends. The final sample permits a stop. All three stopped resources retain their slots and billing obligations. Keep them for another minute, reconcile, then separately confirm deletion for each exact target. The test verifies an additional 10 millionths per resource, three settled reservations, zero outstanding balance and independently readable packs for every prepared job.

## Host contract and safe defaults

Use the original `Target` from `SimulatedFleet::allocate`. Fleet compares run, origin, project, operation UUID, provider, account, immutable resource ID and T3 environment with the journal and simulator receipt. Never substitute a machine name. Keep the database, private workspaces and output store under the trusted host's control.

- Supply `Evidence` only from verified activity and task observations for that target. Use independent `activity_at` and `tasks_at` timestamps, the latest activity including lease release, connection and running/pending counts, and the exact set of quiesced workspace job UUIDs in `finished_jobs`. Confirm each job through T3, including definitive non-dispatch. Release, expiry, lost contact and submission acceptance alone cannot establish completion.
- Both samples must cover the latest known activity, be at most 15 seconds old, no later than the host clock and newer than the previous decision. A human connection, outstanding lease, queued work in the run, unresolved submission, missing or changed output pack, or changed remaining checkout blocks action. Fleet checks again under the write lock immediately before the simulated mutation.
- For automatic stop in the **Boat simulation only**, call `fleet.observe(&target, &sample, true, now)` with a verified provider expiry more than 30 seconds ahead. Allow at least 60 seconds of idle time and a further 30 seconds of grace. Continue sampling both sources at intervals of at most 15 seconds. Changed activity or timer and sampling gaps restart grace. A new lease breaks continuity even if released between samples. Only `Watch::Ready` permits `fleet.stop_if_idle(&target, now)`. No background task runs this call.
- Call `fleet.cancel_watch(&target, now)` to revoke a pending decision. A rejected observation also clears the watch. If cancellation or storage fails, halt submissions and reconcile before continuing. Cancellation cannot undo an already committed action.
- For a manual stop, obtain a fresh quiet sample with `fleet.observe(&target, &sample, false, now)` and separately confirm `fleet.cleanup(&target, true, now)`. This skips the automatic idle timer and grace, while retaining identity, activity, task, lease and output checks. Manual and automatic observations cannot substitute for each other.
- **Stop leaves data and charges behind.** After a reconciled stop, take a new manual sample later than reconciliation. Only separate authorization for this target permits `fleet.delete(&target, true, now)`. The fake provider records a deletion timestamp and retains its audit receipt. It never removes host files. No automatic path calls delete.

The optional [JavaScript watchdog](../optional/watchdog.mjs) only recommends review. Its caller supplies `enabled: true`, the previous result, exact identity fields, affirmative ownership and output checks, timestamps and zero activity counts as in the [fixture](../tests/workflow.test.mjs). Its defaults are 900 seconds idle and 120 seconds grace. It cannot grant a Rust mutation or verify an artifact itself.

## Recovery and accounting

Stop new admissions first. Preserve the registry including committed WAL data, the working directories and the external artifact store. Reopen the same registry. Use `fleet.inventory(&owner, now)` and `db.inspect_run(&owner)?.activity(now)` to inspect every operation, lease association and cost. Recover uncertain T3 submissions by job UUID before export or release. A failed export requires the original checkout or the previously pinned pack. Preserve late changes separately before restoring an exported revision.

| Inventory | Recovery |
| --- | --- |
| Reserved or Creating | Call `fleet.reconcile(&owner, operation, now)`. It cancels an unissued hold or checks the exact create receipt. Never repeat a create on timeout. |
| Active | Reconcile usage. Complete or cancel queued work and recover each job. Collect new evidence before shutdown. |
| Retiring or Deleting | Placement is fenced. Reconcile before any retry. A matching provider receipt confirms the action. Authoritative evidence of no mutation disarms the interrupted caller and returns to Active or Stopped. An identity mismatch or unknown result requires investigation. |
| Stopped | Refresh usage with reconcile. Verify the retained outputs and seek separate deletion permission. Never treat a stopped machine as free capacity. |
| Retired or Unused | Confirm the final ledger state and outstanding balance. Preserve identities for replay protection. Reconciliation never submits another mutation. |

The fake quote covers the allocation through confirmed deletion, including retained storage at the same rate. Activity counts billable seconds. Subtract the issue time from `Allocation.stopped_at` for powered runtime. `residual_micros` estimates incremental rounded units since stop. The provider bills cumulative totals, so do not add residuals to Activity again. Stop produces a partial bill. Only confirmed deletion ends the interval and a final bill settles it. An overrun can block new work. Before downgrade, reconcile obligations and test a registry copy. Older hosts cannot enforce these safeguards.

## Checklist for a separately authorized future live pilot

- [ ] Obtain explicit written scope for one disposable account and one resource, permitted actions, a time limit, a hard all-in cost cap and a named recovery owner. Keep deletion permission separate. Verify Windows lifecycle and packaging on Windows.
- [ ] Establish provider-specific guarantees for idempotent creation, immutable identity, ownership proof, account selection, permissions, stop versus suspension, timers, retained volumes, address charges and delayed invoices. Reject unknown pricing or unverifiable ownership.
- [ ] Record redacted before/after state and timestamps for create, exact lookup, lost replies and reconciliation across restart. Prove a safe fence against concurrent provider requests. The simulator's shared SQLite write lock cannot establish this for a remote API.
- [ ] Verify independent current T3 activity, connections, cancellation, lease races and restoration from external outputs. Confirm stop, inspect residual resources and reconcile charges against the approved ceiling.
- [ ] Obtain deletion approval for the exact resource, confirm final provider state independently, reconcile the final invoice and document outstanding liability and rollback. Review evidence before enabling any automation. Repeat the full validation before adding another provider.
