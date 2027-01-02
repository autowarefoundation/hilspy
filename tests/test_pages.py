"""hilspy studio without a server, as GitHub Pages has it: HILSPY_TEST_PAGES is
the directory that tools/build_pages.py wrote, HILSPY_TEST_BROWSER a browser as
in test_studio_page.py."""

from __future__ import annotations

import functools
import json
import os
import re
import shlex
import struct
import subprocess
import sys
import threading
import zipfile
from collections.abc import Iterator
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

import pytest
from test_page_fmu import ECUS, FMU, is_as_its_chart
from test_studio_page import BROWSER, active

import hilspy
from hilspy import Clock

PAGES = os.environ.get("HILSPY_TEST_PAGES", "")

pytestmark = pytest.mark.skipif(not (PAGES and BROWSER), reason="HILSPY_TEST_PAGES is not set")


class Quiet(SimpleHTTPRequestHandler):
    def log_message(self, format: str, *args: Any) -> None:
        pass


@pytest.fixture(scope="module")
def site() -> Iterator[str]:
    # Below a path, as https://autowarefoundation.github.io/hilspy/ is.
    handler = functools.partial(Quiet, directory=str(Path(PAGES).resolve().parent))
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        yield f"http://127.0.0.1:{server.server_address[1]}/{Path(PAGES).resolve().name}/"
        server.shutdown()


@pytest.fixture(scope="module")
def context() -> Iterator[Any]:
    from playwright.sync_api import sync_playwright

    with sync_playwright() as p:
        browser = p.chromium.launch(executable_path=None if BROWSER == "chromium" else BROWSER)
        yield browser
        browser.close()


@pytest.fixture
def page(context: Any, site: str) -> Iterator[Any]:
    page = context.new_page(viewport={"width": 1440, "height": 900})
    page.set_default_timeout(60_000)
    errors: list[str] = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.goto(site)
    page.wait_for_selector(".overview .state")
    page.wait_for_selector(".loading", state="detached")
    yield page
    page.close()
    assert errors == []


def choose(page: Any, *files: Path) -> None:
    page.on("dialog", lambda d: d.accept())
    page.set_input_files("input.project", files)


def test_what_the_page_cannot_do_is_said(context: Any, site: str, tmp_path: Path) -> None:
    here = context.new_context()
    page = here.new_page()
    page.set_default_timeout(60_000)
    page.goto(site)
    page.wait_for_selector(".limits:has-text('macOS')")
    page.wait_for_selector(".overview .state")
    assert page.locator(".unsupported").count() == 0  # the example runs
    page.click("text=Close")
    page.reload()
    page.click("text=Don't show again")
    page.reload()
    page.wait_for_selector(".overview .state")
    assert page.locator(".limits").count() == 0

    # What is in a project is said whether that was read or not.
    system = json.loads((ECUS / "system.json").read_text())
    system["ecus"]["BRAKE"] = {"command": ["./brake"], "node": "BRAKE"}
    system["buses"]["can0"]["url"] = "can://can0"
    (tmp_path / "system.json").write_text(json.dumps(system))
    choose(page, tmp_path / "system.json")
    shown = page.wait_for_selector(".unsupported").inner_text()
    assert "BRAKE is embedded code" in shown and "can://can0" in shown
    here.close()


def test_a_run(page: Any, tmp_path: Path) -> None:
    page.select_option("header select", "10")
    page.click("text=▶ Run")
    page.click('[role=tab]:text-is("Signals")')
    page.check("input[aria-label=ignition]")
    page.click('.ecus button:has-text("VCU")')
    active(page, "Standby")
    page.click('.ecus button:has-text("ADAS")')
    page.check("input[aria-label=cruise]")
    active(page, "Cruise")
    page.click("text=⏸ Pause")
    page.click('button:text-is("Step")')
    page.click("text=■ Stop")
    with page.expect_download() as download:
        page.click("text=Save log")
    log = [json.loads(line) for line in download.value.path().read_text().splitlines()]
    assert any(e["name"] == "ecu.log" and "Off -> On" in e["fields"]["message"] for e in log)


