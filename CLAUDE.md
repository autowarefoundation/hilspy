# hilspy

HILS I/O library: a Rust core (`crates/hilspy-core`) with a thin PyO3 layer
(`crates/hilspy-python`, module `hilspy._hilspy`) and a Python package
(`python/hilspy`). State charts (virtual ECUs) are `crates/hilspy-chart`, their
WebAssembly editor `studio/` (served by `python/hilspy/studio`, or without a
server by `web/` on GitHub Pages). Intended to be embedded in a scenario library
(`autoware_carla_scenario`). Design: `docs/design.md`.

## Commands

```sh
uv sync                                   # build the extension (maturin) + dev deps
uv run pytest                             # Python tests (cantools cross-checks DBC)
cargo test -p hilspy-chart -p hilspy-core # Rust tests
cargo fmt --all && cargo clippy --all-targets -- -D warnings
uv run ruff check . && uv run ruff format . && uv run mypy
HILSPY_TEST_VCAN=vcan0 uv run pytest tests/test_socketcan.py   # needs vcan0 (CI job `socketcan`)
uv run --group setup tools/setup_host.py   # v4l2loopback /dev/video10
uv run --group setup tools/setup_host.py --vcan vcan0:fd --no-v4l2   # vcan0 (CI job `socketcan`)
HILSPY_TEST_V4L2=/dev/video10 uv run pytest tests/test_v4l2.py   # CI job `v4l2`
uv run tools/build_studio.py               # studio/ -> python/hilspy/studio/static (wasm; not committed)
(cd studio && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test)
HILSPY_TEST_BROWSER=chromium uv run --with playwright pytest tests/test_studio_page.py   # CI job `studio`
uv run --group pages tools/build_pages.py  # the studio without a server -> build/pages
(cd web && cargo fmt --check)              # its Rust builds for wasm32-wasip1 only (build_pages.py)
HILSPY_TEST_PAGES=build/pages HILSPY_TEST_BROWSER=chromium uv run --with playwright pytest tests/test_pages.py   # CI job `pages`
docker build -t hilspy-dashboard dashboard   # Prometheus + Perses image (CI job `dashboard`)
uv run tools/setup_host.py --dashboard --no-v4l2   # docker pull the image of this version
```

`uv sync` rebuilds the extension when Rust sources change (`tool.uv.cache-keys`).

## Rules

- Behaviour lives in `hilspy-core`; `hilspy-python` only converts types,
  releases the GIL around every core call that can reach a transport or codec,
  and wraps Python plugins as Rust traits. `hilspy-core` must not depend on PyO3.
- The Python API is deliberately tiny: `open`, `Channel`, `merge`, `Message`,
  `Periodic`, `Clock`, `Error`, `register_transport`, `register_codec`
  (`tests/test_api.py` pins it). New I/O goes behind a transport (URL scheme),
  new formats behind a codec (name), configured by URL query / codec options;
  do not add public Python classes or functions per format or transport.
- Use existing Rust crates for formats and I/O (`can-dbc`, `libsbf`,
  `socketcan`); do not hand-write a parser a maintained crate provides.
- `Channel`/`merge`/`open` are Python (`python/hilspy/_channel.py`) over the
  Rust `_Channel`: asyncio glue only; receiving stays in Rust
  (`Channel::subscribe`, one thread per channel).
- Every Python-visible change updates `python/hilspy/_hilspy.pyi`; mypy runs
  in strict mode over the package, tests and examples.
- `socketcan` is Linux-only: keep it behind `cfg(target_os = "linux")` so the
  core builds elsewhere (`can://` then reports that it needs Linux).
- `v4l2://` is Linux-only like `socketcan`, and links no system library: it
  converts frames in Rust and talks to the device by ioctl and mmap
  (`transport/v4l2/`), so the wheels carry it. Host setup goes
  in the ansible playbooks under `python/hilspy/ansible/` (`v4l2loopback.yml`,
  `vcan.yml`): they ship in the wheel, so `scenario-hils --setup`
  (autoware_carla_scenario) runs them with variables it derives from its
  configuration. Their variables are an interface: keep them compatible.
