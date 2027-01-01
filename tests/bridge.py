"""Run after cargo build --workspace on Linux: python3 tests/bridge.py target/debug."""
import json
import subprocess
import sys
import time
import uuid
import tempfile
import select
import socket
import shutil
import sqlite3
from contextlib import ExitStack
from pathlib import Path


def wait_for(condition):
    deadline = time.monotonic() + 6
    while not condition():
        if time.monotonic() >= deadline:
            raise TimeoutError("Timed out waiting for the fixture")
        time.sleep(0.025)


def check(mode, binaries):
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as stack:
        home = Path(tmp)
        env = dict(PATH="/usr/bin:/bin", HOME=tmp, T3FLEET_SOCKET_DIR=tmp)
        mock = home / ".ascii/bin/boat"
        mock.parent.mkdir(parents=True)
        mock.write_text("""#!/bin/sh
set -eu
cd "$HOME"
test "$4" = bx_fixture
echo "$3" >> calls
case "$3" in
 info)
 while ! test -f ready; do sleep 0.025; done
 if test -f awake; then
 echo '{"sandbox":{"id":"bx_fixture","createdById":"test","state":"ready","archiveAfter":"2099-01-01T00:00:00Z"}}'
 else
 echo '{"sandbox":{"id":"bx_fixture","createdById":"test","state":"archived","ttlSeconds":1800,"snapshotAvailable":true}}'
 fi ;;
 resume)
 if test -f crash; then exec sleep 1; fi
 if test -f lost; then exit 1; fi
 touch awake ;;
 *) exit 99 ;;
esac
""")
        mock.chmod(0o700)
        machine = dict(name="test", key=dict(provider="boat", account="test", resource="bx_fixture"),
                       enabled = True, automatic=True, cli=str(mock), environment="fixture", service=True,
                       linked = True, login=True, stable=True, allow_snapshot=True)
        maps = [dict(machine="test", origin="here", project=p, remote=p, path="/"+p, source="git") for p in ["one", "two"]]
        (home / "bootstrap.json").write_text(json.dumps(dict(machines=[machine], mappings=maps)))

        def spawn(*cmd):
            proc = subprocess.Popen(cmd, cwd=tmp, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
            def cleanup():
                proc.terminate()
                proc.wait(timeout=3)
            stack.callback(cleanup)
            return proc

        def start():
            host = spawn(binaries / "t3fleet", "--headless", tmp)
            for _ in range(100):
                if host.poll() is not None:
                    break
                if not (home / "bootstrap.json").exists():
                    with socket.socket(socket.AF_UNIX) as sock:
                        if sock.connect_ex(str(home / "fleet.sock")) == 0:
                            return host
                time.sleep(0.02)
            raise RuntimeError("headless startup failed")
        host = start()
        if mode == "dispatch":
            subprocess.run([shutil.which("node"), Path(__file__).with_name("dispatch.mjs").resolve(),
                            binaries / "t3fleet-mcp"], cwd=tmp, env=env, check=True, timeout=20)
            assert (home / "calls").read_text().splitlines().count("resume") == 1
            print("dispatch: two jobs, one wake, lost reply reconciled, separate releases", flush=True)
            return
        clients = [spawn(binaries / "t3fleet-mcp") for _ in maps]
        def rpc(p, method, params, notify=False):
            m = dict(jsonrpc="2.0", method=method, params=params)
            if not notify:
                m["id"] = str(uuid.uuid4())
            p.stdin.write(json.dumps(m)+"\n")
            p.stdin.flush()
            if not notify:
                if not select.select([p.stdout], [], [], 5)[0]:
                    raise TimeoutError("No MCP reply")
                r = json.loads(p.stdout.readline())
                assert "result" in r, r
                return r["result"]

        def tool(i, name, args):
            return rpc(clients[i], "tools/call", dict(name=name, arguments=args))["structuredContent"]

        for p in clients:
            rpc(p, "initialize", dict(protocolVersion="2025-06-18", capabilities={}, clientInfo={"name": "fixture", "version": "1"}))
            rpc(p, "notifications/initialized", {}, True)
            tools = {x["name"]: x["inputSchema"] for x in rpc(p, "tools/list", {})["tools"]}
            assert set(tools) == {"sandbox_list", "sandbox_prepare", "sandbox_lease_acquire",
                                  "sandbox_lease_status", "sandbox_lease_release", "sandbox_readiness"}
            assert set(tools["sandbox_readiness"]["required"]) == {"id", "origin"}
            assert set(tools["sandbox_lease_acquire"]["required"]) == {
                "job_id", "mapping", "key", "environment", "duration_secs"}
            for name in ("sandbox_lease_status", "sandbox_lease_release"):
                assert set(tools[name]["required"]) == {"job_id", "origin", "project"}
        assert tool(0, "sandbox_readiness", dict(id=str(uuid.uuid4()), origin="here")) == {
            "result": "blocked", "data": "missing_ticket"}
        for n in range(20):
            assert tool(n%2, "sandbox_list", {})["result"] == "cached"
        assert not (home / "calls").exists()
        args = [dict(machine="test", origin="here", project=x["project"], request_id=str(uuid.uuid4()),
                     expected_key=machine["key"], expected_environment=machine["environment"], runtime_secs=100) for x in maps]
        if mode == "share":
            for change in (dict(expected_environment="other"), dict(expected_key=dict(machine["key"], resource="bx_mock"))):
                reply = tool(0, "sandbox_prepare", dict(args[0], action="prepare", **change))
                assert reply == dict(result="blocked", data="identity_mismatch"), reply
            reply = tool(0, "sandbox_prepare", dict(args[0], action="poll"))
            assert reply == dict(result="blocked", data="missing_ticket"), reply
            assert not (home / "calls").exists()
        def poll(i, action="poll"):
            r = tool(i, "sandbox_prepare", dict(args[i], action=action))
            assert r["result"] == "ticket", r
            return r["data"]
        if mode == "lost":
            (home / "lost").touch()
        if mode == "crash":
            (home / "crash").touch()
        if mode == "budget":
            for a in args:
                a["runtime_secs"] = 2000
        a, b = poll(0, "prepare"), poll(1, "prepare")
        assert a["operation"] == b["operation"] and a["id"] != b["id"] and b["shared"]
        if mode in ("cancel", "both"):
            poll(0, "cancel")
        if mode == "both":
            poll(1, "cancel")
        (home / "ready").touch()

        def wakes():
            calls = home / "calls"
            return calls.read_text().splitlines().count("resume") if calls.exists() else 0

        def restart(paused=False):
            host.terminate()
            host.wait(timeout=3)
            if paused:
                # Model a persisted desktop pause, with the coordinator stopped.
                with sqlite3.connect(home / "fleet.sqlite") as db:
                    db.execute("UPDATE registry SET snapshot=json_set(snapshot,'$.paused',json('true'))")
            start()

        def settled(i):
            return poll(i)["phase"]["status"] in ("blocked", "running")

        if mode == "crash":
            wait_for(lambda: wakes() == 1)
            assert poll(0)["phase"]["status"] == "waking"
            restart()
        wait_for(lambda: settled(0) and settled(1))
        tickets = [poll(0), poll(1)]
        phases = [t["phase"].get("reason", t["phase"]["status"]) for t in tickets]
        count = wakes()
        print(mode, phases, "mock wakes", count, flush=True)
        expected = {"share": ["running", "running"], "cancel": ["cancelled", "running"], "both": ["cancelled"]*2,
                  "budget": ["insufficient_runtime"]*2, "lost": ["unknown_outcome"]*2, "crash": ["unknown_outcome"]*2}
        assert phases == expected[mode]
        assert count == (0 if mode in ("both", "budget") else 1)
        if mode == "share":
            assert len({t["id"] for t in tickets}) == 2 and all(t["shared"] for t in tickets)
            assert poll(0)["operation"] == poll(1)["operation"]
            before = (home / "calls").read_text()
            owner = dict(job_id=str(uuid.uuid4()), origin="here", project="one")
            request = dict(job_id=owner["job_id"], mapping=maps[0], key=machine["key"],
                           environment=machine["environment"], duration_secs=100)
            def acquire(args):
                return tool(0, "sandbox_lease_acquire", args)

            assert acquire(dict(request, environment="stale")) == dict(result="blocked", data="identity_mismatch")
            lease = acquire(request)
            assert lease["data"]["status"] == "active"
            poll(0, "cancel")
            restart(paused=True)
            cached = tool(1, "sandbox_list", {})
            assert cached["data"]["paused"] and owner["job_id"] not in json.dumps(cached)
            assert tool(0, "sandbox_lease_status", owner) == lease
            assert acquire(request) == lease
            released = tool(0, "sandbox_lease_release", owner)
            assert released["data"]["status"] == "released"
            assert acquire(request) == released
            assert acquire(dict(request, job_id=str(uuid.uuid4())))["data"]["status"] == "active"
            assert (home / "calls").read_text() == before
        if mode == "lost":
            restart()
        if mode in ("crash", "lost"):
            args[0]["request_id"] = str(uuid.uuid4())
            poll(0, "prepare")
            wait_for(lambda: settled(0))
            assert poll(0)["phase"]["reason"] == "unknown_outcome"
            assert wakes() == 1
            print("restart without duplicate wake", flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without -O to enable assertions")
    for scenario in ("dispatch", "share", "cancel", "both", "budget", "lost", "crash"):
        check(scenario, Path(sys.argv[1]).resolve())
