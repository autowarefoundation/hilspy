//! A coding agent in a terminal, on the project open here. Its MCP server
//! (`python -m hilspy.agent`, python/hilspy/agent.py) listens on 127.0.0.1;
//! the page connects to it, says hello with the token of the pairing, and runs
//! the tools it is sent. As the Scenario Editor of autoware_carla_scenario.

use hilspy_chart::{is_chart, Chart, System};
use leptos::html;
use leptos::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{spawn_local, JsFuture};
use web_sys::{CloseEvent, MessageEvent, WebSocket};

use crate::api;
use crate::store::{store, Selection, Store};

const KEY: &str = "hilspy-studio.agent";
const RETRY: std::time::Duration = std::time::Duration::from_secs(2);
/// Transitions and errors of a simulation that are told.
const ENTRIES: usize = 500;

/// How the server closes the connection of a page that it does not take, or
/// takes no more (`hilspy.agent`).
const WRONG_TOKEN: u16 = 4401;
const WRONG_PAGE: u16 = 4403;
const REPLACED: u16 = 4409;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Agent {
    Claude,
    Codex,
}

impl Agent {
    fn command(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
        }
    }
}

/// Where the server listens and the secret that it checks, made here.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Pairing {
    agent: Agent,
    port: u16,
    token: String,
}

impl Pairing {
    fn new(agent: Agent) -> Option<Self> {
        let mut bytes = [0u8; 18];
        let crypto = window().crypto().ok()?;
        crypto.get_random_values_with_u8_array(&mut bytes).ok()?;
        Some(Self::of(agent, &bytes))
    }

    fn of(agent: Agent, bytes: &[u8; 18]) -> Self {
        let token = bytes[2..].iter().map(|b| format!("{b:02x}")).collect();
        let port = 20000 + u16::from_be_bytes([bytes[0], bytes[1]]) % 40000;
        Self { agent, port, token }
    }

    /// What starts the agent; `version`: with that release of hilspy, or
    /// without one with the hilspy that is installed.
    fn command(&self, version: Option<&str>) -> String {
        let run = match version {
            Some(v) => format!("uv run --no-project --with 'hilspy[agent]=={v}' python"),
            None => "python".into(),
        };
        let Self { agent, port, token } = self;
        let agent = agent.command();
        format!("{run} -m hilspy.agent {agent} --page 'ws://127.0.0.1:{port}/#{token}'")
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Status {
    Off,
    Waiting,
    Connected,
}

#[derive(Clone, Copy)]
pub struct Link {
    store: Store,
    pairing: RwSignal<Option<Pairing>>,
    status: RwSignal<Status>,
    /// The tool that runs.
    busy: RwSignal<Option<String>>,
    open: RwSignal<bool>,
    /// Counts the pairings: a connection of an old one is none of ours.
    turn: StoredValue<u32>,
    socket: StoredValue<Option<WebSocket>, LocalStorage>,
}

fn storage() -> Option<web_sys::Storage> {
    window().session_storage().ok().flatten()
}

impl Link {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            pairing: RwSignal::default(),
            status: RwSignal::new(Status::Off),
            busy: RwSignal::default(),
            open: RwSignal::default(),
            turn: StoredValue::default(),
            socket: StoredValue::new_local(None),
        }
    }

