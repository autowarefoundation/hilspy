//! The page of `hilspy.studio`: virtual ECUs as state charts, edited, run
//! and watched. Rust compiled to WebAssembly; the charts are checked here by
//! the same code (`hilspy-chart`) that builds them into FMUs, the C in them by
//! the server's compiler.

mod agent;
mod api;
mod canvas;
mod geometry;
mod limits;
mod routes;
mod side;
mod store;
mod trace;
mod watch;

use hilspy_chart::{Chart, Ecu, State, CHART_SUFFIX};
use leptos::ev;
use leptos::prelude::*;
use serde_json::json;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::spawn_local;

use canvas::{remove_selected, Editor, MiniChart};
use side::{Properties, Signals};
use store::{fresh, Store};
use watch::Watch;

fn main() {
    mount_to_body(App);
}

#[component]
fn App() -> impl IntoView {
    let store = Store::new();
    let agent = agent::Link::new(store);
    provide_context(store);
    provide_context(agent);
    agent.restore();
    api::watch_loading(move |part| store.loading.set((part < 1.0).then_some(part)));
    let online = RwSignal::new(true);
    spawn_local(store.load());
    api::listen(
        move |text| store.receive(&text),
        move |up| {
            online.set(up);
            if up {
                store.connected();
            }
        },
    );
    let _ = window_event_listener(ev::keydown, move |e| shortcut(store, &e));
    let _ = window_event_listener(ev::beforeunload, move |e| {
        if store.dirty.get_untracked() {
            e.prevent_default();
        }
    });
    // The C in the charts is compiled once typing pauses.
    let edits = StoredValue::new(0u32);
    Effect::new(move |_| {
        store.charts.track();
        edits.update_value(|n| *n += 1);
        let now = edits.get_value();
        set_timeout(
            move || {
                if edits.get_value() == now {
                    spawn_local(store.check());
                }
            },
            std::time::Duration::from_millis(400),
        );
    });
    // Messages go away by themselves, unless a newer one has come.
    Effect::new(move |_| {
        if let Some(n) = store.notice.get() {
            set_timeout(
                move || {
                    if store.notice.get_untracked().as_ref() == Some(&n) {
                        store.notice.set(None);
                    }
                },
                std::time::Duration::from_secs(12),
            );
        }
    });
    view! {
        <Header/>
        <Show when=move || !online.get()>
            <p class="banner">"No connection to hilspy.studio: is it still running?"</p>
        </Show>
        {move || store.loading.get().map(|part| view! {
            <p class="loading" role="status">
                "Getting the C compiler…"
                <progress max="1" value=part.to_string()></progress>
            </p>
        })}
        <limits::Limits/>
        <agent::Dialog/>
        <div class="body">
            <Ecus/>
            <main>
                <div class="view">
                    {move || match store.ecu.get() {
                        Some(ecu) => view! { <Chosen ecu=ecu/> }.into_any(),
                        None => view! { <Overview/> }.into_any(),
                    }}
                </div>
                <Watch/>
            </main>
            <aside>
                <nav role="tablist">
                    <button role="tab" class:on=move || !store.signals_tab.get()
                        on:click=move |_| store.signals_tab.set(false)>"Properties"</button>
                    <button role="tab" class:on=move || store.signals_tab.get()
                        on:click=move |_| store.signals_tab.set(true)>"Signals"</button>
                </nav>
                <div class="fields">
                    <Show when=move || store.signals_tab.get() fallback=|| view! { <Properties/> }>
                        <Signals/>
                    </Show>
                </div>
            </aside>
        </div>
        {move || store.notice.get().map(|n| view! {
            <div class="notice" role="alert">
                <span>{n}</span>
                <button class="quiet" title="Close" on:click=move |_| store.notice.set(None)>"✕"</button>
            </div>
        })}
    }
}

fn shortcut(store: Store, e: &web_sys::KeyboardEvent) {
    let command = e.ctrl_key() || e.meta_key();
    if command && e.key() == "s" {
        e.prevent_default();
        spawn_local(async move {
            store.save().await;
        });
        return;
    }
    // In a field the keys are the field's.
    let typing = document()
        .active_element()
        .and_then(|a| a.dyn_into::<web_sys::HtmlElement>().ok())
        .is_some_and(|a| ["INPUT", "TEXTAREA", "SELECT"].contains(&a.tag_name().as_str()));
    if typing {
        return;
    }
    match (command, e.key().to_lowercase().as_str()) {
        (true, "z") if e.shift_key() => store.redo(),
        (true, "z") => store.undo(),
        (true, "y") => store.redo(),
        (false, "delete" | "backspace") => remove_selected(store),
        (false, "escape") => store.selection.set(store::Selection::Nothing),
        _ => return,
    }
    e.prevent_default();
}

