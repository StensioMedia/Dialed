"""Check the production dependency graph from the repository root."""
import subprocess
import unittest


def dependencies(package):
    output = subprocess.check_output(
        ["cargo", "tree", "--locked", "-p", package, "--edges", "normal",
         "--prefix", "none", "--format", "{p}"], encoding="utf-8")
    return {line.split()[0] for line in output.splitlines() if line.strip()}


class Architecture(unittest.TestCase):
    def test_server_uses_shared_format_without_desktop_or_hardware(self):
        names = dependencies("dialed-mcp")
        self.assertIn("dialed-config", names)
        self.assertFalse(names & {"dialed", "hidapi", "tray-icon", "eframe"})

    def test_desktop_uses_shared_format_without_protocol_runtime(self):
        names = dependencies("dialed")
        self.assertIn("dialed-config", names)
        self.assertNotIn("rmcp", names)

    def test_shared_format_is_independent_of_both_clients(self):
        names = dependencies("dialed-config")
        self.assertFalse(names & {"dialed", "dialed-mcp", "hidapi", "rmcp", "eframe", "windows"})


if __name__ == "__main__":
    unittest.main()

