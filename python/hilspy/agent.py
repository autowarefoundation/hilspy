"""A coding agent on the page of hilspy.studio, over MCP.

    python -m hilspy.agent claude --page 'ws://127.0.0.1:<port>/#<token>'

The page (https://autowarefoundation.github.io/hilspy/, or the one of
``python -m hilspy.studio``) shows this command: *Edit with coding agent*. It
starts Claude Code or Codex with one MCP server more, this module again
(``python -m hilspy.agent serve URL``), which any other MCP client can start,
too.

An agent starts MCP servers as processes and speaks to them over stdio; the
charts, the compiler and the fuzzer are in the page. So the server relays: it
says itself which tools there are, and sends each call to the page, which
connects to it over a WebSocket on 127.0.0.1. The page's first message must
have the token, and its ``Origin`` must be one of :data:`ORIGINS`, so that no
other page can speak for it.

It is the protocol of ``autoware_carla_scenario.agent.editor_bridge``, the same
for the Scenario Editor. Needs the extra ``agent`` (websockets).
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import re
import shutil
import subprocess
import sys
import threading
from collections.abc import Sequence
from typing import Any, NamedTuple
from urllib.parse import urlsplit

from hilspy import __version__

#: The name of the server in the agent.
SERVER = "hilspy_studio"
#: MCP's version, if the client names none.
PROTOCOL = "2025-06-18"
#: Where the page may be from: the published one, or this computer.
ORIGINS = ("https://autowarefoundation.github.io", r"re:http://(localhost|127\.0\.0\.1)(:\d+)?")
#: Seconds a tool may take; a search up to ten minutes, and it shortens what it found.
TIMEOUT = 120.0
TIMEOUTS = {"fuzz_chart": 900.0, "fuzz_ecu": 900.0, "simulate": 600.0}
MAX_MESSAGE = 64 << 20
#: How the page closes the connection of one that it lets go of.
REPLACED = 4409

NOT_CONNECTED = (
    "The page of hilspy studio is not connected. In the page that showed the command this agent "
    "was started with, open 'Edit with coding agent' and keep the page open: it connects by itself."
)

INSTRUCTIONS = (
    "These tools act on the project open in the user's hilspy studio: virtual ECUs, each a state "
    "chart whose guards and actions are C, on simulated CAN buses. Read it with get_project and "
    "get_chart before changing it; write a whole chart with set_chart, and check what it returns. "
    "fuzz_chart finds inputs for every transition and code that crashes; simulate runs the system "
    "with inputs of yours; build_fmu builds an FMU. The user sees every change and can undo it."
)


def _tool(name: str, description: str, required: str = "", **properties: Any) -> dict[str, Any]:
    schema = {"type": "object", "properties": properties, "required": required.split()}
    return {"name": name, "description": description, "inputSchema": schema}


_MODEL = {"type": "string", "description": "The file of the chart, e.g. vcu.chart.json."}
_SECONDS = {"type": "number", "description": "Search at most this long (up to 600)."}
_SEED = {"type": "integer", "description": "Another number searches another way.", "minimum": 0}
_INPUTS = {
    "type": "array",
    "description": "In order of time.",
    "items": {
        "type": "object",
        "properties": {
            "at": {"type": "number", "description": "Seconds from the start."},
            "ecu": {"type": "string"},
            "set": {"type": "object", "description": "Inputs and parameters by name."},
        },
        "required": ["at", "ecu", "set"],
    },
}

#: The tools, as ``tools/list`` has them; studio/src/agent.rs runs them.
TOOLS: list[dict[str, Any]] = [
    _tool(
        "get_project",
        "Read the project open in hilspy studio: the system file (its buses, ECUs and what is "
        "compared), the charts with their problems, the network of each bus (its nodes and "
        "messages), and what the user looks at.",
    ),
    _tool(
        "get_chart",
        "Read a state chart (*.chart.json) whole: its variables, states and transitions. A "
        "variable named Message.Signal is a signal of a bus.",
        "model",
        model=_MODEL,
    ),
    _tool(
        "set_chart",
        "Replace a state chart with this one, whole (as get_chart gives it), or add one. Guards "
        "and actions are C, with after(seconds), held(condition, seconds), rising(condition) and "
        "active(State). Returns its problems, those of the C compiler included.",
        "model chart",
        model=_MODEL,
        chart={"type": "object", "description": "The chart, as in a *.chart.json."},
    ),
    _tool(
        "set_system",
        "Replace the system file with this one, whole (as get_project gives it): buses, ECUs and "
        "their models. Add the charts that it names with set_chart.",
        "system",
        system={"type": "object", "description": "The system, as in a system.json."},
    ),
    _tool(
        "describe_bus",
        "The messages of a bus with their signals: units, value tables, cycle times, senders.",
        "bus",
        bus={"type": "string"},
        messages={"type": "array", "items": {"type": "string"}, "description": "Only these."},
    ),
    _tool("validate", "Check all charts, their C code included: the problems by chart."),
    _tool(
        "fuzz_chart",
        "Search with a fuzzer (LibAFL) for the inputs that make each transition of a chart happen, "
        "and for code that crashes or never returns. Returns a report: of each transition the "
        "inputs found, or null. The user sees it, too.",
        "model",
        model=_MODEL,
        seconds=_SECONDS,
        seed=_SEED,
        thorough={"type": "boolean", "description": "Use all the time, to find crashes."},
        ranges={
            "type": "object",
            "description": "The lowest and highest value of an input, by its name.",
            "additionalProperties": {
                "type": "array",
                "items": {"type": "number"},
                "minItems": 2,
                "maxItems": 2,
            },
        },
    ),
    _tool(
        "replay_chart",
        "Run the inputs of a report of fuzz_chart again, as a regression test: what happens "
        "differently now is in `failed`.",
        "model report",
        model=_MODEL,
        report={"type": "object", "description": "A report of fuzz_chart."},
    ),
    _tool(
        "fuzz_ecu",
        "Search for inputs with which an ECU that the system compares with a reference does not do "
        "what the reference does. Saves the project first.",
        "ecu",
        ecu={"type": "string"},
        seconds=_SECONDS,
        seed=_SEED,
    ),
    _tool(
        "simulate",
        "Run the whole system from its start with these inputs, as fast as it goes. Returns the "
        "transitions and errors on the way and the last values of every ECU; the user sees the "
        "run. Saves the project first.",
        "until",
        inputs=_INPUTS,
        until={"type": "number", "description": "Simulated seconds (up to 600)."},
    ),
    _tool(
        "build_fmu",
        "Build the FMU (FMI 3.0 co-simulation) of a chart; the browser downloads it.",
        "model",
        model=_MODEL,
    ),
    _tool("save_project", "Save the project, as the user's Save button does."),
]


class PageUrl(NamedTuple):
    """Where to listen, and the token that the page has."""

    port: int
    token: str


def parse_url(text: str) -> PageUrl:
    """Read ``ws://127.0.0.1:<port>/#<token>``."""
    wrong = ValueError(f"{text!r} is not ws://127.0.0.1:<port>/#<token>, which the page shows")
    try:
        parts = urlsplit(text.strip())
        port = parts.port
    except ValueError:
        raise wrong from None
    if parts.scheme != "ws" or parts.hostname not in ("127.0.0.1", "localhost") or not port:
        raise wrong
    if not re.fullmatch(r"[A-Za-z0-9_-]{16,128}", parts.fragment):
        raise wrong
    return PageUrl(port, parts.fragment)


