"""The MCP server of a coding agent on hilspy studio's page (hilspy.agent)."""

from __future__ import annotations

import asyncio
import json
import secrets
import socket
import subprocess
import sys
from collections.abc import AsyncIterator
from contextlib import asynccontextmanager
from pathlib import Path
from typing import Any

import pytest
from websockets.asyncio.client import ClientConnection, connect
from websockets.exceptions import ConnectionClosed

from hilspy import agent

TOKEN = "t" * 32
PAGES = "https://autowarefoundation.github.io"


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


class Server:
    """`python -m hilspy.agent serve`, as an agent starts it."""

    def __init__(self, process: asyncio.subprocess.Process, port: int) -> None:
        self.process = process
        self.port = port

    def send(self, method: str, number: int | None = None, **params: Any) -> None:
        assert self.process.stdin is not None
        message: dict[str, Any] = {"jsonrpc": "2.0", "method": method, "params": params}
        if number is not None:
            message["id"] = number
        self.process.stdin.write(json.dumps(message, ensure_ascii=False).encode() + b"\n")

    async def receive(self) -> dict[str, Any]:
        assert self.process.stdout is not None
        line = await asyncio.wait_for(self.process.stdout.readline(), 10)
        answer: dict[str, Any] = json.loads(line)
        return answer

    async def page(self, token: str = TOKEN, origin: str | None = PAGES) -> ClientConnection:
        socket = await connect(f"ws://127.0.0.1:{self.port}/", origin=origin)  # type: ignore[arg-type]
        await socket.send(json.dumps({"type": "hello", "token": token}))
        return socket


@asynccontextmanager
async def serving() -> AsyncIterator[Server]:
    port = free_port()
    pipe = asyncio.subprocess.PIPE
    process = await asyncio.create_subprocess_exec(
        *[sys.executable, "-m", "hilspy.agent", "serve", f"ws://127.0.0.1:{port}/#{TOKEN}"],
        stdin=pipe,
        stdout=pipe,
    )
    server = Server(process, port)
    try:
        server.send("initialize", 0, protocolVersion="2025-03-26")
        answer = await server.receive()
        assert answer["result"]["protocolVersion"] == "2025-03-26"
        assert answer["result"]["capabilities"] == {"tools": {}}
        server.send("notifications/initialized")
        yield server
        # It ends with the agent.
        assert process.stdin is not None
        process.stdin.close()
        assert await asyncio.wait_for(process.wait(), 10) == 0
    finally:
        if process.returncode is None:
            process.kill()


def test_a_call_goes_to_the_page_and_back() -> None:
    async def run() -> None:
        async with serving() as server:
            server.send("tools/list", 1)
            tools = (await server.receive())["result"]["tools"]
            assert tools == agent.TOOLS
            server.send("tools/call", 2, name="validate")
            answer = (await server.receive())["result"]
            assert answer["isError"] and "not connected" in answer["content"][0]["text"]

            page = await server.page()
            assert json.loads(await page.recv()) == {"type": "welcome"}
            server.send("tools/call", 3, name="fuzz_chart", arguments={"model": "é.chart.json"})
            first = json.loads(await page.recv())
            assert (first["tool"], first["args"]) == ("fuzz_chart", {"model": "é.chart.json"})
            # A search holds up nothing.
            server.send("tools/call", 4, name="get_project")
            second = json.loads(await page.recv())
            await page.send(json.dumps({"id": second["id"], "result": {"path": "é"}}))
            answer = await server.receive()
            assert answer["id"] == 4 and not answer["result"]["isError"]
            assert json.loads(answer["result"]["content"][0]["text"]) == {"path": "é"}
            await page.send(json.dumps({"id": first["id"], "error": "no such chart"}))
            answer = await server.receive()
            assert answer["id"] == 3 and answer["result"]["isError"]
            assert answer["result"]["content"][0]["text"] == "no such chart"

            # The page goes away during a call.
            server.send("tools/call", 5, name="validate")
            await page.recv()
            await page.close()
            assert (await server.receive())["result"]["isError"]

            server.send("tools/call", 6, name="rm")
            assert "no tool 'rm'" in (await server.receive())["result"]["content"][0]["text"]
            server.send("nothing", 7)
            assert (await server.receive())["error"]["code"] == -32601

    asyncio.run(run())


