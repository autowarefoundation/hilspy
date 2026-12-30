"""Build the page of hilspy.studio: Rust to WebAssembly.

Compiles `studio/` for wasm32-unknown-unknown and writes `studio.js` and
`studio_bg.wasm` to `python/hilspy/studio/static/`, from where the wheel and
the source distribution take them. They are not committed.

    python tools/build_studio.py

Needs cargo; the wasm target and the matching wasm-bindgen are installed when
they are missing (wasm-bindgen into `studio/target/`).
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
STUDIO = ROOT / "studio"
TARGET = STUDIO / "target"
STATIC = ROOT / "python" / "hilspy" / "studio" / "static"
WASM = "wasm32-unknown-unknown"


def wasm_bindgen() -> str:
    """The wasm-bindgen of the version studio/Cargo.toml pins."""
    pin = re.search(r'^wasm-bindgen = "=(.+)"$', (STUDIO / "Cargo.toml").read_text(), re.M)
    if pin is None:
        sys.exit("studio/Cargo.toml does not pin wasm-bindgen")
    version = pin.group(1)
    own = TARGET / "tools"
    exe = own / "bin" / ("wasm-bindgen.exe" if os.name == "nt" else "wasm-bindgen")
    for candidate in ("wasm-bindgen", str(exe)):
        try:
            out = subprocess.run([candidate, "--version"], capture_output=True, text=True)
        except OSError:
            continue
        if out.stdout.split()[1:2] == [version]:
            return candidate
    install = ["cargo", "install", "wasm-bindgen-cli", "--version", version, "--locked"]
    subprocess.run([*install, "--root", str(own)], check=True)
    return str(exe)


def main() -> None:
    try:
        subprocess.run(["rustup", "target", "add", WASM], check=True)
    except FileNotFoundError:
        pass  # not a rustup toolchain: cargo says whether it has the target
    subprocess.run(
        ["cargo", "build", "--release", "--locked", "--target", WASM],
        cwd=STUDIO,
        env={**os.environ, "CARGO_TARGET_DIR": str(TARGET)},
        check=True,
    )
    built = TARGET / WASM / "release" / "hilspy-studio.wasm"
    bindgen = [wasm_bindgen(), "--target", "web", "--no-typescript", "--remove-name-section"]
    subprocess.run(
        [*bindgen, "--out-name", "studio", "--out-dir", str(STATIC), str(built)], check=True
    )
    size = (STATIC / "studio_bg.wasm").stat().st_size
    print(f"{STATIC}: studio_bg.wasm, {size / 1024:.0f} KiB")


if __name__ == "__main__":
    main()