def allowed(origin: str | None, origins: Sequence[str]) -> bool:
    """Whether a page of `origin` may connect; ``re:`` begins a pattern."""
    return origin is not None and any(
        re.fullmatch(o[3:], origin) is not None if o.startswith("re:") else o == origin
        for o in origins
    )


class Page:
    """The page's side: which one is connected, and the calls it has yet to answer."""

    def __init__(self, token: str, origins: Sequence[str] = ORIGINS) -> None:
        self._token = token
        self._origins = origins
        self._socket: Any = None
        self._calls: dict[int, tuple[Any, asyncio.Future[Any]]] = {}
        self._last = 0

    async def serve(self, socket: Any) -> None:
        """One connection, until it ends (the handler of ``websockets``)."""
        if not allowed(socket.request.headers.get("Origin"), self._origins):
            await socket.close(4403, "not from a page of hilspy studio")
            return
        try:
            hello = json.loads(await asyncio.wait_for(socket.recv(), 10))
            token = hello["token"]
        except (asyncio.TimeoutError, KeyError, TypeError, ValueError):
            token = None
        if token != self._token:
            await socket.close(4401, "wrong token")
            return
        # A page that connects again, or a second one, takes the place of the first.
        old, self._socket = self._socket, socket
        if old is not None:
            await old.close(REPLACED, "replaced by another page")
        try:
            await socket.send(json.dumps({"type": "welcome"}))
            async for text in socket:
                self._answer(socket, text)
        except OSError:
            pass
        finally:
            if self._socket is socket:
                self._socket = None
            for of, future in self._calls.values():
                if of is socket and not future.done():
                    future.set_exception(ConnectionError(NOT_CONNECTED))

    def _answer(self, socket: Any, text: str | bytes) -> None:
        try:
            answer = json.loads(text)
            of, future = self._calls[answer["id"]]
        except (KeyError, TypeError, ValueError):
            return
        if of is not socket or future.done():
            return
        if "error" in answer:
            future.set_exception(RuntimeError(str(answer["error"])))
        else:
            future.set_result(answer.get("result"))

    async def call(self, tool: str, arguments: dict[str, Any]) -> Any:
        """What the page's tool returns; a `RuntimeError` or `ConnectionError` if it fails."""
        from websockets.exceptions import ConnectionClosed

        socket = self._socket
        if socket is None:
            raise ConnectionError(NOT_CONNECTED)
        self._last += 1
        number = self._last
        future: asyncio.Future[Any] = asyncio.get_running_loop().create_future()
        self._calls[number] = (socket, future)
        call = {"type": "call", "id": number, "tool": tool, "args": arguments}
        timeout = TIMEOUTS.get(tool, TIMEOUT)
        try:
            await socket.send(json.dumps(call))
            return await asyncio.wait_for(future, timeout)
        except ConnectionClosed:
            raise ConnectionError(NOT_CONNECTED) from None
        except asyncio.TimeoutError:
            raise RuntimeError(f"the page did not answer within {timeout:g} s") from None
        finally:
            del self._calls[number]
            if future.done() and not future.cancelled():
                future.exception()  # seen