    fn label(&self) -> &'static str {
        self.pairing
            .with_untracked(|p| p.as_ref().map_or("The agent", |p| p.agent.label()))
    }

    /// The pairing of this tab before it was loaded again: the server still
    /// waits for it.
    pub fn restore(self) {
        let text = storage().and_then(|s| s.get_item(KEY).ok().flatten());
        if let Some(p) = text.and_then(|t| serde_json::from_str(&t).ok()) {
            self.pair(p);
        }
    }

    /// Connect to the server of `pairing` as soon as it is there.
    fn pair(self, pairing: Pairing) {
        self.disconnect();
        if let (Some(s), Ok(text)) = (storage(), serde_json::to_string(&pairing)) {
            // Without it the pairing lasts as long as the page.
            let _ = s.set_item(KEY, &text);
        }
        let port = pairing.port;
        self.pairing.set(Some(pairing));
        self.status.set(Status::Waiting);
        self.attempt(port, self.turn.get_value());
    }

    fn disconnect(self) {
        self.turn.update_value(|t| *t += 1);
        if let Some(s) = self.socket.try_update_value(Option::take).flatten() {
            let _ = s.close();
        }
        if let Some(s) = storage() {
            let _ = s.remove_item(KEY);
        }
        self.pairing.set(None);
        self.status.set(Status::Off);
        self.busy.set(None);
    }

    fn attempt(self, port: u16, turn: u32) {
        if self.turn.get_value() != turn {
            return;
        }
        let Ok(socket) = WebSocket::new(&format!("ws://127.0.0.1:{port}/")) else {
            self.disconnect();
            return self
                .store
                .fail("the browser does not let this page reach this computer");
        };
        let s = socket.clone();
        let hello = Closure::<dyn Fn()>::new(move || {
            let token = self
                .pairing
                .with_untracked(|p| p.as_ref().map(|p| p.token.clone()));
            let _ = s.send_with_str(&json!({"type": "hello", "token": token}).to_string());
        });
        socket.set_onopen(Some(hello.as_ref().unchecked_ref()));
        let s = socket.clone();
        let take = Closure::<dyn Fn(_)>::new(move |e: MessageEvent| {
            if let Some(text) = e.data().as_string() {
                self.receive(s.clone(), &text);
            }
        });
        socket.set_onmessage(Some(take.as_ref().unchecked_ref()));
        let end = Closure::<dyn Fn(_)>::new(move |e: CloseEvent| self.closed(port, turn, e.code()));
        socket.set_onclose(Some(end.as_ref().unchecked_ref()));
        // The browser drops them with the socket.
        for f in [
            hello.into_js_value(),
            take.into_js_value(),
            end.into_js_value(),
        ] {
            drop(f);
        }
        self.socket.set_value(Some(socket));
    }

    fn closed(self, port: u16, turn: u32, code: u16) {
        if self.turn.get_value() != turn {
            return;
        }
        match code {
            WRONG_TOKEN | WRONG_PAGE => {
                self.disconnect();
                self.store
                    .fail("The agent's server refused this page: pair again.");
            }
            // Trying again would take the connection back, and so on.
            REPLACED => {
                let label = self.label();
                self.disconnect();
                let message = format!("{label} is connected to another tab now, not to this one.");
                self.store.fail(message);
            }
            _ => {
                self.status.set(Status::Waiting);
                self.busy.set(None);
                set_timeout(move || self.attempt(port, turn), RETRY);
            }
        }
    }

    fn receive(self, socket: WebSocket, text: &str) {
        #[derive(Deserialize)]
        #[serde(tag = "type", rename_all = "lowercase")]
        enum Message {
            Welcome,
            Call {
                id: Value,
                tool: String,
                #[serde(default)]
                args: Value,
            },
        }
        match serde_json::from_str(text) {
            Ok(Message::Welcome) => {
                self.status.set(Status::Connected);
                let label = self.label();
                let message = format!("{label} is connected: it can edit this project.");
                self.store.fail(message);
            }
            Ok(Message::Call { id, tool, args }) => spawn_local(async move {
                self.busy.set(Some(tool.clone()));
                let reply = match run(self.store, self.label(), &tool, args).await {
                    Ok(result) => json!({"id": id, "result": result}),
                    Err(error) => json!({"id": id, "error": error}),
                };
                self.busy.set(None);
                // Or the agent is gone.
                let _ = socket.send_with_str(&reply.to_string());
            }),
            Err(_) => {}
        }
    }
}

fn read<T: serde::de::DeserializeOwned>(args: Value) -> Result<T, String> {
    serde_json::from_value(args).map_err(|e| format!("wrong arguments: {e}"))
}

#[derive(Deserialize)]
struct OfModel {
    model: String,
}

/// The chart, if it is a part of the project.
fn chart(store: Store, model: &str) -> Result<Chart, String> {
    store.charts.with_untracked(|c| {
        let names = || c.keys().cloned().collect::<Vec<_>>().join(", ");
        let chart = c.get(model).cloned();
        chart.ok_or_else(|| format!("there is no chart {model}; there are: {}", names()))
    })
}

/// What is wrong with the charts, and with one alone.
fn problems(store: Store) -> Map<String, Value> {
    let charts = store.charts.get_untracked();
    let all = store.problems.get_untracked().into_iter().map(|(m, p)| {
        let chart = charts.get(&m).cloned().unwrap_or_default();
        let p: Vec<_> = p.iter().map(|p| p.describe(&chart)).collect();
        (m, json!(p))
    });
    let unreadable = store.unreadable.get_untracked().into_iter();
    all.chain(unreadable.map(|(m, e)| (m, json!([e]))))
        .collect()
}

