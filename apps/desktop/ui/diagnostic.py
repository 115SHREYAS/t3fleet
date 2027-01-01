# Run in the destination's existing Linux terminal as the T3 service user.
# Only fixed status checks. Never print command output, addresses or account details.
import json
import os
import pathlib
import subprocess

def check(*args, negative=()):
    try:
        p = subprocess.run(args, capture_output=True, timeout=10, stdin=subprocess.DEVNULL)
        value = p.stdout.decode().strip()
        if p.returncode == 0 or value in negative:
            return value
    except (OSError, UnicodeError, subprocess.TimeoutExpired):
        pass
    return None

home = pathlib.Path(os.environ.get("T3CODE_HOME", "~/.t3")).expanduser()
try:
    env = (home / "userdata/environment-id").read_text().strip()
except (OSError, UnicodeError):
    raise SystemExit("Cannot read the T3 environment ID. Check the service user and T3 home.")
if env != "__ENVIRONMENT__":
    raise SystemExit("Different T3 environment. Check the destination and T3 home.")

startup = "unknown"
try:
    service = json.loads(check("t3", "status", "--json"))["service"]
    if (service["supported"] is True and service["installed"] is True
            and service["otherBaseDir"] is None):
        enabled = check("systemctl", "--user", "is-enabled", "t3code.service",
                        negative=("disabled", "masked", "enabled-runtime"))
        active = check("systemctl", "--user", "is-active", "t3code.service",
                       negative=("inactive", "failed"))
        linger = check("loginctl", "show-user", str(os.getuid()), "--property=Linger", "--value")
        if enabled == "enabled" and active == "active" and linger == "yes":
            startup = "enabled_active_linger"
        elif enabled in ("disabled", "masked", "enabled-runtime"):
            startup = "not_enabled"
        elif active in ("inactive", "failed"):
            startup = "inactive"
        elif linger == "no":
            startup = "no_linger"
except (TypeError, KeyError, ValueError):
    pass

login = "credentials" if check("codex", "login", "status") is not None else "unknown"
print(json.dumps(dict(id="__REQUEST__", environment=env, service=startup, login=login)))
