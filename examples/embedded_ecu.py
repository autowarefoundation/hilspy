"""Find bugs in embedded code by running it as an ECU next to its reference.

    uv run python examples/embedded_ecu.py             # the right code, then five bugs
    uv run python examples/embedded_ecu.py --bug 3     # one of them, every difference

examples/ecus/firmware is the C code of a brake ECU. Built for this computer,
with hal_sil.c in place of its board functions, it brakes in the simulation of
examples/ecus/sil.json. hilspy gives the state chart brake.chart.json the same
frames and inputs, and reports where the code sends something else.
"""

from __future__ import annotations

import argparse
import os
import shlex
import subprocess
import sys
from pathlib import Path

import hilspy

ECUS = Path(__file__).parent / "ecus"
HEADER = Path(hilspy.__file__).parent / "include"  # hilspy_sil.h

# (when, the ECU's inputs)
SCENARIO: list[tuple[float, str, dict[str, float | bool]]] = [
    (0.5, "VCU", {"ignition": True}),
    (1.0, "ADAS", {"cruise": True, "set_speed": 60.0}),
    (8.0, "ADAS", {"obstacle": 20.0}),  # an emergency stop
    (12.0, "ADAS", {"obstacle": 200.0}),
    (18.0, "ADAS", {"obstacle": 15.0}),  # another, and the requests stop
    (18.4, "ADAS", {"silent": True}),
    (20.0, "BRAKE", {"broken": True}),  # the pressure sensor fails, twice
    (20.2, "BRAKE", {"broken": False}),
    (22.0, "BRAKE", {"broken": True}),
    (22.2, "BRAKE", {"broken": False}),
]
END = 24.0

BUGS = [
    "none: the right code",
    "the request's timeout is ten times too long",
    "the high byte of the speed is lost",
    "the fault timer starts only once",
    "the pressure wraps around below zero",
    "the status is one bit off in the frame",
]


def build(ecus: Path = ECUS, bug: int = 0) -> None:
    """Compile the firmware for this computer."""
    firmware = ecus / "firmware"
    (firmware / "build").mkdir(exist_ok=True)
    sources = [str(firmware / name) for name in ("main.c", "brake.c", "hal_sil.c")]
    command = [
        *shlex.split(os.environ.get("CC", "cc")),
        *("-std=c99", "-Wall", "-Wextra", "-g", f"-DBRAKE_BUG={bug}", "-I", str(HEADER)),
        *(*sources, "-o", str(firmware / "build" / "brake")),
    ]
    subprocess.run(command, check=True)


def run(ecus: Path = ECUS) -> tuple[list[hilspy.Message], int]:
    """Drive the scenario: the differences found, and the frames compared."""
    clock = hilspy.Clock()
    found: list[hilspy.Message] = []
    frames = 0
    with hilspy.open(f"ecu://{ecus / 'sil.json'}", "json", clock=clock) as system:
        for at, ecu, inputs in [*SCENARIO, (END, "", {})]:
            clock.advance_to(at)
            while (m := system.recv(timeout=0)) is not None:
                if m.name in ("ecu.mismatch", "ecu.error"):
                    found.append(m)
                elif m.name == "ecu.compare":
                    frames = int(m["frames"])
            if ecu:
                system.send(ecu, inputs)
    return found, frames


def describe(m: hilspy.Message) -> str:
    if m.name == "ecu.error":
        return f"t={m['t']:.2f} {m['message']}"
    if m["kind"] != "value":
        return f"t={m['t']:.2f} {m['message']}: {m['kind']}"
    signal = f"{m['message']}.{m['signal']}"
    return f"t={m['t']:.2f} {signal} is {m['actual']}, not {m['expected']}"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0] if __doc__ else None)
    parser.add_argument("--bug", type=int, choices=range(len(BUGS)), help="build in only this bug")
    bug = parser.parse_args().bug
    unexpected = False
    for i in range(len(BUGS)) if bug is None else [bug]:
        build(bug=i)
        found, frames = run()
        unexpected |= bool(found) != bool(i) or not frames
        print(f"bug {i} ({BUGS[i]}): {len(found)} differences, {frames} frames compared")
        for m in found if bug is not None else found[:1]:
            print(f"    {describe(m)}")
    return int(unexpected)


if __name__ == "__main__":
    sys.exit(main())
