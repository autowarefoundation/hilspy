"""The server of hilspy.studio (python -m hilspy.studio) and its API."""

from __future__ import annotations

import http.client
import json
import os
import shutil
import threading
import time
from collections.abc import Iterator
from contextlib import contextmanager
from pathlib import Path
from typing import Any

import pytest
from test_ecu import ECUS, needs_compiler

from hilspy.examples import embedded_ecu
from hilspy.studio._project import Project
from hilspy.studio._server import Server


class Client:
    def __init__(self, port: int) -> None:
        self.port = port

    def ask(
        self, method: str, path: str, body: Any = None, **headers: str
    ) -> tuple[int, bytes, http.client.HTTPMessage]:
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=30)
        data = None if body is None else json.dumps(body)
        sent = {k.replace("_", "-"): v for k, v in headers.items()}
        if data is not None:
            sent.setdefault("Content-Type", "application/json")
        connection.request(method, path, data, sent)
        response = connection.getresponse()
        answer = response.read()
        connection.close()
        return response.status, answer, response.headers

    def post(self, path: str, body: Any) -> Any:
        status, answer, _ = self.ask("POST", path, body)
        assert status == 200, answer
        return json.loads(answer)

    def log(self) -> list[dict[str, Any]]:
        return [json.loads(line) for line in self.ask("GET", "/api/log")[1].splitlines()]


@pytest.fixture
def directory(tmp_path: Path) -> Path:
    for file in ECUS.glob("*.*"):
        shutil.copy(file, tmp_path)
    return tmp_path


@contextmanager
def serve(system: Path) -> Iterator[Client]:
    server = Server(Project(system))
    thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.02})
    thread.start()
    yield Client(server.server_port)
    server.project.stop()
    server.shutdown()
    thread.join()
    server.server_close()


@pytest.fixture
def client(directory: Path) -> Iterator[Client]:
    with serve(directory / "system.json") as client:
        yield client


def test_pages(client: Client) -> None:
    status, page, headers = client.ask("GET", "/")
    assert status == 200 and b"boot.js" in page
    assert headers["Content-Type"].startswith("text/html")
    assert client.ask("GET", "/style.css")[0] == 200
    for path in ("/../_server.py", "/%2e%2e/_server.py", "/nothing", "/api/nothing"):
        assert client.ask("GET", path)[0] == 404, path


def test_only_its_own_page_is_answered(client: Client) -> None:
    # A web site, by a name of its own that points here, or across origins.
    assert client.ask("GET", "/api/project", Host="evil.example")[0] == 403
    assert client.ask("POST", "/api/stop", {}, Origin="http://evil.example")[0] == 403
    # Without the preflight that JSON needs.
    assert client.ask("POST", "/api/stop", {}, Content_Type="text/plain")[0] >= 400
    own = f"http://localhost:{client.port}"
    host = f"localhost:{client.port}"
    assert client.ask("POST", "/api/stop", {}, Origin=own, Host=host)[0] == 200


def test_load_and_save(client: Client, directory: Path) -> None:
    project = json.loads(client.ask("GET", "/api/project")[1])
    assert project["errors"] == {}
    assert set(project["charts"]) == {f"{n}.chart.json" for n in ("vcu", "adas", "brake")}
    assert project["networks"]["can0"]["network"]["nodes"]
    chart = project["charts"]["vcu.chart.json"]
    chart["description"] = "changed"
    client.post("/api/save", {"system": project["system"], "charts": {"new.chart.json": chart}})
    assert json.loads((directory / "new.chart.json").read_text())["description"] == "changed"
    assert json.loads((directory / "system.json").read_text()) == project["system"]
    for name in ("../x.chart.json", "/tmp/x.chart.json", "x.json", "c:x.chart.json"):
        body = {"system": project["system"], "charts": {name: chart}}
        assert client.ask("POST", "/api/save", body)[0] == 400, name
    assert not (directory.parent / "x.chart.json").exists()


def test_network(client: Client) -> None:
    status, answer, _ = client.ask("POST", "/api/network", {"bus": {"url": "x", "codec": "dbc:no"}})
    assert status == 200 and "no" in json.loads(answer)["error"]


