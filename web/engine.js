// The core of hilspy in this thread: hilspy-web (Rust, WASI), and what
// crates/hilspy-core/src/ecu/host.rs asks of a page: clang, and the loading of
// what it builds as a system loads a shared library.
//
// Everything here blocks: it is for a worker (worker.js).

import {
  ConsoleStdout, Directory, File, OpenFile, PreopenDirectory, WASI,
} from "./wasi/index.js";

const decoder = new TextDecoder();
const encoder = new TextEncoder();

/** The chart's code did something that the program does not survive. */
export class Crash extends Error {}

/** The sizes in a module's `dylink.0`, as clang writes it for -shared. */
function needs(module) {
  const [section] = WebAssembly.Module.customSections(module, "dylink.0");
  const bytes = new Uint8Array(section);
  let at = 0;
  const number = () => {
    let value = 0;
    for (let shift = 0; ; shift += 7) {
      const byte = bytes[at++];
      value |= (byte & 0x7f) << shift;
      if (byte < 0x80) return value;
    }
  };
  while (at < bytes.length) {
    const kind = number();
    const end = number() + at;
    if (kind === 1) return { memory: number(), align: 1 << number(), table: number() };
    at = end;
  }
  return { memory: 0, align: 1, table: 0 };
}

/** The files below a directory, as clang takes and gives them. */
function tree(directory) {
  const all = {};
  for (const [name, inode] of directory.contents) {
    all[name] = inode instanceof Directory ? tree(inode) : inode.data;
  }
  return all;
}

function directory(files) {
  const all = new Map();
  for (const [name, content] of Object.entries(files)) {
    const part = typeof content === "string" ? encoder.encode(content) : content;
    all.set(name, part instanceof Uint8Array ? new File(part) : directory(part));
  }
  return new Directory(all);
}

export class Engine {
  /** `module` is hilspy_web.wasm; `clang` runs @yowasp/clang, loaded before. */
  constructor(module, clang) {
    this.module = module;
    this.clang = clang;
    this.project = new Map();
    this.#begin();
  }

