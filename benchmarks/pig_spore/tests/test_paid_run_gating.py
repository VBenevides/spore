"""Offline tests that a paid benchmark run needs explicit operator consent."""

from __future__ import annotations

import io
import tempfile
import unittest
from argparse import Namespace
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

from benchmarks.pig_spore import cli
from benchmarks.pig_spore.config import ConfigError, load_config
from benchmarks.pig_spore.external import CheckReport, ExternalError
from benchmarks.pig_spore.runner import plan_summary, start_run
from support import base_config, write_json


class PaidRunGatingTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.config_path = write_json(self.root / "benchmark.json", base_config())
        self.config = load_config(self.config_path)
        self.args = Namespace(
            config=self.config_path,
            auth_file=None,
            execute=False,
            confirm_paid_run=False,
            no_tools_check=True,
            run_dir=self.root / "run",
            run_id=None,
            retry_rate_limited=False,
        )

    def test_execute_requires_the_confirm_paid_run_flag(self) -> None:
        args = Namespace(execute=True, confirm_paid_run=False)
        with self.assertRaises(ConfigError) as raised:
            cli._require_paid_consent(args)
        self.assertIn("--confirm-paid-run", str(raised.exception))

        args.confirm_paid_run = True
        self.assertTrue(cli._require_paid_consent(args))

    def test_without_execute_is_only_a_preview_even_when_confirmed(self) -> None:
        args = Namespace(execute=False, confirm_paid_run=True)
        self.assertFalse(cli._require_paid_consent(args))

    def test_run_command_refuses_execute_without_confirmation_before_preflight(
        self,
    ) -> None:
        self.args.execute = True
        self.args.confirm_paid_run = False
        with (
            mock.patch.object(cli, "preflight") as preflight,
            mock.patch.object(cli, "start_run") as start_run,
            self.assertRaises(ConfigError),
        ):
            cli.cmd_run(self.args)
        preflight.assert_not_called()
        start_run.assert_not_called()

    def test_resume_command_refuses_execute_without_confirmation_before_preflight(
        self,
    ) -> None:
        self.args.execute = True
        self.args.confirm_paid_run = False
        with (
            mock.patch.object(cli, "preflight") as preflight,
            mock.patch.object(cli, "resume_run") as resume_run,
            self.assertRaises(ConfigError),
        ):
            cli.cmd_resume(self.args)
        preflight.assert_not_called()
        resume_run.assert_not_called()

    def test_a_run_preview_reports_the_plan_and_never_starts_a_run(self) -> None:
        self.args.execute = False
        self.args.confirm_paid_run = True
        self.args.no_tools_check = False
        report = CheckReport(warnings=["preview warning"])
        stdout = io.StringIO()
        stderr = io.StringIO()
        with (
            mock.patch.object(cli, "preflight", return_value=report) as preflight,
            mock.patch.object(cli, "_print_plan") as print_plan,
            mock.patch.object(cli, "start_run") as start_run,
            redirect_stdout(stdout),
            redirect_stderr(stderr),
        ):
            status = cli.cmd_run(self.args)

        self.assertEqual(status, 0)
        start_run.assert_not_called()
        preflight.assert_called_once()
        _, kwargs = preflight.call_args
        self.assertIs(kwargs["require_auth"], False)
        self.assertIs(kwargs["check_tools"], True)
        print_plan.assert_called_once()
        self.assertIn("To start a paid run", stderr.getvalue())

    def test_start_run_refuses_a_preflight_that_is_not_ready(self) -> None:
        run_dir = self.root / "not-ready-run"
        auth_file = self.root / "auth.json"
        auth_file.write_text("{}")
        report = CheckReport(errors=["missing binary"])

        with self.assertRaises(ExternalError) as raised:
            start_run(
                self.config,
                report=report,
                auth_file=auth_file,
                run_dir=run_dir,
            )
        self.assertIn("preflight is not ready", str(raised.exception))
        self.assertFalse(run_dir.exists())

    def test_start_run_refuses_a_missing_auth_file_before_creating_the_run(
        self,
    ) -> None:
        run_dir = self.root / "missing-auth-run"
        with self.assertRaises(ConfigError) as raised:
            start_run(
                self.config,
                report=CheckReport(),
                auth_file=None,  # type: ignore[arg-type]
                run_dir=run_dir,
            )
        self.assertIn("auth file is required", str(raised.exception))
        self.assertFalse(run_dir.exists())

    def test_the_plan_never_claims_a_paid_run_started(self) -> None:
        summary = plan_summary(self.config)
        self.assertIs(summary["paid_run_started"], False)
        self.assertEqual(summary["expected_attempts"], self.config.expected_attempts)

        with_report = plan_summary(self.config, report=CheckReport(warnings=["w"]))
        self.assertIs(with_report["paid_run_started"], False)
        self.assertTrue(with_report["ready"])


if __name__ == "__main__":
    unittest.main()