fn project(store: Store) -> Value {
    let wrong = problems(store);
    let charts = store.charts.get_untracked().into_iter().map(|(model, c)| {
        let states: Vec<_> = c.states.iter().map(|s| s.id.as_str()).collect();
        let about = json!({
            "name": c.name,
            "states": states,
            "transitions": c.transitions.len(),
            "editable": is_chart(&model),
            "problems": wrong.get(&model).cloned().unwrap_or(json!([])),
        });
        (model, about)
    });
    let charts: Map<_, _> = charts.collect();
    let buses = store.networks.get_untracked().into_iter().map(|(bus, n)| {
        let network = n.network.map(|n| {
            let messages: Vec<_> = n.messages.iter().map(|m| m.name.as_str()).collect();
            json!({"nodes": n.nodes, "messages": messages})
        });
        (bus, network.unwrap_or_else(|| json!({"error": n.error})))
    });
    let buses: Map<_, _> = buses.collect();
    let looked_at = store.ecu.get_untracked().map(|ecu| {
        let chart = untrack(|| store.chart()).unwrap_or_default();
        let selected = match store.selection.get_untracked() {
            Selection::Nothing => Value::Null,
            Selection::State(i) => json!({"state": chart.states.get(i).map(|s| &s.id)}),
            Selection::Transition(i) => json!({"transition": i}),
        };
        json!({"ecu": ecu, "selected": selected})
    });
    json!({
        "path": store.path.get_untracked(),
        "system": store.system.get_untracked(),
        "charts": charts,
        "unreadable": store.unreadable.get_untracked(),
        "buses": buses,
        "looked_at": looked_at,
        "unsaved": store.dirty.get_untracked(),
    })
}

/// A file of the project, as a system file names it.
fn is_inside(model: &str) -> bool {
    let wrong = |part| matches!(part, "" | "." | "..");
    !model.contains(['\\', ':']) && !model.split('/').any(wrong)
}

async fn set_chart(store: Store, label: &str, args: Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    struct Args {
        model: String,
        chart: Value,
    }
    let Args { model, chart } = read(args)?;
    if !is_chart(&model) || !is_inside(&model) {
        return Err(format!("{model} is not a *.chart.json in the project"));
    }
    let chart = Chart::parse(&chart.to_string())?;
    store.remember("");
    // What is selected is a place in the old one.
    store.selection.set(Selection::Nothing);
    store.unreadable.update(|u| {
        u.remove(&model);
    });
    store.charts.update(|c| {
        c.insert(model.clone(), chart);
    });
    let users = store.system.with_untracked(|s| {
        let ecus = s.ecus.iter().filter(|(_, e)| e.model == model);
        ecus.map(|(n, _)| n.clone()).collect::<Vec<_>>()
    });
    if let Some(ecu) = users.first() {
        store.select_ecu(Some(ecu.clone()));
    }
    store.fail(format!("{label} changed {model}. Ctrl+Z undoes it."));
    store.check().await;
    let wrong = problems(store).remove(&model).unwrap_or(json!([]));
    Ok(json!({"problems": wrong, "ecus": users}))
}

async fn set_system(store: Store, label: &str, args: Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    struct Args {
        system: Value,
    }
    let Args { system } = read(args)?;
    let system = System::parse(&system.to_string())?;
    store.edit_system("", |s| *s = system.clone());
    if store
        .ecu
        .get_untracked()
        .is_some_and(|e| crate::store::ecu_of(&system, &e).is_none())
    {
        store.select_ecu(None);
    }
    store
        .networks
        .update(|n| n.retain(|bus, _| system.buses.contains_key(bus)));
    for bus in system.buses.keys() {
        store.look_up(bus.clone()).await;
    }
    store.fail(format!("{label} changed the system. Ctrl+Z undoes it."));
    let charts = store.charts.get_untracked();
    let references = system.compare.values().map(|c| &c.reference);
    let models = system.ecus.values().chain(references).map(|e| &e.model);
    let missing: Vec<_> = models
        .filter(|m| is_chart(m) && !charts.contains_key(*m))
        .collect();
    let buses = project(store)["buses"].take();
    Ok(json!({"missing_charts": missing, "buses": buses}))
}

