<h1 align="center">
  <img src="apps/desktop/icons/icon.png" width="44" height="44" alt="" align="absmiddle">
  T3 Fleet
</h1>

<p align="center">
  Wake <strong>InstaBox</strong> and <strong>Boat</strong> from <strong>T3 Code</strong>.<br>
  Track sandbox jobs in your Windows tray.
</p>

<p align="center">
  <a href="https://github.com/115SHREYAS/t3fleet/releases"><strong>Download for Windows</strong></a> &nbsp;·&nbsp;
  <a href="#windows-setup"><strong>Windows setup</strong></a> &nbsp;·&nbsp;
  <a href="#local-simulation">Local demo</a> &nbsp;·&nbsp;
  <a href="docs/development.md">Build</a>
</p>

![T3 Fleet showing one shared wake approval for two requests on the auto-paused build-box machine](assets/shared-wake.png)

## One wake, two jobs

> On `build-box`, run the storefront tests and have a second agent review the payments API.

If both requests arrive while `build-box` is auto-paused, choose **Allow once** to wake it for both jobs. Cancel the review while it waits and the tests still go ahead.

- In **Machines**, check cached status or pause new wakes without contacting a sandbox.
- In **Projects**, map each project to a remote folder. T3 checks access and source for every job.
- In **Activity**, review wake requests and [recover interrupted jobs](docs/windows.md#recover-an-interrupted-job). Each job has a lease that keeps its destination assigned across restarts.

<details>
<summary>See job leases and run budgets in Activity</summary>

![Activity showing one outstanding storefront lease and two simulated machines using a separate run budget](assets/activity.png)

In this example, `storefront` holds a lease on `build-box`. The budget belongs to a separate simulation. It shows how much Fleet reserved, what the observed runtime would cost and how much the provider has confirmed.

</details>

## Windows setup

**x64 developer preview** &nbsp; [T3 Wake migration](docs/windows.md#moving-from-t3-wake)

1. Open [Releases](https://github.com/115SHREYAS/t3fleet/releases) and download the Windows x64 `-setup.exe` under **Assets**. No GitHub account is required. Windows may block the unsigned installer. If no release is available yet, see [development builds](docs/windows.md#development-builds).
2. [Connect a machine](docs/windows.md#connect-a-machine) with your signed-in provider CLI and [verify machine readiness](docs/windows.md#verify-machine-readiness). Both providers start disabled. Paid Boat snapshot resume requires separate permission.
3. Select **Map project**, then [connect Fleet to T3 Code](docs/windows.md#connect-fleet-to-t3-code) with the bundled MCP bridge and skill. Try `sandbox_list` to check the mapping without waking anything.

## Local simulation

Try a three-machine run without cloud credentials. Two simulated agents start from the same commit in isolated checkouts. A third tests the merged changes after both original checkouts are gone.

![A pinned commit feeds separate frontend and backend jobs. A third environment tests the merged outputs.](assets/feature-run.svg)

Run the [end-to-end test](apps/mcp/tests/feature.rs) from the repository root on Linux with stable Rust, Git and Python 3.

```sh
cargo test --locked -p t3fleet-mcp --test feature
```

The [simulator](docs/simulation.md) reserves a budget for each temporary machine and queues jobs when all slots are busy. The test recovers a lost reply, verifies both Git packs and tracks charges through [shutdown and deletion](docs/retirement.md). **Fleet never creates, stops or deletes live machines.**

---

[Agent skill](skills/t3fleet/SKILL.md) · [Headless mode and integrations](docs/development.md#optional-integrations) · [Release checks](docs/milestones.md) · [Roadmap](docs/fleet-roadmap.md)
