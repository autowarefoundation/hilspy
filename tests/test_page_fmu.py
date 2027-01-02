"""An FMU that hilspy studio's page built without a server (test_pages.py saves
one to HILSPY_TEST_PAGE_FMU) does on this computer what its chart does."""

from __future__ import annotations

import json
import os
import shutil
from pathlib import Path
from typing import Any

import pytest

import hilspy

ECUS = Path(hilspy.__file__).parent / "examples" / "ecus"
FMU = os.environ.get("HILSPY_TEST_PAGE_FMU", "")


def trace(directory: Path, model: str) -> list[tuple[str | None, Any]]:
    """What the example does with this model as its VCU."""
    system = json.loads((directory / "system.json").read_text())
    system["ecus"]["VCU"]["model"] = model
    path = directory / f"{model}.system.json"
    path.write_text(json.dumps(system))
    clock = hilspy.Clock(0)
    all = []
    with hilspy.open(f"ecu://{path}", "json", clock=clock) as channel:
        for at, ecu, inputs in (
            (0.5, "VCU", {"ignition": True}),
            (1.0, "ADAS", {"cruise": True}),
            (6.0, "VCU", {"ignition": False}),
            (9.0, "VCU", {"ignition": False}),
        ):
            clock.advance_to(at)
            while (m := channel.recv(timeout=0)) is not None:
                if m.name != "ecu.info":  # says which file it is
                    all.append((m.name, m.fields))
            channel.send(ecu, inputs)
    return all


def is_as_its_chart(fmu: Path, directory: Path) -> None:
    for file in ("system.json", "network.dbc", *(f.name for f in ECUS.glob("*.chart.json"))):
        shutil.copy(ECUS / file, directory)
    shutil.copy(fmu, directory / "vcu.fmu")
    chart = trace(directory, "vcu.chart.json")
    assert any(name == "ecu.log" for name, _ in chart)
    assert trace(directory, "vcu.fmu") == chart


@pytest.mark.skipif(not (FMU and Path(FMU).exists()), reason="HILSPY_TEST_PAGE_FMU is no file")
def test_an_fmu_of_the_page(tmp_path: Path) -> None:
    is_as_its_chart(Path(FMU), tmp_path)
