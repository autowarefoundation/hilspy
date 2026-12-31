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
from hilspy.examples import embedded_ecu

pytestmark = pytest.mark.skipif(
    os.name == "nt" or not any(map(shutil.which, ("cc", "gcc", "clang"))),
    reason="embedded code needs a Unix and a C compiler",
)


@pytest.fixture
def ecus(tmp_path: Path) -> Path:
    """The example's files, to build and change."""
    return embedded_ecu.copy(tmp_path / "ecus")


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


def program(ecus: Path, body: str) -> None:
    """Build a program of its own in place of the brake: `body` runs in every step."""
    (ecus / "firmware" / "main.c").write_text(
        f"""
        #define HILSPY_SIL_IMPLEMENTATION
        #include "hilspy_sil.h"
        int main(void) {{
            while (hils_tick()) {{ {body} }}
            return 0;
        }}
        """
    )
    for name in ("brake.c", "hal_sil.c"):
        (ecus / "firmware" / name).write_text("typedef int nothing;\n")
    embedded_ecu.build(ecus)


def test_frames_of_other_buses(ecus: Path) -> None:
    """LIN, FlexRay and bytes, each on a bus of its own, sent back changed."""
    program(
        ecus,
        """
        hils_lin_frame lin;
        hils_flexray_frame fr;
        static uint8_t bytes[65536];
        long n;
        while (hils_lin_receive(0, &lin)) {
            lin.id++;
            lin.data[0] = lin.checksum_bad;
            hils_lin_send(0, &lin);
        }
        while (hils_flexray_receive(1, &fr)) {
            fr.slot++;
            hils_flexray_send(1, &fr);
        }
        while ((n = hils_receive(2, bytes, sizeof bytes)) >= 0) hils_send(2, bytes, (size_t)n);
        /* A buffer that is too small gets the rest in the next call. */
        while ((n = hils_receive(3, bytes, 2)) >= 0) hils_log("%ld", n);
        """,
    )
    names = ["lin", "flexray", "udp", "serial"]
    edit(
        ecus,
        buses={n: {"url": f"mem://other-{n}", "codec": "raw"} for n in names},
        ecus={"A": {"command": ["firmware/build/brake"], "buses": names}},
        compare={},
    )
    clock = hilspy.Clock()
    path = f"ecu://{ecus / 'sil.json'}"
    lin, flexray, udp, serial = (hilspy.open(f"mem://other-{n}", clock=clock) for n in names)
    with hilspy.open(path, "json", clock=clock) as system, lin, flexray, udp, serial:
        lin.send(hilspy.Message(data=b"\xff\x02", id=0x10, bus="lin"))
        lin.send(hilspy.Message(data=b"\xff", id=0x11, enhanced=False, checksum=0x12))
        flexray.send(hilspy.Message(data=bytes(254), id=2046, cycle=63, channel="AB"))
        big = bytes(range(256)) * 200
        for data in (b"", b"one", big):
            udp.send(hilspy.Message(data=data))
        serial.send(hilspy.Message(data=b"12345"))
        clock.advance(0.01)
        a, b = received(lin)
        good = hilspy.Message(data=b"\x00\x02", id=0x11, bus="lin")
        assert (a.id, a.data, a.enhanced, a.checksum) == (0x11, good.data, True, good.checksum)
        assert (b.id, b.data, b.enhanced) == (0x12, b"\x01", False)
        (f,) = received(flexray)
        assert (f.id, f.cycle, f.channel, f.data) == (2047, 63, "AB", bytes(254))
        assert [m.data for m in received(udp)] == [b"", b"one", big]
        messages = received(system)
        assert [m["message"] for m in messages if m.name == "ecu.log"] == ["2", "2", "1"]
        assert not [m for m in messages if m.name == "ecu.error"]


def compare_with_chart(
    ecus: Path, body: str, bus: dict[str, Any], node: str | None, variables: list[dict[str, Any]]
) -> str:
    """A program and, as its reference, a chart that copies its input."""
    program(ecus, body)
    (source, target) = (v["name"] for v in variables)
    chart = {
        "name": "Copy",
        "step": 0.01,
        "initial": "On",
        "variables": variables,
        "states": [{"id": "On", "during": f"{target} = {source}"}],
    }
    (ecus / "copy.chart.json").write_text(json.dumps(chart))
    ecu: dict[str, Any] = {
        "command": ["firmware/build/brake"],
        "start": {"x": 0} if source == "x" else {},
    } | ({"node": node} if node else {})
    edit(
        ecus,
        buses={"bus": bus},
        ecus={"A": ecu},
        compare={"A": {"reference": {"model": "copy.chart.json"}}},
    )
    return f"ecu://{ecus / 'sil.json'}"


