//! The page of `hilspy.studio`: virtual ECUs as state charts, edited, run
//! and watched. Rust compiled to WebAssembly; the charts are checked here by
//! the same code (`hilspy-chart`) that translates them to FMUs.

mod api;
mod canvas;
mod geometry;
mod side;
mod store;
mod trace;
mod watch;

use hilspy_chart::{Chart, Ecu, State};
use leptos::ev;
use leptos::prelude::*;
use serde_json::json;
use wasm_bindgen::JsCast;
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
    provide_context(store);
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
            <span class="space"></span>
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

/// The states an ECU is in now.
fn state_now(store: Store, ecu: &str) -> Option<String> {
    let now = store.now();
    let model = store.model_of(ecu)?;
    store.charts.with(|c| {
        let chart = c.get(&model)?;
        Some(store.with_trace(|t| t.innermost(ecu, chart, now)))
    })
}

fn add_ecu(store: Store) {
    let mut added = String::new();
    let (name, model) = {
        let (system, charts) = (store.system.get_untracked(), store.charts.get_untracked());
        let name = fresh("ECU", |n| system.ecus.contains_key(n));
        let model = fresh(&name.to_lowercase(), |m| {
            charts.contains_key(&format!("{m}.chart.json"))
        });
        (name, format!("{model}.chart.json"))
    };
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
        added.clone_from(&name);
    });
    store.charts.update(|c| {
        c.insert(
            model,
            Chart {
                name: added.clone(),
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
    store.select_ecu(Some(added));
}

/// Give an ECU another name.
fn rename_ecu(store: Store, old: &str) {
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
    });
    store.select_ecu(Some(new));
}

#[component]
fn Ecus() -> impl IntoView {
    let store = store::store();
    let names = Memo::new(move |_| {
        store
            .system
            .with(|s| s.ecus.keys().cloned().collect::<Vec<_>>())
    });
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
    let names = Memo::new(move |_| {
        store
            .system
            .with(|s| s.ecus.keys().cloned().collect::<Vec<_>>())
    });
    view! {
        <div class="overview">
            <For each=move || names.get() key=Clone::clone children=move |name| {
                let (open, model) = (name.clone(), name.clone());
                view! {
                    <article>
                        <h2><button on:click=move |_| store.select_ecu(Some(open.clone()))>
                            {name.clone()}
                        </button></h2>
                        <MiniChart ecu=name.clone()/>
                        <Show when={
                            let model = model.clone();
                            move || !store.model_of(&model)
                                .is_some_and(|m| store.charts.with(|c| c.contains_key(&m)))
                        }>
                            <p class="hint">"An FMU without a chart: see its signals"</p>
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
    let has_chart = Memo::new(move |_| {
        store
            .model_of(&name)
            .is_some_and(|m| store.charts.with(|c| c.contains_key(&m)))
    });
    view! {
        <Show when=move || has_chart.get() fallback=|| view! {
            <p class="hint">"This FMU holds no chart to show. Its variables are under Signals."</p>
        }>
            <Editor ecu=ecu.clone()/>
        </Show>
    }
}
