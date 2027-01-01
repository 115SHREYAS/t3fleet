"""Run the Linux diagnostic with simulated T3, systemd and Codex responses."""
import contextlib
import io
import json
import pathlib
import subprocess
import unittest
from unittest.mock import patch

source = pathlib.Path(__file__).parents[1] / "apps/desktop/ui/diagnostic.py"
script = source.read_text().replace("__ENVIRONMENT__", "there").replace("__REQUEST__", "request")


class Diagnostic(unittest.TestCase):
    def simulate(self, env="there", **changes):
        calls = []
        def run(args, **kwargs):
            name = args[0] if args[0] != "systemctl" else args[2]
            calls.append(name)
            status = json.dumps(dict(service=dict(installed=True, supported=True, otherBaseDir=None)))
            result = dict(t3=status, loginctl="yes", codex="private account",
                          **{"is-enabled": "enabled", "is-active": "active"})
            result.update(changes)
            if result[name] is None:
                raise FileNotFoundError()
            code = 1 if result[name] in ("disabled", "masked", "inactive", "failed") else 0
            return subprocess.CompletedProcess(args, code, result[name].encode(), b"private output")
        out = io.StringIO()
        with patch.object(pathlib.Path, "read_text", return_value=env), patch.object(
            subprocess, "run", run
        ), contextlib.redirect_stdout(out):
            if env != "there":
                with self.assertRaises(SystemExit):
                    exec(script, {})
                self.assertEqual(calls, [])
                return
            exec(script, {})
        self.assertNotIn("private", out.getvalue())
        return json.loads(out.getvalue())

    def test_scoped_summary(self):
        self.simulate("elsewhere")
        self.assertEqual(self.simulate(), dict(id="request", environment="there",
                         service="enabled_active_linger", login="credentials"))

    def test_partial(self):
        self.assertEqual(self.simulate(loginctl="no")["service"], "no_linger")
        for name in ("disabled", "masked", "enabled-runtime"):
            self.assertEqual(self.simulate(**{"is-enabled":name})["service"], "not_enabled")
        for name in ("inactive", "failed"):
            self.assertEqual(self.simulate(**{"is-active":name})["service"], "inactive")
        for change in [{"t3":"bad data"}, {"loginctl":None}, {"is-enabled":None}]:
            self.assertEqual(self.simulate(**change)["service"], "unknown")
        self.assertEqual(self.simulate(codex=None)["login"], "unknown")


if __name__ == "__main__":
    unittest.main()
