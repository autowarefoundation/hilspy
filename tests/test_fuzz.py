"""hilspy.fuzz: inputs that make the transitions of a chart happen, or with
which embedded code is not as its chart."""

from __future__ import annotations

import json
import os
from pathlib import Path
from typing import Any

import pytest

import hilspy
from hilspy import fuzz
from hilspy._hilspy import _check_chart
from hilspy.examples import embedded_ecu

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


#: Ends by the number of runs, never by the time: with the same seed a search
#: does the same on a slow computer. A compiler that numbers the branches of the
#: C code in another way makes it another search, so there is much to spare.
CHART = ["--seconds", "600", "--runs", "200000"]
SYSTEM = ["--seconds", "600", "--runs", "1000"]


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
    assert fuzz.main([*arguments, *CHART, "--range", "brake=0:100"]) == 0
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
    assert fuzz.main([str(ECUS / f"{name}.chart.json"), *CHART]) == 0


def test_what_is_not_found_is_said(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    dead = chart()
    dead["transitions"][0]["guard"] = "brake * brake < -1.0"
    (tmp_path / "dead.chart.json").write_text(json.dumps(dead))
    assert fuzz.main([str(tmp_path / "dead.chart.json"), "--seconds", "600", "--runs", "200"]) == 1
    printed = capsys.readouterr().out
    assert "Auto was active, but the condition was never true" in printed
    assert "Override was never active" in printed


@pytest.mark.parametrize(
    ("action", "what"),
    [("if (key == 42) abort();", "ends the program"), ("while (key == 42) {}", "never returns")],
)
def test_code_that_does_not_survive(
    action: str, what: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(fuzz, "STUCK", 2.0)
    path, found = tmp_path / "drive.chart.json", tmp_path / "found.json"
    path.write_text(json.dumps(chart(action)))
    assert fuzz.main([str(path), *CHART, "--output", str(found)]) == 1
    report = json.loads(found.read_text())
    assert what in report["error"]
    assert 42 in [change["set"].get("key") for change in report["inputs"]]


@pytest.mark.parametrize("code", ["abort();", "while (true) {}"])
def test_a_crash_found_becomes_a_test(
    code: str, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
) -> None:
    monkeypatch.setattr(fuzz, "STUCK", 2.0)
    path, found = tmp_path / "drive.chart.json", tmp_path / "crash.json"
    # Some time after the last change of an input.
    path.write_text(json.dumps(chart(f"if (held(key == 42, 0.3)) {{ {code} }}")))
    assert fuzz.main([str(path), *CHART, "--output", str(found)]) == 1
    assert fuzz.main([str(path), "--replay", str(found)]) == 1
    assert "the chart's code" in capsys.readouterr().err
    path.write_text(json.dumps(chart()))
    assert fuzz.main([str(path), "--replay", str(found)]) == 0
    assert "1 runs replayed, 0 failed" in capsys.readouterr().out


def test_a_search_can_go_on_for_crashes(tmp_path: Path) -> None:
    path, found = tmp_path / "drive.chart.json", tmp_path / "crash.json"
    # Every transition is found at once; what the chart must never do is C too.
    checked = chart("if (brake > 99.0 && key == 7) abort();")
    checked["transitions"] = [{"from": "Auto", "to": "Override"}]
    checked["states"][1] = {"id": "Override", "during": checked["states"][0].pop("during")}
    path.write_text(json.dumps(checked))
    search = [str(path), *CHART, "--output", str(found)]
    assert fuzz.main(search) == 0
    assert fuzz.main([*search, "--thorough"]) == 1
    assert "ends the program" in json.loads(found.read_text())["error"]


def test_transitions_found_become_tests(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    path, found = tmp_path / "drive.chart.json", tmp_path / "found.json"
    path.write_text(json.dumps(chart()))
    assert fuzz.main([str(path), *CHART, "--output", str(found)]) == 0
    replay = [str(path), "--replay", str(found)]
    assert fuzz.main(replay) == 0

    def changed(old: str, new: str) -> str:
        path.write_text(json.dumps(chart()).replace(old, new))
        capsys.readouterr()
        assert fuzz.main(replay) == 1
        return capsys.readouterr().out

    assert "Auto -> Override: not taken at" in changed("10.0, 1.0", "10.0, 2.0")
    assert ", but at " in changed("10.0, 1.0", "10.0, 0.8")
    assert "the chart has no state Override" in changed("Override", "Manual")

    # A way that must not be there: it is until the chart is mended.
    report = json.loads(found.read_text())
    report["transitions"] = report["transitions"][:1]
    report["transitions"][0]["never"] = True
    found.write_text(json.dumps(report))
    assert "but never may be" in changed("", "")
    path.write_text(json.dumps(chart()).replace("10.0, 1.0", "10.0, 2.0"))
    assert fuzz.main(replay) == 0


def test_mistakes(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    wrong = chart("nothing();")
    (tmp_path / "wrong.chart.json").write_text(json.dumps(wrong))
    path = str(tmp_path / "wrong.chart.json")
    assert fuzz.main([path]) == 2
    assert "nothing" in capsys.readouterr().err
    (tmp_path / "good.chart.json").write_text(json.dumps(chart()))
    for report in ("{}", "[", '{"inputs": [{"at": 0, "set": {"horn": 1}}]}'):
        (tmp_path / "report.json").write_text(report)
        good = str(tmp_path / "good.chart.json")
        assert fuzz.main([good, "--replay", str(tmp_path / "report.json")]) == 2
        assert "the report" in capsys.readouterr().err
    for arguments in (
        [str(tmp_path / "none.chart.json")],
        [path, "--range", "brake=1"],
        [path, "--range", "brake=2:1"],
        [path, "--seconds", "0"],
        [path, "--runs", "0"],
        [path, "--replay", str(tmp_path / "none.json")],
        [path, "--replay", path, "--output", str(tmp_path / "out.json")],
        [],
    ):
        with pytest.raises(SystemExit) as e:
            fuzz.main(arguments)
        assert e.value.code == 2


embedded = pytest.mark.skipif(os.name == "nt", reason="embedded code needs a Unix")


@pytest.fixture
def ecus(tmp_path: Path) -> Path:
    return embedded_ecu.copy(tmp_path / "ecus")


@embedded
def test_the_right_code_has_no_difference(ecus: Path, capsys: pytest.CaptureFixture[str]) -> None:
    embedded_ecu.build(ecus)
    found = [ecus / "found.json", ecus / "again.json"]
    search = [str(ecus / "sil.json"), "--seconds", "600", "--runs", "100", "--output"]
    assert fuzz.main([*search, str(found[0])]) == 0
    printed = capsys.readouterr().out
    # The same search again finds the same.
    assert fuzz.main([*search, str(found[1])]) == 0
    assert found[0].read_text() == found[1].read_text()
    assert "BRAKE and its reference: 0 differences" in printed
    assert "6 of 6 transitions taken" in printed


@embedded
@pytest.mark.parametrize("bug", [1, 2, 3, 4, 5])
def test_every_bug_is_found_and_stays_mended(
    ecus: Path, bug: int, capsys: pytest.CaptureFixture[str]
) -> None:
    embedded_ecu.build(ecus, bug)
    system, found = str(ecus / "sil.json"), ecus / "found.json"
    # The high byte of the speed is lost: seen where the low one is almost 0, as
    # from 2.56 km/h, which is rare among all that the network allows.
    limits = ["--range", "VehicleState.Speed=2.5:2.7"] if bug == 2 else []
    # It ends at the first difference.
    assert fuzz.main([system, *SYSTEM, *limits, "--output", str(found)]) == 1
    difference = json.loads(found.read_text())["differences"][0]
    assert (difference["kind"], difference["message"]) == ("value", "BrakeState")
    assert fuzz.main([system, "--replay", str(found)]) == 1
    assert "FAILED at" in capsys.readouterr().out
    embedded_ecu.build(ecus)
    assert fuzz.main([system, "--replay", str(found)]) == 0


@embedded
@pytest.mark.parametrize("code", ["abort();", "for (;;) {}"])
def test_embedded_code_that_does_not_survive(ecus: Path, code: str) -> None:
    source = ecus / "firmware" / "brake.c"
    begin = "    uint8_t demand;\n"
    text = source.read_text()
    assert begin in text
    # At the speed of a train, which only the network description allows.
    text = text.replace(begin, f"{begin}    if (speed > 50000) {{ {code} }}\n")
    source.write_text("#include <stdlib.h>\n" + text)
    embedded_ecu.build(ecus)
    text = (ecus / "sil.json").read_text()
    (ecus / "sil.json").write_text(
        text.replace('"node": "BRAKE"', '"node": "BRAKE", "timeout": 0.5')
    )
    found = ecus / "found.json"
    system = str(ecus / "sil.json")
    assert fuzz.main([system, *SYSTEM, "--output", str(found)]) == 1
    [difference] = json.loads(found.read_text())["differences"]
    assert difference["kind"] == "error" and "BRAKE" in difference["error"]
    speeds = [c["set"].get("VehicleState.Speed", 0) for c in difference["inputs"]]
    assert max(speeds) > 500
    # Within what is possible there is none.
    assert fuzz.main([system, "--runs", "100", "--range", "VehicleState.Speed=0:300"]) == 0


@embedded
def test_mistakes_with_a_system(ecus: Path, capsys: pytest.CaptureFixture[str]) -> None:
    embedded_ecu.build(ecus)
    system = str(ecus / "sil.json")
    (ecus / "report.json").write_text('{"transitions": []}')
    for arguments, expected in [
        ([str(ecus / "system.json")], "the system compares no ECU"),
        ([system, "--ecu", "VCU"], "it does not name ECU VCU"),
        ([system, "--range", "horn=0:1"], "there is no input horn"),
        ([system, "--replay", str(ecus / "report.json")], "no inputs to replay"),
    ]:
        assert fuzz.main(arguments) == 2
        assert expected in capsys.readouterr().err
