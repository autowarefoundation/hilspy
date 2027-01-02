"""A system file with its charts, and the run of it."""

import json
import tempfile
import threading
import time
import zipfile
from pathlib import Path, PurePosixPath
from typing import Any

import hilspy
from hilspy import fuzz
from hilspy._hilspy import (
    _CHART_ENTRY,
    _CHART_SUFFIX,
    _build_fmu,
    _check_chart,
    _describe_network,
)

#: Trace messages kept of a run; the oldest go first.
HISTORY = 400_000
#: Seconds between two advances of the simulation.
TICK = 0.02
MAX_SPEED = 20.0
#: Seconds that a search for differences or transitions may take.
MAX_SEARCH = 600.0
#: Simulated seconds of `Project.simulate`.
MAX_SIMULATION = 600.0


def _write(path: Path, text: str) -> None:
    """Replace a file whole, so that a crash does not leave half of it."""
    part = path.with_name(f".{path.name}.part")
    part.write_text(text, encoding="utf-8")
    part.replace(path)


class Project:
    """Methods may be called from any thread."""

    def __init__(self, path: Path) -> None:
        self.path = path.resolve()
        self.directory = self.path.parent
        self._lock = threading.Lock()
        self._run: Run | None = None
        self._runs = 0

    def _model(self, name: str, suffix: str) -> Path:
        """The path of a model file, which must be inside the project."""
        parts = PurePosixPath(name).parts
        if (
            not name.endswith(suffix)
            or "\\" in name
            or ":" in name
            or not parts
            or parts[0] == "/"
            or ".." in parts
        ):
            raise ValueError(f"{name!r} is not a *{suffix} file inside {self.directory}")
        path = self.directory.joinpath(*parts)
        if not path.resolve().is_relative_to(self.directory):
            raise ValueError(f"{name!r} is outside {self.directory}")
        return path

    def load(self) -> dict[str, Any]:
        """The system, the charts of its ECUs and the networks of its buses."""
        system = json.loads(self.path.read_text(encoding="utf-8"))
        charts: dict[str, Any] = {}
        errors: dict[str, str] = {}
        references = [c.get("reference", {}) for c in system.get("compare", {}).values()]
        for ecu in [*system.get("ecus", {}).values(), *references]:
            if ecu.get("command"):  # embedded code: nothing to show or edit
                continue
            model = str(ecu.get("model", ""))
            try:
                if model.endswith(".fmu"):
                    with zipfile.ZipFile(self.directory / model) as fmu:
                        if _CHART_ENTRY in fmu.namelist():
                            charts[model] = json.loads(fmu.read(_CHART_ENTRY))
                else:
                    text = self._model(model, _CHART_SUFFIX).read_text(encoding="utf-8")
                    charts[model] = json.loads(text)
            except (OSError, ValueError, zipfile.BadZipFile) as e:
                errors[model] = str(e)
        networks = {}
        for name, bus in system.get("buses", {}).items():
            networks[name] = self.network(bus)
        return {
            "version": hilspy.__version__,
            "path": str(self.path),
            "system": system,
            "charts": charts,
            "networks": networks,
            "errors": errors,
        }

    def network(self, bus: Any) -> dict[str, Any]:
        try:
            return {"network": json.loads(_describe_network(json.dumps(bus), self.directory))}
        except (hilspy.Error, OSError, ValueError) as e:
            return {"error": str(e)}

    def save(self, system: Any, charts: dict[str, Any]) -> None:
        if not isinstance(system, dict) or not isinstance(charts, dict):
            raise ValueError("a system and its charts are needed")
        with self._lock:
            paths = {self._model(name, _CHART_SUFFIX): chart for name, chart in charts.items()}
            for path, chart in paths.items():
                path.parent.mkdir(parents=True, exist_ok=True)
                _write(path, json.dumps(chart, indent=2, ensure_ascii=False) + "\n")
            _write(self.path, json.dumps(system, indent=2, ensure_ascii=False) + "\n")

    def check(self, chart: Any) -> list[dict[str, Any]]:
        """What is wrong with a chart, its C code included."""
        problems: list[dict[str, Any]] = json.loads(_check_chart(json.dumps(chart)))
        return problems

    def build(self, chart: Any) -> bytes:
        """The FMU of a chart."""
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "chart.fmu"
            _build_fmu(json.dumps(chart), path)
            return path.read_bytes()

    def fuzz(self, ecu: str, seconds: float, seed: int) -> dict[str, Any]:
        """The report of a search for what an ECU does unlike its reference."""
        if not 0 < seconds <= MAX_SEARCH or seed < 0:
            raise ValueError(f"a search takes above 0 and at most {MAX_SEARCH:g} seconds")
        search = json.dumps({"seconds": seconds, "seed": seed})
        report = fuzz._run(self.path, search, ecu=ecu)
        if "error" in report:
            raise ValueError(report["error"])
        return report

    def replay(self, ecu: str, difference: Any) -> dict[str, Any]:
        """What the two do with the inputs of a difference: the ``trace``, and
        the differences that there are now (``failed``)."""
        report = json.dumps({"ecu": ecu, "differences": [difference]})
        with tempfile.TemporaryDirectory() as directory:
            trace = Path(directory) / "trace.jsonl"
            result = fuzz._run(self.path, report, replay=True, ecu=ecu, trace=trace)
            if "error" in result:
                raise ValueError(result["error"])
            return {"trace": trace.read_text(encoding="utf-8"), "failed": result["failed"]}

    def _chart_report(self, chart: Any, text: str, replay: bool) -> dict[str, Any]:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / f"chart{_CHART_SUFFIX}"
            path.write_text(json.dumps(chart), encoding="utf-8")
            report = fuzz._run(path, text, replay=replay)
        # Inputs that end the chart's code are a result.
        if "error" in report and "inputs" not in report:
            raise ValueError(report["error"])
        return report

    def explore(self, chart: Any, search: dict[str, Any]) -> dict[str, Any]:
        """The report of a search for inputs that make each transition of a
        chart happen (``python -m hilspy.fuzz``); of code that does not survive
        it, the ``error`` and the ``inputs``."""
        search = {"seconds": 10.0, "seed": 0, **search}
        if not 0 < float(search["seconds"]) <= MAX_SEARCH or int(search["seed"]) < 0:
            raise ValueError(f"a search takes above 0 and at most {MAX_SEARCH:g} seconds")
        return self._chart_report(chart, json.dumps(search), False)

    def replay_chart(self, chart: Any, report: Any) -> dict[str, Any]:
        """What a chart does unlike a report of `explore` (``failed``)."""
        return self._chart_report(chart, json.dumps(report), True)

    def simulate(self, inputs: list[dict[str, Any]], until: float) -> str:
        """The trace of the system from its start to `until`, as fast as it
        goes, with ``inputs`` (``at``, ``ecu``, ``set``) on the way. What runs
        stops: it would be on the same buses."""
        if not 0 < until <= MAX_SIMULATION:
            raise ValueError(f"a simulation takes above 0 and at most {MAX_SIMULATION:g} seconds")
        self.stop()
        clock = hilspy.Clock(0)
        with hilspy.open(f"ecu://{self.path}", clock=clock) as channel:
            for change in inputs:
                clock.advance_to(float(change["at"]))
                line = json.dumps({"name": str(change["ecu"]), "fields": change["set"]})
                channel.send(hilspy.Message(data=line.encode()))
            clock.advance_to(until)
            lines = []
            while (m := channel.recv(timeout=0)) is not None:
                if m.data is not None:
                    lines.append(m.data.decode())
        return "".join(lines)

    def start(self, speed: float) -> None:
        with self._lock:
            if self._run is not None:
                self._run.stop()
            self._runs += 1
            self._run = Run(self.path, self._runs, speed)

    def stop(self) -> None:
        with self._lock:
            if self._run is not None:
                self._run.stop()

    @property
    def run(self) -> "Run | None":
        return self._run