def test_every_transition_and_a_crash_is_found(page: Any, tmp_path: Path) -> None:
    page.click('.ecus button:has-text("VCU")')
    page.click('[role=tab]:text-is("Fuzzing")')
    page.click("text=Find every transition")
    page.wait_for_selector(".findings li")
    assert page.locator(".findings li.bad").count() == 0
    page.click("text=Run it again")
    page.wait_for_selector(".findings .good")
    with page.expect_download() as download:
        page.click("text=Save report")
    # The report is the command's, too.
    report = tmp_path / "found.json"
    download.value.save_as(report)
    chart = ECUS / "vcu.chart.json"
    replay = [sys.executable, "-m", "hilspy.fuzz", str(chart), "--replay", str(report)]
    assert subprocess.run(replay).returncode == 0

    # Code that does not end: the page says with which inputs, and goes on.
    page.click('.canvas [data-state="Standby"] .title')
    page.locator('.field:has-text("during") textarea').fill("for (;;) {}")
    page.click("text=Find every transition")
    page.wait_for_selector('.findings .bad:has-text("never returns"):has-text("ignition = true")')
    page.keyboard.press("Escape")


def test_what_is_wrong_is_said_while_typing(page: Any) -> None:
    page.click('.ecus button:has-text("VCU")')
    page.click('.canvas [data-state="Off"] .title')
    page.locator('.field:has-text("during") textarea').fill("nothing = 1;")
    page.click('[role=tab]:has-text("Problems")')
    page.wait_for_selector(".problems li:has-text(\"undeclared identifier 'nothing'\")")


def test_the_project_is_kept_and_taken_along(context: Any, site: str, tmp_path: Path) -> None:
    here = context.new_context()
    page = here.new_page()
    page.set_default_timeout(60_000)
    page.goto(site)
    page.wait_for_selector(".overview .state")
    page.click("text=＋ ECU")
    page.click("text=Save")
    page.wait_for_selector("button:text-is('Save'):disabled")
    page.reload()
    page.wait_for_selector('.ecus button:has-text("ECU2"), .ecus button:has-text("ECU")')
    with page.expect_download() as download:
        page.click("text=Download")
    archive = tmp_path / "ecus.zip"
    download.value.save_as(archive)
    with zipfile.ZipFile(archive) as z:
        assert {"system.json", "network.dbc", "vcu.chart.json"} <= set(z.namelist())
        z.extractall(tmp_path / "ecus")
    # It runs on the computer as it did on the page.
    clock = Clock(0)
    with hilspy.open(f"ecu://{tmp_path / 'ecus' / 'system.json'}", clock=clock):
        clock.advance(0.1)

    choose(page, archive)
    page.wait_for_selector('.ecus button:has-text("VCU")')
    here.close()


def test_a_difference_is_found_and_shown(page: Any, tmp_path: Path) -> None:
    chart = json.loads((ECUS / "brake.chart.json").read_text())
    guards = [t["guard"] for t in chart["transitions"]]
    chart["transitions"][guards.index("demand > 1.0")]["guard"] = "demand > 2.0"
    system = json.loads((ECUS / "system.json").read_text())
    system["ecus"]["BRAKE"]["model"] = "new.chart.json"
    system["compare"] = {"BRAKE": {"reference": {"model": "brake.chart.json"}}}
    (tmp_path / "system.json").write_text(json.dumps(system))
    (tmp_path / "new.chart.json").write_text(json.dumps(chart))
    old = [ECUS / f for f in ("network.dbc", *(f.name for f in ECUS.glob("*.chart.json")))]
    choose(page, tmp_path / "system.json", tmp_path / "new.chart.json", *old)
    page.click('[role=tab]:text-is("Differences")')
    page.click("text=Find a difference")
    page.wait_for_selector(".differences li:has-text('BrakeState')")
    page.wait_for_selector(".differences .timeline")
    page.wait_for_selector('.canvas [data-state="Applying"]')


