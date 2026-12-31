"""ecu:// with embedded code (a program built with hilspy_sil.h) and a reference."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

import pytest

import hilspy

sys.path.insert(0, str(Path(__file__).parent.parent / "examples"))
import embedded_ecu

pytestmark = pytest.mark.skipif(
    os.name == "nt" or not any(map(shutil.which, ("cc", "gcc", "clang"))),
    reason="embedded code needs a Unix and a C compiler",
)


@pytest.fixture
def ecus(tmp_path: Path) -> Path:
    """The example's files, to build and change."""
    ignore = shutil.ignore_patterns("build")
    return Path(shutil.copytree(embedded_ecu.ECUS, tmp_path / "ecus", ignore=ignore))


def edit(path: Path, **changes: Any) -> dict[str, Any]:
    path /= "sil.json"
    system: dict[str, Any] = json.loads(path.read_text())
    system.update(changes)
    path.write_text(json.dumps(system))
    return system


def received(channel: hilspy.Channel) -> list[hilspy.Message]:
    out = []
    while (m := channel.recv(timeout=0)) is not None:
        out.append(m)
    return out


def test_the_right_code_is_as_its_chart(ecus: Path) -> None:
    embedded_ecu.build(ecus)
    found, frames = embedded_ecu.run(ecus)
    assert found == []
    assert frames == 1200  # every 20 ms for 24 s


@pytest.mark.parametrize(
    ("bug", "signal"),
    [(1, "Pressure"), (2, "Status"), (3, "Status"), (4, "Pressure"), (5, "Status")],
)
def test_every_bug_is_found(ecus: Path, bug: int, signal: str) -> None:
    embedded_ecu.build(ecus, bug)
    found, _ = embedded_ecu.run(ecus)
    assert found, embedded_ecu.BUGS[bug]
    first = found[0]
    assert (first.name, first["ecu"], first["kind"]) == ("ecu.mismatch", "BRAKE", "value")
    assert (first["bus"], first["message"], first["signal"]) == ("can0", "BrakeState", signal)
    # A run is repeatable.
    assert [(m.name, m.fields) for m in embedded_ecu.run(ecus)[0]] == [
        (m.name, m.fields) for m in found
    ]


def test_a_reference_of_a_chart(ecus: Path) -> None:
    """Not only embedded code is compared: here one chart with another."""
    chart = json.loads((ecus / "brake.chart.json").read_text())
    next(v for v in chart["variables"] if v["name"] == "rate")["start"] = 250.0
    (ecus / "slow.chart.json").write_text(json.dumps(chart))
    system = json.loads((ecus / "sil.json").read_text())
    system["ecus"]["BRAKE"] = {"model": "slow.chart.json", "node": "BRAKE"}
    edit(ecus, **system)
    found, frames = embedded_ecu.run(ecus)
    assert frames == 1200 and found[0]["signal"] == "Pressure"
    system["compare"]["BRAKE"]["tolerance"] = {"BrakeState.Pressure": 20.0}
    edit(ecus, **system)
    assert {m["signal"] for m in embedded_ecu.run(ecus)[0]} <= {"Status"}


