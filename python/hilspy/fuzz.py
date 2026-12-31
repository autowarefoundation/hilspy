"""Look for inputs that show something, with a fuzzer (LibAFL).

    python -m hilspy.fuzz ecus/sil.json          # embedded code against its chart
    python -m hilspy.fuzz ecus/vcu.chart.json    # a chart alone

Of a system file, an ECU that is compared with a reference (``compare``) runs
beside it, and the search is for inputs with which the two do not do the same:
then one of them is wrong. In place of the other ECUs it sends the messages of
the bus. It ends at the first difference (--thorough: it looks for more).

Of a chart, the search is for the inputs that make each transition happen, and
for code that crashes. It ends when all are found (--thorough: it goes on).
What it does not find may still be possible: search longer.

What was found can be a regression test: keep the file of --output, and run
its inputs again whenever something has changed.

    python -m hilspy.fuzz ecus/sil.json --output found.json
    python -m hilspy.fuzz ecus/sil.json --replay found.json

There must be no difference then; inputs that crashed a chart must not any
more, and its transitions must happen at the same time again; with ``"never":
true`` written beside its "from" and "to" in the file, one must not happen.

The exit status is 0 if there was no difference, if every transition of the
chart was found, or if all inputs replayed do what they must; 1 if not, or if
the chart's code crashes or never returns; and 2 if there is no search or
replay.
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
from hilspy._hilspy import (
    _CHART_SUFFIX,
    _explore_chart,
    _explore_system,
    _replay_chart,
    _replay_system,
)

#: Seconds after which a run, some milliseconds long, is stuck. Embedded code
#: has the ``timeout`` of the system file for a step, and is ended then.
STUCK = 10.0
STUCK_SYSTEM = 60.0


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
    current = directory / "current"
    try:
        job = json.loads((directory / "job.json").read_text(encoding="utf-8"))
        model, ecu, text = Path(job["model"]), job["ecu"], job["text"]
        if model.name.endswith(_CHART_SUFFIX):
            run = _replay_chart if job["replay"] else _explore_chart
            report = run(model.read_text(encoding="utf-8"), text, current)
        elif job["replay"]:
            report = _replay_system(model, ecu, text, current, job["trace"])
        else:
            report = _explore_system(model, ecu, text, current)
    except (hilspy.Error, OSError, ValueError) as e:
        report = json.dumps({"error": str(e)})
    (directory / "report.json").write_text(report, encoding="utf-8")


def _run(
    model: Path,
    text: str,
    *,
    replay: bool = False,
    ecu: str | None = None,
    trace: Path | None = None,
) -> dict[str, Any]:
    """The report of a search (`text`: how) or replay (`text`: a report); of one
    that failed, an ``error`` and, if the chart's code is to blame, the ``inputs``
    that show it, run ``until`` then. What the ECUs of a system do in a replay
    goes to the file `trace`, as the JSON lines of ``ecu://``."""
    stuck = STUCK if model.name.endswith(_CHART_SUFFIX) else STUCK_SYSTEM
    with tempfile.TemporaryDirectory() as name:
        directory = Path(name)
        current = directory / "current"
        job = {"model": str(model), "ecu": ecu, "text": text, "replay": replay}
        job["trace"] = None if trace is None else str(trace)
        (directory / "job.json").write_text(json.dumps(job), encoding="utf-8")
        process = subprocess.Popen(
            [sys.executable, "-m", "hilspy.fuzz", "--worker", name],
            stdout=subprocess.DEVNULL,  # what embedded code prints, in every run
        )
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
                elif time.monotonic() - since > stuck:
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
            return {"error": f"the search ended with status {status}"}
        return {"error": f"the chart's code {what}", **shown}


def _inputs(inputs: list[dict[str, Any]]) -> str:
    def values(change: dict[str, Any]) -> str:
        return ", ".join(f"{k} = {json.dumps(v)}" for k, v in change["set"].items())

    return "".join(f"\n      at {c['at']:g} s: {values(c)}" for c in inputs)


def _difference(d: dict[str, Any]) -> str:
    if d["kind"] == "error":
        text = d["error"]
    elif d["kind"] == "value":
        text = f"{d['message']}.{d['signal']} is {d['actual']}, not {d['expected']}"
    elif d["kind"] == "missing":
        text = f"{d['message']} is not sent, but the reference sends it"
    else:
        text = f"{d['message']} is sent, but not by the reference"
    return f"at {d['at']:g} s: {text}"


