# Build T3 Fleet on Boat

Use a separate checkout for **T3 Fleet**, for example `/home/user/t3fleet`. On a shared Boat host, select the project by its exact path and project ID. Leave other workspaces and the existing T3 service in place.

## Before a build

From the originating Windows host read `boat --no-update --json info <sandbox-id>`. Confirm the ID and running state, check the current `archiveAfter` in UTC, and leave time for compilation and downloads. If the deadline is too close, defer the build or request a runtime change. The build script never changes power or billing settings.

Boat applies a [countdown from start or resume](https://docs.boat.dev/long-running-tasks/auto-stop). A running Boat agent prompt can extend that deadline. Shell commands, SSH, T3 processes and services cannot be assumed to extend it. Read the deadline again before starting another long operation. A stop can interrupt both projects.

## Work in the project

Use these commands from the T3 Fleet checkout on the sandbox.

| Command | Purpose |
| --- | --- |
| `bash scripts/boat.sh status` | Show the isolated Rust targets, Node, LLVM, NSIS and Tauri versions |
| `bash scripts/boat.sh setup` | Install or repair local dependencies and refresh the project's node_modules |
| `nice -n 12 ionice -c 3 bash scripts/boat.sh build` | Compile both Windows executables, build the frontend and package the installer |
| `bash scripts/boat.sh package` | Retry packaging after a successful compile |
| `bash scripts/boat.sh test` | Run the Linux Rust, workflow and UI suites separately when testing is desired |

The first setup assumes Ubuntu 24.04 x86-64 with Node 24, npm, rustup, a Linux C compiler, curl, xz, tar and dpkg-deb. The wrapper isolates HOME, Cargo, rustup, npm, XDG caches, the Windows target and the cross-linker under `/home/user/.t3fleet-build`. LLVM-MinGW and NSIS packages are checked against pinned SHA-256 values. It runs two Cargo jobs and needs no sudo, service restarts, shell profile changes, account credentials or global package installation. Isolation keeps files separate. Processes still share CPU, RAM, disk and the sandbox timer.

The Windows bridge is built first and staged with the shared skill and optional modules. The NSIS bundle, both executables and WebView2Loader.dll go in `artifacts/` with `SHA256SUMS`. Keep the DLL next to the standalone desktop executable. Use [Boat file downloads](https://docs.boat.dev/cli-reference) from the originating host and compare SHA-256 values before use. A Linux build cannot establish how Windows will handle an unsigned installer or test the tray, named pipe, sign-in startup or uninstall behavior.

## Source and recovery

The wrapper does not synchronize source. Check `git status` on each side before copying changes. A matching HEAD alone does not cover the working tree. Keep credentials, registry data and other projects out of transfers.

After an interruption, recheck the sandbox state, T3 service, project path and existing build processes before resuming. Run `status` first. If a compiler was interrupted, Cargo can reuse completed dependencies. Do not extend or stop a shared machine without explicit authorization.
