# Set up T3 Fleet on Windows

One tray app serves all the T3 Code projects in your Windows account. You need WebView2, a signed-in provider CLI and a remote machine with a working T3 service.

**Upgrading from T3 Wake?** [Quit the old coordinator and check the migration steps](#moving-from-t3-wake) before launching Fleet.

## Install the preview

Open [Releases](https://github.com/115SHREYAS/t3fleet/releases) and choose the Windows x64 `-setup.exe` under **Assets**. Published previews are available without signing in. To verify the download, run `Get-FileHash -Algorithm SHA256` with the path to the installer in PowerShell and compare the hash with `SHA256SUMS` from the same release.

Run the setup executable for the current user. The preview is unsigned. Smart App Control blocked the installer on the test host. See the [release checks](milestones.md) before installing.

### Development builds

For unreleased changes, sign in to GitHub, open a successful [build on main](https://github.com/115SHREYAS/t3fleet/actions/workflows/build.yml?query=branch%3Amain), download `t3fleet-windows-x64` and extract it. You can also [build the installer locally](development.md).

For portable use, keep `t3fleet.exe`, `t3fleet-mcp.exe` and any supplied `WebView2Loader.dll` together. You'll also need the [skill directory](../skills/t3fleet) for the agent.

## Connect a machine

A new registry has two disabled entries with no resource IDs. Select one under **Machines → Edit setup**, or use **+** to add a named machine such as `build-box`.

| Provider | Signed-in CLI | When Fleet can wake it |
| --- | --- | --- |
| InstaBox | Ubuntu on WSL, at `/home/<user>/.local/bin/instabox` | The provider reports **Auto-paused**. |
| Boat | Windows, at `%USERPROFILE%\.ascii\bin\boat.exe` | The stopped machine has a snapshot and you permit paid resume. |

1. Enter your resource ID. Use **Test provider connection** to resolve the account and resource IDs. Keep tokens and passwords out of setup fields. Testing and enabling contact the provider and can start Ubuntu.
2. Save the machine with its T3 environment ID. Reopen **Edit setup** and select [Verify machine readiness](#verify-machine-readiness), or confirm the checks manually. A live T3 connection can wake the machine and incur charges.
3. Enable and save the machine. **Ask every time** is the default. Automatic mode allows every local caller with access to the bridge to wake this machine without approval.

For Boat, give T3 a runtime estimate. Fleet checks the snapshot lifetime before resume and the running timer before dispatch. Each must cover the estimate plus 60 seconds. An unknown or short timer blocks work. Fleet never extends it.

## Verify machine readiness

Start with the correct account, resource and destination environment IDs. Verify the association yourself. T3 identifies a server by environment ID and cannot confirm which cloud resource hosts it. Save new IDs while disabled, then reopen **Machines → Edit setup**. Existing saved confirmations remain yours. Reassigning a destination clears the draft confirmations and permissions, and saving a reassignment clears its mappings subject to existing protections.

**Verify machine readiness** starts a ten-minute local review. It does not test a connection. Fleet reads only the local T3 environment ID from `userdata/environment-id` under `T3CODE_HOME` or the default Windows user’s `.t3`. A missing ID, invalid destination or conflicting mapping origin leaves manual confirmation available.

| Check | How to gather evidence | What to review |
| --- | --- | --- |
| Windows link | With the [matching Fleet bridge and skill](#connect-fleet-to-t3-code), authorize one read, copy the prompt and send it in local T3. **This can wake the selected machine and incur charges.** | The initiating agent reports the exact ID returned by a targeted `t3_environment_read`. Review denials or unknowns in T3. |
| Startup | In an already open Linux terminal on the destination, review and run the optional Python 3 check as the T3 service user. Paste only its last JSON line in Fleet. Opening a connection may wake a machine. | The check requires a matching environment ID, a matching installed T3 service, an active and persistently enabled user unit and systemd lingering. This verifies configuration. For other service managers check boot behavior manually. |
| Agent sign-in | The same diagnostic checks `codex login status` with the current user's Codex home. | Credentials may be expired or belong to another profile. Confirm the intended T3 agent and a recent successful request yourself. No job is submitted. |
| Address after resume | Compare the destination address before and after a separately authorized resume. | Confirm the same address reaches the same environment without relinking. Fleet never cycles power to test this. |

Review the results and use **Confirm** to accept detected startup or link evidence together. Check remaining items manually. **Save machine** persists your confirmations. Enabling, automatic wakes and paid snapshot resume are separate choices. Saving an enabled machine still performs the existing provider identity check.

Evidence is advisory. The bridge accepts a single scoped agent report, and the Linux result is supplied by the user. Neither is a signed attestation. Closing the editor, ending or replacing a request, an identity mismatch, timeout or restart invalidates the review. Ending a review cannot retract a read already issued. Fleet stores no raw CLI output or report history. Per-job checks still apply.

The [T3 CLI](https://t3.codes/docs/cli) lists links with a live check across destinations. Fleet deliberately avoids that operation and its agent equivalent. Local T3 settings, provider metadata and model catalogs cannot establish remote readiness. The agent tools are available inside T3. Fleet's MCP bridge only receives the scoped observation.

## Map a project

Choose **Projects → Map project**. Enter the origin environment ID, local project ID, remote project ID and exact absolute remote workspace path. Choose the source already present there.

- **Git checkout** — For a specific revision, the agent verifies the repository root, full commit ID and clean working tree.
- **Source copy** — Revision-specific work requires an independently verified snapshot. Leave the copy intact.

Mapping and waking never transfer local edits. Changing the machine's account, resource or environment clears its mappings. An outstanding job lease protects its destination from reassignment.

## Connect Fleet to T3 Code

1. On the originating Windows host, register a stdio server named `t3fleet` at T3 environment scope using `t3_mcp_server_update`. Set the command to the absolute installed path of `t3fleet-mcp.exe`, with no arguments or credentials.
2. Copy the entire [`skills/t3fleet` directory](../skills/t3fleet), including `agents/`, into the originating Codex user's skills directory. Use a single wake workflow per machine. If an existing preflight already sent a wake, wait for T3 to reconnect.
3. Open new sessions in two unrelated projects. Verify the [skill](../skills/t3fleet/SKILL.md) and all six tools below are visible. Test only `sandbox_list` for this check.

| MCP tool | Purpose |
| --- | --- |
| `sandbox_list` | Read cached machines, settings and mappings locally. |
| `sandbox_readiness` | Claim a one-time request approved in Fleet and report the targeted T3 link check. |
| `sandbox_prepare` | Request, poll or cancel a wake, report a connection or check runtime. |
| `sandbox_lease_acquire` | Record one verified job destination before delegation. |
| `sandbox_lease_status` | Look up that job's local lease. |
| `sandbox_lease_release` | Release that lease after confirming the task ended or never started. |

For actual work the agent tries the mapped T3 link first. A reachable machine skips the wake. Only a valid link confirmed unreachable qualifies for a wake request. T3 verifies access, project and source for each job and owns delegation, task IDs and results.

## Recover an interrupted job

**Activity** lists requests, outstanding leases and any [simulated run budgets](simulation.md). Pausing wakes leaves running machines and existing jobs alone. A review deadline flags a lease for attention and never releases it.

| What happened | Next step |
| --- | --- |
| Lost wake reply | Poll with the original request UUID. If the ticket is missing or the outcome is uncertain, check provider state before retrying. Only a fresh running observation clears an uncertain wake. |
| Lost delegation reply | Check T3 using the original job UUID as `clientRequestId`. Keep the lease while the outcome is unknown. |
| Job ended or never started | Confirm in T3, then use **Activity → Review lease**. Release affects only that job. |

Keep the job UUID separate from wake request IDs. Lease status and release use the original job UUID, origin and local project. These identify a local record. T3 controls access.

Close the window to keep Fleet in the tray. **Quit T3 Fleet** exits the coordinator and leaves machines running. A later MCP call can start it in the background. Preserve the registry and redacted logs under `%LOCALAPPDATA%\dev.t3fleet.desktop` during recovery. The journal holds up to 256 wake tickets.

## Moving from T3 Wake

Quit T3 Wake from its tray menu and disable its launch at sign-in setting if used. Closing the window leaves it running. Install Fleet separately and re-enable launch at sign-in in Fleet if desired.

On first launch Fleet copies the old registry into `%LOCALAPPDATA%\dev.t3fleet.desktop\fleet.sqlite`. Review imported machines, automatic wake permissions, mappings and outstanding requests before connecting agents. Keep the old files until you verify the new setup. The two databases do not sync.

Replace the old bridge registration and skill using the [connection steps](#connect-fleet-to-t3-code). Update the coordinator, bridge and skill together. Every `sandbox_prepare` call requires the original `expected_key` and `expected_environment` from `sandbox_list`. Use `action: "poll"` to observe an existing ticket.

For [headless mode](development.md#headless-coordinator), stop the old coordinator, reuse its private state directory and set `T3FLEET_SOCKET_DIR` for Linux clients. Fleet reserves the earlier endpoint to prevent simultaneous coordination.