async def answer(page: Page, message: Any) -> dict[str, Any] | None:
    """The answer to a message of the agent (JSON-RPC), if it is a request."""
    if not isinstance(message, dict) or "method" not in message or "id" not in message:
        return None
    method, params = message["method"], message.get("params") or {}
    reply: dict[str, Any] = {"jsonrpc": "2.0", "id": message["id"]}
    if method == "initialize":
        version = params.get("protocolVersion")
        reply["result"] = {
            "protocolVersion": version if isinstance(version, str) else PROTOCOL,
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "hilspy-studio", "version": __version__},
            "instructions": INSTRUCTIONS,
        }
    elif method == "ping":
        reply["result"] = {}
    elif method == "tools/list":
        reply["result"] = {"tools": TOOLS}
    elif method == "tools/call":
        name = str(params.get("name"))
        failed = False
        try:
            if not any(t["name"] == name for t in TOOLS):
                raise RuntimeError(f"there is no tool {name!r}")
            result = await page.call(name, params.get("arguments") or {})
            text = json.dumps(result, ensure_ascii=False)
        except (ConnectionError, RuntimeError) as e:
            failed, text = True, str(e)
        reply["result"] = {"content": [{"type": "text", "text": text}], "isError": failed}
    else:
        reply["error"] = {"code": -32601, "message": f"no method {method!r}"}
    return reply