def stack_flags(library: bytes) -> int | None:
    """What an ELF library asks of the stack (PT_GNU_STACK). glibc from 2.41 on
    does not load one that wants it executable, or does not say."""
    (start,), (size, count) = (
        struct.unpack_from("<Q", library, 32),
        struct.unpack_from("<HH", library, 54),
    )
    for at in range(start, start + size * count, size):
        kind, flags = struct.unpack_from("<II", library, at)
        if kind == 0x6474E551:
            return int(flags)
    return None


def test_an_fmu_of_the_page_is_the_chart(page: Any, tmp_path: Path) -> None:
    page.click('.ecus button:has-text("VCU")')
    with page.expect_download() as download:
        page.click("text=Export FMU")
    fmu = Path(FMU) if FMU else tmp_path / "vcu.fmu"
    download.value.save_as(fmu)
    (tmp_path / "ecus").mkdir()
    is_as_its_chart(fmu, tmp_path / "ecus")
    with zipfile.ZipFile(fmu) as archive:
        names = archive.namelist()
        for name in names:
            if name.endswith(".so"):
                assert stack_flags(archive.read(name)) == 6, name  # readable, writable
    for platform in ("x86_64-linux", "aarch64-linux", "x86_64-windows"):
        assert any(n.startswith(f"binaries/{platform}/") for n in names)


def test_an_agent_works_on_the_page(page: Any, tmp_path: Path) -> None:
    page.click("text=Edit with coding agent")
    page.click("text=Claude Code")
    shown = page.locator("dialog code").first.inner_text()
    assert f"hilspy[agent]=={hilspy.__version__}" in shown
    url = shlex.split(shown)[-1]
    page.click("dialog >> text=Close")
    server = subprocess.Popen(
        [sys.executable, "-m", "hilspy.agent", "serve", url],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    )
    assert server.stdin is not None and server.stdout is not None
    numbers = iter(range(1000))

    def call(tool: str, **arguments: Any) -> Any:
        assert server.stdin is not None and server.stdout is not None
        params = {"name": tool, "arguments": arguments}
        request = {"jsonrpc": "2.0", "id": next(numbers), "method": "tools/call", "params": params}
        server.stdin.write(json.dumps(request) + "\n")
        server.stdin.flush()
        # The browser's events are handled while this waits, as it is a process of its own.
        result = json.loads(server.stdout.readline())["result"]
        text = result["content"][0]["text"]
        assert not result["isError"], text
        return json.loads(text)

    try:
        page.wait_for_selector(".agent.connected")
        project = call("get_project")
        assert set(project["charts"]) >= {"vcu.chart.json", "adas.chart.json"}
        assert all(c["problems"] == [] for c in project["charts"].values())
        assert call("describe_bus", bus=next(iter(project["buses"])))["messages"]
        assert call("fuzz_chart", model="vcu.chart.json", seconds=20)["transitions"]
        run = call(
            "simulate", until=3, inputs=[{"at": 0.5, "ecu": "VCU", "set": {"ignition": True}}]
        )
        assert any("Off -> On" in e["message"] for e in run["log"])
        assert run["values"]["VCU"]["ignition"] is True and run["end"] == pytest.approx(3)

        chart = call("get_chart", model="vcu.chart.json")
        chart["transitions"][0]["guard"] = "ignitoin"
        changed = call("set_chart", model="vcu.chart.json", chart=chart)
        assert "ignitoin" in changed["problems"][0]
        page.wait_for_selector(".notice:has-text('Claude Code changed vcu.chart.json')")
        page.click("[title='Undo (Ctrl+Z)']")
        assert call("validate") == {"problems": {}}
        with page.expect_download():
            built = call("build_fmu", model="vcu.chart.json")
        assert re.fullmatch(r"\w+\.fmu", built["downloaded"])

        # Loaded again, it connects by itself.
        call("save_project")
        page.reload()
        page.wait_for_selector(".agent.connected")
        assert call("get_project")["unsaved"] is False
    finally:
        server.kill()
