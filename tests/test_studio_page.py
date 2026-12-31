"""The page of hilspy.studio in a browser: HILSPY_TEST_BROWSER is `chromium`
(Playwright's own) or the path of one; needs tools/build_studio.py."""

from __future__ import annotations

import json
import os
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import Any

import pytest
from test_studio import Client, client, directory, serve  # noqa: F401

from hilspy.examples import embedded_ecu

BROWSER = os.environ.get("HILSPY_TEST_BROWSER", "")

pytestmark = pytest.mark.skipif(not BROWSER, reason="HILSPY_TEST_BROWSER is not set")


@contextmanager
def opened(port: int) -> Iterator[Any]:
    from playwright.sync_api import sync_playwright

    with sync_playwright() as p:
        path = None if BROWSER == "chromium" else BROWSER
        browser = p.chromium.launch(executable_path=path)
        page = browser.new_page(viewport={"width": 1440, "height": 900})
        page.set_default_timeout(15_000)
        errors: list[str] = []
        page.on("pageerror", lambda e: errors.append(str(e)))
        page.goto(f"http://127.0.0.1:{port}/")
        page.wait_for_selector(".overview .state")
        yield page
        browser.close()
        assert errors == []


@pytest.fixture
def page(client: Client) -> Iterator[Any]:  # noqa: F811
    with opened(client.port) as page:
        yield page


def active(page: Any, state: str) -> None:
    """Wait until a state of the chart shown is active."""
    page.wait_for_selector(f'.canvas .state.active[data-state="{state}"]')


def test_watch_a_run_and_its_log(page: Any, tmp_path: Path) -> None:
    page.select_option("header select", "10")
    page.click("text=▶ Run")
    page.click('[role=tab]:text-is("Signals")')
    page.check("input[aria-label=ignition]")
    page.click('.ecus button:has-text("VCU")')
    active(page, "Standby")
    page.click('.ecus button:has-text("ADAS")')
    page.check("input[aria-label=cruise]")
    active(page, "Cruise")
    page.click('[role=tab]:text-is("Bus messages")')
    page.wait_for_selector('.frames tr:has-text("VehicleState"):has-text("Drive")')
    page.click("text=■ Stop")
    with page.expect_download() as download:
        page.click("text=Save log")
    log = tmp_path / "log.jsonl"
    download.value.save_as(log)

    # The log alone shows the same, and where a transition is in the chart.
    page.set_input_files("input[type=file]", log)
    page.click('[role=tab]:text-is("Log")')
    page.click('.log tr:has-text("Off → On")')
    page.wait_for_selector(".canvas .transition.selected.recent")
    active(page, "Standby")
    page.click('[role=tab]:text-is("Timeline")')
    page.wait_for_selector('.span:has-text("Drive")')


def test_draw_an_ecu_and_run_it(page: Any, directory: Path) -> None:  # noqa: F811
    page.click("text=＋ ECU")
    page.click("text=＋ State")
    page.locator('.field:has-text("name") input').first.fill("On")
    page.wait_for_selector('.canvas [data-state="On"]')
    # From the dot on Off's right side into On.
    page.hover('.canvas [data-state="Off"] .title')
    port = page.locator('.canvas [data-state="Off"] .port').bounding_box()
    to = page.locator('.canvas [data-state="On"] > rect').first.bounding_box()
    page.mouse.move(port["x"] + port["width"] / 2, port["y"] + port["height"] / 2)
    page.mouse.down()
    page.mouse.move(to["x"] + 30, to["y"] + 30, steps=5)
    page.mouse.up()
    page.locator('.field:has-text("guard") textarea').fill("lever")
    page.wait_for_selector('.field:has-text("guard") .error:has-text("lever")')
    page.keyboard.press("Tab")
    page.locator(".canvas svg.chart").click(position={"x": 5, "y": 5})
    page.click("text=＋ Variable")
    variable = page.locator(".variable").last
    variable.locator(".name").fill("lever")
    variable.locator("select").nth(0).select_option("input")
    variable.locator("select").nth(1).select_option("Boolean")
    page.wait_for_selector('[role=tab]:text-is("Problems")')
    # Undone and done again.
    page.locator("header h1").click()
    for _ in range(3):
        page.keyboard.press("Control+z")
    page.wait_for_selector('[role=tab]:has-text("Problems (")')
    for _ in range(3):
        page.keyboard.press("Control+Shift+Z")
    page.click("text=▶ Run")
    page.click('[role=tab]:text-is("Signals")')
    page.check("input[aria-label=lever]")
    active(page, "On")
    chart = json.loads((directory / "ecu.chart.json").read_text())
    assert [t["guard"] for t in chart["transitions"]] == ["lever"]


@pytest.mark.skipif(os.name == "nt", reason="embedded code needs a Unix")
def test_find_and_look_at_a_difference(tmp_path: Path) -> None:
    ecus = embedded_ecu.copy(tmp_path / "ecus")
    embedded_ecu.build(ecus, 5)
    with serve(ecus / "sil.json") as studio, opened(studio.port) as page:
        page.click('[role=tab]:text-is("Differences")')
        page.click("text=Find a difference")
        # Drawn over the reference, which its chart shows at that moment.
        page.wait_for_selector(".differences .plots .apart", timeout=60_000)
        page.wait_for_selector(".differences li.on:has-text('BrakeState.Status is')")
        page.wait_for_selector(".labels .differs:has-text('≠')")
        page.wait_for_selector(".canvas .state.active")
        with page.expect_download() as download:
            page.click("text=Save report")
        report = tmp_path / "found.json"
        download.value.save_as(report)
        page.click("text=· close")
        page.wait_for_selector(".differences li.on", state="detached")
        embedded_ecu.build(ecus)
        page.set_input_files(".differences-report", report)
        page.wait_for_selector(".notice:has-text('no difference with these inputs')")
