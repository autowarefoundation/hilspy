from __future__ import annotations

import itertools
import socket
from pathlib import Path

import pytest

DATA = Path(__file__).parent / "data"
_names = itertools.count()


@pytest.fixture
def vehicle_dbc() -> str:
    """The codec spec of the test DBC."""
    return f"dbc:{DATA / 'vehicle.dbc'}"


@pytest.fixture
def mem() -> str:
    """A mem:// URL no other test uses."""
    return f"mem://test-{next(_names)}"


@pytest.fixture
def free_port() -> int:
    """A port free for TCP and for UDP: Windows reserves ranges of each apart."""
    for _ in range(100):
        with (
            socket.socket() as tcp,
            socket.socket(type=socket.SOCK_DGRAM) as udp,
        ):
            tcp.bind(("127.0.0.1", 0))
            port: int = tcp.getsockname()[1]
            try:
                udp.bind(("127.0.0.1", port))
            except OSError:
                continue
            return port
    raise RuntimeError("no port is free for both TCP and UDP")
