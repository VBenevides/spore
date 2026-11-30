"""Command line for the pig-minimal versus Spore-minimal comparison."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any

from benchmarks.pig_spore import analysis
from benchmarks.pig_spore.checkpoint import AlreadyRunning, CheckpointError
from benchmarks.pig_spore.config import (
    BenchmarkConfig,
    ConfigError,
    auth_reference,
    load_config,
    resolve_auth_file,
)
from benchmarks.pig_spore.external import CheckReport, ExternalError, preflight
from benchmarks.pig_spore.runner import (
    ResumeBlocked,
    SubprocessExecutor,
    plan_summary,
    resume_run,
    start_run,
)


def _load(args: argparse.Namespace) -> BenchmarkConfig:
    return load_config(
        args.config,
        external_repo=getattr(args, "external_repo", None),
    )


def _auth(args: argparse.Namespace, config: BenchmarkConfig) -> Path | None:
    return resolve_auth_file(config, getattr(args, "auth_file", None))


def _print_issues(title: str, items: list[str]) -> None:
    if not items:
        return
    print(f"\n{title}:")
    for item in items:
        print(f"  - {item}")


def _print_source_facts(facts: dict[str, Any]) -> None:
    external_git = facts.get("external_git") or {}
    dataset = facts.get("dataset") or {}
    external_source = facts.get("external_source") or {}
    binaries = facts.get("binaries") or {}
    print(f"  external commit: {external_git.get('commit', 'n/a')}")
    print(f"  external dirty: {external_git.get('dirty', 'n/a')}")
    print(f"  external fingerprint: {external_source.get('fingerprint', 'n/a')}")
    print(f"  dataset revision: {dataset.get('git', {}).get('commit', 'n/a')}")
    print(f"  spore sha256: {binaries.get('spore', {}).get('sha256', 'n/a')}")
    print(
        f"  pig-plugins sha256: {binaries.get('pig_plugins', {}).get('sha256', 'n/a')}"
    )


def _print_tool_facts(tools: dict[str, Any]) -> None:
    harbor = tools.get("harbor") or {}
    print("  harbor: " + str(harbor.get("version") or harbor.get("path") or "n/a"))
    print(f"  docker: {(tools.get('docker') or {}).get('path', 'n/a')}")


def _print_report(report: CheckReport) -> None:
    print("ready: " + ("yes" if report.ready else "no"))
    _print_issues("errors", report.errors)
    _print_issues("warnings", report.warnings)
    facts = report.facts
    print("\nfacts:")
    _print_source_facts(facts)
    auth = facts.get("auth") or {}
    print(f"  auth supplied: {auth.get('provided', False)}")
    _print_tool_facts(facts.get("tools") or {})


def _print_plan(summary: dict[str, Any], report: CheckReport | None) -> None:
    print(f"Experiment: {summary['experiment']}")
    print(f"Model:      {summary['provider']}/{summary['model']}")
    print(f"Reasoning:  {summary['reasoning']}")
    print(f"Harnesses:  {', '.join(summary['harnesses'])}")
    print(f"Tasks:      {len(summary['tasks'])}")
    print(f"Attempts:   {summary['attempts']} per task/harness")
    print(f"Expected:   {summary['expected_attempts']} attempts")
    print(f"External:   {summary['external_repo']}")
    print(f"Dataset:    {summary['dataset']['path']}")
    print(f"Output:     {summary['output_root']}")
    print("\nBatches:")
    for batch in summary["batches"]:
        print(
            f"  {batch['name']}: {len(batch['tasks'])} task(s), "
            f"{batch['expected_attempts']} expected attempt(s)"
        )
        for task in batch["tasks"]:
            print(f"    - {task}")
    if report is not None:
        print("\nPreflight:")
        _print_report(report)
    print("\nPlan only. No model calls were made and no paid run was started.")


def cmd_check(args: argparse.Namespace) -> int:
    config = _load(args)
    auth = _auth(args, config)
    report = preflight(
        config,
        auth_file=auth,
        require_auth=True,
        check_tools=not args.no_tools_check,
    )
    if args.json:
        print(json.dumps(report.as_dict(), indent=2, sort_keys=True))
    else:
        _print_report(report)
    return 0 if report.ready else 1


def cmd_plan(args: argparse.Namespace) -> int:
    config = _load(args)
    auth = _auth(args, config)
    report = preflight(
        config,
        auth_file=auth,
        require_auth=False,
        check_tools=not args.no_tools_check,
    )
    summary = plan_summary(config, report=report)
    if args.json:
        print(json.dumps(summary, indent=2, sort_keys=True))
    else:
        _print_plan(summary, report)
    return 0


def _require_paid_consent(args: argparse.Namespace) -> bool:
    if not args.execute:
        return False
    if not args.confirm_paid_run:
        raise ConfigError(
            "--execute requires --confirm-paid-run. This starts real model calls; "
            "the task containers must be disposable."
        )
    return True


def _execute_preflight(
    config: BenchmarkConfig, auth: Path | None, *, no_tools_check: bool
) -> CheckReport:
    report = preflight(
        config,
        auth_file=auth,
        require_auth=True,
        check_tools=not no_tools_check,
    )
    if not report.ready:
        _print_report(report)
        raise ExternalError("preflight is not ready; no paid run was started")
    return report


def cmd_run(args: argparse.Namespace) -> int:
    config = _load(args)
    auth = _auth(args, config)
    if not _require_paid_consent(args):
        report = preflight(
            config,
            auth_file=auth,
            require_auth=False,
            check_tools=not args.no_tools_check,
        )
        _print_plan(plan_summary(config, report=report), report)
        print(
            f"\nTo start a paid run, add --execute --confirm-paid-run and supply "
            f"{auth_reference(config)}.",
            file=sys.stderr,
        )
        return 0
    report = _execute_preflight(config, auth, no_tools_check=args.no_tools_check)
    if auth is None:
        print("A paid run requires an auth file.", file=sys.stderr)
        return 2
    run_dir, checkpoint = start_run(
        config,
        report=report,
        auth_file=auth,
        run_dir=args.run_dir,
        run_id=args.run_id,
        executor=SubprocessExecutor(),
    )
    print(f"Run directory: {run_dir}")
    print(f"Status: {checkpoint['status']}")
    print(
        f"Graded: {checkpoint['progress']['graded']} / "
        f"{checkpoint['progress']['expected']}"
    )
    return 0 if checkpoint["status"] == "complete" else 1


def cmd_resume(args: argparse.Namespace) -> int:
    config = _load(args)
    auth = _auth(args, config)
    if not _require_paid_consent(args):
        print(
            "Resume preview only. Add --execute --confirm-paid-run to resume the run."
        )
        return 0
    report = _execute_preflight(config, auth, no_tools_check=args.no_tools_check)
    if auth is None:
        print("A paid run requires an auth file.", file=sys.stderr)
        return 2
    checkpoint = resume_run(
        config,
        report=report,
        auth_file=auth,
        run_dir=args.run_dir,
        retry_rate_limited=args.retry_rate_limited,
        executor=SubprocessExecutor(),
    )
    print(f"Status: {checkpoint['status']}")
    print(
        f"Graded: {checkpoint['progress']['graded']} / "
        f"{checkpoint['progress']['expected']}"
    )
    return 0 if checkpoint["status"] == "complete" else 1


def cmd_analyze(args: argparse.Namespace) -> int:
    result = analysis.analyze(args.input, args.output)
    summary = result["summary"]
    print(result["report"])
    print(f"Analysis written to: {result['output']}")
    if summary["integrity_errors"]:
        return 2
    if args.require_complete and not summary["graded_complete"]:
        print(
            "error: analysis is interim; not all expected attempts are graded",
            file=sys.stderr,
        )
        return 1
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="python3 -m benchmarks.pig_spore",
        description=(
            "Compare pig-plugins minimal with Spore minimal through the external "
            "harness-benchmark checkout. The default is a no-cost plan/check."
        ),
    )
    subcommands = parser.add_subparsers(dest="command", required=True)

    def common(sub: argparse.ArgumentParser, *, external: bool = True) -> None:
        sub.add_argument(
            "--config",
            type=Path,
            default=Path(__file__).with_name("benchmark.json"),
            help="benchmark configuration JSON",
        )
        sub.add_argument(
            "--auth-file", type=Path, help="provider auth file path; never copied"
        )
        if external:
            sub.add_argument(
                "--external-repo",
                type=Path,
                help="override the external harness-benchmark checkout",
            )

    check = subcommands.add_parser("check", help="read-only preflight checks")
    common(check)
    check.add_argument("--json", action="store_true")
    check.add_argument("--no-tools-check", action="store_true")
    check.set_defaults(func=cmd_check)

    plan = subcommands.add_parser(
        "plan", help="print batches and checks without model calls"
    )
    common(plan)
    plan.add_argument("--json", action="store_true")
    plan.add_argument("--no-tools-check", action="store_true")
    plan.set_defaults(func=cmd_plan)

    run = subcommands.add_parser(
        "run", help="start a new run (paid calls need explicit gates)"
    )
    common(run)
    run.add_argument("--run-dir", type=Path)
    run.add_argument("--run-id")
    run.add_argument("--execute", action="store_true", help="start the external runner")
    run.add_argument(
        "--confirm-paid-run",
        action="store_true",
        help="acknowledge real model calls in disposable task containers",
    )
    run.add_argument("--no-tools-check", action="store_true")
    run.set_defaults(func=cmd_run)

    resume = subcommands.add_parser("resume", help="resume an incomplete run")
    common(resume)
    resume.add_argument("--run-dir", type=Path, required=True)
    resume.add_argument("--execute", action="store_true")
    resume.add_argument("--confirm-paid-run", action="store_true")
    resume.add_argument(
        "--retry-rate-limited",
        action="store_true",
        help="allow resuming a batch that recorded a rate-limit event",
    )
    resume.add_argument("--no-tools-check", action="store_true")
    resume.set_defaults(func=cmd_resume)

    analyze = subcommands.add_parser(
        "analyze", help="analyze a run directory or external state.json"
    )
    analyze.add_argument(
        "input",
        type=Path,
        help="managed run directory, or an external results directory/state.json",
    )
    analyze.add_argument("--output", type=Path)
    analyze.add_argument(
        "--require-complete",
        action="store_true",
        help="exit nonzero unless every expected attempt is graded",
    )
    analyze.set_defaults(func=cmd_analyze)
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except KeyboardInterrupt:
        print("interrupted; durable state was retained", file=sys.stderr)
        return 130
    except (
        AlreadyRunning,
        CheckpointError,
        ConfigError,
        ExternalError,
        ResumeBlocked,
        analysis.AnalysisError,
    ) as error:
        print(f"error: {error}", file=sys.stderr)
        return 2
