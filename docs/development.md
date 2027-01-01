# Build and test T3 Fleet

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