/// What a run did: the events of its log, and how it ended.
fn outcome(store: Store) -> Value {
    untrack(|| {
        store.with_trace(|t| {
            let log = t
                .log
                .iter()
                .filter(|e| e.status != "OK" || hilspy_chart::parse_event(&e.message).is_some());
            let log: Vec<_> = log
                .map(|e| json!({"t": e.t, "ecu": e.ecu, "status": e.status, "message": e.message}))
                .collect();
            let ends = t.ecus.iter().map(|(name, ecu)| {
                let values = ecu
                    .variables
                    .iter()
                    .filter_map(|v| Some((v.name.clone(), t.value(name, &v.name, t.end)?.clone())));
                (name.clone(), Value::Object(values.collect()))
            });
            let ends: Map<_, _> = ends.collect();
            json!({
                "end": t.end,
                "log": log[..log.len().min(ENTRIES)],
                "log_left_out": log.len().saturating_sub(ENTRIES),
                "values": ends,
            })
        })
    })
}

async fn simulate(store: Store, args: Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    struct Answer {
        trace: String,
    }
    store.saved().await?;
    let answer: Answer = store
        .ask_long("Simulating…", "/api/simulate", &args)
        .await?;
    store.open_log("simulation".into(), &answer.trace);
    Ok(outcome(store))
}

fn describe_bus(store: Store, args: Value) -> Result<Value, String> {
    #[derive(Deserialize)]
    struct Args {
        bus: String,
        messages: Option<Vec<String>>,
    }
    let Args { bus, messages } = read(args)?;
    let answer = store.networks.with_untracked(|n| n.get(&bus).cloned());
    let answer = answer.ok_or_else(|| format!("there is no bus {bus}"))?;
    let Some(mut network) = answer.network else {
        return Err(answer
            .error
            .unwrap_or_else(|| format!("{bus} has no description")));
    };
    if let Some(only) = messages {
        network.messages.retain(|m| only.contains(&m.name));
    }
    Ok(json!(network))
}

/// Run a tool (`TOOLS` in python/hilspy/agent.py).
async fn run(store: Store, label: &str, tool: &str, args: Value) -> Result<Value, String> {
    match tool {
        "get_project" => {
            store.check().await;
            Ok(project(store))
        }
        "get_chart" => Ok(json!(chart(store, &read::<OfModel>(args)?.model)?)),
        "set_chart" => set_chart(store, label, args).await,
        "set_system" => set_system(store, label, args).await,
        "describe_bus" => describe_bus(store, args),
        "validate" => {
            store.check().await;
            Ok(json!({"problems": problems(store)}))
        }
        "fuzz_chart" => {
            let mut search: Map<String, Value> = read(args)?;
            let model = search.remove("model").unwrap_or_default();
            let model = model.as_str().unwrap_or_default().to_owned();
            store.explore(model, Value::Object(search)).await
        }
        "replay_chart" => {
            #[derive(Deserialize)]
            struct Args {
                model: String,
                report: Value,
            }
            let Args { model, report } = read(args)?;
            store.replay_chart(model, report).await
        }
        "fuzz_ecu" => {
            #[derive(Deserialize)]
            struct Args {
                ecu: String,
                seconds: Option<f64>,
                seed: Option<u64>,
            }
            let Args { ecu, seconds, seed } = read(args)?;
            store
                .search(ecu, seconds.unwrap_or(10.0), seed.unwrap_or(0))
                .await
        }
        "simulate" => simulate(store, args).await,
        "build_fmu" => {
            let chart = chart(store, &read::<OfModel>(args)?.model)?;
            let file = format!("{}.fmu", chart.name);
            let size = api::download("/api/build", &json!({"chart": chart}), &file).await?;
            Ok(json!({"downloaded": file, "bytes": size}))
        }
        "save_project" => {
            store.saved().await?;
            Ok(json!({"saved": store.path.get_untracked()}))
        }
        _ => Err(format!(
            "this page has no tool {tool}: is hilspy newer than it?"
        )),
    }
}

