// A worker of the page: the engine with its compilers. The page has one that
// answers at once and runs the system, and one that searches (backend.js).

import { Engine } from "./engine.js";
import { Tcc } from "./tcc.js";

/** Milliseconds between two advances of a run, as hilspy.studio. */
const TICK = 20;
const MAX_SPEED = 20;

const url = (name) => new URL(name, self.location.href);
const bytes = async (name) => {
  const response = await fetch(url(name));
  if (!response.ok) throw new Error(`${name}: ${response.status}`);
  return response.arrayBuffer();
};
const compiled = async (name) => WebAssembly.compile(await bytes(name));

async function begin() {
  const [module, { commands }] = await Promise.all([
    compiled("engine.wasm"), import(url("clang/bundle.js")),
  ]);
  // Once, so that it is here: from then on it runs without waiting.
  await commands.clang(["--version"], {}, {
    stdout: null, stderr: null,
    fetchProgress: ({ doneLength, totalLength }) => postMessage({ loading: doneLength / totalLength }),
  });
  postMessage({ loading: 1 });
  return new Engine(module, commands.clang);
}

const ready = begin();
// Who asks is told; nobody may have asked yet.
ready.catch(() => {});

let tcc;
function compilers() {
  tcc ??= (async () => {
    const names = ["x86_64", "arm64", "win64"];
    const [archive, ...modules] = await Promise.all([
      bytes("tcc.zip"), ...names.map((n) => compiled(`tcc-${n}.wasm`)),
    ]);
    return new Tcc(Object.fromEntries(names.map((n, i) => [n, modules[i]])), new Uint8Array(archive));
  })();
  tcc.catch(() => { tcc = undefined; });
  return tcc;
}

const run = { run: 0, running: false, paused: false, speed: 1, error: null };
let last = 0;
let timer;

const stream = (events) => postMessage({ stream: { status: { ...run }, events } });

/** Advance the run, by `seconds` if they are given. */
function advance(engine, seconds) {
  const now = performance.now();
  // A computer too slow for the speed runs slower, not in bursts.
  const step = seconds ?? (Math.min(now - last, 5 * TICK) / 1000) * run.speed;
  last = now;
  try {
    stream(engine.ask({ do: "advance", seconds: step }));
  } catch (e) {
    // The engine began again if the chart's code ended it.
    Object.assign(run, { running: false, error: e.message });
    stream([]);
  }
}

function tick(engine) {
  clearTimeout(timer);
  if (!run.running || run.paused) return;
  const begun = performance.now();
  advance(engine);
  timer = setTimeout(() => tick(engine), Math.max(0, TICK - (performance.now() - begun)));
}

function speed(value) {
  if (!(value > 0 && value <= MAX_SPEED)) {
    throw new Error(`the speed is above 0 and at most ${MAX_SPEED}`);
  }
  run.speed = value;
}

/** What is asked that the engine alone does not do. */
const COMMANDS = {
  async fmu(engine, { chart }) {
    // What is wrong is said of the chart's code, not of a C file.
    const problems = engine.ask({ do: "check", chart });
    if (problems.length) throw new Error(problems.map((p) => p.message).join("; "));
    const sources = engine.ask({ do: "sources", chart });
    return { ...sources, ...(await compilers()).build(chart.name, sources) };
  },
  start(engine, { speed: value, system }) {
    speed(value);
    clearTimeout(timer);
    Object.assign(run, { run: run.run + 1, running: false, paused: false, error: null });
    const events = engine.ask({ do: "start", system });
    run.running = true;
    last = performance.now();
    stream(events);
    tick(engine);
  },
  stop(engine) {
    clearTimeout(timer);
    engine.ask({ do: "stop" });
    run.running = false;
    stream([]);
  },
  pause(engine, { paused }) {
    run.paused = paused;
    last = performance.now();
    stream([]);
    tick(engine);
  },
  speed(engine, { speed: value }) {
    speed(value);
    stream([]);
  },
  step(engine, { seconds }) {
    if (!(seconds > 0 && seconds <= 60)) {
      throw new Error("a step is above 0 and at most 60 seconds");
    }
    run.paused = true;
    if (run.running) advance(engine, seconds);
  },
};

self.onmessage = async ({ data: { id, command, request, files } }) => {
  try {
    const engine = await ready;
    if (files) engine.setFiles(files);
    const ok = command ? await COMMANDS[command](engine, request) : engine.ask(request);
    postMessage({ id, ok });
  } catch (e) {
    postMessage({ id, error: e.message, inputs: e.inputs, until: e.until });
  }
};
