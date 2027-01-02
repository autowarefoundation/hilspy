"""The HTTP server of the page and its API, for this computer only.

Running a system compiles charts and loads FMUs, that is, native code: so the
server listens on the loopback interface, answers only requests made to it
under a loopback name (a web site cannot reach it by rebinding its own name)
and takes commands only from its own page (JSON bodies, checked ``Origin``).
"""

import json
import time
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

import hilspy
from hilspy.studio._project import Project

STATIC = Path(__file__).parent / "static"
TYPES = {
    ".html": "text/html; charset=utf-8",
    ".css": "text/css; charset=utf-8",
    ".js": "text/javascript; charset=utf-8",
    ".wasm": "application/wasm",
}
LOOPBACK = {"localhost", "127.0.0.1", "::1"}
MAX_BODY = 32 << 20
#: Seconds between two messages of the event stream.
STREAM_PERIOD = 0.05
#: Trace messages in one of them.
STREAM_BATCH = 20_000


class Server(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, project: Project, port: int = 0) -> None:
        self.project = project
        super().__init__(("127.0.0.1", port), Handler)


def _is_loopback(netloc: str) -> bool:
    try:
        return urlsplit(f"//{netloc}").hostname in LOOPBACK
    except ValueError:
        return False


class Handler(BaseHTTPRequestHandler):
    server: Server

    def log_message(self, format: str, *args: Any) -> None:
        pass

    def _send(self, body: bytes, kind: str, status: HTTPStatus = HTTPStatus.OK) -> None:
        self.send_response(status)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-cache")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.end_headers()
        self.wfile.write(body)

    def _json(self, value: Any, status: HTTPStatus = HTTPStatus.OK) -> None:
        self._send(json.dumps(value).encode(), "application/json", status)

    def _refuse(self, status: HTTPStatus, message: str) -> None:
        self.close_connection = True
        self._json({"error": message}, status)

    def _local(self) -> bool:
        if not _is_loopback(self.headers.get("Host", "")):
            self._refuse(HTTPStatus.FORBIDDEN, "open this page as localhost")
            return False
        origin = self.headers.get("Origin")
        if origin is not None and urlsplit(origin).netloc != self.headers.get("Host"):
            self._refuse(HTTPStatus.FORBIDDEN, "not from this page")
            return False
        return True

    def do_GET(self) -> None:
        if not self._local():
            return
        path = urlsplit(self.path).path
        if path == "/api/project":
            try:
                self._json(self.server.project.load())
            except (OSError, ValueError) as e:
                self._refuse(HTTPStatus.INTERNAL_SERVER_ERROR, str(e))
        elif path == "/api/events":
            self._events()
        elif path == "/api/log":
            run = self.server.project.run
            lines = run.events(0, 0)[1] if run is not None else []
            self._send("".join(f"{line}\n" for line in lines).encode(), "application/jsonl")
        else:
            name = path.lstrip("/") or "index.html"
            file = STATIC / name
            # Names, not paths: nothing outside the directory.
            if name not in {f.name for f in STATIC.iterdir()} or file.suffix not in TYPES:
                self._refuse(HTTPStatus.NOT_FOUND, "no such page")
                return
            self._send(file.read_bytes(), TYPES[file.suffix])

    def do_POST(self) -> None:
        if not self._local():
            return
        if self.headers.get_content_type() != "application/json":
            self._refuse(HTTPStatus.UNSUPPORTED_MEDIA_TYPE, "application/json is needed")
            return
        try:
            size = int(self.headers.get("Content-Length", ""))
        except ValueError:
            size = -1
        if not 0 <= size <= MAX_BODY:
            self._refuse(HTTPStatus.REQUEST_ENTITY_TOO_LARGE, "too large")
            return
        try:
            body = json.loads(self.rfile.read(size))
            if not isinstance(body, dict):
                raise ValueError("a JSON object is needed")
            self._command(urlsplit(self.path).path, body)
        except KeyError as e:
            self._refuse(HTTPStatus.BAD_REQUEST, f"{e} is missing")
        except (hilspy.Error, OSError, TypeError, ValueError) as e:
            self._refuse(HTTPStatus.BAD_REQUEST, str(e))

    def _command(self, path: str, body: dict[str, Any]) -> None:
        project = self.server.project
        if path == "/api/build":
            self._send(project.build(body["chart"]), "application/octet-stream")
            return
        if path == "/api/check":
            self._json(project.check(body["chart"]))
            return
        if path == "/api/fuzz":
            self._json(
                project.fuzz(str(body["ecu"]), float(body["seconds"]), int(body.get("seed", 0)))
            )
            return
        if path == "/api/replay":
            self._json(project.replay(str(body["ecu"]), body["difference"]))
            return
        if path == "/api/explore":
            self._json(project.explore(body["chart"], dict(body.get("search", {}))))
            return
        if path == "/api/replay_chart":
            self._json(project.replay_chart(body["chart"], body["report"]))
            return
        if path == "/api/simulate":
            trace = project.simulate(list(body.get("inputs", [])), float(body["until"]))
            self._json({"trace": trace})
            return
        if path == "/api/save":
            project.save(body["system"], body["charts"])
        elif path == "/api/network":
            self._json(project.network(body["bus"]))
            return
        elif path == "/api/start":
            project.start(float(body.get("speed", 1.0)))
        elif path == "/api/stop":
            project.stop()
        else:
            run = project.run
            if run is None:
                raise ValueError("nothing is running")
            if path == "/api/pause":
                run.pause(bool(body["paused"]))
            elif path == "/api/step":
                run.step(float(body["seconds"]))
            elif path == "/api/speed":
                run.speed(float(body["speed"]))
            elif path == "/api/set":
                run.set(str(body["ecu"]), dict(body["values"]))
            else:
                self._refuse(HTTPStatus.NOT_FOUND, "no such command")
                return
        self._json({})

    def _events(self) -> None:
        """Server-sent events: the status and what the ECUs did since."""
        self.send_response(HTTPStatus.OK)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.close_connection = True
        number, seen = 0, 0
        last: Any = None
        quiet = time.monotonic()
        try:
            while True:
                run = self.server.project.run
                if run is None:
                    status: dict[str, Any] = {"run": 0, "running": False}
                    events: list[str] = []
                    time.sleep(STREAM_PERIOD)
                else:
                    if run.number != number:
                        number, seen = run.number, 0
                    total, events = run.events(seen, STREAM_PERIOD * 5)
                    if len(events) > STREAM_BATCH:
                        total -= len(events) - STREAM_BATCH
                        events = events[:STREAM_BATCH]
                    seen = total
                    status = run.status
                if events or status != last:
                    text = f'{{"status":{json.dumps(status)},"events":[{",".join(events)}]}}'
                    self.wfile.write(f"data: {text}\n\n".encode())
                    last = status
                    quiet = time.monotonic()
                elif time.monotonic() - quiet > 5:
                    # Notices a page that has gone.
                    self.wfile.write(b":\n\n")
                    quiet = time.monotonic()
                time.sleep(STREAM_PERIOD)
        except OSError:
            pass