  #begin() {
    this.said = "";
    this.stuck = false;
    this.libraries = new Map();
    this.next = 1;
    this.free = [];
    this.tmp = new PreopenDirectory("/tmp", new Map());
    const say = ConsoleStdout.lineBuffered((line) => { this.said += `${line}\n`; });
    const wasi = new WASI([], [], [
      new OpenFile(new File([])), say, say,
      this.tmp, new PreopenDirectory("/project", this.project),
    ], { debug: false });
    const text = (at, size) => decoder.decode(new Uint8Array(this.exports.memory.buffer, at, size));
    const instance = new WebAssembly.Instance(this.module, {
      wasi_snapshot_preview1: wasi.wasiImport,
      hilspy: {
        compile: (a, an, r, rn, s, sn) => this.#compile(JSON.parse(text(a, an)), text(r, rn), text(s, sn)),
        load: (p, n) => this.#load(text(p, n)),
        symbol: (library, p, n) => this.#symbol(library, text(p, n)),
        unload: (library) => this.#unload(library),
      },
    });
    this.exports = instance.exports;
    wasi.initialize(instance);
    this.exports.hilspy_begin();
  }

  /** The files of the project: bytes by their path in it. */
  setFiles(files) {
    const nested = {};
    for (const [path, bytes] of Object.entries(files)) {
      const parts = path.split("/");
      const name = parts.pop();
      let at = nested;
      for (const part of parts) at = at[part] ??= {};
      at[name] = bytes;
    }
    this.project.clear();
    for (const [name, inode] of directory(nested).contents) this.project.set(name, inode);
  }

  /** Where a path of the program is: the directory and the name in it. */
  #place(path) {
    const [, root, ...parts] = path.split("/");
    let at = root === "tmp" ? this.tmp.dir : null;
    const name = parts.pop();
    for (const part of parts) at = at?.contents.get(part);
    return at ? [at, name] : null;
  }

  #compile(args, root, said) {
    const [parent, name] = this.#place(root);
    const all = parent.contents.get(name);
    let messages = "";
    let status = 0;
    try {
      const files = this.clang(
        args.map((a) => (a.startsWith(`${root}/`) ? a.slice(root.length + 1) : a)),
        tree(all),
        { synchronously: true, stdout: null, stderr: (b) => { if (b) messages += decoder.decode(b); } },
      );
      all.contents = directory(files).contents;
    } catch (e) {
      status = e.code ?? 1;
      if (e.code === undefined) messages += String(e);
    }
    const [where, file] = this.#place(said);
    where.contents.set(file, new File(encoder.encode(messages)));
    return status;
  }

  #load(path) {
    const [parent, name] = this.#place(path) ?? [];
    const file = parent?.contents.get(name);
    if (!file) return 0;
    const module = new WebAssembly.Module(file.data);
    const { memory: size, align, table: count } = needs(module);
    const { memory, malloc, __indirect_function_table: table, __stack_pointer } = this.exports;
    const room = malloc(size + align);
    if (!room) return 0;
    const base = Math.ceil(room / align) * align;
    new Uint8Array(memory.buffer, room, size + align).fill(0);
    const library = { room, base, slots: [], symbols: new Map() };
    const first = count ? table.grow(count) : 0;
    const env = {
      memory, __indirect_function_table: table, __stack_pointer,
      __memory_base: new WebAssembly.Global({ value: "i32" }, base),
      __table_base: new WebAssembly.Global({ value: "i32" }, first),
      h_stuck: () => { this.stuck = true; throw new Crash("never returns"); },
    };
    // Addresses the module finds only when it is there: its own, mostly.
    const later = [];
    const imports = { env: {}, "GOT.mem": {}, "GOT.func": {} };
    for (const { module: from, name: what } of WebAssembly.Module.imports(module)) {
      if (from === "env") {
        imports.env[what] = env[what] ?? this.exports[what]
          ?? (() => { throw new Crash(`calls ${what}, which is not here`); });
      } else {
        const place = new WebAssembly.Global({ value: "i32", mutable: true }, 0);
        imports[from][what] = place;
        later.push([what, place]);
      }
    }
    library.exports = new WebAssembly.Instance(module, imports).exports;
    const number = this.next++;
    this.libraries.set(number, library);
    for (const [what, place] of later) {
      const own = this.#symbol(number, what);
      place.value = own || this.#address(library, what, this.exports[what]);
    }
    library.exports.__wasm_apply_data_relocs?.();
    library.exports.__wasm_call_ctors?.();
    return number;
  }

  #address(library, name, symbol) {
    if (symbol === undefined) return 0;
    if (symbol instanceof WebAssembly.Global) return symbol.value;
    let at = library.symbols.get(name);
    if (at === undefined) {
      const table = this.exports.__indirect_function_table;
      at = this.free.pop() ?? table.grow(1);
      table.set(at, symbol);
      library.slots.push(at);
      library.symbols.set(name, at);
    }
    return at;
  }

  #symbol(number, name) {
    const library = this.libraries.get(number);
    const symbol = library.exports[name];
    // A variable is exported as where it is in the module's memory.
    if (symbol instanceof WebAssembly.Global) return library.base + symbol.value;
    return this.#address(library, name, symbol);
  }

  #unload(number) {
    const { room, slots } = this.libraries.get(number);
    this.libraries.delete(number);
    this.exports.free(room);
    for (const at of slots) this.exports.__indirect_function_table.set(at, null);
    this.free.push(...slots);
  }

  /**
   * Ask the core (hilspy-web's `Request`). Throws an Error with what is wrong,
   * or a Crash, which has the `inputs` and `until` of the run if a search or
   * replay was at one. After that the core begins again: nothing is running.
   */
  ask(request) {
    const { memory, hilspy_room, hilspy_ask, hilspy_done, malloc, free } = this.exports;
    let answer;
    try {
      const bytes = encoder.encode(JSON.stringify(request));
      const room = hilspy_room(bytes.length);
      new Uint8Array(memory.buffer, room, bytes.length).set(bytes);
      const sizeAt = malloc(4);
      const at = hilspy_ask(room, bytes.length, sizeAt);
      const size = new DataView(memory.buffer).getUint32(sizeAt, true);
      answer = JSON.parse(decoder.decode(new Uint8Array(memory.buffer, at, size)));
      hilspy_done(at, size);
      free(sizeAt);
    } catch (e) {
      const { said, stuck } = this;
      let run = {};
      try {
        const { inputs, until } = JSON.parse(decoder.decode(this.tmp.dir.contents.get("current").data));
        run = { inputs, until };
      } catch {
        // It was not at one.
      }
      this.#begin();
      if (said.includes("panicked")) throw new Error(`hilspy failed: ${said.trim()}`);
      const what = stuck ? "never returns" : `ends the program (${e.message ?? e})`;
      throw Object.assign(new Crash(`the chart's code ${what}`), run);
    }
    // Of a search that is over there is nothing to tell.
    this.tmp.dir.contents.delete("current");
    if (answer.error !== undefined) throw new Error(answer.error);
    return answer.ok;
  }
}
