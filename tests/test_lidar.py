"""The lidar codec: Hesai/Velodyne data packets <-> point clouds."""

from __future__ import annotations

import math
import urllib.error
import urllib.request
from array import array
from pathlib import Path

import numpy as np
import pytest

import hilspy

PROFILES = Path(__file__).parents[1] / "crates/hilspy-core/lidar/profiles.binpb"
MODELS = [
    "pandar_40p",
    "pandar_64",
    "pandar_qt64",
    "pandar_qt128",
    "pandar_xt16",
    "pandar_xt32",
    "pandar_xt32m",
    "pandar_128e3x",
    "pandar_128e4x",
    "pandar_at128",
    "vlp16",
    "vlp16_hires",
    "vlp32c",
    "vlp32mr",
    "hdl32e",
    "hdl64e",
    "vls128",
]


def ring(n: int = 720, distance: float = 10.0) -> dict[str, list[float]]:
    """Points `distance` m away on the horizon, `n` per revolution."""
    angles = [2 * math.pi * i / n for i in range(n)]
    return {
        "x": [distance * math.cos(a) for a in angles],
        "y": [-distance * math.sin(a) for a in angles],
        "z": [0.0] * n,
    }


def drain(ch: hilspy.Channel) -> list[hilspy.Message]:
    out = []
    while (m := ch.recv(timeout=0.5)) is not None:
        out.append(m)
    return out


@pytest.mark.parametrize("model", MODELS)
def test_every_model_round_trips(mem: str, model: str) -> None:
    with (
        hilspy.open(mem, f"lidar:{model}") as tx,
        hilspy.open(mem, f"lidar:{model}", frame="packet") as rx,
    ):
        # 2 degrees apart: coarser than any sensor's resolution (QT64: 0.6).
        tx.send("scan", {**ring(180), "intensity": 9, "timestamp": 1_760_000_000.0})
        packets = drain(rx)
        assert packets and all(m.name == "scan" for m in packets)
        x = [v for m in packets for v in m["x"]]
        # AT128 sees 120 degrees of the ring; the rest a whole revolution.
        assert len(x) == (60 if model == "pandar_at128" else 180), model
        distance = [v for m in packets for v in m["distance"]]
        assert all(abs(d - 10.0) < 0.2 for d in distance)
        assert {v for m in packets for v in m["intensity"]} == {9}
        assert all(m["model"] == model for m in packets)
        assert packets[0].timestamp == packets[0]["timestamp"]
        t = packets[0]["timestamp"]
        if model.startswith(("vlp", "hdl", "vls")):
            # Velodyne packets carry microseconds past the hour only.
            t = 1_760_000_000.0 + (t - 1_760_000_000.0) % 3600
        assert abs(t - 1_760_000_000.0) < 0.05


def test_scans_and_array_fields(mem: str) -> None:
    with hilspy.open(mem, "lidar:pandar_xt32") as tx, hilspy.open(mem, "lidar:xt32") as rx:
        for rev in range(3):
            tx.send("scan", {**ring(), "timestamp": 100.0 + rev * 0.1})
        scans = drain(rx)
        # A scan ends when the next revolution starts.
        assert len(scans) == 2
        s = scans[1]
        assert abs(s["timestamp"] - 100.1) < 1e-4
        assert s["return_mode"] == "strongest" and s["rpm"] == 600 and s["packets"] == 250
        types = {k: v.typecode for k, v in s.fields.items() if isinstance(v, array)}
        assert types == {
            "x": "f",
            "y": "f",
            "z": "f",
            "intensity": "B",
            "channel": "H",
            "azimuth": "f",
            "distance": "f",
            "return": "B",
            "time": "f",
        }
        assert len(s["x"]) == 720
        assert all(0.0 <= t < 0.1 for t in s["time"])
        # The XT32's channel nearest the horizon.
        assert set(s["channel"]) == {15}
        # numpy reads the arrays without copying them element by element.
        xyz = np.frombuffer(s["x"], dtype=np.float32)
        assert np.allclose(np.hypot(xyz, np.frombuffer(s["y"], dtype=np.float32)), 10, atol=0.01)
        # A received scan can be sent back as is.
        tx.send(s)
        tx.send("scan", {**ring(), "timestamp": 101.0})
        (again,) = drain(rx)[-1:]
        assert sorted(again["azimuth"]) == pytest.approx(sorted(s["azimuth"]), abs=0.01)


