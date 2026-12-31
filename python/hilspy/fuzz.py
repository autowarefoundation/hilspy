"""Look for inputs that make each transition of a state chart happen.

    python -m hilspy.fuzz ecus/vcu.chart.json
    python -m hilspy.fuzz ecus/vcu.chart.json --range speed=0:250 --output found.json

A fuzzer (LibAFL) sets the chart's inputs, those from a bus too, and keeps
what brings it further. For each transition it prints the shortest way there
it found. A transition it did not find may still be possible: search longer.

What was found can be a regression test: keep the file of --output, and run
the chart again with its inputs whenever the chart has changed.

    python -m hilspy.fuzz ecus/vcu.chart.json --replay found.json

Inputs that crashed the chart must not any more, and each transition must
happen at the same time again; with ``"never": true`` written beside its
"from" and "to" in the file, it must not happen.

The exit status is 0 if every transition was found, or all inputs replayed do
what they must; 1 if not, or if the chart's code crashes or never returns;
and 2 if there is no search or replay.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

import hilspy
from hilspy._hilspy import _explore_chart, _replay_chart

#: Seconds after which a run of the chart, some milliseconds long, is stuck.
STUCK = 10.0


def _range(text: str) -> tuple[str, tuple[float, float]]:
    name, _, limits = text.partition("=")
    low, _, high = limits.partition(":")
    try:
        limit = (float(low), float(high))
    except ValueError:
        limit = (1.0, 0.0)
    if not name or not limit[0] <= limit[1]:
        raise argparse.ArgumentTypeError(f"{text!r} is not INPUT=LOW:HIGH")
    return name, limit


def _positive(text: str) -> float:
    value = float(text)
    if not 0 < value < float("inf"):
        raise argparse.ArgumentTypeError(f"{text} is not above 0")
    return value


def _worker(directory: Path) -> None:
    """The search or replay itself, in a process that the chart's code may end."""
    try:
        chart = (directory / "chart.json").read_text(encoding="utf-8")
        run = _explore_chart if (directory / "explore.json").exists() else _replay_chart
        what = directory / ("explore.json" if run is _explore_chart else "replay.json")
        report = run(chart, what.read_text(encoding="utf-8"), directory / "current")
    except (hilspy.Error, OSError, ValueError) as e:
        report = json.dumps({"error": str(e)})
    (directory / "report.json").write_text(report, encoding="utf-8")


def explore(chart: str, search: dict[str, Any], stuck: float | None = None) -> dict[str, Any]:
    """The report of a search; of one that failed, an ``error`` and, if the
    chart's code is to blame, the ``inputs`` that show it, run ``until`` then."""
    return _run("explore", chart, json.dumps(search), stuck)


def replay(chart: str, report: str, stuck: float | None = None) -> dict[str, Any]:
    """How many runs of a report were ``replayed`` and what ``failed``; or an
    ``error`` as :func:`explore`."""
    return _run("replay", chart, report, stuck)


def _run(mode: str, chart: str, what: str, stuck: float | None) -> dict[str, Any]:
    with tempfile.TemporaryDirectory() as name:
        directory = Path(name)
        current = directory / "current"
        (directory / "chart.json").write_text(chart, encoding="utf-8")
        (directory / f"{mode}.json").write_text(what, encoding="utf-8")
        process = subprocess.Popen([sys.executable, "-m", "hilspy.fuzz", "--worker", name])
        try:
            last, since = b"", time.monotonic()
            while True:
                try:
                    status: int | None = process.wait(0.5)
                    break
                except subprocess.TimeoutExpired:
                    pass
                # Empty or missing while the chart is compiled.
                now = current.read_bytes() if current.exists() else b""
                if now != last or not now:
                    last, since = now, time.monotonic()
                elif time.monotonic() - since > (stuck or STUCK):
                    status = None
                    break
        finally:
            process.kill()
            process.wait()
        if status == 0:
            report: dict[str, Any] = json.loads(
                (directory / "report.json").read_text(encoding="utf-8")
            )
            return report
        what = "never returns" if status is None else f"ends the program (status {status})"
        try:
            run = json.loads(current.read_bytes())
            shown = {"inputs": run["inputs"], "until": run["until"]}
        except (OSError, ValueError):
            return {"error": f"the {mode} ended with status {status}"}
        return {"error": f"the chart's code {what}", **shown}