def test_only_the_paired_page_is_answered() -> None:
    async def refused(server: Server, **how: Any) -> int | None:
        try:
            page = await server.page(**how)
            await page.recv()
        except ConnectionClosed as e:
            return e.rcvd.code if e.rcvd is not None else None
        raise AssertionError("it was answered")

    async def run() -> None:
        async with serving() as server:
            assert await refused(server, token=secrets.token_hex(16)) == 4401
            for origin in (None, "https://example.org", f"{PAGES}.example.org"):
                assert await refused(server, origin=origin) == 4403
            first = await server.page(origin="http://localhost:8123")
            await first.recv()
            second = await server.page()
            await second.recv()
            with pytest.raises(ConnectionClosed) as closed:
                await first.recv()
            assert closed.value.rcvd is not None and closed.value.rcvd.code == agent.REPLACED
            # The first going away leaves the second connected.
            server.send("tools/call", 1, name="validate")
            call = json.loads(await second.recv())
            await second.send(json.dumps({"id": call["id"], "result": None}))
            assert not (await server.receive())["result"]["isError"]

    asyncio.run(run())


def test_the_page_has_every_tool() -> None:
    page = Path(__file__).parent.parent / "studio" / "src" / "agent.rs"
    text = page.read_text(encoding="utf-8")
    for tool in agent.TOOLS:
        assert f'"{tool["name"]}" =>' in text
        assert set(tool["inputSchema"]["required"]) <= set(tool["inputSchema"]["properties"])


def test_urls() -> None:
    url = f"ws://127.0.0.1:20000/#{TOKEN}"
    assert agent.parse_url(url) == (20000, TOKEN)
    for wrong in (
        url.replace("127.0.0.1", "example.org"),
        url.replace("ws:", "http:"),
        url.replace(":20000", ""),
        url.replace("20000", "99999"),
        "ws://127.0.0.1:20000/#short",
    ):
        with pytest.raises(ValueError, match="which the page shows"):
            agent.parse_url(wrong)


@pytest.mark.parametrize("name", ["claude", "codex"])
def test_the_agent_is_started_with_the_server(name: str, monkeypatch: pytest.MonkeyPatch) -> None:
    started: list[str] = []

    def execv(program: str, arguments: list[str]) -> None:
        started.extend([program, *arguments])

    def call(arguments: list[str]) -> int:  # Windows
        started.extend([arguments[0], name, *arguments[1:]])
        return 0

    monkeypatch.setattr("os.execv", execv)
    monkeypatch.setattr("subprocess.call", call)
    monkeypatch.setattr("shutil.which", lambda program: f"/bin/{program}")
    url = f"ws://127.0.0.1:20000/#{TOKEN}"
    agent.main([name, "--page", url, "fix", "the brake"])
    assert started[:2] == [f"/bin/{name}", name] and started[-2:] == ["--", "fix the brake"]
    server = ["-m", "hilspy.agent", "serve", url]
    if name == "claude":
        config = json.loads(started[started.index("--mcp-config") + 1])
        assert config["mcpServers"]["hilspy_studio"] == {"command": sys.executable, "args": server}
    else:
        assert f"mcp_servers.hilspy_studio.args={json.dumps(server)}" in started


def test_usage() -> None:
    run = [sys.executable, "-m", "hilspy.agent", "claude", "--page", "ws://example.org/"]
    done = subprocess.run(run, capture_output=True, text=True)
    assert done.returncode == 2 and "which the page shows" in done.stderr
