# Build and test T3 Fleet

## Publish a Windows release

Pushes and pull requests run checks and build the installer. Only a manual run on `main` with a **release tag** publishes a release. Leave the field blank for a test build. The workflow creates the tag itself.

### First preview

1. Merge the changes you want to ship into `main`. Review the [Windows release checks](milestones.md), including the unsigned installer warning.
2. Open [Actions → Build T3 Fleet](https://github.com/115SHREYAS/t3fleet/actions/workflows/build.yml), select **Run workflow** and choose `main`.
3. Enter `v0.1.0-preview.1` and select **Run workflow**. This publishes publicly after the checks pass. There is no separate approval step.
4. When the **release** job succeeds, open [Releases](https://github.com/115SHREYAS/t3fleet/releases) in a signed-out window. Check the **Pre-release** label and download the setup executable and `SHA256SUMS` under **Assets**. [Verify the download](windows.md#install-the-preview) before sharing the release link.

The workflow tags the exact commit it tested. It uses the Windows installer that passed installation, reinstallation and removal, verifies the build checksums and generates release notes. The built-in GitHub token has write access only in the release job.

### Later releases

Use the same form whenever a change is ready for users. Pick a fresh tag each time.

| Change | Example tag | What to update before running |
| --- | --- | --- |
| Another preview | `v0.1.0-preview.2` | Increase the preview number only |
| First stable build | `v0.1.0` | Drop the preview suffix |
| Bug fix after 0.1.0 | `v0.1.1` | Bump the app version to `0.1.1` |
| New features | `v0.2.0` | Bump the app version to `0.2.0` |

The preview number appears on GitHub and in the download filename. Windows sees the same numeric app version throughout a preview cycle, so it may offer a reinstall.

For a new numeric version, update `workspace.package.version` in [Cargo.toml](../Cargo.toml) and `version` in [tauri.conf.json](../apps/desktop/tauri.conf.json). From the repo root, update the desktop package and refresh both lockfiles. Replace `0.1.1` with your new version.

```sh
npm --prefix apps/desktop version 0.1.1 --no-git-tag-version
cargo tree --workspace --depth 0
```

Commit the updated manifests and both lockfiles, then merge into `main` before launching the workflow. If publishing fails, check [Releases](https://github.com/115SHREYAS/t3fleet/releases) for a partial draft and [Tags](https://github.com/115SHREYAS/t3fleet/tags) for an existing tag before retrying. The workflow refuses to reuse a tag.

## Build the Windows installer

Install stable Rust with the Windows MSVC toolchain, Visual C++ build tools, the Windows SDK, Node 24, npm and WebView2. In PowerShell, run the following from the repository root.

```powershell
./scripts/package.ps1
```

The [packaging script](../scripts/package.ps1) builds the bridge, stages the shared skill and optional modules, then builds the desktop UI and per-user NSIS installer. Look in `artifacts/` for the installer, both executables and `SHA256SUMS`. Follow the [Windows setup guide](windows.md) to connect T3 Code.

For an Ubuntu 24.04 Boat build host, follow the [Boat build guide](boat-build.md). It covers runtime checks, the project-local toolchain, `bash scripts/boat.sh setup` and `bash scripts/boat.sh build`.

## Run the portable checks

Use Linux with stable Rust, Git, Python 3 and Node 24. Run from the repository root.

```sh
cargo fmt --all -- --check
cargo test --locked --workspace
cargo build --locked --workspace
python3 tests/bridge.py target/debug
node --test tests/workflow.test.mjs
cd apps/desktop
npm ci
npm test
npm run build
```

The [bridge test](../tests/bridge.py) uses two real MCP processes, an isolated home directory, simulated T3 delegation and a simulated provider. The [three-environment test](simulation.md#run-the-example) exercises scheduling, source recovery and cleanup. Neither needs cloud credentials.

[CI](../.github/workflows/build.yml) also runs the [Windows installer smoke test](../scripts/installer-smoke.ps1). See the [implementation plan](implementation-plan.md) and [release checks](milestones.md) for the verification sequence and remaining work.

## Optional integrations

### Dispatch callbacks

Call the [dispatch module](../optional/dispatch.mjs) explicitly from a trusted host. Fleet installs no proxy or automatic pre-dispatch hook.

- Supply a stable lowercase UUID as `clientRequestId`, a review interval in `duration_secs` (defaults to `runtime_secs`) and a per-job `canDelegate` check. Bind `leaseAcquire`, `leaseStatus` and `leaseRelease` to structured MCP replies.
- Implement `claim(id,binding)` as an atomic durable insert or read of the original `{binding,phase}`. Start in `preflight`, which can be retried after interruption. Only `beginSubmission(id)` can atomically move it to `submitting`. Return true only to the winner. Only that caller may use `resetSubmission(id)` to return to preflight if a final policy, lease, cancellation or runtime check fails before calling T3.
- Reconcile uncertain submissions by the original ID. Only return `{submitted:false}` for definitive refusal, never for a pending or unknown outcome. Persist `record(id,taskId)` idempotently, with a null task ID marking the claim `refused` for repeatable release. Call `releaseJob` on confirmed completion or abandonment before submission. The [test host](../tests/claims.mjs) simulates this contract in memory.

### Idle watchdog

The [watchdog module](../optional/watchdog.mjs) evaluates timestamped activity and timer observations. It recommends review after an uninterrupted grace period. It cannot send a power command or install a remote service.

### Headless coordinator

Run `t3fleet --headless` with the absolute path of a private directory on an authorized host. Give it its own CLI sessions, T3 links and registry.

- **Windows** — The headless coordinator and tray use the same per-user pipe namespace. Run one mode at a time.
- **Linux** — Use a private directory with mode `0700`. Set `T3FLEET_SOCKET_DIR` to that directory for the local bridge.

For a new Linux host with the binaries on your path, start the coordinator in the foreground.

```sh
export T3FLEET_SOCKET_DIR="$HOME/.t3fleet"
mkdir -m 700 "$T3FLEET_SOCKET_DIR" && t3fleet --headless "$T3FLEET_SOCKET_DIR"
```

For later starts, reuse the same directory. The coordinator exposes no network listener. A first-run `bootstrap.json` may contain `machines` and `mappings` matching the [Rust model](../crates/core/src/lib.rs). The [host](../apps/desktop/src/host.rs) accepts only fully configured machines with an explicit automatic wake policy. Keep a single coordinator responsible for each physical machine.
