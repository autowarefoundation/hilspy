//! The lower pane: what happened, as a timeline, a log and a list of the
//! messages on the buses; and the problems of the charts.

use std::collections::BTreeSet;
use std::fmt::Write;

use leptos::html;
use leptos::prelude::*;
use serde_json::Value;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::store::{store, Panel, Selection, Store};
use crate::trace::{is_never, show, Trace};
use hilspy_chart::{Causality, NO_STATE};

#[component]
pub fn Watch() -> impl IntoView {
    let store = store();
    let problems = move || {
        store
            .problems
            .with(|p| p.values().map(Vec::len).sum::<usize>())
    };
    let tab = move |panel: Panel, name: &'static str| {
        view! {
            <button
                role="tab"
                class:on=move || store.panel.get() == panel
                on:click=move |_| store.panel.set(panel)
            >
                {name}
                {(panel == Panel::Problems).then_some(move || match problems() {
                    0 => String::new(),
                    n => format!(" ({n})"),
                })}
            </button>
        }
    };
    let open = move |e: web_sys::Event| {
        let Some(input) = e
            .target()
            .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
        else {
            return;
        };
        let file = input.files().and_then(|f| f.get(0));
        // The same file can be chosen again.
        let reset = move || input.set_value("");
        if let Some(file) = file {
            spawn_local(async move {
                let name = file.name();
                match wasm_bindgen_futures::JsFuture::from(file.text()).await {
                    Ok(text) => {
                        store.open_log(name, &text.as_string().unwrap_or_default());
                    }
                    Err(_) => store.fail(format!("cannot read {name}")),
                }
                reset();
            });
        }
    };
    view! {
        <section class="watch">
            <nav role="tablist">
                {tab(Panel::Timeline, "Timeline")}
                {tab(Panel::Log, "Log")}
                {tab(Panel::Frames, "Bus messages")}
                {tab(Panel::Problems, "Problems")}
                <span class="space"></span>
                <label class="button" title="Show a log saved earlier (JSON lines)">
                    "Open log…"
                    <input type="file" accept=".jsonl,.json,.log" on:change=open/>
                </label>
                <a class="button" href="/api/log" download="ecus.jsonl"
                    title="Everything kept of the last run, as JSON lines">"Save log"</a>
            </nav>
            <div class="pane">
                {move || match store.panel.get() {
                    Panel::Timeline => view! { <Timeline/> }.into_any(),
                    Panel::Log => view! { <Log/> }.into_any(),
                    Panel::Frames => view! { <Messages/> }.into_any(),
                    Panel::Problems => view! { <Problems/> }.into_any(),
                }}
            </div>
        </section>
    }
}

const LANE: f64 = 22.0;
const PLOT: f64 = 54.0;
const AXIS: f64 = 20.0;

#[derive(Clone, Debug, PartialEq)]
struct Row {
    ecu: String,
    variable: String,
    unit: String,
    /// The names of the states, in the order of their colours; empty: a
    /// plotted number.
    states: Vec<String>,
}

impl Row {
    fn height(&self) -> f64 {
        if self.states.is_empty() {
            PLOT
        } else {
            LANE
        }
    }

    fn label(&self) -> String {
        match self.variable.strip_prefix("state") {
            Some("") => self.ecu.clone(),
            Some(s) if s.starts_with('.') => format!("{} › {}", self.ecu, &s[1..]),
            _ => format!("{} {}", self.ecu, self.variable),
        }
    }
}

/// The states of every ECU, then the plotted signals.
fn rows(trace: &Trace, plotted: &BTreeSet<(String, String)>) -> Vec<Row> {
    let mut lanes = Vec::new();
    let mut plots = Vec::new();
    for (ecu, e) in &trace.ecus {
        for v in &e.variables {
            let states: Vec<String> = v.items.iter().map(|i| i.name.clone()).collect();
            let row = Row {
                ecu: ecu.clone(),
                variable: v.name.clone(),
                unit: v.unit.clone(),
                states,
            };
            if v.is_state() {
                lanes.push(row);
            } else if plotted.contains(&(ecu.clone(), v.name.clone())) {
                plots.push(row);
            }
        }
    }
    lanes.extend(plots);
    lanes
}