class Run:
    """A running system, on a virtual clock paced by the wall clock."""

    def __init__(self, system: Path, number: int, speed: float) -> None:
        self.number = number
        self._changed = threading.Condition()
        self._events: list[str] = []
        self._dropped = 0
        self._paused = False
        self._steps = 0.0
        self._stopping = False
        self._error: str | None = None
        self.speed(speed)
        self._clock = hilspy.Clock()
        # The JSON lines go to the page as they are.
        self._channel = hilspy.open(f"ecu://{system}", clock=self._clock)
        self._collect()
        self._thread = threading.Thread(target=self._loop, name="hilspy-studio-run", daemon=True)
        self._thread.start()

    def _collect(self) -> None:
        events = []
        while (m := self._channel.recv(timeout=0)) is not None:
            if m.data is not None:
                events.append(m.data.decode().rstrip("\n"))
        with self._changed:
            self._events += events
            if len(self._events) > HISTORY * 5 // 4:
                extra = len(self._events) - HISTORY
                del self._events[:extra]
                self._dropped += extra
            self._changed.notify_all()

    def _loop(self) -> None:
        last = time.monotonic()
        try:
            while True:
                with self._changed:
                    while self._paused and not self._steps and not self._stopping:
                        self._changed.wait()
                        last = time.monotonic()
                    if self._stopping:
                        return
                    step, self._steps = self._steps, 0.0
                    speed = self._speed
                now = time.monotonic()
                if step:
                    self._clock.advance(step)
                else:
                    # A computer too slow for the speed runs slower, not in bursts.
                    self._clock.advance(min(now - last, 5 * TICK) * speed)
                last = now
                self._collect()
                if not step:
                    time.sleep(max(0.0, TICK - (time.monotonic() - now)))
        except Exception as e:  # shown on the page
            self._error = str(e)
        finally:
            self._channel.close()
            with self._changed:
                self._stopping = True
                self._changed.notify_all()

    def speed(self, speed: float) -> None:
        if not 0 < speed <= MAX_SPEED:
            raise ValueError(f"the speed is above 0 and at most {MAX_SPEED:g}")
        with self._changed:
            self._speed = speed
            self._changed.notify_all()

    def pause(self, paused: bool) -> None:
        with self._changed:
            self._paused = paused
            self._steps = 0.0
            self._changed.notify_all()

    def step(self, seconds: float) -> None:
        if not 0 < seconds <= 60:
            raise ValueError("a step is above 0 and at most 60 seconds")
        with self._changed:
            self._paused = True
            self._steps += seconds
            self._changed.notify_all()

    def set(self, ecu: str, values: dict[str, Any]) -> None:
        line = json.dumps({"name": ecu, "fields": values})
        self._channel.send(hilspy.Message(data=line.encode()))

    def stop(self) -> None:
        with self._changed:
            self._stopping = True
            self._changed.notify_all()
        self._thread.join()

    @property
    def status(self) -> dict[str, Any]:
        return {
            "run": self.number,
            "running": not self._stopping,
            "paused": self._paused,
            "speed": self._speed,
            "error": self._error,
        }

    def events(self, since: int, timeout: float) -> tuple[int, list[str]]:
        """What happened after the first ``since`` events, and the new count."""
        with self._changed:
            if self._dropped + len(self._events) <= since and not self._stopping:
                self._changed.wait(timeout)
            events = self._events[max(0, since - self._dropped) :]
            return self._dropped + len(self._events), events