def test_numpy_and_polar_input(mem: str) -> None:
    with (
        hilspy.open(mem, "lidar:vlp16", rpm=1200) as tx,
        hilspy.open(mem, "lidar:vlp16", frame="packet") as rx,
    ):
        azimuth = np.arange(0, 360, 1.0, dtype=np.float64)
        tx.send(
            "scan",
            {
                "distance": np.full(360, 25.0, dtype=np.float32),
                "azimuth": azimuth,
                "channel": np.full(360, 3, dtype=np.uint16),
                "intensity": np.arange(360) % 256,
            },
        )
        packets = drain(rx)
        assert len(packets) == 38  # 1200 rpm: 0.4 degrees per firing
        assert {c for m in packets for c in m["channel"]} == {3}
        got = sorted(a for m in packets for a in m["azimuth"])
        assert got == pytest.approx(list(azimuth), abs=0.21)


def test_udp_sensor_and_profile_file(free_port: int) -> None:
    # A simulated sensor sends to port `free_port`; a driver listens there.
    with (
        hilspy.open(f"udp://127.0.0.1:{free_port}?listen", "lidar:VLP-16") as driver,
        hilspy.open(
            f"udp://127.0.0.1:{free_port}", "lidar:vlp16", profiles=str(PROFILES)
        ) as sensor,
    ):
        sensor.send("scan", {**ring(), "timestamp": 3600.0 * 1000 + 12.5})
        sensor.send("scan", {**ring(), "timestamp": 3600.0 * 1000 + 12.6})
        (scan,) = drain(driver)
        assert len(scan["x"]) == 720
        assert scan["rpm"] is None  # VLP-16 packets carry no motor speed
        # Velodyne packets carry microseconds past the hour; the hour comes
        # from the reception time.
        assert scan["timestamp"] % 3600 == pytest.approx(12.5, abs=1e-4)


def test_errors(mem: str, tmp_path: Path) -> None:
    with pytest.raises(hilspy.Error, match="needs a model"):
        hilspy.open(mem, "lidar")
    with pytest.raises(hilspy.Error, match="unknown LiDAR"):
        hilspy.open(mem, "lidar:nope")
    bad = tmp_path / "bad.binpb"
    bad.write_bytes(b"\xff\xff")
    with pytest.raises(hilspy.Error, match="ProfileSet"):
        hilspy.open(mem, "lidar:vlp16", profiles=str(bad))
    with pytest.raises(hilspy.Error, match="single-return"):
        hilspy.open(mem, "lidar:vlp16", return_mode="last_strongest")
    with hilspy.open(mem, "lidar:pandar_xt32") as lidar, hilspy.open(mem) as raw:
        with pytest.raises(hilspy.Error, match="x, y and z"):
            lidar.send("scan", {"x": [1.0]})
        with pytest.raises(hilspy.Error, match="finite"):
            lidar.send("scan", {**ring(), "timestamp": float("nan")})
        with pytest.raises(hilspy.Error, match="numbers"):
            lidar.send("scan", {"x": [1.0, "a"], "y": [0.0], "z": [0.0]})
        raw.send(hilspy.Message(data=b"\x00" * 64))
        with pytest.raises(hilspy.Error, match="not a pandar_xt32 data packet"):
            lidar.recv(timeout=1)


def test_list_values_elsewhere(mem: str) -> None:
    # Arrays are field values for every codec; DBC signals reject them.
    m = hilspy.Message("x", {"a": [1, 2], "b": (1.5, 2), "c": array("h", [-1, 2])})
    assert m["a"] == array("q", [1, 2])
    assert m["b"] == array("d", [1.5, 2.0])
    assert m["c"] == array("i", [-1, 2])
    assert m["c"].typecode == "i"


