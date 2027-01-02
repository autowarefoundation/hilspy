"""tools/build_pages.py, without building: what it fetches stays in target/."""

from __future__ import annotations

import runpy
import subprocess
import sys
from pathlib import Path

import pytest

TOOLS = Path(__file__).resolve().parent.parent / "tools"


def git(repository: Path, *arguments: str) -> str:
    identity = ["-c", "user.name=test", "-c", "user.email=test@example.com"]
    command = ["git", "-C", str(repository), *identity, *arguments]
    return subprocess.run(command, check=True, capture_output=True, text=True).stdout.strip()


def repository(at: Path, file: str) -> str:
    at.mkdir()
    (at / file).write_text(file)
    git(at, "init", "-q")
    git(at, "add", file)
    git(at, "commit", "-q", "-m", file)
    return git(at, "rev-parse", "HEAD")


@pytest.mark.skipif(not TOOLS.exists(), reason="needs the checkout")
def test_a_cache_without_files_does_not_touch_the_checkout(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(sys, "path", [str(TOOLS), *sys.path])
    checkout = runpy.run_path(str(TOOLS / "build_pages.py"))["checkout"]
    wanted = repository(tmp_path / "upstream", "tcc.c")
    own = repository(tmp_path / "hilspy", "ours")
    source = tmp_path / "hilspy" / "target" / "tinycc"

    checkout(source, str(tmp_path / "upstream"), wanted)
    for file in [*source.rglob("*")]:  # as CI's cache of target/ does
        if file.is_file():
            file.chmod(0o666)  # Windows deletes no read-only file
            file.unlink()
    for _ in range(2):  # and once more, where nothing is to be fetched
        checkout(source, str(tmp_path / "upstream"), wanted)
        assert (source / "tcc.c").read_text() == "tcc.c"
        assert (tmp_path / "hilspy" / "ours").exists()
        assert git(tmp_path / "hilspy", "rev-parse", "HEAD") == own