/// Opens the dialog, and shows the connection.
#[component]
pub fn Button() -> impl IntoView {
    let link: Link = expect_context();
    let label = move || {
        let agent = link.pairing.with(|p| p.as_ref().map(|p| p.agent.label()));
        match (link.status.get(), agent) {
            (Status::Connected, Some(agent)) => match link.busy.get() {
                Some(tool) => format!("● {agent} · {tool}"),
                None => format!("● {agent}"),
            },
            (Status::Waiting, _) => "○ Waiting for the agent…".into(),
            _ => "Edit with coding agent".into(),
        }
    };
    view! {
        <button class="agent" class:connected=move || link.status.get() == Status::Connected
            title="Edit this project with a coding agent in a terminal (Claude Code, Codex)"
            on:click=move |_| link.open.set(true)>{label}</button>
    }
}

/// A command and a button that copies it.
fn command(store: Store, text: String) -> impl IntoView {
    let copied = text.clone();
    let copy = move |_| {
        let written = window().navigator().clipboard().write_text(&copied);
        spawn_local(async move {
            store.fail(match JsFuture::from(written).await {
                Ok(_) => "Copied: paste it into a terminal.",
                Err(_) => "The browser does not let the page copy: select the command.",
            });
        });
    };
    view! {
        <div class="row"><code>{text}</code><button on:click=copy>"Copy"</button></div>
    }
}

#[component]
pub fn Dialog() -> impl IntoView {
    let link: Link = expect_context();
    let store = store();
    let dialog = NodeRef::<html::Dialog>::new();
    Effect::new(move |_| {
        let Some(d) = dialog.get() else { return };
        if link.open.get() && !d.open() {
            let _ = d.show_modal();
        } else if !link.open.get() {
            d.close();
        }
    });
    let choose = move |agent| match Pairing::new(agent) {
        Some(p) => link.pair(p),
        None => store.fail("the browser has no random numbers for a page of this address"),
    };
    let commands = move || {
        link.pairing.get().map(|p| {
            let version = store.hilspy.get();
            let released = command(store, p.command(Some(&version)));
            view! {
                <p>"Run this in a terminal. It starts "{p.agent.label()}":"</p>
                {released}
                <p class="hint">"With the hilspy installed there, and its extra "<code>"agent"</code>":"</p>
                {command(store, p.command(None))}
                <p role="status">{move || match link.status.get() {
                    Status::Connected => "● Connected: ask the agent in the terminal.",
                    _ => "○ Waiting for the agent: this page connects as soon as it starts. Keep it open.",
                }}</p>
                <p class="hint">
                    "The command needs "<a href="https://docs.astral.sh/uv/">"uv"</a>" and "
                    <code>{p.agent.command()}</code>". The browser may ask whether this page may reach "
                    "this computer: allow it. Another tab needs a command of its own."
                </p>
            }
        })
    };
    view! {
        <dialog node_ref=dialog on:close=move |_| link.open.set(false)>
            <h2>"Edit with a coding agent"</h2>
            <p>
                "An agent in a terminal of this computer edits, checks, runs and fuzzes the project "
                "open here. You see each change at once, and Ctrl+Z undoes it."
            </p>
            <div class="row">
                {[Agent::Claude, Agent::Codex].map(|a| view! {
                    <button class:primary=move || link.pairing.with(|p| p.as_ref().is_some_and(|p| p.agent == a))
                        on:click=move |_| choose(a)>{a.label()}</button>
                }).collect_view()}
                <Show when=move || link.pairing.with(Option::is_some)>
                    <button on:click=move |_| link.disconnect()>"Disconnect"</button>
                </Show>
                <span class="space"></span>
                <button on:click=move |_| link.open.set(false)>"Close"</button>
            </div>
            {commands}
        </dialog>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pairing_is_what_the_server_takes() {
        let p = Pairing::of(Agent::Claude, &[0xff; 18]);
        assert_eq!(
            (p.port, p.token.as_str()),
            (20000 + 25535, "f".repeat(32).as_str())
        );
        assert_eq!(
            Pairing::of(Agent::Codex, &[0; 18]).command(Some("1.2.3")),
            format!(
                "uv run --no-project --with 'hilspy[agent]==1.2.3' python -m hilspy.agent codex \
                 --page 'ws://127.0.0.1:20000/#{}'",
                "0".repeat(32)
            )
        );
    }

    #[test]
    fn models_are_files_of_the_project() {
        for (model, inside) in [("a/b.chart.json", true), ("../b.chart.json", false)] {
            assert_eq!(is_inside(model), inside);
        }
        for model in ["/b.chart.json", "a//b.chart.json", "c:b.chart.json"] {
            assert!(!is_inside(model));
        }
    }
}