def _print_error(name: str, report: dict[str, Any]) -> int:
    print(f"{name}: {report['error']}", file=sys.stderr)
    if "inputs" not in report:
        return 2
    print(f"  within {report['until']:g} s, with{_inputs(report['inputs'])}", file=sys.stderr)
    return 1


def _print_chart(name: str, report: dict[str, Any]) -> int:
    transitions = report["transitions"]
    found = sum(t["found"] is not None for t in transitions)
    print(f"{name}: {found} of {len(transitions)} transitions found, {report['runs']} runs")
    for k, t in enumerate(transitions):
        print(f"  {_transition(k, t)}")
        if t["found"] is not None:
            print(f"    taken at {t['found']['at']:g} s{_inputs(t['found']['inputs'])}")
        elif not t["was_active"]:
            print(f"    NOT FOUND: {t['from']} was never active")
        else:
            print(
                f"    NOT FOUND: {t['from']} was active, but the condition was never "
                "true, or another transition always came first"
            )
    return int(found < len(transitions))


def _transition(k: int, t: dict[str, Any]) -> str:
    guard = f" [{t['guard']}]" if t["guard"] else ""
    return f"{k}: {t['from']} -> {t['to']}{guard}"


def _print_system(name: str, report: dict[str, Any]) -> int:
    differences, transitions = report["differences"], report["transitions"]
    taken = sum(t["taken"] for t in transitions)
    print(
        f"{name}: {report['ecu']} and its reference: {len(differences)} differences, "
        f"{report['runs']} runs, {report['frames']} frames compared, "
        f"{taken} of {len(transitions)} transitions taken"
    )
    for d in differences:
        print(f"  DIFFERENT {_difference(d)}\n    with{_inputs(d['inputs'])}")
    if differences:
        return 1
    # The search was not cut short: these were not compared.
    for k, t in enumerate(transitions):
        if not t["taken"]:
            print(f"  NOT COMPARED {_transition(k, t)}: never taken")
    if not report["frames"]:
        print(f"{name}: no frame was compared", file=sys.stderr)
        return 2
    return 0


def _replay_all(model: Path, files: list[Path], ecu: str | None) -> int:
    worst = 0
    for file in files:
        result = _run(model, file.read_text(encoding="utf-8"), replay=True, ecu=ecu)
        title = f"{model}, {file}"
        if "error" in result:
            worst = max(worst, _print_error(title, result))
            continue
        failed = result["failed"]
        print(f"{title}: {result['replayed']} runs replayed, {len(failed)} failed")
        for f in failed:
            what = f["what"] if "what" in f else _difference(f)
            print(f"  FAILED {what}{_inputs(f['inputs'])}")
        worst = max(worst, int(bool(failed)))
    return worst


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="python -m hilspy.fuzz",
        description="Look for inputs with which an ECU is not as its reference, "
        "or that make each transition of a state chart happen.",
    )
    parser.add_argument(
        "model", type=Path, nargs="?", help="a system file with `compare`, or a *.chart.json"
    )
    parser.add_argument("--ecu", help="of a system that compares several: which one")
    parser.add_argument(
        "--seconds",
        type=_positive,
        help="search at most this long (default: 30; of a chart alone 10)",
    )
    parser.add_argument("--runs", type=int, help="run at most this often")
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
        help="use all the time: look for more differences, or for code that crashes",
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
    if args.model is None:
        parser.error("which system or chart?")
    if args.seed < 0 or (args.runs is not None and args.runs < 1):
        parser.error("--seed is 0 or more, --runs 1 or more")
    if args.replay and args.output is not None:
        parser.error("--output is of a search, not of --replay")
    is_chart = args.model.name.endswith(_CHART_SUFFIX)
    if args.ecu is not None and is_chart:
        parser.error("--ecu is for a system file")
    search = {
        "seconds": args.seconds or (10.0 if is_chart else 30.0),
        "runs": args.runs,
        "seed": args.seed,
        "thorough": args.thorough,
        "length": args.length,
        "ranges": dict(args.range),
    }
    name = str(args.model)
    try:
        args.model.read_bytes()  # a mistake of the command line, if it fails
        if args.replay:
            return _replay_all(args.model, args.replay, args.ecu)
        report = _run(args.model, json.dumps(search), ecu=args.ecu)
        if args.output is not None:
            text = json.dumps(report, indent=2, ensure_ascii=False) + "\n"
            args.output.write_text(text, encoding="utf-8")
    except (OSError, UnicodeDecodeError) as e:
        parser.error(str(e))
    if "error" in report:
        return _print_error(name, report)
    return (_print_chart if is_chart else _print_system)(name, report)


if __name__ == "__main__":
    sys.exit(main())