def test_packet_sizes() -> None:
    # Real sensors: Velodyne 1206-byte, Hesai XT32 1080-byte datagrams.
    for model, size in (("vlp16", 1206), ("pandar_xt32", 1080), ("pandar_40p", 1262)):
        with hilspy.open("mem://size", f"lidar:{model}") as tx, hilspy.open("mem://size") as rx:
            tx.send("scan", ring())
            m = rx.recv(timeout=1)
            assert m is not None and len(m.data or b"") == size, model
            drain(rx)


SCANNING = {
    # model: (field of view in degrees: azimuth, elevation; grid step)
    "falcon_k1": ((-60, 60), (-12.7, 12.7), 2.0),
    "falcon_k2": ((-60, 60), (-12.7, 12.7), 2.0),
    "robin_w": ((-60, 60), (-35, 35), 2.0),
    "robin_e1x": ((-60, 60), (-12.5, 12.5), 2.0),
    "hummingbird_d1": ((-70, 70), (-50, 50), 4.0),
    "nova": ((-60, 60), (-45, 45), 2.0),
    "nova_ultra": ((-60, 60), (-45, 45), 2.0),
    "vista_x90": ((-45, 45), (-12.5, 12.5), 2.0),
    "vista_x90_plus": ((-45, 45), (-12.5, 12.5), 2.0),
    "vista_x120_plus": ((-60, 60), (-9.5, 9.5), 2.0),
    "vista_ultra": ((-45, 45), (-12.5, 12.5), 2.0),
}


def fov_grid(model: str, distance: float = 20.0) -> dict[str, list[float]]:
    """Points `distance` m away on a grid over a model's field of view."""
    (a0, a1), (e0, e1), step = SCANNING[model]
    az = np.radians(np.arange(a0 + step / 2, a1, step))
    el = np.radians(np.arange(e0 + step / 2, e1, step))
    a, e = (g.ravel() for g in np.meshgrid(az, el))
    return {
        "x": list(distance * np.cos(e) * np.cos(a)),
        "y": list(-distance * np.cos(e) * np.sin(a)),
        "z": list(distance * np.sin(e)),
    }


