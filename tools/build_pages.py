"""Build hilspy studio as a static site, for GitHub Pages: no server at all.

    uv run --group pages tools/build_pages.py          # to build/pages/
    python -m http.server -d build/pages               # look at it

The page is that of `hilspy.studio` (tools/build_studio.py). In the place of
its server is `web/`: hilspy-core compiled to WebAssembly (WASI), clang as
WebAssembly (npm: @yowasp/clang), which compiles charts to run in the page,
and TinyCC, compiled here to WebAssembly, which compiles them for the FMUs
that the page gives out.

What is fetched is pinned: npm packages by their hash, TinyCC by its commit.
Needs cargo (rustup), git and zig (dependency group `pages`).
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import importlib.util
import io
import os
import re
import shutil
import subprocess
import sys
import tarfile
import urllib.request
import zipfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import build_studio
from bump_version import current_version

ROOT = Path(__file__).resolve().parent.parent
WEB = ROOT / "web"
TARGET = WEB / "target"
EXAMPLE = ROOT / "python" / "hilspy" / "examples" / "ecus"
WASM = "wasm32-wasip1"

#: npm packages: version and integrity, as in the registry.
PACKAGES = {
    "@yowasp/clang": (
        "22.0.0-git20695-13",
        "sha512-nNIUdoQKrttdSEvO7gpkgczB1fhRtiWEqxYNJHloD9EBf0HBu1bvcYnkTYTmUacXDItRGTFWnogWKnfS"
        "e+04Cg==",
    ),
    "fflate": (
        "0.8.4",
        "sha512-31zLjOeUJqsPvFbeH42HtJbWsD1yuoqmx8qkBr34rC7FbWbN8R8wdFydoXLcT2zM+LjOdXZxUQ6e7lcu"
        "b5vuoQ==",
    ),
    "@bjorn3/browser_wasi_shim": (
        "0.4.2",
        "sha512-/iHkCVUG3VbcbmEHn5iIUpIrh7a7WPiwZ3sHy4HZKZzBdSadwdddYDZAII2zBvQYV0Lfi8naZngPCN7W"
        "PHI/hA==",
    ),
}
TINYCC = "https://github.com/TinyCC/tinycc"
TINYCC_COMMIT = "ec246b34fea6d0ff5851f954194a9cfa392067ce"
#: Of TinyCC, by the name in web/tcc.js.
TARGETS = {
    "x86_64": ["-DTCC_TARGET_X86_64"],
    "arm64": ["-DTCC_TARGET_ARM64"],
    "win64": ["-DTCC_TARGET_X86_64", "-DTCC_TARGET_PE"],
}
#: What TinyCC reads when it compiles.
TCC_FILES = ("include", "lib", "win32/include", "win32/lib")

LICENSES = f"""\
This page is hilspy studio (https://github.com/autowarefoundation/hilspy),
licensed under the Apache License, Version 2.0. It contains:

* clang/: LLVM and clang with the WASI SDK, as packaged by YoWASP
  (https://www.npmjs.com/package/@yowasp/clang): Apache License 2.0 with LLVM
  Exceptions; the packaging: ISC.
* tcc-*.wasm, tcc.zip: TinyCC ({TINYCC}, commit
  {TINYCC_COMMIT}): GNU Lesser General Public License,
  version 2.1 or later; the text is in tcc.zip (tcc/COPYING). Built by
  tools/build_pages.py of hilspy, with the sources of web/tcc/, from which it
  can be built again and put in the place of these files.
* fflate.js (https://github.com/101arrowz/fflate): MIT.
* wasi/ (https://github.com/bjorn3/browser_wasi_shim): MIT or Apache-2.0.
* engine.wasm, studio_bg.wasm: also the Rust crates named in web/Cargo.lock and
  studio/Cargo.lock of hilspy, each under its own license.
"""


def package(name: str) -> dict[str, bytes]:
    """The files of an npm package, by path; kept in `web/target/`."""
    version, integrity = PACKAGES[name]
    base = name.rsplit("/", 1)[-1]
    kept = TARGET / "npm" / f"{base}-{version}.tgz"
    if not kept.exists():
        url = f"https://registry.npmjs.org/{name}/-/{base}-{version}.tgz"
        with urllib.request.urlopen(url) as response:
            data = response.read()
        kept.parent.mkdir(parents=True, exist_ok=True)
        kept.write_bytes(data)
    data = kept.read_bytes()
    found = "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode()
    if found != integrity:
        kept.unlink()
        sys.exit(f"{name} {version} is not what it was: {found}")
    files = {}
    with tarfile.open(fileobj=io.BytesIO(data)) as archive:
        for member in archive:
            content = archive.extractfile(member) if member.isfile() else None
            if content is not None:
                files[member.name.split("/", 1)[1]] = content.read()
    return files


def zig() -> tuple[Path, Path]:
    """`cc` and `ar` for WASI, as cargo's build scripts call them."""
    if importlib.util.find_spec("ziglang") is None:
        sys.exit("zig is missing: uv run --group pages tools/build_pages.py")
    tools = TARGET / "tools"
    tools.mkdir(parents=True, exist_ok=True)
    python = f'"{sys.executable}" -m ziglang'
    # Without cc-rs' name of the target: zig has one of its own.
    cc, ar = tools / "cc", tools / "ar"
    drop = 'for a; do shift; case "$a" in --target=*) ;; *) set -- "$@" "$a";; esac; done'
    cc.write_text(f'#!/bin/sh\n{drop}\nexec {python} cc --target=wasm32-wasi "$@"\n')
    ar.write_text(f'#!/bin/sh\nexec {python} ar "$@"\n')
    for tool in (cc, ar):
        tool.chmod(0o755)
    return cc, ar


def engine(out: Path, cc: Path, ar: Path) -> None:
    """hilspy-core, for the page's workers."""
    try:
        subprocess.run(["rustup", "target", "add", WASM], check=True)
    except FileNotFoundError:
        pass  # not a rustup toolchain: cargo says whether it has the target
    subprocess.run(
        ["cargo", "build", "--release", "--locked", "--target", WASM],
        cwd=WEB,
        env={
            **os.environ,
            "CARGO_TARGET_DIR": str(TARGET),
            "CC_wasm32_wasip1": str(cc),
            "AR_wasm32_wasip1": str(ar),
        },
        check=True,
    )
    shutil.copy(TARGET / WASM / "release" / "hilspy_web.wasm", out / "engine.wasm")


def checkout(source: Path, url: str, commit: str) -> None:
    """The files of a commit, in `source`.

    CI's cache of target/ keeps the folders of `.git` without their files. So
    git is told which repository it works on: it would look for one further up,
    and check the commit out over hilspy's own. And `git init` comes first,
    always: it mends such a repository, and leaves a whole one as it is."""
    git = ["git", f"--git-dir={source / '.git'}", f"--work-tree={source}"]
    source.mkdir(parents=True, exist_ok=True)
    subprocess.run([*git, "init", "-q"], check=True)
    fetched = subprocess.run([*git, "cat-file", "-e", f"{commit}^{{commit}}"], capture_output=True)
    if fetched.returncode != 0:
        subprocess.run([*git, "fetch", "-q", "--depth=1", url, commit], check=True)
    subprocess.run([*git, "checkout", "-q", "--force", commit], cwd=source, check=True)


def tinycc(out: Path, cc: Path) -> None:
    """TinyCC for each system that an FMU has a library for, and its files."""
    source = TARGET / "tinycc"
    checkout(source, TINYCC, TINYCC_COMMIT)
    version = (source / "VERSION").read_text().strip()
    (source / "config.h").write_text(
        f'#define TCC_VERSION "{version}"\n#define CONFIG_TCCDIR "/tcc"\n'
    )
    without = ["BACKTRACE", "BCHECK", "SEMLOCK"]
    common = [
        *[str(cc), "-Os", "-s", "-w", "-include", str(WEB / "tcc" / "wasi.h")],
        *["-DONE_SOURCE=1", "-DCONFIG_TCC_STATIC", *(f"-DCONFIG_TCC_{w}=0" for w in without)],
    ]
    for name, options in TARGETS.items():
        output = str(out / f"tcc-{name}.wasm")
        subprocess.run([*common, *options, "-o", output, "tcc.c"], cwd=source, check=True)
    with zipfile.ZipFile(out / "tcc.zip", "w", zipfile.ZIP_DEFLATED) as archive:
        archive.write(source / "COPYING", "tcc/COPYING")
        for base, root, parts in (
            ("tcc", source, TCC_FILES),
            ("libc", WEB / "tcc" / "libc", ("",)),
        ):
            for part in parts:
                for file in sorted((root / part).rglob("*")):
                    if file.is_file():
                        archive.write(file, f"{base}/{file.relative_to(root).as_posix()}")


def page(out: Path) -> None:
    """The studio's page with `web/` in the place of its server."""
    static = build_studio.STATIC
    for name in ("style.css", "boot.js", "studio.js", "studio_bg.wasm"):
        shutil.copy(static / name, out / name)
    html = (static / "index.html").read_text()
    for before, more in (
        ("    <title>", f'    <meta name="hilspy-version" content="{current_version()}">\n'),
        ('    <script type="module"', '    <script type="module" src="backend.js"></script>\n'),
    ):
        if html.count(before) != 1:
            sys.exit(f"index.html has not one {before.strip()}")
        html = html.replace(before, more + before)
    (out / "index.html").write_text(html)
    for script in WEB.glob("*.js"):
        shutil.copy(script, out / script.name)
    with zipfile.ZipFile(out / "example.zip", "w", zipfile.ZIP_DEFLATED) as archive:
        for file in [EXAMPLE / "system.json", *sorted(EXAMPLE.glob("*.chart.json"))]:
            archive.write(file, file.name)
        archive.write(EXAMPLE / "network.dbc", "network.dbc")
    (out / "licenses.txt").write_text(LICENSES)
    # GitHub Pages: files as they are.
    (out / ".nojekyll").touch()


def packages(out: Path) -> None:
    for path, data in package("@yowasp/clang").items():
        if path.startswith("gen/"):
            file = out / "clang" / path[4:]
            file.parent.mkdir(exist_ok=True)
            file.write_bytes(data)
    (out / "fflate.js").write_bytes(package("fflate")["esm/browser.js"])
    for path, data in package("@bjorn3/browser_wasi_shim").items():
        if re.fullmatch(r"dist/\w+\.js", path):
            file = out / "wasi" / path[5:]
            file.parent.mkdir(exist_ok=True)
            file.write_bytes(data)


def main() -> None:
    parser = argparse.ArgumentParser(description=(__doc__ or "").splitlines()[0])
    parser.add_argument("--output", type=Path, default=ROOT / "build" / "pages")
    parser.add_argument("--skip-studio", action="store_true", help="tools/build_studio.py has run")
    args = parser.parse_args()
    out = args.output.resolve()
    if out.exists() and not (out / ".nojekyll").exists() and any(out.iterdir()):
        sys.exit(f"{out} is not a page that this has built")
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True)
    if not args.skip_studio:
        build_studio.main()
    cc, ar = zig()
    with ThreadPoolExecutor() as pool:
        jobs = [
            pool.submit(packages, out),
            pool.submit(engine, out, cc, ar),
            pool.submit(tinycc, out, cc),
        ]
        for job in jobs:
            job.result()
    page(out)
    size = sum(f.stat().st_size for f in out.rglob("*") if f.is_file())
    print(f"{out}: {size / 1024 / 1024:.0f} MiB")


if __name__ == "__main__":
    main()
