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


def test_the_limits_of_github_pages_are_not_those_here(page: Any) -> None:
    assert page.locator(".limits").count() == 0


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


# What is drawn over what, as the browser lays out the text: labels over
# anything, code and names over the border of their state.
OVERLAPS = """() => {
  const box = (e) => {
    const b = e.getBBox();
    return {x: b.x + 1, y: b.y + 2, r: b.x + b.width - 1, b: b.y + b.height - 3};
  };
  const meet = (a, b) => a.x < b.r && b.x < a.r && a.y < b.b && b.y < a.b;
  const holds = (a, b) => b.x >= a.x && b.y >= a.y && b.r <= a.r && b.b <= a.b;
  const all = (s) => [...document.querySelectorAll('.canvas ' + s)];
  const labels = all('.label'), texts = all('.state .title, .state .code'), found = [];
  for (const [i, l] of labels.entries()) {
    const a = box(l), name = l.textContent;
    for (const o of labels.slice(i + 1)) if (meet(a, box(o))) found.push([name, o.textContent]);
    for (const o of texts) if (meet(a, box(o))) found.push([name, o.textContent]);
    for (const s of all('.state > rect:first-child')) {
      const b = box(s);
      if (meet(a, b) && !(s.parentNode.matches('.composite') && holds(b, a)))
        found.push([name, 'state ' + s.parentNode.dataset.state]);
    }
    for (const p of all('.transition .line, .initial path')) {
      const n = p.getTotalLength();
      for (let d = 0; d <= n; d += 2) {
        const {x, y} = p.getPointAtLength(d);
        if (x > a.x && x < a.r && y > a.y && y < a.b) { found.push([name, 'a line']); break; }
      }
    }
  }
  for (const t of texts) {
    const a = box(t);
    for (const p of all('.transition .line, .initial path')) {
      const n = p.getTotalLength();
      for (let d = 0; d <= n; d += 2) {
        const {x, y} = p.getPointAtLength(d);
        if (x > a.x && x < a.r && y > a.y && y < a.b) {
          found.push([t.textContent, 'a line']);
          break;
        }
      }
    }
  }
  for (const t of all('.state .code')) {
    if (!holds(box(t.parentNode.firstElementChild), box(t))) found.push([t.textContent, 'border']);
  }
  return found;
}"""


def test_nothing_is_drawn_over_a_text(page: Any, directory: Path) -> None:  # noqa: F811
    for ecu in ("VCU", "ADAS", "BRAKE"):
        page.click(f'.ecus button:has-text("{ecu}")')
        page.wait_for_selector(".canvas .label")
        assert page.evaluate(OVERLAPS) == [], ecu
    # Also with long guards both ways, wide characters, and a state moved
    # onto where the labels were.
    page.click('.ecus button:has-text("VCU")')
    page.click(".canvas .state:not(.composite) .title")
    code = page.locator('.field:has-text("entry") textarea').first
    code.fill("/* 幅の広い文字も枠の中に収まるように短くして表示する. 長い説明の例. */")
    code.blur()
    page.wait_for_selector('.canvas .code:has-text("幅の広い")')
    assert page.evaluate(OVERLAPS) == []
    # Next to where it was: far enough for the lines to go elsewhere.
    title = page.locator(".canvas .state:not(.composite) .title").first.bounding_box()
    page.mouse.move(title["x"] + 5, title["y"] + 5)
    page.mouse.down()
    for step in range(1, 6):
        page.mouse.move(title["x"] + 5 + 25 * step, title["y"] + 5 + 12 * step)
        assert page.evaluate(OVERLAPS) == []
    page.mouse.up()
    assert page.evaluate(OVERLAPS) == []
