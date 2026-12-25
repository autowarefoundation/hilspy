"""v4l2:// (Linux).

The device tests run when ``HILSPY_TEST_V4L2`` names a v4l2loopback device,
e.g.::

    uv run --group setup tools/setup_host.py             # /dev/video10
    HILSPY_TEST_V4L2=/dev/video10 uv run pytest tests/test_v4l2.py
"""

from __future__ import annotations

import os
import select
import struct
import time
import zlib

import pytest

import hilspy
from hilspy import Message

DEVICE = os.environ.get("HILSPY_TEST_V4L2")
needs_device = pytest.mark.skipif(not DEVICE, reason="HILSPY_TEST_V4L2 is not set")


def test_a_missing_device_or_feature_is_an_error() -> None:
    # On Linux the device is missing; elsewhere the scheme is.
    with pytest.raises(hilspy.Error):
        hilspy.open("v4l2:///nonexistent/video0?width=4&height=2")


def read_frame(device: str, size: int, timeout: float = 5.0) -> bytes:
    """One frame read as a V4L2 capture client (read() I/O) would."""
    deadline = time.monotonic() + timeout
    error: OSError | None = None
    while True:
        try:
            fd = os.open(device, os.O_RDONLY | os.O_NONBLOCK)
            try:
                select.select([fd], [], [], 0.5)
                data = os.read(fd, size)
                if len(data) == size:
                    return data
            finally:
                os.close(fd)
        except OSError as e:
            error = e  # exclusive_caps: no capture side until the writer streams
        if time.monotonic() > deadline:
            raise error or TimeoutError(f"no frame from {device}")
        time.sleep(0.05)


@needs_device
def test_frames_reach_a_capture_client() -> None:
    assert DEVICE
    w, h = 64, 48
    frame = bytes(range(256)) * (w * h * 2 // 256)  # YUY2 in, YUY2 out: unchanged
    with hilspy.open(f"v4l2://{DEVICE}?format=YUY2&width={w}&height={h}") as camera:
        camera.send(Message(data=frame))
        streaming = camera.every(1 / 30, Message(data=frame))
        try:
            assert read_frame(DEVICE, len(frame)) == frame
            assert camera.recv(timeout=0.01) is None  # an output receives nothing
        finally:
            streaming.stop()
        assert streaming.last_error is None


@needs_device
def test_rgb_frames_are_converted() -> None:
    assert DEVICE
    w, h = 32, 16
    with hilspy.open(f"v4l2://{DEVICE}?width={w}&height={h}") as camera:  # RGB -> YUY2
        streaming = camera.every(1 / 30, Message(data=bytes([255, 0, 0]) * (w * h)))
        try:
            frame = read_frame(DEVICE, w * h * 2)
        finally:
            streaming.stop()
        y, u, v = frame[0], frame[1], frame[3]
        assert 60 <= y <= 100 and u < 110 and v > 200  # red in BT.601
        with pytest.raises(hilspy.Error):
            camera.send(Message(data=b"too short"))


@needs_device
def test_a_capture_client_finds_a_camera_before_the_first_send() -> None:
    assert DEVICE
    w, h = 64, 48
    with hilspy.open(f"v4l2://{DEVICE}?format=YUY2&width={w}&height={h}"):
        # Nothing sent yet: the black frame from the open makes it a camera.
        frame = read_frame(DEVICE, w * h * 2)
        assert all(y <= 20 for y in frame[0::2])
        assert all(abs(c - 128) <= 2 for c in frame[1::2])
    # And it closes, with no frame of its own sent.


@needs_device
def test_closes_after_a_single_frame() -> None:
    assert DEVICE
    w, h = 64, 48
    with hilspy.open(f"v4l2://{DEVICE}?format=YUY2&width={w}&height={h}") as camera:
        camera.send(Message(data=bytes(w * h * 2)))


def png(w: int, h: int, rgb: tuple[int, int, int]) -> bytes:
    """A one-color 8-bit RGB PNG."""

    def chunk(kind: bytes, data: bytes) -> bytes:
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    rows = b"".join(b"\0" + bytes(rgb) * w for _ in range(h))
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(rows))
        + chunk(b"IEND", b"")
    )


@needs_device
def test_png_frames_are_decoded_and_scaled() -> None:
    assert DEVICE
    w, h = 64, 48
    with hilspy.open(f"v4l2://{DEVICE}?format=png&width={w}&height={h}") as camera:
        streaming = camera.every(1 / 30, Message(data=png(16, 8, (255, 255, 255))))
        try:
            deadline = time.monotonic() + 5
            while True:  # past the black frame of the open
                frame = read_frame(DEVICE, w * h * 2)
                if all(y >= 230 for y in frame[0::2]) or time.monotonic() > deadline:
                    break
        finally:
            streaming.stop()
        assert all(y >= 230 for y in frame[0::2])
        with pytest.raises(hilspy.Error):
            camera.send(Message(data=b"not a png"))
        camera.send(Message(data=png(16, 8, (0, 0, 0))))  # and it still sends