#[component]
fn Header() -> impl IntoView {
    let store = store::store();
    let running = move || store.status.with(|s| s.running);
    let paused = move || store.status.with(|s| s.paused);
    let run = move |_| {
        store.close_log();
        if running() && !paused() {
            spawn_local(store.command("/api/pause", json!({"paused": true})));
        } else if running() {
            spawn_local(store.command("/api/pause", json!({"paused": false})));
        } else {
            spawn_local(store.run());
        }
    };
    view! {
        <header>
            <h1>"hilspy studio"</h1>
            <span class="path" title=move || store.path.get()>
                {move || store.path.with(|p| p.rsplit(['/', '\\']).next().unwrap_or("").to_owned())}
                {move || store.dirty.get().then_some(" ●")}
            </span>
            <button on:click=move |_| spawn_local(async move { store.save().await; })
                disabled=move || !store.dirty.get()>"Save"</button>
            <button title="Undo (Ctrl+Z)" on:click=move |_| store.undo()
                disabled=move || store.history.get().0 == 0>"↶"</button>
            <button title="Redo (Ctrl+Shift+Z)" on:click=move |_| store.redo()
                disabled=move || store.history.get().1 == 0>"↷"</button>
            <Files/>
            <span class="space"></span>
            <agent::Button/>
            <button class="primary" on:click=run>
                {move || match (running(), paused()) {
                    (false, _) => "▶ Run",
                    (true, true) => "▶ Resume",
                    (true, false) => "⏸ Pause",
                }}
            </button>
            <button title="Advance 10 ms" disabled=move || !running()
                on:click=move |_| {
                    store.close_log();
                    spawn_local(store.command("/api/step", json!({"seconds": 0.01})));
                }>"Step"</button>
            <button disabled=move || !running()
                on:click=move |_| spawn_local(store.command("/api/stop", json!({})))>"■ Stop"</button>
            <label>"Speed "
                <select on:change:target=move |e| {
                    let speed: f64 = e.target().value().parse().unwrap_or(1.0);
                    if running() {
                        spawn_local(store.command("/api/speed", json!({"speed": speed})));
                    } else {
                        store.status.update(|s| s.speed = speed);
                    }
                }>
                    {["0.05", "0.1", "0.25", "0.5", "1", "2", "5", "10"].map(|s| view! {
                        <option value=s selected=s == "1">{s}"×"</option>
                    }).collect_view()}
                </select>
            </label>
            <time>{move || format!("{:.2} s", store.now())}</time>
            <Show when=move || store.cursor.with(Option::is_some) || store.log_file.with(Option::is_some)>
                <button class="past" on:click=move |_| store.close_log()>
                    {move || match store.log_file.get() {
                        Some(f) => format!("{f} · close"),
                        None => "In the past · back to now".into(),
                    }}
                </button>
            </Show>
        </header>
    }
}

/// The project as files of the computer, in a page without a server.
#[component]
fn Files() -> impl IntoView {
    let store = store::store();
    /// Take what `change` put in the place of the project.
    async fn other(
        store: Store,
        change: impl std::future::Future<Output = Result<JsValue, JsValue>>,
    ) {
        match change.await {
            Ok(changed) if changed.is_truthy() => store.load_other().await,
            Ok(_) => {}
            Err(e) => store.fail(api::text_of(&e)),
        }
    }
    let open = move |e: web_sys::Event| {
        let input = e
            .target()
            .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok());
        let Some((input, b)) = input.zip(api::backend()) else {
            return;
        };
        spawn_local(async move {
            // Files may go to those of the project: as it is now.
            if let (Some(files), Ok(())) = (input.files(), store.saved().await) {
                other(store, b.open(&files)).await;
            }
            // The same can be chosen again.
            input.set_value("");
        });
    };
    let download = move |_| {
        spawn_local(async move {
            let Some(b) = api::backend() else { return };
            if store.saved().await.is_ok() {
                if let Err(e) = api::download_project(b, "ecus.zip").await {
                    store.fail(e);
                }
            }
        });
    };
    let begin = move |example: bool| {
        spawn_local(async move {
            let Some(b) = api::backend() else { return };
            if example {
                other(store, b.example()).await;
            } else {
                other(store, b.empty()).await;
            }
        });
    };
    api::backend().map(|_| view! {
        <label class="button" title="A .zip of a project, or its files: system.json, *.chart.json, *.dbc, … \
            Without a system file they are added to the project.">
            "Open…"
            <input class="project" type="file" multiple accept=".zip,.json,.dbc,.xml,.fmu" on:change=open/>
        </label>
        <button title="The project as a .zip, for python -m hilspy.studio and ecu://"
            on:click=download>"Download"</button>
        <button title="A project without ECUs" on:click=move |_| begin(false)>"New"</button>
        <button title="The project this page begins with" on:click=move |_| begin(true)>"Example"</button>
    })
}

