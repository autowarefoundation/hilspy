// hilspy.studio's server (python/hilspy/studio/_server.py, _project.py) in the
// page itself: the page asks it the same, its files are kept in this browser
// and the core runs in workers. Nothing leaves the computer.

import { strFromU8, strToU8, unzipSync, zipSync } from "./fflate.js";

const CHART = ".chart.json";
/** Where an FMU keeps the chart that it was built from. */
const CHART_ENTRY = "extra/io.github.autowarefoundation.hilspy/chart.json";
/** Trace messages kept of a run; the oldest go first. */
const HISTORY = 400_000;
const MAX_SEARCH = 600;
const MAX_SIMULATION = 600;

/** Of hilspy, as tools/build_pages.py built the page. */
const VERSION = document.querySelector('meta[name="hilspy-version"]').content;

const page = (name) => new URL(name, document.baseURI).href;
const pretty = (value) => strToU8(`${JSON.stringify(value, null, 2)}\n`);
const read = (bytes) => JSON.parse(strFromU8(bytes));

/** What is kept in this browser: the one project, as a record. */
const kept = {
  async open() {
    return new Promise((resolve, reject) => {
      const request = indexedDB.open("hilspy-studio", 1);
      request.onupgradeneeded = () => request.result.createObjectStore("projects");
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error);
    });
  },
  async ask(mode, what) {
    const database = await this.open();
    try {
      const transaction = database.transaction("projects", mode);
      const request = what(transaction.objectStore("projects"));
      await new Promise((resolve, reject) => {
        transaction.oncomplete = resolve;
        transaction.onabort = () => reject(transaction.error);
      });
      return request.result;
    } finally {
      database.close();
    }
  },
  get() {
    return this.ask("readonly", (store) => store.get("current"));
  },
  put(project) {
    return this.ask("readwrite", (store) => store.put(project, "current"));
  },
};

/** A worker, and the answers it owes. */
class Remote {
  constructor({ stream, loading }) {
    this.waiting = new Map();
    this.next = 1;
    this.worker = new Worker(page("worker.js"), { type: "module" });
    this.worker.onmessage = ({ data }) => {
      if (data.stream) return stream?.(data.stream);
      if (data.loading !== undefined) return loading?.(data.loading);
      const { resolve, reject } = this.waiting.get(data.id);
      this.waiting.delete(data.id);
      if (data.error === undefined) return resolve(data.ok);
      const { inputs, until } = data;
      reject(Object.assign(new Error(data.error), inputs && { inputs, until }));
    };
    this.worker.onerror = (e) => {
      for (const { reject } of this.waiting.values()) reject(new Error(e.message || "the worker failed"));
      this.waiting.clear();
    };
  }

  send(message) {
    return new Promise((resolve, reject) => {
      const id = this.next++;
      this.waiting.set(id, { resolve, reject });
      this.worker.postMessage({ id, ...message });
    });
  }

  /** What the engine is asked, with the files of the project if it reads them. */
  ask(request, files) {
    return this.send({ request, files });
  }

  command(command, request, files) {
    return this.send({ command, request, files });
  }
}

/** A path as one in the project, or an error. */
function inside(name, suffix) {
  const parts = String(name).split("/");
  if (!name.endsWith(suffix) || /[\\:]/.test(name) || parts.some((p) => p === "" || p === "." || p === "..")) {
    throw new Error(`"${name}" is not a *${suffix} file inside the project`);
  }
  return name;
}

/** Whether a JSON file is a system file. */
function isSystem(name, bytes) {
  if (!name.endsWith(".json") || name.endsWith(CHART)) return false;
  try {
    const system = read(bytes);
    return typeof system.ecus === "object" || typeof system.buses === "object";
  } catch {
    return false;
  }
}

class Backend {
  constructor() {
    this.listeners = [];
    this.log = [];
    this.status = { run: 0, running: false };
    this.part = 0;
    this.showLoading = () => {};
    this.live = new Remote({
      stream: (part) => this.#stream(part),
      loading: (part) => { this.part = part; this.showLoading(part); },
    });
  }

  /** The worker for what takes its time, from the first time on. */
  get search() {
    return (this.searcher ??= new Remote({}));
  }

