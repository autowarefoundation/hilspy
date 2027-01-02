// The libraries of an FMU for other computers, built in the page: TinyCC,
// itself WebAssembly (tools/build_pages.py), one for each platform. What
// clang there can build is WebAssembly only.

import { ConsoleStdout, Directory, File, OpenFile, PreopenDirectory, WASI } from "./wasi/index.js";
import { unzipSync } from "./fflate.js";

const encoder = new TextEncoder();
const COMMON = ["-nostdinc", "-isystem", "/tcc/include", "-shared", "-nostdlib", "-fvisibility=hidden"];

/** FMI's names of them, and how TinyCC is asked. */
const PLATFORMS = {
  "x86_64-linux": {
    tcc: "x86_64", suffix: ".so",
    sources: ["/tcc/lib/libtcc1.c", "/tcc/lib/va_list.c"],
  },
  "aarch64-linux": { tcc: "arm64", suffix: ".so", sources: ["/tcc/lib/lib-arm64.c"] },
  "x86_64-windows": {
    tcc: "win64", suffix: ".dll",
    sources: ["/libc/windows_dll.c", "/tcc/lib/libtcc1.c", "/tcc/win32/lib/chkstk.S"],
  },
};

/** The files of an archive below its directories. */
function unpack(archive) {
  const root = new Map();
  for (const [path, bytes] of Object.entries(unzipSync(archive))) {
    const parts = path.split("/");
    const name = parts.pop();
    let at = root;
    for (const part of parts) {
      if (!at.has(part)) at.set(part, new Directory(new Map()));
      at = at.get(part).contents;
    }
    if (name) at.set(name, new File(bytes));
  }
  return root;
}

export class Tcc {
  /** `modules`: by PLATFORMS' `tcc`; `archive`: tcc/ and libc/ (tcc.zip). */
  constructor(modules, archive) {
    this.modules = modules;
    this.files = unpack(archive);
  }

  #run(name, args, work) {
    let said = "";
    const say = ConsoleStdout.lineBuffered((line) => { said += `${line}\n`; });
    const at = (path) => new PreopenDirectory(path, this.files.get(path.slice(1)).contents);
    const wasi = new WASI(["tcc", ...args], [], [
      new OpenFile(new File([])), say, say, at("/tcc"), at("/libc"), new PreopenDirectory("/work", work),
    ], { debug: false });
    const instance = new WebAssembly.Instance(this.modules[name], {
      wasi_snapshot_preview1: wasi.wasiImport,
    });
    const status = wasi.start(instance);
    // It takes a function it does not know for one of a library.
    if (status !== 0 || said.includes("implicit declaration")) {
      throw new Error(`TinyCC failed: ${said.trim()}`);
    }
  }

  /**
   * The libraries of the FMU `model` with the `sources` (texts by path): bytes
   * by their paths in it.
   */
  build(model, sources) {
    const binaries = {};
    for (const [platform, { tcc, suffix, sources: own }] of Object.entries(PLATFORMS)) {
      const work = new Map([["stub.c", new File(encoder.encode("int hilspy_stub;\n"))]]);
      for (const [path, text] of Object.entries(sources)) {
        if (path.startsWith("sources/")) work.set(path.slice(8), new File(encoder.encode(text)));
      }
      const args = [...COMMON, "-o", "/work/library"];
      if (tcc === "win64") {
        args.push("-isystem", "/tcc/win32/include", "-L/tcc/win32/lib", "/work/chart.c", ...own, "-lmsvcrt");
      } else {
        // Named, not read: these are on every Linux with glibc.
        for (const library of ["libm.so.6", "libc.so.6"]) {
          this.#run(tcc, ["-B/tcc", "-shared", "-nostdlib", `-Wl,-soname=${library}`, "-o", `/work/${library}`, "/work/stub.c"], work);
        }
        // Without it a library asks for a stack that is code, and glibc
        // from 2.41 on does not load it.
        args.push("-Wl,-z,noexecstack", "-isystem", "/libc", "/work/chart.c", ...own, "/work/libm.so.6", "/work/libc.so.6");
      }
      this.#run(tcc, ["-B/tcc", ...args], work);
      binaries[`binaries/${platform}/${model}${suffix}`] = work.get("library").data;
    }
    return binaries;
  }
}
