"""Run a real stdio client against the supplied Dialed MCP executable."""
import json
import os
from pathlib import Path
import queue
import subprocess
import sys
import tempfile
import threading
import unittest

EXE = Path(sys.argv.pop(1)).resolve()


class SettingsProtocol(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.file = Path(tmp.name) / "Dialed" / "config.toml"
        self.process = subprocess.Popen([str(EXE)], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            text=True, encoding="utf-8", env={**os.environ, "APPDATA": tmp.name})
        self.addCleanup(self.close)
        self.responses = queue.Queue()
        def receive():
            for line in self.process.stdout:
                self.responses.put(json.loads(line))
        threading.Thread(target=receive, daemon=True).start()
        self.counter = 0
        result = self.request("initialize", {"protocolVersion": "2025-11-25",
            "capabilities": {}, "clientInfo": {"name": "integration", "version": "1"}})
        self.assertEqual(result["serverInfo"]["name"], "dialed-mcp")
        self.send({"method": "notifications/initialized"})

    def close(self):
        self.process.stdin.close()
        try:
            self.assertEqual(self.process.wait(timeout=10), 0)
        finally:
            if self.process.poll() is None:
                self.process.kill()
                self.process.wait()
            self.process.stdout.close()

    def send(self, body):
        self.process.stdin.write(json.dumps({"jsonrpc": "2.0", **body}) + "\n")
        self.process.stdin.flush()

    def request(self, method, params):
        self.counter += 1
        self.send({"id": self.counter, "method": method, "params": params})
        response = self.responses.get(timeout=15)
        self.assertEqual(response["id"], self.counter)
        return response["result"]

    def get_settings(self):
        return self.request("tools/call", {"name": "get_settings", "arguments": {}})

    def test_only_read_tool_and_defaults(self):
        tools = self.request("tools/list", {})["tools"]
        self.assertEqual([tool["name"] for tool in tools], ["get_settings"])
        self.assertTrue(tools[0]["annotations"]["readOnlyHint"])
        result = json.loads(self.get_settings()["content"][0]["text"])
        self.assertEqual(result["source"], "defaults")
        self.assertEqual(result["settings"]["enabled_modes"], ["scroll", "volume", "zoom"])
        self.assertFalse(self.file.parent.exists())

    def test_broken_file_is_preserved_and_next_call_recovers(self):
        self.file.parent.mkdir()
        self.file.write_bytes(b"last_mode = [")
        self.assertTrue(self.get_settings()["isError"])
        self.assertEqual(self.file.read_bytes(), b"last_mode = [")
        self.assertEqual(list(self.file.parent.iterdir()), [self.file])
        self.file.write_text('enabled_modes = ["frame", "frame", "volume"]\nscroll_speed = 15')
        result = json.loads(self.get_settings()["content"][0]["text"])
        self.assertEqual(result["source"], "file")
        self.assertEqual(result["settings"]["enabled_modes"], ["frame", "volume"])
        self.assertEqual(result["settings"]["scroll_speed"], 5)

    def test_oversize_file_is_rejected(self):
        self.file.parent.mkdir()
        self.file.write_bytes(b" " * (1024 * 1024 + 1))
        self.assertTrue(self.get_settings()["isError"])


if __name__ == "__main__":
    unittest.main()

