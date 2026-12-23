import io
import subprocess
import unittest
from contextlib import redirect_stderr, redirect_stdout
from unittest import mock

from duplicate_finder.__main__ import main
from duplicate_finder.service import ServiceError


class CliTests(unittest.TestCase):
    def test_default_command_still_runs_in_foreground(self):
        with mock.patch("duplicate_finder.__main__.run") as run:
            result = main(["--port", "9000", "--open"])

        self.assertEqual(result, 0)
        run.assert_called_once_with(9000, True)

    def test_service_install_uses_selected_port(self):
        output = io.StringIO()
        with mock.patch("duplicate_finder.__main__.run") as run, mock.patch(
            "duplicate_finder.__main__.SystemdUserService"
        ) as service_class, redirect_stdout(output):
            service_class.return_value.install.return_value = "http://127.0.0.1:9000"
            result = main(["--service", "install", "--port", "9000"])

        self.assertEqual(result, 0)
        service_class.return_value.install.assert_called_once_with(9000)
        run.assert_not_called()
        self.assertIn("installed and started", output.getvalue())
        self.assertIn("journalctl --user", output.getvalue())

    def test_service_remove(self):
        output = io.StringIO()
        with mock.patch("duplicate_finder.__main__.SystemdUserService") as service_class, redirect_stdout(output):
            result = main(["--service", "remove"])

        self.assertEqual(result, 0)
        service_class.return_value.remove.assert_called_once_with()
        self.assertIn("disabled and removed", output.getvalue())

    def test_service_status_preserves_systemctl_exit_code(self):
        output = io.StringIO()
        with mock.patch("duplicate_finder.__main__.SystemdUserService") as service_class, redirect_stdout(output):
            service_class.return_value.status.return_value = subprocess.CompletedProcess(
                [], 3, stdout="inactive\n", stderr=""
            )
            result = main(["--service", "status"])

        self.assertEqual(result, 3)
        self.assertEqual(output.getvalue(), "inactive\n")

    def test_service_errors_have_a_clean_cli_error(self):
        errors = io.StringIO()
        with mock.patch("duplicate_finder.__main__.SystemdUserService") as service_class, redirect_stderr(errors):
            service_class.return_value.install.side_effect = ServiceError("systemctl unavailable")
            result = main(["--service", "install"])

        self.assertEqual(result, 1)
        self.assertIn("Service error: systemctl unavailable", errors.getvalue())

    def test_browser_open_is_rejected_for_service_mode(self):
        with self.assertRaises(SystemExit) as caught, redirect_stderr(io.StringIO()):
            main(["--service", "install", "--open"])
        self.assertEqual(caught.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