def test_frames_and_log(ecus: Path) -> None:
    """The code's frames are on the bus; extended and FD ones pass unchanged."""
    (ecus / "firmware" / "main.c").write_text(
        """
        #define HILSPY_SIL_IMPLEMENTATION
        #include "hilspy_sil.h"
        int main(void) {
            hils_can_frame f;
            while (hils_tick()) {
                while (hils_can_receive(0, &f)) {
                    f.id++;
                    if (!hils_can_send(0, &f)) hils_log("not sent");
                }
                hils_log("%d ms, x=%g y=%g", (int)(hils_now_ns() / 1000000),
                         hils_input("x", -1), hils_input("y", -1));
                f.id = 0x800; f.extended = f.fd = 0; f.len = 0;
                if (hils_can_send(0, &f)) hils_log("0x800 has more than 11 bits");
            }
            return 0;
        }
        """
    )
    for name in ("brake.c", "hal_sil.c"):
        (ecus / "firmware" / name).write_text("typedef int nothing;\n")
    embedded_ecu.build(ecus)
    edit(
        ecus,
        buses={"can0": {"url": "mem://frames", "codec": "raw"}},
        ecus={"A": {"command": ["firmware/build/brake"], "step": 0.005, "start": {"x": 2.5}}},
        compare={},
    )
    clock = hilspy.Clock()
    with (
        hilspy.open(f"ecu://{ecus / 'sil.json'}", "json", clock=clock) as system,
        hilspy.open("mem://frames", clock=clock) as bus,
    ):
        bus.send(hilspy.Message(data=b"\x01\x02", id=0x100))
        bus.send(hilspy.Message(data=bytes(range(64)), id=0x1ABCDE, extended=True, fd=True))
        clock.advance(0.005)
        got = received(bus)
        assert [(m.id, m.data, m.extended, m.fd) for m in got] == [
            (0x101, b"\x01\x02", False, False),
            (0x1ABCDF, bytes(range(64)), True, True),
        ]
        system.send("A", {"x": 7})
        clock.advance(0.005)
        with pytest.raises(hilspy.Error, match="no variable"):
            system.send("A", {"y": 1})
        log = [m["message"] for m in received(system) if m.name == "ecu.log"]
        assert log == ["5 ms, x=2.5 y=-1", "10 ms, x=7 y=-1"]


@pytest.mark.parametrize(
    ("script", "error"),
    [
        ("exit 3", "ended before it began: exit status: 3"),
        ("sleep 30", r"did not call hils_tick\(\)"),
    ],
)
def test_a_program_that_does_not_start(ecus: Path, script: str, error: str) -> None:
    edit(ecus, ecus={"A": {"command": ["sh", "-c", script], "timeout": 0.3}}, compare={})
    with pytest.raises(hilspy.Error, match=error):
        hilspy.open(f"ecu://{ecus / 'sil.json'}", "json", clock=hilspy.Clock())


@pytest.mark.parametrize(
    ("code", "error"),
    [
        ("abort();", "the program ended: signal"),
        ("while (hal_time_ms() < 1000) {}", "did not end its step in time"),
    ],
)
def test_a_program_that_fails(ecus: Path, code: str, error: str) -> None:
    """It stops with a reason, the others go on, and its frames are missed."""
    main = ecus / "firmware" / "main.c"
    text = main.read_text().replace(
        "hal_wait_tick();", f"hal_wait_tick(); if (hal_time_ms() == 500) {{ {code} }}"
    )
    main.write_text("#include <stdlib.h>\n" + text)
    embedded_ecu.build(ecus)
    system = json.loads((ecus / "sil.json").read_text())
    system["ecus"]["BRAKE"]["timeout"] = 0.5
    edit(ecus, **system)
    clock = hilspy.Clock()
    with hilspy.open(f"ecu://{ecus / 'sil.json'}", "json", clock=clock) as ecu:
        start = time.monotonic()
        clock.advance(1.0)
        assert time.monotonic() - start < 10
        messages = received(ecu)
    errors = [str(m["message"]) for m in messages if m.name == "ecu.error"]
    assert len(errors) == 1 and error in errors[0], errors
    missed = [m for m in messages if m.name == "ecu.mismatch"]
    assert [m["kind"] for m in missed] == ["missing"]
    assert max(float(str(m["t"])) for m in messages if m.name == "ecu.message") > 0.9


def test_a_trace_is_needed_to_compare(ecus: Path) -> None:
    embedded_ecu.build(ecus)
    with pytest.raises(hilspy.Error, match="trace=false"):
        hilspy.open(f"ecu://{ecus / 'sil.json'}?trace=false", "json", clock=hilspy.Clock())


def test_the_example_reports_every_bug() -> None:
    script = Path(embedded_ecu.__file__)
    done = subprocess.run([sys.executable, script], capture_output=True, text=True, timeout=300)
    assert done.returncode == 0, done.stdout + done.stderr
    assert done.stdout.count("frames compared") == len(embedded_ecu.BUGS)
