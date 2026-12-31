"""ecu://: virtual ECUs (FMUs built from state charts) on simulated buses."""

from __future__ import annotations

import importlib.util
import json
import os
import shutil
import subprocess
import sys
import zipfile
from pathlib import Path
from typing import Any

import pytest

import hilspy
from hilspy import Message
from hilspy._hilspy import _build_fmu, _compiler, _describe_network

ECUS = Path(hilspy.__file__).parent / "examples" / "ecus"

CC = next(filter(None, map(shutil.which, ("cc", "gcc", "clang"))), None)
ZIG = importlib.util.find_spec("ziglang")
needs_compiler = pytest.mark.skipif(
    CC is None and ZIG is None,
    reason="building an FMU from a chart needs a C compiler",
)

CHART: dict[str, Any] = {
    "name": "Lamp",
    "step": 0.01,
    "initial": "Off",
    "variables": [
        {"name": "button", "causality": "input", "type": "Boolean"},
        {"name": "count", "causality": "output", "type": "Int32"},
    ],
    "states": [{"id": "Off"}, {"id": "On", "entry": "count += 1;"}],
    "transitions": [
        {"from": "Off", "to": "On", "guard": "button"},
        {"from": "On", "to": "Off", "guard": "!button && after(0.05)"},
    ],
}


def received(channel: hilspy.Channel) -> list[Message]:
    out = []
    while (m := channel.recv(timeout=0)) is not None:
        out.append(m)
    return out


@pytest.fixture
def lamp(tmp_path: Path) -> Path:
    (tmp_path / "lamp.chart.json").write_text(json.dumps(CHART))
    system = tmp_path / "system.json"
    system.write_text(json.dumps({"ecus": {"LAMP": {"model": "lamp.chart.json"}}}))
    return system


def build_without_compiler(chart: Path, *path: Path) -> subprocess.CompletedProcess[str]:
    """Build the chart in a process that finds no compiler installed."""
    code = (
        "import sys; from hilspy._hilspy import _build_fmu; "
        "_build_fmu(open(sys.argv[1]).read(), sys.argv[1] + '.fmu')"
    )
    env = {k: v for k, v in os.environ.items() if k != "CC"} | {"PATH": ""}
    env["PYTHONPATH"] = os.pathsep.join([*map(str, path), *filter(None, sys.path)])
    command = [sys.executable, "-c", code, str(chart)]
    return subprocess.run(command, env=env, capture_output=True, text=True, timeout=300)


