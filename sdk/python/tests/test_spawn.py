import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
import unittest.mock

import _support  # noqa: F401

from stewpot import Stewpot, TransportError, clean_env, sandbox_request
from stewpot.testing import fake_model_script

FIXTURE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fixtures", "fake_core.py")
OS_ADDED = {"PWD", "SHLVL", "_", "OLDPWD", "__CF_USER_TEXT_ENCODING", "LC_CTYPE"}


def fake_binary(folder):
    path = os.path.join(folder, "stewpot")
    with open(path, "w") as f:
        f.write(f'#!/bin/sh\nexec "{sys.executable}" "{FIXTURE}" "$@"\n')
    os.chmod(path, os.stat(path).st_mode | stat.S_IEXEC)
    return path


@unittest.skipIf(sys.platform == "win32", "uses a shell script as the fake binary")
class SpawnTests(unittest.IsolatedAsyncioTestCase):
    def test_a_sandbox_request_has_a_version(self):
        self.assertEqual(sandbox_request({"STEWPOT_SANDBOX_REQUEST": '{"version": 1, "command": ["ls"]}'})["command"], ["ls"])
        for env in ({}, {"STEWPOT_SANDBOX_REQUEST": '{"version": 2}'}):
            with self.assertRaises(RuntimeError):
                sandbox_request(env)

    async def test_spawn_args_and_clean_environment(self):
        d = tempfile.mkdtemp(prefix="stewpot-spawn-")
        record = os.path.join(d, "record.json")
        script = fake_model_script([{"text": "hi"}], dir=d)
        os.environ["STEWPOT_TEST_SECRET"] = "must-not-leak"
        try:
            client = await Stewpot.spawn(
                binary=fake_binary(d), fake_model=script, data_dir=os.path.join(d, "data"), sandbox_program="/opt/box", sandbox_container="debian", args=["--verbose"],
                env={"FAKE_CORE_RECORD": record, "ANTHROPIC_API_KEY": "sk-test"}, stderr=subprocess.DEVNULL)
            self.assertEqual(client.info["client_id"], "stdio")
            self.assertEqual(await client.request("session/list"), {"sessions": []})
            await client.close()
        finally:
            del os.environ["STEWPOT_TEST_SECRET"]
        with open(record) as f:
            rec = json.load(f)
        self.assertEqual(rec["argv"], ["serve", "--stdio", "--fake-model", script, "--data-dir",
                                       os.path.join(d, "data"), "--sandbox-program", "/opt/box", "--sandbox-container", "debian", "--verbose"])
        env = rec["env"]
        self.assertNotIn("STEWPOT_TEST_SECRET", env)
        self.assertEqual(env["ANTHROPIC_API_KEY"], "sk-test")
        self.assertEqual(env.get("PATH"), os.environ.get("PATH"))
        self.assertEqual(env.get("HOME"), os.environ.get("HOME"))
        allowed = {"PATH", "HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME", "FAKE_CORE_RECORD", "ANTHROPIC_API_KEY"}
        leaked = [k for k in env if k not in allowed and k not in OS_ADDED and k in os.environ]
        self.assertEqual(leaked, [])
        with open(script) as f:
            self.assertEqual(json.load(f), {"steps": [{"text": "hi"}]})

    async def test_missing_binary(self):
        with self.assertRaises(TransportError) as cm:
            await Stewpot.spawn(binary="/nonexistent/stewpot-binary")
        self.assertTrue(cm.exception.retryable)

    def test_clean_env(self):
        with unittest.mock.patch.dict(os.environ, {"XDG_STATE_HOME": "/state"}):
            env = clean_env({"A": "1"})
            self.assertEqual(env["XDG_STATE_HOME"], "/state")
            self.assertEqual(set(env), {"A"} | {k for k in ("PATH", "HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME") if k in os.environ})


class WindowsPath(unittest.TestCase):
    def test_the_core_never_comes_from_the_current_folder(self):
        from stewpot.transport import program_path

        path = '.;;bin;\\tools;C:relative;"C:\\Program Files\\Stewpot";D:\\bin'
        there = [".\\stewpot.exe", "stewpot.exe", "bin\\stewpot.exe", "\\tools\\stewpot.exe", "C:relative\\stewpot.exe", "D:\\bin\\stewpot.exe"]
        self.assertEqual(program_path("stewpot", path, there.__contains__), "D:\\bin\\stewpot.exe")
        self.assertEqual(program_path("stewpot.exe", path, lambda _: True), "C:\\Program Files\\Stewpot\\stewpot.exe")
        self.assertEqual(program_path("C:\\here\\stewpot.exe", path, lambda _: False), "C:\\here\\stewpot.exe")
        with self.assertRaises(TransportError):
            program_path("stewpot", path, lambda _: False)


if __name__ == "__main__":
    unittest.main()