@pytest.mark.parametrize("wrong", [False, True])
def test_compare_on_lin(ecus: Path, wrong: bool) -> None:
    fibex = f"fibex:{Path(__file__).parent / 'data' / 'lin_flexray.xml'}"
    body = """
        static unsigned tick;
        static uint8_t level;
        hils_lin_frame f;
        while (hils_lin_receive(0, &f))
            if (f.id == 16) level = f.data[0]; /* 0.5 % */
        if (tick++ % 4 == 0) {
            hils_lin_frame s = {17, 1, 0, 2, {0, 0}};
            s.data[0] = (uint8_t)(LEVEL); /* 0.1 A */
            hils_lin_send(0, &s);
        }
    """.replace("LEVEL", "level * 5 & 0x7f" if wrong else "level * 5")
    url = compare_with_chart(
        ecus,
        body,
        {"url": "mem://sil-lin", "codec": fibex, "options": {"channel": "Lin", "strict": False}},
        "Lamp",
        [
            {"name": "LightCmd.Brightness", "causality": "input", "type": "Float64"},
            {"name": "LightStatus.Current", "causality": "output", "type": "Float64"},
        ],
    )
    clock = hilspy.Clock()
    with (
        hilspy.open(url, "json", clock=clock) as system,
        hilspy.open("mem://sil-lin", fibex, channel="Lin", ecu="Bcm", clock=clock) as master,
    ):
        for level in (10, 20):
            master.send("LightCmd", {"Brightness": level, "Mode": 1})
            clock.advance(1)
        messages = received(system)
        status = received(master)
    assert {m.name for m in status} == {"LightStatus"} and len(status) == 50
    assert [m["frames"] for m in messages if m.name == "ecu.compare"][-1] == 50
    assert not [m for m in messages if m.name == "ecu.error"]
    found = [(m["message"], m["signal"]) for m in messages if m.name == "ecu.mismatch"]
    assert found == ([("LightStatus", "Current")] if wrong else [])


@pytest.mark.parametrize("wrong", [False, True])
def test_compare_someip_on_udp(ecus: Path, wrong: bool, free_port: int) -> None:
    """A notification of SOME/IP, sent as UDP datagrams, when an input changes."""
    someip = f"someip:{Path(__file__).parent / 'data' / 'someip.xml'}"
    body = """
        static int last = -1;
        static uint8_t session;
        int mode = (int)hils_input("x", 0);
        if (mode != last) {
            uint8_t m[17] = {0x12, 0x34, 0x80, 0x02, 0, 0, 0, 9, 0, 0, 0, 0, 1, 1, 2, 0, 0};
            m[11] = ++session;
            m[16] = MODE;
            hils_send(0, m, sizeof m);
            last = mode;
        }
    """.replace("MODE", "0" if wrong else "(uint8_t)mode")
    url = compare_with_chart(
        ecus,
        body,
        {"url": f"udp://127.0.0.1:{free_port}", "codec": someip},
        None,
        [
            {"name": "x", "causality": "input", "type": "Float64"},
            {
                "name": "VehicleService.changed_Mode_field.Mode",
                "causality": "output",
                "type": "Int32",
            },
        ],
    )
    chart = json.loads((ecus / "copy.chart.json").read_text())
    chart["states"][0]["during"] = "VehicleService.changed_Mode_field.Mode = int(x)"
    (ecus / "copy.chart.json").write_text(json.dumps(chart))
    clock = hilspy.Clock()
    with (
        hilspy.open(f"udp://127.0.0.1:{free_port}?listen", someip) as other,
        hilspy.open(url, "json", clock=clock) as system,
    ):
        clock.advance(0.5)
        system.send("A", {"x": 2})
        clock.advance(0.5)
        first, second = other.recv(timeout=5), other.recv(timeout=5)
        messages = received(system)
    assert first is not None and second is not None
    assert second.name == "VehicleService.changed_Mode_field" and second["session_id"] == 2
    assert [m["frames"] for m in messages if m.name == "ecu.compare"] == [2]
    assert not [m for m in messages if m.name == "ecu.error"]
    found = [m["signal"] for m in messages if m.name == "ecu.mismatch"]
    assert found == (["Mode"] if wrong else [])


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


def example(directory: Path, *args: str) -> subprocess.CompletedProcess[str]:
    """Run it as a user of the installed package does, from any directory."""
    command = [sys.executable, "-m", "hilspy.examples.embedded_ecu", *args]
    return subprocess.run(command, cwd=directory, capture_output=True, text=True, timeout=300)


def test_the_example_copies_its_files(tmp_path: Path) -> None:
    assert example(tmp_path, "--copy", "mine").returncode == 0
    assert embedded_ecu.run(tmp_path / "mine") == ([], 1200)
    again = example(tmp_path, "--copy", "mine")
    assert again.returncode != 0 and "exists already" in again.stderr


def test_the_example_reports_every_bug(tmp_path: Path) -> None:
    done = example(tmp_path)
    assert done.returncode == 0, done.stdout + done.stderr
    assert list(tmp_path.iterdir()) == []
    assert done.stdout.count("frames compared") == len(embedded_ecu.BUGS)