def test_the_compiler_is_a_command(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("CC", "ccache gcc -g")
    assert _compiler() == ["ccache", "gcc", "-g"]


@pytest.mark.skipif(CC is None or os.name == "nt", reason="needs a C compiler to stand in")
def test_ziglang_compiles_where_no_compiler_is_installed(lamp: Path, tmp_path: Path) -> None:
    package = tmp_path / "path" / "ziglang"
    package.mkdir(parents=True)
    (package / "__init__.py").touch()
    zig = package / "zig"
    zig.write_text(
        f'#!/bin/sh\n[ "$1" = cc ] || exit 1\nshift\nPATH={os.environ["PATH"]!r} exec {CC} "$@"\n'
    )
    zig.chmod(0o755)
    chart = lamp.with_name("lamp.chart.json")
    done = build_without_compiler(chart, package.parent)
    assert done.returncode == 0, done.stderr
    with zipfile.ZipFile(f"{chart}.fmu") as fmu:
        assert any(n.startswith("binaries/") for n in fmu.namelist())


def test_without_any_compiler(lamp: Path) -> None:
    done = build_without_compiler(lamp.with_name("lamp.chart.json"))
    if ZIG is None:
        assert "hilspy[ecu]" in done.stderr
    else:
        assert done.returncode == 0, done.stderr


@needs_compiler
def test_transitions_are_logged_through_fmi(lamp: Path) -> None:
    clock = hilspy.Clock()
    with hilspy.open(f"ecu://{lamp}", "json", clock=clock) as ecus:
        clock.advance(0.1)
        ecus.send("LAMP", {"button": True})
        clock.advance(0.1)
        ecus.send("LAMP", {"button": False})
        clock.advance(0.1)
        messages = received(ecus)
        with pytest.raises(hilspy.Error, match="nope"):
            ecus.send("LAMP", {"nope": 1})
        with pytest.raises(hilspy.Error, match="BULB"):
            ecus.send("BULB", {"button": True})
    log = [m for m in messages if m.name == "ecu.log"]
    assert [m["category"] for m in log] == ["logEvents"] * 2
    assert "transition 0: Off -> On [button]" in str(log[0]["message"])
    assert "transition 1: On -> Off" in str(log[1]["message"])
    assert 0.1 <= float(str(log[0]["t"])) <= 0.12
    info = next(m for m in messages if m.name == "ecu.info")
    assert info["ecu"] == "LAMP" and info["step"] == 0.01


@needs_compiler
def test_the_driver_overrides_by_holding_the_brake(tmp_path: Path) -> None:
    chart = {
        "name": "Drive",
        "step": 0.01,
        "initial": "Auto",
        "variables": [{"name": "brake", "causality": "input", "type": "Float64"}],
        "states": [{"id": "Auto"}, {"id": "Override"}],
        "transitions": [{"from": "Auto", "to": "Override", "guard": "held(brake >= 10.0, 1.0)"}],
    }
    (tmp_path / "drive.chart.json").write_text(json.dumps(chart))
    system = {"ecus": {"DRIVE": {"model": "drive.chart.json"}}}
    (tmp_path / "system.json").write_text(json.dumps(system))
    clock = hilspy.Clock()
    with hilspy.open(f"ecu://{tmp_path / 'system.json'}", "json", clock=clock) as ecus:
        # Too short, too weak, then long enough.
        for at, brake in ((1.0, 30.0), (1.5, 0.0), (2.0, 9.9), (4.0, 10.0)):
            clock.advance_to(at)
            ecus.send("DRIVE", {"brake": brake})
        clock.advance_to(7)
        log = [m for m in received(ecus) if m.name == "ecu.log"]
    assert [m["t"] for m in log] == [pytest.approx(5.01)]


@needs_compiler
def test_ecus_talk_over_a_bus() -> None:
    clock = hilspy.Clock()
    url = "mem://ecus"  # of system.json
    with (
        hilspy.open(url, f"dbc:{ECUS / 'network.dbc'}", clock=clock) as can,
        hilspy.open(f"ecu://{ECUS / 'system.json'}", "json", clock=clock) as ecus,
    ):
        ecus.send("VCU", {"ignition": True})
        ecus.send("ADAS", {"cruise": True, "set_speed": 50.0})
        clock.advance(10)
        state = [m for m in received(can) if m.name == "VehicleState"][-1]
        assert state["Mode"] == "Drive" and state["Speed"] == pytest.approx(50, abs=1)
        # The others notice when one falls silent.
        ecus.send("ADAS", {"silent": True})
        clock.advance(1)
        state = [m for m in received(can) if m.name == "VehicleState"][-1]
        assert state["Mode"] == "SafeStop"


@needs_compiler
def test_a_trace_can_be_recorded(lamp: Path, tmp_path: Path) -> None:
    clock = hilspy.Clock()
    path = tmp_path / "log.jsonl"
    with (
        hilspy.open(f"ecu://{lamp}", "json", clock=clock) as ecus,
        hilspy.open(f"file://{path}?write", "json") as log,
    ):
        ecus.send("LAMP", {"button": True})
        clock.advance(0.1)
        sent = received(ecus)
        for m in sent:
            log.send(m)
    with hilspy.open(f"file://{path}", "json") as log:
        again = [log.recv(timeout=1) for _ in sent]
    assert [m and (m.name, m.fields) for m in again] == [(m.name, m.fields) for m in sent]


@needs_compiler
def test_an_fmu_is_built_with_its_chart(tmp_path: Path) -> None:
    path = tmp_path / "lamp.fmu"
    _build_fmu(json.dumps(CHART), path)
    with zipfile.ZipFile(path) as fmu:
        names = fmu.namelist()
        assert "modelDescription.xml" in names
        assert any(n.startswith("binaries/") for n in names)
        assert "sources/chart.c" in names
        assert "logEvents" in fmu.read("modelDescription.xml").decode()


@needs_compiler
def test_what_is_wrong_with_a_chart_is_named(tmp_path: Path) -> None:
    chart = {**CHART, "transitions": [{"from": "Off", "to": "On", "guard": "knob > 1"}]}
    with pytest.raises(hilspy.Error, match="knob"):
        _build_fmu(json.dumps(chart), tmp_path / "x.fmu")
    with pytest.raises(hilspy.Error, match=r"system\.json"):
        hilspy.open(f"ecu://{tmp_path / 'system.json'}", "json")


def test_network_of_a_bus() -> None:
    bus = {"url": "mem://x", "codec": "dbc:network.dbc"}
    network = json.loads(_describe_network(json.dumps(bus), ECUS))
    assert set(network["nodes"]) == {"ADAS", "BRAKE", "VCU"}
    state = next(m for m in network["messages"] if m["name"] == "VehicleState")
    assert state["transmitters"] == ["VCU"] and state["cycle"] == 0.01
    mode = next(s for s in state["signals"] if s["name"] == "Mode")
    assert {"name": "Drive", "value": 2} in mode["choices"]
    assert _describe_network('{"url": "mem://x", "codec": "raw"}', ECUS) == "null"


def test_json_codec(mem: str) -> None:
    with hilspy.open(mem, "json") as a, hilspy.open(mem, "json") as b:
        a.send("Any", {"x": 1, "y": {"z": "é"}, "on": True})
        m = b.recv(timeout=1)
        assert m is not None and m.name == "Any"
        assert m.fields == {"x": 1, "y": {"z": "é"}, "on": True}
