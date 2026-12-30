"""Run three virtual ECUs (examples/ecus: state charts, built into FMUs) on one
simulated CAN bus, and watch their state transitions and frames.

    uv run python examples/virtual_ecus.py [LOG.jsonl]

`python -m hilspy.studio examples/ecus/system.json` shows and edits the same ECUs.
"""

import sys
from pathlib import Path

import hilspy

DIR = Path(__file__).parent / "ecus"

# (when, the ECU's inputs): a drive, an obstacle, then ADAS falls silent.
SCENARIO: list[tuple[float, str, dict[str, float | bool]]] = [
    (0.5, "VCU", {"ignition": True}),
    (1.0, "ADAS", {"cruise": True, "set_speed": 60.0}),
    (8.0, "ADAS", {"obstacle": 20.0}),
    (12.0, "ADAS", {"obstacle": 200.0}),
    (18.0, "ADAS", {"silent": True}),
]


def main() -> None:
    clock = hilspy.Clock()
    log = hilspy.open(f"file://{sys.argv[1]}?write", "json") if len(sys.argv) > 1 else None
    can = hilspy.open("mem://ecus", f"dbc:{DIR / 'network.dbc'}", clock=clock)
    with hilspy.open(f"ecu://{DIR / 'system.json'}", "json", clock=clock) as ecus, can:
        steps = [*SCENARIO, (20.0, "", {})]
        for at, ecu, inputs in steps:
            clock.advance_to(at)
            while (m := ecus.recv(timeout=0)) is not None:
                if log is not None:
                    log.send(m)
                if m.name in ("ecu.log", "ecu.error"):
                    print(f"{m['t']:7.3f} {m['ecu']:5} {m['message']}")
            if ecu:
                print(f"{at:7.3f} {ecu:5} <- {inputs}")
                ecus.send(ecu, inputs)
        last = {}
        while (m := can.recv(timeout=0)) is not None:
            last[m.name] = m.fields
        for name, fields in sorted(last.items(), key=str):
            print(f"last {name}: {fields}")
    if log is not None:
        log.close()


if __name__ == "__main__":
    main()