/// The states an ECU is in now.
fn state_now(store: Store, ecu: &str) -> Option<String> {
    let now = store.now();
    store.with_chart_of(ecu, |c| store.with_trace(|t| t.innermost(ecu, c, now)))
}

fn add_ecu(store: Store) {
    let name = store
        .system
        .with_untracked(|s| fresh("ECU", |n| s.ecus.contains_key(n)));
    let file = |m: &str| format!("{m}{CHART_SUFFIX}");
    let model = store
        .charts
        .with_untracked(|c| file(&fresh(&name.to_lowercase(), |m| c.contains_key(&file(m)))));
    store.edit_system("", |s| {
        let buses = match s.buses.len() {
            0 | 1 => Vec::new(),
            _ => s.buses.keys().take(1).cloned().collect(),
        };
        s.ecus.insert(
            name.clone(),
            Ecu {
                model: model.clone(),
                buses,
                ..Ecu::default()
            },
        );
    });
    store.charts.update(|c| {
        c.insert(
            model,
            Chart {
                name: name.clone(),
                step: 0.01,
                initial: Some("Off".into()),
                states: vec![State {
                    id: "Off".into(),
                    x: 80.0,
                    y: 80.0,
                    w: 140.0,
                    h: 60.0,
                    ..State::default()
                }],
                ..Chart::default()
            },
        );
    });
    store.select_ecu(Some(name));
}

/// Give an ECU another name.
fn rename_ecu(store: Store, old: &str) {
    if !store.system.with_untracked(|s| s.ecus.contains_key(old)) {
        return store.fail("a reference has the name of its ECU");
    }
    let answer = window().prompt_with_message_and_default("Name of the ECU", old);
    let Ok(Some(new)) = answer else { return };
    let new = new.trim().to_owned();
    if new.is_empty() || new == old {
        return;
    }
    if store.system.with_untracked(|s| s.ecus.contains_key(&new)) {
        return store.fail(format!("there is an ECU named {new}"));
    }
    store.edit_system("", |s| {
        if let Some(e) = s.ecus.remove(old) {
            s.ecus.insert(new.clone(), e);
        }
        if let Some(c) = s.compare.remove(old) {
            s.compare.insert(new.clone(), c);
        }
    });
    store.select_ecu(Some(new));
}

#[component]
fn Ecus() -> impl IntoView {
    let store = store::store();
    let names = store.ecu_names();
    view! {
        <nav class="ecus" aria-label="ECUs">
            <button class:on=move || store.ecu.with(Option::is_none)
                on:click=move |_| store.select_ecu(None)>"All ECUs"</button>
            <For each=move || names.get() key=Clone::clone children=move |name| {
                let (a, b, c, d) = (name.clone(), name.clone(), name.clone(), name.clone());
                let wrong = move || {
                    store.model_of(&c).is_some_and(|m| {
                        store.problems.with(|p| p.contains_key(&m))
                            || store.unreadable.with(|u| u.contains_key(&m))
                    })
                };
                view! {
                    <button class:on=move || store.ecu.with(|e| e.as_ref() == Some(&a))
                        title="Double-click to rename"
                        on:click=move |_| store.select_ecu(Some(b.clone()))
                        on:dblclick=move |_| rename_ecu(store, &d)>
                        {name.clone()}
                        {move || wrong().then(|| view! { <span title="Has problems">" ⚠"</span> })}
                        <small>{move || state_now(store, &name)}</small>
                    </button>
                }
            }/>
            <button class="add" on:click=move |_| add_ecu(store)>"＋ ECU"</button>
        </nav>
    }
}

/// Every ECU at once.
#[component]
fn Overview() -> impl IntoView {
    let store = store::store();
    let names = store.ecu_names();
    view! {
        <div class="overview">
            <For each=move || names.get() key=Clone::clone children=move |name| {
                let open = name.clone();
                view! {
                    <article>
                        <h2><button on:click=move |_| store.select_ecu(Some(open.clone()))>
                            {name.clone()}
                        </button></h2>
                        <MiniChart ecu=name.clone()/>
                        <Show when=move || !store.has_chart(&name)>
                            <p class="hint">"Without a chart: see its signals"</p>
                        </Show>
                    </article>
                }
            }/>
            <Show when=move || names.with(Vec::is_empty)>
                <p class="hint">"No ECUs yet: add a bus on the right and an ECU on the left."</p>
            </Show>
        </div>
    }
}

/// The chart of the chosen ECU.
#[component]
fn Chosen(ecu: String) -> impl IntoView {
    let store = store::store();
    let name = ecu.clone();
    let has_chart = Memo::new(move |_| store.has_chart(&name));
    view! {
        <Show when=move || has_chart.get() fallback=|| view! {
            <p class="hint">"It has no chart to show. Its variables are under Signals."</p>
        }>
            <Editor ecu=ecu.clone()/>
        </Show>
    }
}