fn number(v: &Value) -> Option<f64> {
    match v {
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        v => v.as_f64(),
    }
}

/// A round distance of about eight ticks.
fn tick_step(span: f64) -> f64 {
    let raw = span / 8.0;
    let power = 10f64.powf(raw.log10().floor());
    [1.0, 2.0, 5.0, 10.0]
        .into_iter()
        .map(|m| m * power)
        .find(|s| *s >= raw)
        .unwrap_or(raw)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Scale {
    from: f64,
    to: f64,
    width: f64,
}

impl Scale {
    fn x(&self, t: f64) -> f64 {
        (t - self.from) / (self.to - self.from) * self.width
    }

    fn t(&self, x: f64) -> f64 {
        self.from + x / self.width * (self.to - self.from)
    }
}

fn draw_lane(trace: &Trace, row: &Row, y: f64, s: &Scale) -> impl IntoView {
    trace
        .spans(&row.ecu, &row.variable, s.from, s.to.min(trace.end))
        .into_iter()
        .filter(|(state, ..)| state != NO_STATE)
        .map(|(state, from, to)| {
            let (x, end) = (s.x(from), s.x(to));
            // A gap to the next one, unless that would hide it.
            let w = (end - x - 2.0).max(1.0);
            let place = row.states.iter().position(|n| *n == state).unwrap_or(0);
            // The first item is NO_STATE; after eight, all alike.
            let class = format!("span c{}", if place > 8 { 0 } else { place });
            let fits = state.chars().count() as f64 * 6.6 + 8.0 < w;
            view! {
                <g class=class>
                    <rect x=x y=y + 2.0 width=w height=LANE - 4.0 rx="3"/>
                    {fits.then(|| view! {
                        <text x=x + 6.0 y=y + LANE / 2.0 + 4.0>{state.clone()}</text>
                    })}
                    <title>
                        {format!("{}: {state}, {from:.3} s to {to:.3} s", row.label())}
                    </title>
                </g>
            }
        })
        .collect_view()
}

/// A vertical line at a time.
fn mark(s: &Scale, t: f64, height: f64, class: &'static str) -> impl IntoView + use<> {
    let x = s.x(t);
    view! { <line class=class x1=x x2=x y1="0" y2=height/> }
}

/// A number over time, held between its changes.
fn draw_plot(trace: &Trace, row: &Row, y: f64, s: &Scale) -> impl IntoView {
    let series = trace.series(&row.ecu, &row.variable);
    let first = series.partition_point(|p| p.0 <= s.from).saturating_sub(1);
    let last = series.partition_point(|p| p.0 <= s.to);
    let points: Vec<(f64, f64)> = series[first.min(last)..last]
        .iter()
        .filter(|(_, v)| !is_never(&row.variable, v))
        .filter_map(|(t, v)| Some((t.max(s.from), number(v)?)))
        .collect();
    let (mut low, mut high) = points.iter().fold((f64::MAX, f64::MIN), |(l, h), (_, v)| {
        (l.min(*v), h.max(*v))
    });
    if points.is_empty() {
        (low, high) = (0.0, 1.0);
    }
    let (shown_low, shown_high) = (low, high);
    if high - low < 1e-9 {
        low -= 1.0;
        high += 1.0;
    }
    let (top, bottom) = (y + 6.0, y + PLOT - 6.0);
    let py = |v: f64| bottom - (v - low) / (high - low) * (bottom - top);
    let mut path = String::new();
    let mut i = 0;
    let mut before: Option<f64> = None;
    while i < points.len() {
        // All that falls on one pixel is one vertical stroke.
        let x = s.x(points[i].0).round();
        let mut j = i;
        let (mut l, mut h) = (points[i].1, points[i].1);
        while j < points.len() && s.x(points[j].0).round() <= x {
            l = l.min(points[j].1);
            h = h.max(points[j].1);
            j += 1;
        }
        let (a, z) = (points[i].1, points[j - 1].1);
        match before {
            None => {
                let _ = write!(path, "M{x} {:.1}", py(a));
            }
            Some(b) => {
                let _ = write!(path, "L{x} {:.1}L{x} {:.1}", py(b), py(a));
            }
        }
        if h > l {
            let _ = write!(path, "L{x} {:.1}L{x} {:.1}L{x} {:.1}", py(l), py(h), py(z));
        }
        before = Some(z);
        i = j;
    }
    if let Some(b) = before {
        let _ = write!(path, "L{:.1} {:.1}", s.x(s.to.min(trace.end)), py(b));
    }
    view! {
        <g class="plot">
            <line class="grid" x1="0" x2=s.width y1=bottom y2=bottom/>
            <path d=path/>
            {(!points.is_empty()).then(|| view! {
                <text class="scale" x="4" y=top + 6.0>{show(&row.variable, &Value::from(shown_high))}</text>
                {(shown_high - shown_low > 1e-9).then(|| view! {
                    <text class="scale" x="4" y=bottom - 2.0>{show(&row.variable, &Value::from(shown_low))}</text>
                })}
            })}
        </g>
    }
}

#[component]
fn Timeline() -> impl IntoView {
    let store = store();
    let area: NodeRef<html::Div> = NodeRef::new();
    let span = RwSignal::new(Some(20.0));
    // The end of the window while a moment is looked at.
    let end = RwSignal::new(None::<f64>);
    let hover = RwSignal::new(None::<f64>);
    // What to plot; none: a choice for the start.
    let chosen = RwSignal::new(None::<BTreeSet<(String, String)>>);

    Effect::new(move |_| {
        if store.cursor.get().is_none() {
            end.set(None);
        }
    });
    let width = RwSignal::new(800.0);
    let measure = move || {
        if let Some(a) = area.get_untracked() {
            let now = f64::from(a.client_width()).max(100.0);
            if now != width.get_untracked() {
                width.set(now);
            }
        }
    };
    // Once it is on the page and has a size.
    Effect::new(move |_| {
        if area.get().is_some() {
            request_animation_frame(measure);
        }
    });
    let resized = window_event_listener(leptos::ev::resize, move |_| measure());
    on_cleanup(move || resized.remove());
    let scale = Memo::new(move |_| {
        let (first, last) = store.with_trace(|t| (t.start.unwrap_or(0.0), t.end));
        let to = end.get().unwrap_or(last);
        let (from, to) = match span.get() {
            Some(s) => (to - s, to),
            None => (first, last),
        };
        let from = from.max(first);
        // At the start of a run the window fills up.
        let to = span.get().map_or(to, |s| to.max(from + s));
        Scale {
            from,
            to: to.max(from + 0.1),
            width: width.get(),
        }
    });
    let plotted = Memo::new(move |_| {
        chosen.get().unwrap_or_else(|| {
            // The first number each ECU gives out.
            store.with_trace(|t| {
                t.ecus
                    .iter()
                    .filter_map(|(ecu, e)| {
                        let v = e
                            .variables
                            .iter()
                            .find(|v| v.causality == Causality::Output && v.is_float())?;
                        Some((ecu.clone(), v.name.clone()))
                    })
                    .take(3)
                    .collect()
            })
        })
    });
    let all_rows = Memo::new(move |_| plotted.with(|p| store.with_trace(|t| rows(t, p))));
    let candidates = Memo::new(move |_| {
        store.with_trace(|t| {
            let mut out = Vec::new();
            for (ecu, e) in &t.ecus {
                for v in e
                    .variables
                    .iter()
                    .filter(|v| v.items.is_empty() && v.kind != "String")
                {
                    out.push((ecu.clone(), v.name.clone()));
                }
            }
            out
        })
    });
    let toggle = move |key: (String, String)| {
        let mut now = plotted.get_untracked();
        if !now.remove(&key) {
            now.insert(key);
        }
        chosen.set(Some(now));
    };
    let height = move || all_rows.with(|r| r.iter().map(Row::height).sum::<f64>());
    let time_at = move |e: &web_sys::PointerEvent| {
        let r = area.get_untracked()?.get_bounding_client_rect();
        let s = scale.get_untracked();
        let x = (f64::from(e.client_x()) - r.left()).clamp(0.0, s.width);
        Some(s.t(x).min(store.with_trace(|t| t.end)))
    };
    let look = move |e: web_sys::PointerEvent| {
        if let Some(t) = untrack(|| time_at(&e)) {
            if end.get_untracked().is_none() {
                end.set(Some(scale.get_untracked().to));
            }
            store.cursor.set(Some(t));
        }
    };
    let shift = move |by: f64| {
        let s = scale.get_untracked();
        let (first, last) = untrack(|| store.with_trace(|t| (t.start.unwrap_or(0.0), t.end)));
        let span = s.to - s.from;
        let to = (s.to + by * span).clamp((first + span).min(last), last.max(first + span));
        end.set(Some(to));
        store.cursor.update(|c| {
            let c = c.get_or_insert(last);
            *c = c.clamp(to - span, to).min(last);
        });
    };
    view! {
        <div class="filters">
            <label>"Window "
                <select on:change:target=move |e| span.set(e.target().value().parse().ok())>
                    {[("5", "5 s"), ("20", "20 s"), ("60", "1 min"), ("300", "5 min"), ("all", "all")]
                        .map(|(v, name)| view! {
                            <option value=v selected=v == "20">{name}</option>
                        }).collect_view()}
                </select>
            </label>
            <button title="Earlier" on:click=move |_| shift(-0.5)>"◀"</button>
            <button title="Later" on:click=move |_| shift(0.5)>"▶"</button>
            <details class="menu">
                <summary>"Signals"</summary>
                <div>
                    {move || candidates.get().into_iter().map(|key| {
                        let (k, label) = (key.clone(), format!("{} {}", key.0, key.1));
                        view! {
                            <label class="check">
                                <input type="checkbox"
                                    prop:checked=move || plotted.with(|p| p.contains(&k))
                                    on:change=move |_| toggle(key.clone())/>
                                {label}
                            </label>
                        }
                    }).collect_view()}
                </div>
            </details>
            <span class="hint">"Click the timeline to look at a moment"</span>
        </div>
        <Show when=move || !all_rows.with(Vec::is_empty) fallback=|| view! {
            <p class="hint">"Run the system, or open a log, to see its states over time."</p>
        }>
            <div class="timeline">
                <div class="labels">
                    {move || {
                        let t = hover.get().unwrap_or_else(|| store.now());
                        all_rows.get().into_iter().map(|r| {
                            let v = store.with_trace(|x| {
                                x.value(&r.ecu, &r.variable, t).map(|v| show(&r.variable, v))
                            });
                            view! {
                                <div style:height=format!("{}px", r.height()) title=r.label()>
                                    <span>{r.label()}</span>
                                    <b>{v.unwrap_or_default()}" "<small>{r.unit.clone()}</small></b>
                                </div>
                            }
                        }).collect_view()
                    }}
                    <div class="axis"></div>
                </div>
                <div class="plots" node_ref=area
                    on:pointermove=move |e| hover.set(untrack(|| time_at(&e)))
                    on:pointerleave=move |_| hover.set(None)
                    on:pointerdown=look
                >
                    {move || {
                        let s = scale.get();
                        let rows = all_rows.get();
                        let height = height();
                        let step = tick_step(s.to - s.from);
                        let ticks: Vec<f64> = ((s.from / step).ceil() as i64..)
                            .map(|i| i as f64 * step)
                            .take_while(|t| *t <= s.to)
                            .collect();
                        let digits = if step < 1.0 { 1 } else { 0 };
                        let mut y = 0.0;
                        let drawn = store.with_trace(|t| {
                            rows.iter().map(|r| {
                                let at = y;
                                y += r.height();
                                if r.states.is_empty() {
                                    draw_plot(t, r, at, &s).into_any()
                                } else {
                                    draw_lane(t, r, at, &s).into_any()
                                }
                            }).collect_view()
                        });
                        view! {
                            <svg width=s.width height=height + AXIS>
                                {ticks.into_iter().map(|t| view! {
                                    {mark(&s, t, height, "grid")}
                                    <text class="tick" x=s.x(t) y=height + 14.0>
                                        {format!("{t:.digits$} s")}
                                    </text>
                                }).collect_view()}
                                {drawn}
                                // On their own: the pointer moves more often than the rest.
                                {move || store.cursor.get()
                                    .filter(|t| *t >= s.from && *t <= s.to)
                                    .map(|t| mark(&s, t, height, "cursor"))}
                                {move || hover.get().map(|t| view! {
                                    {mark(&s, t, height, "hover")}
                                    <text class="hover-time" x=(s.x(t) + 5.0).min(s.width - 52.0)
                                        y=height + 14.0>{format!("{t:.3} s")}</text>
                                })}
                            </svg>
                        }
                    }}
                </div>
            </div>
        </Show>
    }
}

#[component]
fn Log() -> impl IntoView {
    const SHOWN: usize = 300;
    let store = store();
    let ecu = RwSignal::new(String::new());
    let category = RwSignal::new(String::new());
    let search = RwSignal::new(String::new());
    let names =
        Memo::new(move |_| store.with_trace(|t| t.ecus.keys().cloned().collect::<Vec<_>>()));
    let categories = Memo::new(move |_| {
        store.with_trace(|t| {
            let all: BTreeSet<_> = t.log.iter().map(|e| e.category.clone()).collect();
            all
        })
    });
    let choice = move |label: &'static str,
                       all: &'static str,
                       of: RwSignal<String>,
                       options: Signal<Vec<String>>| {
        view! {
            <select aria-label=label on:change:target=move |e| of.set(e.target().value())>
                <option value="">{all}</option>
                {move || options.get().into_iter().map(|o| view! {
                    <option value=o.clone() selected=of.get_untracked() == o>{o.clone()}</option>
                }).collect_view()}
            </select>
        }
    };
    let entries = Memo::new(move |_| {
        let (ecu, category) = (ecu.get(), category.get());
        let search = search.get().to_lowercase();
        store.with_trace(|t| {
            let matching = t.log.iter().rev().filter(|e| {
                (ecu.is_empty() || e.ecu == ecu)
                    && (category.is_empty() || e.category == category)
                    && (search.is_empty() || e.message.to_lowercase().contains(&search))
            });
            let count = matching.clone().count();
            (count, matching.take(SHOWN).cloned().collect::<Vec<_>>())
        })
    });
    let go = move |t: f64, name: String, message: String| {
        store.cursor.set(Some(t));
        store.go_to_transition(&name, &message);
    };
    view! {
        <div class="filters">
            {choice("ECU", "All ECUs", ecu, names.into())}
            {choice("Category", "All categories", category,
                Signal::derive(move || categories.get().into_iter().collect()))}
            <input type="search" placeholder="Filter messages" aria-label="Filter messages"
                on:input:target=move |e| search.set(e.target().value())/>
            <span class="hint">
                {move || match entries.with(|e| e.0) {
                    n if n > SHOWN => format!("the last {SHOWN} of {n}"),
                    0 => "State transitions and what else the FMUs log (FMI logMessage) appear here".into(),
                    n => format!("{n}"),
                }}
            </span>
        </div>
        <table class="log">
            <thead><tr><th>"Time"</th><th>"ECU"</th><th>"Category"</th><th>"Message"</th></tr></thead>
            <tbody>
                {move || entries.get().1.into_iter().map(|e| {
                    let event = hilspy_chart::parse_event(&e.message);
                    let (name, text) = (e.ecu.clone(), e.message.clone());
                    let shown = match &event {
                        Some(x) => view! {
                            <b>{x.from.clone()}" → "{x.to.clone()}</b>" "
                            <code>{x.guard.clone()}</code>
                        }.into_any(),
                        None => e.message.clone().into_any(),
                    };
                    view! {
                        <tr class:problem=e.is_problem()
                            on:click=move |_| go(e.t, name.clone(), text.clone())>
                            <td>{format!("{:.3}", e.t)}</td>
                            <td>{e.ecu.clone()}</td>
                            <td>{if e.is_problem() { format!("⚠ {}", e.category) }
                                 else { e.category.clone() }}</td>
                            <td>{shown}</td>
                        </tr>
                    }
                }).collect_view()}
            </tbody>
        </table>
    }
}

#[component]
fn Messages() -> impl IntoView {
    let store = store();
    let list = move || {
        let now = store.now();
        store.with_trace(|t| {
            t.frames
                .iter()
                .filter_map(|((bus, name), f)| {
                    let (sent, fields, period) = f.at(now)?;
                    Some((
                        bus.clone(),
                        name.clone(),
                        f.sender.clone(),
                        f.receivers.join(", "),
                        f.count,
                        period,
                        now - sent,
                        fields.clone(),
                    ))
                })
                .collect::<Vec<_>>()
        })
    };
    // A value table's name for a number.
    let named = move |bus: &str, message: &str, signal: &str, v: &Value| {
        store.networks.with(|n| {
            let m = n
                .get(bus)?
                .network
                .as_ref()?
                .messages
                .iter()
                .find(|m| m.name == message)?;
            let s = m.signals.iter().find(|s| s.name == signal)?;
            let value = v.as_i64();
            let name = s
                .choices
                .iter()
                .find(|c| Some(c.value) == value)
                .map(|c| c.name.clone());
            Some((name, s.unit.clone()))
        })
    };
    view! {
        <table class="frames">
            <thead><tr>
                <th>"Bus"</th><th>"Message"</th><th>"From"</th><th>"To"</th><th>"Count"</th>
                <th>"Period"</th><th>"Age"</th><th>"Signals"</th>
            </tr></thead>
            <tbody>
                {move || list().into_iter().map(|(bus, name, from, to, count, period, age, fields)| {
                    let signals = fields.iter().map(|(k, v)| {
                        let (choice, unit) = named(&bus, &name, k, v).unwrap_or_default();
                        let value = choice.unwrap_or_else(|| show(k, v));
                        view! { <span class="pair">{k.clone()}" "<b>{value}</b>" "{unit}</span> }
                    }).collect_view();
                    view! {
                        <tr class:stale={age > 0.5}>
                            <td>{bus.clone()}</td>
                            <td><b>{name.clone()}</b></td>
                            <td>{if from.is_empty() { "outside".to_owned() } else { from }}</td>
                            <td>{to}</td>
                            <td>{count}</td>
                            <td>{period.map(|p| format!("{:.0} ms", p * 1e3))}</td>
                            <td>{format!("{:.0} ms", age * 1e3)}</td>
                            <td>{signals}</td>
                        </tr>
                    }
                }).collect_view()}
            </tbody>
        </table>
        <Show when=move || list().is_empty()>
            <p class="hint">"Run the system to see the messages on its buses."</p>
        </Show>
    }
}

/// Show what a problem is about.
fn go_to_problem(store: Store, model: &str, kind: &str, index: usize) {
    let ecu = store.system.with_untracked(|s| {
        s.ecus
            .iter()
            .find(|(_, e)| e.model == model)
            .map(|(n, _)| n.clone())
    });
    store.select_ecu(ecu);
    store.signals_tab.set(false);
    store.selection.set(match kind {
        "state" => Selection::State(index),
        "transition" => Selection::Transition(index),
        _ => Selection::Nothing,
    });
}

#[component]
fn Problems() -> impl IntoView {
    let store = store();
    view! {
        <Show when=move || store.problems.with(|p| p.is_empty())>
            <p class="hint">"No problems in the charts."</p>
        </Show>
        <ul class="problems">
            {move || store.problems.get().into_iter().flat_map(|(model, problems)| {
                let chart = store.charts.with(|c| c.get(&model).cloned()).unwrap_or_default();
                problems.into_iter().map(move |p| {
                    let (m, text) = (model.clone(), p.describe(&chart));
                    view! {
                        <li><button on:click=move |_| go_to_problem(store, &m, p.kind, p.index)>
                            <b>{model.clone()}</b>" "{text}
                        </button></li>
                    }
                }).collect::<Vec<_>>()
            }).collect_view()}
        </ul>
    }
}
