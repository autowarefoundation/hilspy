"""hilspy.fuzz: inputs that make the transitions of a chart happen."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import pytest

import hilspy
from hilspy import fuzz
from hilspy._hilspy import _check_chart

ECUS = Path(hilspy.__file__).parent / "examples" / "ecus"


@pytest.fixture(autouse=True)
def compiler() -> None:
    chart = {"name": "Probe", "step": 1, "initial": "A", "states": [{"id": "A"}]}
    try:
        _check_chart(json.dumps(chart))
    except hilspy.Error as e:
        if "needs a C compiler" not in str(e):
            raise
        pytest.skip(str(e))


def chart(action: str = "") -> dict[str, Any]:
    return {
        "name": "Drive",
        "step": 0.01,
        "initial": "Auto",
        "variables": [
            {"name": "brake", "causality": "input", "type": "Float64"},
            {"name": "key", "causality": "input", "type": "Int32"},
        ],
        "states": [{"id": "Auto", "during": action}, {"id": "Override"}, {"id": "Locked"}],
        "transitions": [
            {"from": "Auto", "to": "Override", "guard": "held(brake >= 10.0, 1.0)"},
            {"from": "Override", "to": "Locked", "guard": "key == 42 && after(0.5)"},
        ],
    }


def test_the_inputs_found_do_it_in_a_simulation(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    (tmp_path / "drive.chart.json").write_text(json.dumps(chart()))
    output = tmp_path / "found.json"
    arguments = [str(tmp_path / "drive.chart.json"), "--output", str(output)]
    assert fuzz.main([*arguments, "--seconds", "60", "--range", "brake=0:100"]) == 0
    printed = capsys.readouterr().out
    assert "2 of 2 transitions found" in printed and "brake = 10" in printed

    (tmp_path / "system.json").write_text(
        json.dumps({"ecus": {"DRIVE": {"model": "drive.chart.json"}}})
    )
    for k, transition in enumerate(json.loads(output.read_text())["transitions"]):
        found = transition["found"]
        clock = hilspy.Clock(0)
        with hilspy.open(f"ecu://{tmp_path / 'system.json'}", "json", clock=clock) as ecus:
            for change in found["inputs"]:
                clock.advance_to(change["at"])
                ecus.send("DRIVE", change["set"])
            clock.advance_to(found["at"] + 0.02)
            log = []
            while (m := ecus.recv(timeout=0)) is not None:
                if m.name == "ecu.log":
                    log.append(str(m["message"]))
        assert f"transition {k}:" in log[-1]
        assert float(log[-1].split()[0].removeprefix("t=")) == pytest.approx(found["at"], abs=0.011)


@pytest.mark.parametrize("name", ["adas", "brake", "vcu"])
def test_the_examples_have_no_dead_transition(name: str) -> None:
    assert fuzz.main([str(ECUS / f"{name}.chart.json"), "--seconds", "60"]) == 0


def test_what_is_not_found_is_said(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    dead = chart()
    dead["transitions"][0]["guard"] = "brake * brake < -1.0"
    (tmp_path / "dead.chart.json").write_text(json.dumps(dead))
    assert fuzz.main([str(tmp_path / "dead.chart.json"), "--runs", "200"]) == 1
    printed = capsys.readouterr().out
    assert "Auto was active, but the condition was never true" in printed
    assert "Override was never active" in printed


@pytest.mark.parametrize(
    ("action", "what"),
    [("if (key == 42) abort();", "ends the program"), ("while (key == 42) {}", "never returns")],
)
def test_code_that_does_not_survive(action: str, what: str) -> None:
    report = fuzz.explore(json.dumps(chart(action)), {"seconds": 60}, stuck=2.0)
    assert what in report["error"]
    assert 42 in [change["set"].get("key") for change in report["inputs"]]


def test_mistakes(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    wrong = chart("nothing();")
    (tmp_path / "wrong.chart.json").write_text(json.dumps(wrong))
    path = str(tmp_path / "wrong.chart.json")
    assert fuzz.main([path]) == 2
    assert "nothing" in capsys.readouterr().err
    for arguments in (
        [str(tmp_path / "none.chart.json")],
        [path, "--range", "brake=1"],
        [path, "--range", "brake=2:1"],
        [path, "--seconds", "0"],
        [path, "--runs", "0"],
        [],
    ):
        with pytest.raises(SystemExit) as e:
            fuzz.main(arguments)
        assert e.value.code == 2