@pytest.mark.parametrize("model", sorted(SCANNING))
def test_scanning_models_round_trip(mem: str, model: str) -> None:
    with (
        hilspy.open(mem, f"lidar:{model}", pace=False) as tx,
        hilspy.open(mem, f"lidar:{model}") as rx,
    ):
        grid = fov_grid(model)
        for frame in range(3):
            tx.send("scan", {**grid, "intensity": 50, "timestamp": 1_760_000_000.0 + frame * 0.1})
        scans = drain(rx)
        # A frame ends when the next one starts.
        assert len(scans) == 2, model
        s = scans[1]
        assert s["model"] == model and s["rpm"] is None and s["return_mode"] == "strongest"
        assert s["timestamp"] == pytest.approx(1_760_000_000.1, abs=1e-4)
        assert all(0.0 <= t < 0.1 for t in s["time"])
        n = len(grid["x"])
        got = np.column_stack([np.frombuffer(s[k], np.float32) for k in "xyz"])
        sent = np.column_stack([grid[k] for k in "xyz"])
        nearest = np.min(np.linalg.norm(got[:, None, :] - sent[None, :, :], axis=2), axis=1)
        compact = model in ("robin_e1x", "hummingbird_d1")
        # Compact Seyond packets aim at the angle table's slots; the others
        # keep each point's direction.
        assert float(np.max(nearest)) < (0.7 if compact else 0.01), model
        assert len(got) >= (n // 2 if compact else n), model
        assert set(s["intensity"]) == {50}
        # Sending a received scan back encodes its x, y, z.
        tx.send(s)


def test_scanning_options(mem: str, tmp_path: Path) -> None:
    with pytest.raises(hilspy.Error, match="give one"):
        hilspy.open(mem, "lidar:falcon_k1", rpm=600, frame_rate=10)
    with pytest.raises(hilspy.Error, match="angle_table"):
        hilspy.open(mem, "lidar:robin_e1x", angle_table=str(tmp_path / "missing.bin"))
    bad = tmp_path / "table.bin"
    bad.write_bytes(b"\x00" * 100)
    with pytest.raises(hilspy.Error, match="InnoDataPacket"):
        hilspy.open(mem, "lidar:hummingbird_d1", angle_table=str(bad))
    with pytest.raises(hilspy.Error, match="only Seyond COMPACT"):
        hilspy.open(mem, "lidar:vista_x90", angle_table=str(bad))
    with (
        hilspy.open(mem, "lidar:vista_x90", frame_rate=20, pace=False) as tx,
        hilspy.open(mem, "lidar:vista_x90", frame="packet") as rx,
    ):
        with pytest.raises(hilspy.Error, match="x, y and z"):
            tx.send("scan", {"distance": [1.0], "azimuth": [0.0], "channel": [0.0]})
        tx.send("scan", {**fov_grid("vista_x90"), "timestamp": 50.0})
        packets = drain(rx)
        # 20 Hz: a frame's points span 50 ms.
        last = packets[-1]
        assert last["timestamp"] + last["time"][-1] == pytest.approx(50.05, abs=2e-3)
    # A Seyond status packet decodes to nothing; garbage is an error.
    with hilspy.open(mem, "lidar:falcon_k1") as lidar, hilspy.open(mem) as raw:
        raw.send(hilspy.Message(data=b"\x6b\x18" + b"\x00" * 60))
        assert lidar.recv(timeout=0.3) is None
        raw.send(hilspy.Message(data=b"\x00" * 64))
        with pytest.raises(hilspy.Error, match="not a falcon_k1 packet"):
            lidar.recv(timeout=1)


def test_seyond_command_api(mem: str, free_port: int, tmp_path: Path) -> None:
    def get(query: str) -> bytes:
        url = f"http://127.0.0.1:{free_port}/command/?{query}"
        with urllib.request.urlopen(url, timeout=5) as r:
            body: bytes = r.read()
            return body

    with hilspy.open(mem, "lidar:robin_e1x", http=f"127.0.0.1:{free_port}", data_port=9000):
        # What the SDK asks before it reads packets.
        assert get("get_frame_rate") == b"10"
        assert get("get_udp_ports_ip") == b"9000,9000,9000,127.0.0.1"
        assert get("set_udp_ports_ip=9100,9100,9100") == b""
        assert get("get_udp_ports_ip") == b"9100,9100,9100,127.0.0.1"
        assert get("get_model") == b"Robin-E1X"
        with pytest.raises(urllib.error.HTTPError, match="404"):
            get("get_nothing")
        # The angle table, as the sensor serves it: a file angle_table takes.
        table = tmp_path / "table.bin"
        table.write_bytes(get("get_anglehv_table"))
    with hilspy.open(mem, "lidar:robin_e1x", angle_table=str(table)) as lidar:
        assert lidar is not None
    with pytest.raises(hilspy.Error, match="not a Seyond"):
        hilspy.open(mem, "lidar:vlp16", http=f"127.0.0.1:{free_port}")
    with pytest.raises(hilspy.Error, match="needs option http"):
        hilspy.open(mem, "lidar:falcon_k1", data_port=9000)


def test_sparse_cepton_scans(mem: str) -> None:
    with (
        hilspy.open(mem, "lidar:vista_x90", pace=False) as tx,
        hilspy.open(mem, "lidar:vista_x90") as rx,
    ):
        # One point a frame: each frame still ends the one before it.
        for t in (1.0, 1.1, 1.2):
            tx.send("scan", {"x": [10.0], "y": [0.0], "z": [0.0], "timestamp": t})
        scans = [rx.recv(timeout=1), rx.recv(timeout=1)]
        assert [len(s["x"]) for s in scans if s is not None] == [1, 1]
        # Points far apart in time keep their times (a delta holds 255 us).
        n = 50
        az = np.radians(np.linspace(-30, 30, n))
        tx.send("scan", {"x": 10 * np.cos(az), "y": -10 * np.sin(az), "z": np.zeros(n)})
        tx.send("scan", {"x": [10.0], "y": [0.0], "z": [0.0]})
        tx.send("scan", {"x": [10.0], "y": [0.0], "z": [0.0]})
        drained = [rx.recv(timeout=1) for _ in range(2)]
        sparse = drained[-1]
        assert sparse is not None and len(sparse["x"]) == n
        assert sparse["time"][-1] == pytest.approx(0.1 * (n - 1) / n, abs=1e-5)
