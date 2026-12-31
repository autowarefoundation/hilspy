from __future__ import annotations

import itertools
import random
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
    """A port free for TCP and for UDP: Windows reserves ranges of each apart.

    Not one that the system chooses: Windows gives them in order, so that all
    tried may be in one range reserved for UDP. These are below those that
    any system gives to connections.
    """
    for port in random.sample(range(20_000, 32_768), 100):
        with (
            socket.socket() as tcp,
            socket.socket(type=socket.SOCK_DGRAM) as udp,
        ):
            try:
                tcp.bind(("127.0.0.1", port))
                udp.bind(("127.0.0.1", port))
            except OSError:
                continue
            return port
    raise RuntimeError("no port is free for both TCP and UDP")