@needs_compiler
def test_run(client: Client) -> None:
    client.post("/api/start", {"speed": 20})
    client.post("/api/set", {"ecu": "VCU", "values": {"ignition": True}})
    until = time.monotonic() + 20
    while not any("Off -> On" in str(e["fields"].get("message")) for e in client.log()):
        assert time.monotonic() < until
        time.sleep(0.05)
    client.post("/api/pause", {"paused": True})
    time.sleep(0.1)
    before = len(client.log())
    time.sleep(0.1)
    assert len(client.log()) == before
    client.post("/api/step", {"seconds": 0.5})
    while len(client.log()) == before:
        assert time.monotonic() < until
        time.sleep(0.01)
    status, answer, _ = client.ask("POST", "/api/set", {"ecu": "VCU", "values": {"nope": 1}})
    assert status == 400 and "nope" in json.loads(answer)["error"]
    client.post("/api/stop", {})

    # The page gets the whole run, also when it is opened later.
    connection = http.client.HTTPConnection("127.0.0.1", client.port, timeout=10)
    connection.request("GET", "/api/events")
    stream = connection.getresponse()
    line = stream.readline()
    while not line.startswith(b"data: "):
        line = stream.readline()
    part = json.loads(line[6:])
    assert part["status"]["running"] is False
    assert part["events"][0]["name"] == "ecu.info"
    connection.close()


@needs_compiler
def test_check(client: Client) -> None:
    chart = json.loads((ECUS / "vcu.chart.json").read_text())
    status, answer, _ = client.ask("POST", "/api/check", {"chart": chart})
    assert (status, json.loads(answer)) == (200, [])
    chart["transitions"][0]["guard"] = "ignitoin"
    (problem,) = json.loads(client.ask("POST", "/api/check", {"chart": chart})[1])
    assert (problem["kind"], problem["index"], problem["field"]) == ("transition", 0, "guard")
    assert "ignitoin" in problem["message"]


@needs_compiler
def test_explore_a_chart(client: Client, directory: Path) -> None:
    chart = json.loads((directory / "vcu.chart.json").read_text())
    report = client.post("/api/explore", {"chart": chart, "search": {"seconds": 20}})
    assert all(t["found"] for t in report["transitions"])
    again = client.post("/api/replay_chart", {"chart": chart, "report": report})
    assert again["failed"] == []
    chart["transitions"][0]["guard"] = "false"
    again = client.post("/api/replay_chart", {"chart": chart, "report": report})
    assert "Off -> On" in again["failed"][0]["what"]
    # Inputs that end its code are a result, what does not build is not.
    chart["transitions"][0]["guard"] = "ignition && (abort(), true)"
    report = client.post("/api/explore", {"chart": chart})
    assert "ends the program" in report["error"]
    assert any(i["set"].get("ignition") for i in report["inputs"])


@needs_compiler
def test_simulate(client: Client) -> None:
    inputs = [{"at": 0.5, "ecu": "VCU", "set": {"ignition": True}}]
    answer = client.post("/api/simulate", {"inputs": inputs, "until": 1})
    events = [json.loads(line) for line in answer["trace"].splitlines()]
    (change,) = [e["fields"] for e in events if "Off -> On" in str(e["fields"].get("message"))]
    assert change["ecu"] == "VCU" and change["message"].startswith("t=0.51")


@needs_compiler
def test_build(client: Client) -> None:
    chart = json.loads((ECUS / "vcu.chart.json").read_text())
    status, fmu, _ = client.ask("POST", "/api/build", {"chart": chart})
    assert status == 200 and fmu.startswith(b"PK")
    chart["initial"] = "Nowhere"
    status, answer, _ = client.ask("POST", "/api/build", {"chart": chart})
    assert status == 400 and "Nowhere" in json.loads(answer)["error"]


@pytest.mark.skipif(os.name == "nt", reason="embedded code needs a Unix")
def test_a_difference_is_found_and_shown(tmp_path: Path) -> None:
    directory = embedded_ecu.copy(tmp_path / "ecus")
    embedded_ecu.build(directory, 5)
    project = Project(directory / "sil.json")
    # The chart of the reference is there to look at.
    assert "brake.chart.json" in project.load()["charts"]
    report = project.fuzz("BRAKE", 20.0, 0)  # every run shows it
    [difference] = report["differences"]
    shown = project.replay("BRAKE", difference)
    assert shown["failed"]
    names = [json.loads(line)["name"] for line in shown["trace"].splitlines()]
    assert names[0] == "ecu.info" and "ecu.mismatch" in names
    embedded_ecu.build(directory)
    assert project.replay("BRAKE", difference)["failed"] == []
    with pytest.raises(ValueError, match="does not name ECU VCU"):
        project.fuzz("VCU", 1.0, 0)
    with pytest.raises(ValueError, match="at most"):
        project.fuzz("BRAKE", 1e9, 0)
