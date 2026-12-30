"""``python -m hilspy.studio [system.json]``."""

import argparse
import json
import webbrowser
from pathlib import Path

from hilspy.studio._project import Project
from hilspy.studio._server import STATIC, make_server


def main() -> None:
    parser = argparse.ArgumentParser(
        prog="python -m hilspy.studio",
        description="Edit, run and watch virtual ECUs (state charts and FMUs) in the browser.",
    )
    parser.add_argument(
        "system", nargs="?", default="system.json", type=Path, help="system file (made if missing)"
    )
    parser.add_argument("--port", type=int, default=8765, help="0 for any free port")
    parser.add_argument("--no-browser", action="store_true", help="do not open a browser")
    args = parser.parse_args()
    system: Path = args.system
    if not (STATIC / "studio_bg.wasm").exists():
        parser.exit(1, "The page is not built. In a checkout: uv run tools/build_studio.py\n")
    if not system.exists():
        system.write_text(json.dumps({"buses": {}, "ecus": {}}, indent=2) + "\n", encoding="utf-8")
    server = make_server(Project(system), args.port)
    url = f"http://localhost:{server.server_port}/"
    print(f"{system}: {url} (Ctrl+C to stop)")
    if not args.no_browser:
        webbrowser.open(url)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.project.stop()
        server.server_close()


if __name__ == "__main__":
    main()