async def _serve(url: PageUrl, origins: Sequence[str]) -> None:
    from websockets.asyncio.server import serve

    page = Page(url.token, origins)
    loop = asyncio.get_running_loop()
    lines: asyncio.Queue[bytes | None] = asyncio.Queue()

    def read() -> None:
        # MCP is UTF-8, whatever the system's encoding is (Windows).
        for line in sys.stdin.buffer:
            loop.call_soon_threadsafe(lines.put_nowait, line)
        loop.call_soon_threadsafe(lines.put_nowait, None)

    async def handle(line: bytes) -> None:
        try:
            reply = await answer(page, json.loads(line))
        except ValueError:
            return
        if reply is not None:
            # Whole lines: nothing else runs between the two.
            sys.stdout.write(json.dumps(reply) + "\n")
            sys.stdout.flush()

    async with serve(page.serve, "127.0.0.1", url.port, max_size=MAX_MESSAGE):
        # A daemon, so that Ctrl+C does not wait for a line.
        threading.Thread(target=read, daemon=True).start()
        tasks: set[asyncio.Task[None]] = set()
        while (line := await lines.get()) is not None:
            # A search does not hold up what comes after it.
            task = asyncio.create_task(handle(line))
            tasks.add(task)
            task.add_done_callback(tasks.discard)


def command(agent: str, url: str, prompt: Sequence[str]) -> list[str]:
    """What starts the agent with this server."""
    server = [sys.executable, "-m", "hilspy.agent", "serve", url]
    if agent == "claude":
        config = {"mcpServers": {SERVER: {"command": server[0], "args": server[1:]}}}
        started = ["claude", "--mcp-config", json.dumps(config)]
    else:
        # TOML: its strings are JSON's.
        key = f"mcp_servers.{SERVER}"
        started = ["codex", "-c", f"{key}.command={json.dumps(server[0])}"]
        started += ["-c", f"{key}.args={json.dumps(server[1:])}"]
    return [*started, "--", " ".join(prompt)] if prompt else started


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="python -m hilspy.agent",
        description="Start a coding agent on the page of hilspy studio, or the MCP server for one.",
    )
    commands = parser.add_subparsers(dest="agent", required=True)
    for name in ("claude", "codex"):
        start = commands.add_parser(name, help=f"start {name} with the page as an MCP server")
        start.add_argument("--page", required=True, metavar="URL", help="as the page shows it")
        start.add_argument("prompt", nargs="*", help="what it is to do")
    serve = commands.add_parser("serve", help="the MCP server (stdio), for any client")
    serve.add_argument("page", metavar="URL", help="ws://127.0.0.1:<port>/#<token>")
    serve.add_argument(
        "--allow-origin",
        action="append",
        default=[],
        metavar="ORIGIN",
        help="a page from there, too (https://example.org); may be repeated",
    )
    args = parser.parse_args(argv)
    try:
        url = parse_url(args.page)
    except ValueError as e:
        parser.error(str(e))
    try:
        import websockets  # noqa: F401
    except ImportError:
        parser.exit(1, 'This needs websockets: pip install "hilspy[agent]"\n')
    if args.agent == "serve":
        try:
            asyncio.run(_serve(url, [*ORIGINS, *args.allow_origin]))
        except KeyboardInterrupt:
            return 130
        except OSError as e:
            parser.exit(1, f"cannot listen on port {url.port}: {e}\n")
        return 0
    started = command(args.agent, args.page, args.prompt)
    program = shutil.which(started[0])
    if program is None:
        parser.exit(1, f"{args.agent} is not installed\n")
    if os.name == "nt":  # its execv does not wait
        return subprocess.call([program, *started[1:]])
    os.execv(program, started)


if __name__ == "__main__":
    sys.exit(main())