- Virtual ECUs (`ecu://`) are FMUs. The chart model, its checks and the C it
  becomes live in `hilspy-chart`, which does no I/O and must build for wasm32:
  the studio's page uses the same code. Do not check charts anywhere else.
  Guards and actions are C, passed to the C compiler as they are written
  (`code.rs`): do not parse or translate them, and add no syntax of our own.
  The files (`*.chart.json`, `system.json`), the `ecu.*` trace messages and the
  text of a transition's log message are interfaces: keep them compatible.
- `python -m hilspy.fuzz` (`ecu/explore/`) searches with LibAFL: use what it
  has, do not write a fuzzer of our own. Its report (`--output`) and its exit
  status are interfaces.
- Embedded code as an ECU (`"command"`): `python/hilspy/include/hilspy_sil.h`
  is C99 (and C++) for POSIX without dependencies, ships in the wheel and is
  compiled into users' code: keep its functions compatible, and raise the
  version of its protocol when `ecu/process.rs` no longer understands an old
  one. `python/hilspy/examples/ecus/firmware` must behave exactly as
  `brake.chart.json`, and each of its `BRAKE_BUG`s must be found
  (`tests/test_embedded_ecu.py`). `hilspy.examples` ships in the wheel and
  runs without a checkout: it writes to temporary directories only.
- `studio/` is a workspace of its own with its own `Cargo.lock`; its
  `wasm-bindgen` is pinned to the CLI that `tools/build_studio.py` installs.
  The studio's server stays on the loopback interface with its `Host` /
  `Origin` checks: it runs native code on request.
- `web/` is the studio on GitHub Pages, without a server: `backend.js` answers
  what `python/hilspy/studio/_server.py` answers, so change both together.
  `hilspy-core` must build for `wasm32-wasip1`: native code and its crates
  stay behind `cfg(not(target_family = "wasm"))` (`ecu/*/native.rs`), with what
  a browser has in `web.rs`. Nothing that is fetched may be unpinned.
- MCP (`python/hilspy/agent.py`) only relays; its tools run in the page
  (`studio/src/agent.rs`). A tool is added to both. Keep the protocol that of
  autoware_carla_scenario's `editor_bridge`, and its token and `Origin` checks.
- LiDAR sensors are data, not code: a model is a profile in
  `crates/hilspy-core/lidar/profiles/*.txtpb` (schema `lidar_profile.proto`).
  After editing either, run `cargo run -p hilspy-core --example lidar_profiles`
  and commit the regenerated `lidar/profiles.binpb` (`tests/lidar_profiles.rs`
  checks it). Extend the schema and the generic engine (`src/lidar/`) only for
  a layout no profile can express.
- Metrics are OpenTelemetry instruments in `hilspy-core` (`src/telemetry/`),
  configured by the standard `OTEL_*` variables only (no Python API). A new
  or renamed metric updates the table in `telemetry/mod.rs`, the README and,
  if shown, `dashboard/perses/provisioning/dashboard.yaml`
  (`tests/test_dashboard.py`). The dashboard image's Prometheus and Perses
  versions are the `ARG`s in `dashboard/Dockerfile`; it keeps no `RUN` step.
- New behaviour gets a Rust unit test in the core and a Python test; DBC
  bit-layout changes must keep `tests/test_dbc.py::test_matches_cantools` green.
- The Python package supports 3.10+ (abi3 wheel); write 3.10-compatible code.
- Versions: never edit them by hand. `tools/bump_version.py` keeps
  `pyproject.toml`, `Cargo.toml`, `uv.lock` and the `Cargo.lock` files in step
  (`tests/test_version.py`); the release workflow runs it on merge.
- Every PR gets exactly one label: `bump patch` / `bump minor` / `bump major`
  / `no release` (`docs/releasing.md`). Merging a bump label tags `vX`,
  builds wheels + sdist (`build-dist.yml`) and publishes to PyPI.
- All repository content is in English.
