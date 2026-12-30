# T3 Fleet

**Implementation plan · Windows desktop companion for T3 Code · v0.1**

Ask a T3 agent to run work on a named sandbox. T3 Fleet brings the machine online only when the task needs it. T3 checks the destination, starts the agent, and returns the result. One Windows installation covers all mapped projects.

## What it feels like

> Run the integration tests for this commit on build-box. Have a second agent review the migrations there.

The tray entry changes from **Auto-paused** to **Waking · 2 requests**. Both callers check their destinations through T3. The jobs have separate task IDs. Cancelling the review while waiting keeps the test request in place.

> Review the sample application on Boat.

Before onboarding, the answer is **Setup required**. Explain the missing steps and leave the sandbox alone. After onboarding the same request can target the existing folder. Reviewing a specific commit requires a verified checkout or an explicitly verified snapshot.

## Decisions

- Product **T3 Fleet**, repository slug `t3fleet`. A personal application independent of provider names.
- Run on the Windows host as the Windows user owning both CLI sessions. One per-user tray process, optional launch at sign-in, no admin requirement. Close hides the window. Quit exits without stopping a VM.
- Develop and test Windows packaging here in this T3 project on the Windows host.
- The initiating T3 agent on the Windows host owns permissions, native calls and task IDs. The companion handles power and policy. Don't assume transitive links or access to the initiator's tools from a sandbox. See [T3 remote access](https://t3.codes/docs/remote-access).
- Ship the explicit agent workflow, both adapters, tray and installer first. Keep interception, automatic stopping, synchronization, creation and unattended scheduling outside the default workflow.

## Architecture

```text
Windows · signed-in user
  T3 Code agent + shared ensure_ready workflow
    ├─ Native T3 tools ─→ Linked T3 server ─→ Remote agent
    │  check link, verify project, delegate and get result
    └─ MCP over stdio ─→ t3fleet-mcp.exe
                             │ user-only Windows named pipe
                         t3fleet.exe · tray + Rust coordinator
                             ├─ registry, policy, deadlines, shared wakes
                             ├─ Ubuntu WSL CLI ─→ InstaBox
                             └─ Windows CLI ─→ Boat
```

Run a small bridge per session and start a single coordinator on demand. Wait for the existing instance. Fail locally on authentication or launch errors. Bridges never run providers.

Rust keeps cancellation, operations, timeouts, subprocesses and OS integration in one typed model testable without a GUI or a T3 server. Maintain the small web UI and Windows packaging alongside it.

| Layer | Selection and ownership |
| --- | --- |
| apps/desktop | [Tauri 2](https://v2.tauri.app/learn/system-tray/), WebView2, Svelte 5, TypeScript and Vite. Tray, commands, settings, activity and onboarding |
| crates/core | Stable Rust workspace, Tokio, Serde and thiserror. Policy, ownership, cancellation, deadlines and typed results |
| crates/providers | CLI invocation, parsing and error classification |
| crates/local | SQLite via rusqlite in local app data, migrations, recovery, protocol, current-user Windows named pipe rejecting remote clients |
| apps/mcp | [Rust MCP SDK](https://github.com/modelcontextprotocol/rust-sdk), stdio negotiation, validation and structured results |
| skills/t3fleet | Native T3 preflight, readiness and delegation |
| tests/fixtures | Sanitized CLI and T3 transcripts, simulated clocks and failures |
| Diagnostics | Redacted rotating tracing logs with request IDs, transitions, outcomes and timing. Exclude secrets, prompts and raw CLI output |
| Delivery | Cargo, Vitest, Linux portable CI, Windows integration CI and Tauri NSIS installer |

## Agent contract

Ship `ensure_ready(machine, project, revision?)` as a shared T3 skill and two MCP tools. A standalone MCP server cannot assume access to sibling tools or the authority of a T3 thread. Check the installed tool surface and [CLI](https://t3.codes/docs/cli).

| Interface | Result |
| --- | --- |
| sandbox_list(project?) | Passive cached machines, mappings, setup, times and policy |
| sandbox_prepare(machine, origin, project, expected_key, expected_environment, request_id, action, runtime_secs) | Actual work after a valid link is unreachable. Running, waiting with operation ID, or actionable refusal. Use `action: "poll"` with the original UUID to observe the operation. Reconcile `missing_ticket` manually |
| ensure_ready in the skill | Verified environment and project IDs, source status and whether a wake was shared. Only T3 can declare readiness |
| delegate_task in T3 | One actual task per intended job and stable client request ID |

Install the MCP entry at environment scope with T3's management tool on the Windows host when authorized. Keep one reusable skill and check each supported runtime from two unrelated projects. No repository secrets or scripts.

A cooperating agent orders the checks. An unreachable flag cannot prove T3 permissions. Enforce configured machines and mapped projects independently. New machines require manual approval. Unattended wake requires per-machine opt-in covering all local bridge callers unless the host supplies trusted identity. Retain T3 access checks on each task.

## Request sequence

1. Look up origin environment, local project ID and machine. Stop locally on disabled targets, incomplete onboarding or missing mapping. Capture the intended revision.
2. For actual work use t3_environment_read and verify destination ID. Skip wake on success. Repair missing, expired and denied links. Report ambiguous failures without waking. Verify failure classifications against the installed version.
3. Only for unreachable links, recheck policy and inspect metadata inside the shared operation. Wait for starting/running machines. Wake eligible resources once. Explain deliberate stops, unknown states, sign-out and cooldown.
4. Journal before invoking the CLI. Bound each subprocess and the operation. Start with 55 seconds for InstaBox, then poll T3 every five seconds for 60 seconds. Use short calls and measure Boat cold resumes before fixing its final budget.
5. Verify environment and mapped t3_project_read ID, workspace and agent capabilities after each connection. Discovery alone cannot establish login or source status.
6. Require trusted revision verification. Otherwise have the remote task first check the expected commit and working tree and abort on mismatch before tests or edits. Report pending until successful. Local edits never transfer implicitly.
7. Delegate exactly once per job. Reconcile lost acknowledgements by stable client request ID and T3 task state. Never blindly replace a job. Return results to the caller.

## Provider boundaries

Key operations by provider, account and immutable resource ID across projects and aliases. Inspect yields power, resume eligibility, timestamp and runtime limit. Wake receives a deadline and returns a receipt or typed error. No stop, provisioning or arbitrary command interface. Trust executable paths and IDs only from onboarding. Use argument arrays and existing sessions. Reject shell fragments, credentials and executable choices from agents.

Each waiter owns a request ID, deadline and destination check. Detach cancelled waiters. Skip a wake if all detach before issuance. Never stop after issuance. After a crash or timeout reconcile the journal against fresh metadata before a new wake. Report unresolved outcomes explicitly.

### InstaBox · build-box

Resolve the immutable ID during setup. Use Ubuntu's signed-in CLI through wsl.exe, instabox get --json and instabox wake on eligible auto-pause. Preserve idle policy. Passive views use cached data or documented metadata only. Never probe exposed URLs. Establish whether a real T3 request wakes the VM before issuing another wake. See [auto-pause](https://instabox.sh/docs/machines/auto-pause).

### Boat

Start disabled. Verify the Windows CLI's info, resume and machine-readable output. Separately onboard a persistent T3 service, link from the Windows host, sign in Codex and register the existing project folder. Preserve the source copy. Require explicit permission for checkout conversion. Confirm address stability or handle reconnection before enabling automatic use. See [stop and resume](https://docs.boat.dev/snapshots/stop).

Block long jobs with insufficient or unknown remaining runtime. Never silently extend paid runtime. Test real T3 work before promising protection. Coordinate any future watchdog with the provider timer and active tasks. See [auto-stop](https://docs.boat.dev/long-running-tasks/auto-stop).

## Windows experience

- Tray shows cached power, observation times, active wakes and a pause switch. Opening makes zero sandbox requests.
- Machines separates power, T3 connection and setup. Give the next action and warn before a deliberate connection test.
- Projects maps origin and local IDs to destination IDs and expected paths. Distinguish checkouts and source copies. Never infer identity by folder name.
- Activity shows known callers, skip or wake reasons, sharing, duration and uncertain acknowledgements.
- Local coordination pauses during laptop sleep. A remote job can continue while the VM and services remain active. Reconcile operations and T3 tasks on return. An always-on host needs independent authorization and links.

## Delivery order and release checks

| Stage | Deliverable | Evidence to advance |
| --- | --- | --- |
| M0 | Integration check with fixtures first | Tool visibility, safe link-error classification, CLI output, Windows build path and outstanding host checks documented |
| M1 | Portable coordinator, fake provider, simulated T3 workflow | Twenty passive reads, zero wakes. Two jobs, one wake, separate dispatches. One cancellation leaves the other intact |
| M2 | Tray, registry, pipe, MCP, skill, installer | Two bridge processes share one wake across projects. Close keeps coordinator alive. Restart mid-wake cannot retry blindly |
| M3 | WSL adapter and InstaBox pilot | Authorized sleeping request completes, reachable skips wake, denied/expired/missing dispatch nothing, broken T3 times out cleanly |
| M4 | Boat adapter and onboarding | Pending setup causes no wakes. Authorized cold resume reaches correct folder. Runtime guard blocks insufficient time. Same skill for both |
| M5 | Windows release | Clean install, upgrade, uninstall, sleep/resume, CLI sign-out, stale mapping, revision mismatch, interrupted reply, recovery and redaction checks. Record live results separately |

## Later

Prefer a supported T3 pre-dispatch hook. Otherwise evaluate a stable-address proxy with cached passive reads after measuring explicit use. It would own authentication, WebSocket reconnect and replay safety. See [t3boat architecture](https://github.com/paukraft/t3boat/blob/main/apps/desktop/docs/architecture.md). Keep any remote watchdog optional with active-job checks and a final cancellation window before a stop. An always-on coordinator is a separately authorized deployment.