  async project() {
    this.current ??= (await kept.get()) ?? (await this.#example());
    return this.current;
  }

  async #example() {
    const response = await fetch(page("example.zip"));
    return this.#from(unzipSync(new Uint8Array(await response.arrayBuffer())));
  }

  /** A project of files: bytes by path; all may be in one directory. */
  #from(files) {
    let all = Object.entries(files).filter(([name]) => !name.endsWith("/"));
    const first = all[0]?.[0].split("/")[0];
    if (all.length && all.every(([name]) => name.startsWith(`${first}/`))) {
      all = all.map(([name, bytes]) => [name.slice(first.length + 1), bytes]);
    }
    const systems = all.filter(([name, bytes]) => isSystem(name, bytes)).map(([name]) => name);
    const system = systems.includes("system.json") ? "system.json" : systems[0];
    if (!system) throw new Error("there is no system file (system.json) among these");
    // Paths are from there, as the system file has them.
    const base = system.slice(0, system.lastIndexOf("/") + 1);
    const own = all.filter(([name]) => name.startsWith(base));
    return {
      system: system.slice(base.length),
      files: Object.fromEntries(own.map(([name, bytes]) => [name.slice(base.length), bytes])),
    };
  }

  async #keep(project) {
    await kept.put(project);
    this.current = project;
  }

  #stream({ status, events }) {
    if (status.run !== this.status.run) this.log = [];
    this.status = status;
    for (const e of events) this.log.push(e);
    if (this.log.length > (HISTORY * 5) / 4) this.log.splice(0, this.log.length - HISTORY);
    const text = JSON.stringify({ status, events });
    for (const receive of this.listeners) receive(text);
  }

  // What studio/src/api.rs calls.

  /** Call `receive` with every message of the event stream. */
  listen(receive) {
    this.listeners.push(receive);
    receive(JSON.stringify({ status: this.status, events: this.log }));
  }

  /** Call `show` with how much of the compiler is here, from 0 to 1. */
  onLoading(show) {
    this.showLoading = show;
    show(this.part);
  }

  /** As the server answers a request (`body`: a JSON text, or null). */
  async request(path, body) {
    const json = (value, status = 200) => new Response(JSON.stringify(value ?? {}), {
      status, headers: { "Content-Type": "application/json" },
    });
    try {
      const answer = await this.#answer(path, body == null ? {} : JSON.parse(body));
      return answer instanceof Uint8Array ? new Response(answer) : json(answer);
    } catch (e) {
      return json({ error: e.message }, 400);
    }
  }

  /** Put a project in the place of the one there is, if the user agrees. */
  async #replace(project) {
    const question = "This takes the place of the project kept in this browser. Go on?";
    if (this.changed && !confirm(question)) return false;
    await this.#keep(await project());
    this.changed = false;
    return true;
  }

  /** Whether what is kept is more than the example. */
  get changed() {
    return localStorage.getItem("hilspy-studio.changed") === "yes";
  }

  set changed(value) {
    localStorage.setItem("hilspy-studio.changed", value ? "yes" : "no");
  }

  /** Files of the computer (a FileList): a project, or a .zip of one. Without
   * a system file they go to those there are. Whether anything changed. */
  async open(list) {
    const files = {};
    for (const file of list) {
      const bytes = new Uint8Array(await file.arrayBuffer());
      if (file.name.endsWith(".zip")) Object.assign(files, unzipSync(bytes));
      else files[file.name] = bytes;
    }
    if (Object.entries(files).some(([name, bytes]) => isSystem(name, bytes))) {
      const project = this.#from(files);
      return this.#replace(() => project);
    }
    if (!Object.keys(files).length) return false;
    const { system, files: old } = await this.project();
    await this.#keep({ system, files: { ...old, ...files } });
    this.changed = true;
    return true;
  }

  async example() {
    return this.#replace(() => this.#example());
  }

  async empty() {
    const files = { "system.json": pretty({ buses: {}, ecus: {} }) };
    return this.#replace(() => ({ system: "system.json", files }));
  }

  /** The project as a .zip. */
  async archive() {
    return zipSync((await this.project()).files);
  }

  async #answer(path, body) {
    const project = await this.project();
    const system = `/project/${project.system}`;
    switch (path) {
      case "/api/project":
        return this.#load(project);
      case "/api/save":
        return this.#save(project, body);
      case "/api/network":
        return this.#network(body.bus, project.files);
      case "/api/check":
        return this.live.ask({ do: "check", chart: body.chart });
      case "/api/build": {
        const files = await this.live.command("fmu", { chart: body.chart });
        const bytes = ([name, content]) => [name, typeof content === "string" ? strToU8(content) : content];
        return zipSync(Object.fromEntries(Object.entries(files).map(bytes)));
      }
      case "/api/explore":
        return this.#explore({ do: "explore_chart", chart: body.chart, search: this.#limits(body.search) });
      case "/api/replay_chart":
        return this.#explore({ do: "replay_chart", chart: body.chart, report: body.report });
      case "/api/fuzz":
        return this.search.ask(
          { do: "explore_system", system, ecu: body.ecu, search: this.#limits({ seconds: body.seconds, seed: body.seed ?? 0 }) },
          project.files,
        );
      case "/api/replay": {
        const report = { ecu: body.ecu, differences: [body.difference] };
        return this.search.ask({ do: "replay_system", system, ecu: body.ecu, report }, project.files);
      }
      case "/api/simulate": {
        const { inputs = [], until } = body;
        if (!(until > 0 && until <= MAX_SIMULATION)) {
          throw new Error(`a simulation takes above 0 and at most ${MAX_SIMULATION} seconds`);
        }
        const events = await this.search.ask({ do: "simulate", system, inputs, until }, project.files);
        return { trace: events.map((e) => `${JSON.stringify(e)}\n`).join("") };
      }
      case "/api/log":
        return strToU8(this.log.map((e) => `${JSON.stringify(e)}\n`).join(""));
      case "/api/start":
        return this.live.command("start", { speed: body.speed ?? 1, system }, project.files);
      case "/api/stop":
        return this.live.command("stop", {});
      case "/api/set":
        return this.live.ask({ do: "set", ecu: body.ecu, values: body.values });
      case "/api/pause":
      case "/api/step":
      case "/api/speed":
        if (!this.status.run) throw new Error("nothing is running");
        return this.live.command(path.slice(5), body);
      default:
        throw new Error("no such command");
    }
  }

  #limits(search = {}) {
    const { seconds = 10, seed = 0 } = search;
    if (!(seconds > 0 && seconds <= MAX_SEARCH) || !(seed >= 0)) {
      throw new Error(`a search takes above 0 and at most ${MAX_SEARCH} seconds`);
    }
    return { ...search, seconds, seed };
  }

  /** A search or replay of a chart: inputs that end its code are a result. */
  async #explore(request) {
    try {
      return await this.search.ask(request);
    } catch (e) {
      if (!e.inputs) throw e;
      return { error: e.message, inputs: e.inputs, until: e.until };
    }
  }

  async #network(bus, files) {
    try {
      return { network: await this.live.ask({ do: "network", bus }, this.status.running ? undefined : files) };
    } catch (e) {
      return { error: e.message };
    }
  }

  async #load({ system: name, files }) {
    const system = read(files[name]);
    const charts = {};
    const errors = {};
    const references = Object.values(system.compare ?? {}).map((c) => c.reference ?? {});
    for (const ecu of [...Object.values(system.ecus ?? {}), ...references]) {
      // Embedded code: nothing to show or edit, nor does it run here.
      if (ecu.command) continue;
      const model = String(ecu.model ?? "");
      try {
        const bytes = files[model];
        if (!bytes) throw new Error("there is no such file");
        if (model.endsWith(".fmu")) {
          const entry = unzipSync(bytes, { filter: (f) => f.name === CHART_ENTRY })[CHART_ENTRY];
          if (entry) charts[model] = read(entry);
        } else {
          charts[inside(model, CHART)] = read(bytes);
        }
      } catch (e) {
        errors[model] = e.message;
      }
    }
    const networks = {};
    for (const [bus, of] of Object.entries(system.buses ?? {})) {
      networks[bus] = await this.#network(of, files);
    }
    return { version: VERSION, path: name, system, charts, networks, errors };
  }

  async #save({ system: name, files }, { system, charts }) {
    const changed = { ...files, [name]: pretty(system) };
    for (const [model, chart] of Object.entries(charts)) changed[inside(model, CHART)] = pretty(chart);
    await this.#keep({ system: name, files: changed });
    this.changed = true;
  }
}

globalThis.hilspyBackend = new Backend();
