import subprocess
import tempfile
import unittest
from pathlib import Path

from duplicate_finder.service import SERVICE_NAME, ServiceError, SystemdUserService, build_unit


class FakeRunner:
    def __init__(self, *results):
        self.results = list(results)
        self.commands = []

    def __call__(self, command, **kwargs):
        self.commands.append(command)
        if self.results:
            return self.results.pop(0)
        return subprocess.CompletedProcess(command, 0, stdout="", stderr="")


class ServiceTests(unittest.TestCase):
    def setUp(self):
        self.temp_dir = tempfile.TemporaryDirectory()
        self.root = Path(self.temp_dir.name)
        self.unit_path = self.root / "config" / "systemd" / "user" / SERVICE_NAME
        self.project_root = self.root / "project % root"
        (self.project_root / "duplicate_finder").mkdir(parents=True)
        (self.project_root / "duplicate_finder" / "__main__.py").write_text("")
        self.python = self.root / "python env" / "python"
        self.python.parent.mkdir()
        self.python.write_text("")

    def tearDown(self):
        self.temp_dir.cleanup()

    def service(self, runner=None, systemctl="/usr/bin/systemctl"):
        return SystemdUserService(
            unit_path=self.unit_path,
            runner=runner or FakeRunner(),
            systemctl=systemctl,
        )

    def test_install_writes_user_unit_and_enables_service(self):
        runner = FakeRunner()
        service = self.service(runner)

        url = service.install(
            9000,
            project_root=self.project_root,
            python_executable=self.python,
        )

        self.assertEqual(url, "http://127.0.0.1:9000")
        unit = self.unit_path.read_text()
        self.assertIn("[Service]", unit)
        self.assertIn("Restart=on-failure", unit)
        self.assertIn("NoNewPrivileges=true", unit)
        self.assertIn("WantedBy=default.target", unit)
        self.assertIn("--port 9000", unit)
        self.assertIn("project %% root", unit)
        self.assertIn(str(self.python), unit)
        self.assertNotIn("0.0.0.0", unit)
        self.assertEqual(runner.commands, [
            ["/usr/bin/systemctl", "--user", "daemon-reload"],
            ["/usr/bin/systemctl", "--user", "enable", "--now", SERVICE_NAME],
        ])

    def test_install_never_overwrites_an_existing_unit(self):
        self.unit_path.parent.mkdir(parents=True)
        self.unit_path.write_text("custom unit")
        runner = FakeRunner()

        with self.assertRaisesRegex(ServiceError, "already exists"):
            self.service(runner).install(
                8765,
                project_root=self.project_root,
                python_executable=self.python,
            )

        self.assertEqual(self.unit_path.read_text(), "custom unit")
        self.assertEqual(runner.commands, [])

    def test_missing_systemctl_does_not_write_a_unit(self):
        runner = FakeRunner()
        service = self.service(runner, systemctl="")

        with self.assertRaisesRegex(ServiceError, "systemctl was not found"):
            service.install(
                8765,
                project_root=self.project_root,
                python_executable=self.python,
            )

        self.assertFalse(self.unit_path.exists())
        self.assertEqual(runner.commands, [])

    def test_failed_start_preserves_unit_for_inspection(self):
        runner = FakeRunner(
            subprocess.CompletedProcess([], 0, stdout="", stderr=""),
            subprocess.CompletedProcess([], 1, stdout="", stderr="Port already in use"),
        )

        with self.assertRaisesRegex(ServiceError, "Port already in use") as caught:
            self.service(runner).install(
                8765,
                project_root=self.project_root,
                python_executable=self.python,
            )

        self.assertTrue(self.unit_path.exists())
        self.assertIn("unit file remains", str(caught.exception))
        self.assertIn(str(self.unit_path), str(caught.exception))

    def test_remove_disables_service_deletes_unit_and_reloads(self):
        self.unit_path.parent.mkdir(parents=True)
        self.unit_path.write_text("unit")
        runner = FakeRunner()

        self.service(runner).remove()

        self.assertFalse(self.unit_path.exists())
        self.assertEqual(runner.commands, [
            ["/usr/bin/systemctl", "--user", "disable", "--now", SERVICE_NAME],
            ["/usr/bin/systemctl", "--user", "daemon-reload"],
        ])

    def test_failed_remove_keeps_unit(self):
        self.unit_path.parent.mkdir(parents=True)
        self.unit_path.write_text("unit")
        runner = FakeRunner(
            subprocess.CompletedProcess([], 1, stdout="", stderr="Access denied")
        )

        with self.assertRaisesRegex(ServiceError, "Access denied"):
            self.service(runner).remove()

        self.assertTrue(self.unit_path.exists())

    def test_status_returns_inactive_result_without_raising(self):
        expected = subprocess.CompletedProcess([], 3, stdout="inactive\n", stderr="")
        runner = FakeRunner(expected)

        result = self.service(runner).status()

        self.assertIs(result, expected)
        self.assertEqual(result.returncode, 3)

    def test_unit_rejects_newlines_in_paths(self):
        with self.assertRaisesRegex(ServiceError, "newlines"):
            build_unit(Path("/tmp/project\ninjected"), self.python, 8765)


if __name__ == "__main__":
    unittest.main()