def _show(inputs: list[dict[str, Any]]) -> str:
    def values(change: dict[str, Any]) -> str:
        return ", ".join(f"{k} = {json.dumps(v)}" for k, v in change["set"].items())

    return "".join(f"\n      at {c['at']:g} s: {values(c)}" for c in inputs)


def _print(name: str, report: dict[str, Any]) -> bool:
    """Whether every transition was found."""
    if "error" in report:
        print(f"{name}: {report['error']}", file=sys.stderr)
        if "inputs" in report:
            print(f"  within {report['until']:g} s, with{_show(report['inputs'])}", file=sys.stderr)
        return False
    transitions = report["transitions"]
    found = sum(t["found"] is not None for t in transitions)
    print(f"{name}: {found} of {len(transitions)} transitions found, {report['runs']} runs")
    for k, t in enumerate(transitions):
        guard = f" [{t['guard']}]" if t["guard"] else ""
        line = f"  {k}: {t['from']} -> {t['to']}{guard}"
        if t["found"] is not None:
            print(f"{line}\n    taken at {t['found']['at']:g} s{_show(t['found']['inputs'])}")
        elif not t["was_active"]:
            print(f"{line}\n    NOT FOUND: {t['from']} was never active")
        else:
            print(
                f"{line}\n    NOT FOUND: {t['from']} was active, but the condition was never "
                "true, or another transition always came first"
            )
    return found == len(transitions)


def _replay_all(name: str, chart: str, files: list[Path]) -> int:
    worst = 0
    for file in files:
        result = replay(chart, file.read_text(encoding="utf-8"))
        title = f"{name}, {file}"
        if "error" in result:
            _print(title, result)
            worst = max(worst, 1 if "inputs" in result else 2)
            continue
        failed = result["failed"]
        print(f"{title}: {result['replayed']} runs replayed, {len(failed)} failed")
        for f in failed:
            print(f"  FAILED: {f['what']}{_show(f['inputs'])}")
        worst = max(worst, 1 if failed else 0)
    return worst


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="python -m hilspy.fuzz",
        description="Look for inputs that make each transition of a state chart happen.",
    )
    parser.add_argument("chart", type=Path, nargs="?", help="the *.chart.json file")
    parser.add_argument(
        "--seconds", type=_positive, default=10.0, help="search at most this long (default: 10)"
    )
    parser.add_argument("--runs", type=int, help="run the chart at most this often")
    parser.add_argument(
        "--length",
        type=_positive,
        default=60.0,
        help="simulated seconds of one run, at most (default: 60)",
    )
    parser.add_argument(
        "--range",
        type=_range,
        action="append",
        default=[],
        metavar="INPUT=LOW:HIGH",
        help="the values an input can have; may be repeated",
    )
    parser.add_argument(
        "--thorough",
        action="store_true",
        help="go on when every transition is found, to look for code that crashes",
    )
    parser.add_argument("--seed", type=int, default=0, help="search another way (default: 0)")
    parser.add_argument("--output", type=Path, help="write the report as JSON")
    parser.add_argument(
        "--replay",
        type=Path,
        action="append",
        metavar="FILE",
        help="do not search: run the inputs of a file of --output again; may be repeated",
    )
    parser.add_argument("--worker", type=Path, help=argparse.SUPPRESS)
    args = parser.parse_args(argv)
    if args.worker is not None:
        _worker(args.worker)
        return 0
    if args.chart is None:
        parser.error("which chart?")
    if args.seed < 0 or (args.runs is not None and args.runs < 1):
        parser.error("--seed is 0 or more, --runs 1 or more")
    if args.replay and args.output is not None:
        parser.error("--output is of a search, not of --replay")
    search = {
        "seconds": args.seconds,
        "runs": args.runs,
        "seed": args.seed,
        "thorough": args.thorough,
        "length": args.length,
        "ranges": dict(args.range),
    }
    try:
        chart = args.chart.read_text(encoding="utf-8")
        if args.replay:
            return _replay_all(str(args.chart), chart, args.replay)
        report = explore(chart, search)
        if args.output is not None:
            text = json.dumps(report, indent=2, ensure_ascii=False) + "\n"
            args.output.write_text(text, encoding="utf-8")
    except (OSError, UnicodeDecodeError) as e:
        parser.error(str(e))
    complete = _print(str(args.chart), report)
    if "error" in report and "inputs" not in report:
        return 2
    return 0 if complete else 1


if __name__ == "__main__":
    sys.exit(main())
