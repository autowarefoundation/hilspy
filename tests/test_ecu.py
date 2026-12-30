"""ecu://: virtual ECUs (FMUs built from state charts) on simulated buses."""

from __future__ import annotations

import json
import os
import shutil
import zipfile
from pathlib import Path
from typing import Any

import pytest

import hilspy
from hilspy import Message
from hilspy._hilspy import _build_fmu, _describe_network

ECUS = Path(__file__).parent.parent / "examples" / "ecus"

needs_compiler = pytest.mark.skipif(
    not any(shutil.which(c) for c in ("cc", "gcc", "clang")) or os.name == "nt",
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
    "states": [{"id": "Off"}, {"id": "On", "entry": "count += 1"}],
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
def test_ecus_talk_over_a_bus() -> None:
    clock = hilspy.Clock()
    url = "mem://ecus"  # of examples/ecus/system.json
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
