//! The lower pane: what happened, as a timeline, a log and a list of the
//! messages on the buses; and the problems of the charts.

use std::collections::BTreeSet;
use std::fmt::Write;

use leptos::html;
use leptos::prelude::*;
use serde_json::{json, Value};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::api;
use crate::store::{store, ChartReport, Difference, Explored, Inputs, Panel, Selection, Store};
use crate::trace::{is_never, show, Trace};
use hilspy_chart::{Causality, NO_STATE, REFERENCE_SUFFIX, RX_AGE, TX_ENABLE};

/// Read the file chosen in an input.
pub fn read_file(store: Store, e: &web_sys::Event, take: fn(Store, String, String)) {
    let Some(input) = e
        .target()
        .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
    else {
        return;
    };
    let Some(file) = input.files().and_then(|f| f.get(0)) else {
        return;
    };
    spawn_local(async move {
        let name = file.name();
        match wasm_bindgen_futures::JsFuture::from(file.text()).await {
            Ok(text) => take(store, name, text.as_string().unwrap_or_default()),
            Err(_) => store.fail(format!("cannot read {name}")),
        }
        // The same file can be chosen again.
        input.set_value("");
    });
}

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
    view! {
        <section class="watch">
            <nav role="tablist">
                {tab(Panel::Timeline, "Timeline")}
                {tab(Panel::Log, "Log")}
                {tab(Panel::Frames, "Bus messages")}
                {tab(Panel::Problems, "Problems")}
                {tab(Panel::Fuzzing, "Fuzzing")}
                <Show when=move || store.system.with(|s| !s.compare.is_empty())>
                    {tab(Panel::Differences, "Differences")}
                </Show>
                <span class="space"></span>
                <label class="button" title="Show a log saved earlier (JSON lines)">
                    "Open log…"
                    <input type="file" accept=".jsonl,.json,.log" on:change=move |e| read_file(store, &e, |store, name, text| store.open_log(name, &text))/>
                </label>
                <button title="Everything kept of the last run, as JSON lines"
                    on:click=move |_| spawn_local(async move {
                        if let Err(e) = api::download_log("ecus.jsonl").await {
                            store.fail(e);
                        }
                    })>"Save log"</button>
            </nav>
            <div class="pane">
                {move || match store.panel.get() {
                    Panel::Timeline => view! { <Timeline/> }.into_any(),
                    Panel::Log => view! { <Log/> }.into_any(),
                    Panel::Frames => view! { <Messages/> }.into_any(),
                    Panel::Problems => view! { <Problems/> }.into_any(),
                    Panel::Fuzzing => view! { <Fuzzing/> }.into_any(),
                    Panel::Differences => view! { <Differences/> }.into_any(),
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
    /// A signal that the ECU sends, beside its reference's.
    compared: bool,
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
        if self.compared {
            return format!("{} ⇄ {}", self.ecu, self.variable);
        }
        match self.variable.strip_prefix("state") {
            Some("") => self.ecu.clone(),
            Some(s) if s.starts_with('.') => format!("{} › {}", self.ecu, &s[1..]),
            _ => format!("{} {}", self.ecu, self.variable),
        }
    }
}

/// The states of every ECU, then what is compared, then the plotted signals.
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
                compared: false,
            };
            if v.is_state() {
                lanes.push(row);
            } else if plotted.contains(&(ecu.clone(), v.name.clone())) {
                plots.push(row);
            }
        }
    }
    // Those that differ; of a run without differences all.
    let compared = trace.compared();
    let any = !trace.different.is_empty();
    let compared = compared
        .into_iter()
        .filter(|(ecu, signal)| !any || trace.is_different(ecu, signal));
    lanes.extend(compared.map(|(ecu, variable)| Row {
        ecu,
        variable,
        unit: String::new(),
        states: Vec::new(),
        compared: true,
    }));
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

/// The part of a series that is on show, as numbers.
fn points(series: &[(f64, Value)], variable: &str, s: &Scale) -> Vec<(f64, f64)> {
    let first = series.partition_point(|p| p.0 <= s.from).saturating_sub(1);
    let last = series.partition_point(|p| p.0 <= s.to);
    series[first.min(last)..last]
        .iter()
        .filter(|(_, v)| !is_never(variable, v))
        .filter_map(|(t, v)| Some((t.max(s.from), number(v)?)))
        .collect()
}

/// The line of a number held between its changes, until `end`.
fn path_of(points: &[(f64, f64)], end: f64, s: &Scale, py: impl Fn(f64) -> f64) -> String {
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
        let _ = write!(path, "L{:.1} {:.1}", s.x(end), py(b));
    }
    path
}

/// Where two numbers held between their changes are not the same.
fn apart(a: &[(f64, f64)], b: &[(f64, f64)], end: f64) -> Vec<(f64, f64)> {
    let at = |p: &[(f64, f64)], t: f64| {
        let i = p.partition_point(|x| x.0 <= t).checked_sub(1)?;
        Some(p[i].1)
    };
    let mut times: Vec<f64> = a.iter().chain(b).map(|p| p.0).collect();
    times.sort_by(f64::total_cmp);
    times.dedup();
    times.push(end);
    let mut out: Vec<(f64, f64)> = Vec::new();
    for w in times.windows(2) {
        if at(a, w[0]) == at(b, w[0]) {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.1 == w[0] => last.1 = w[1],
            _ => out.push((w[0], w[1])),
        }
    }
    out
}

/// A number over time; of a compared signal the reference's beside it.
fn draw_plot(store: Store, trace: &Trace, row: &Row, y: f64, s: &Scale) -> impl IntoView {
    let (own, reference) = if row.compared {
        let reference = format!("{}{REFERENCE_SUFFIX}", row.ecu);
        (
            trace.sent(&row.ecu, &row.variable),
            trace.sent(&reference, &row.variable),
        )
    } else {
        (trace.series(&row.ecu, &row.variable), Default::default())
    };
    let own = points(own, &row.variable, s);
    let reference = points(reference, &row.variable, s);
    let end = s.to.min(trace.end);
    let (mut low, mut high) = own
        .iter()
        .chain(&reference)
        .fold((f64::MAX, f64::MIN), |(l, h), (_, v)| {
            (l.min(*v), h.max(*v))
        });
    let empty = own.is_empty() && reference.is_empty();
    if empty {
        (low, high) = (0.0, 1.0);
    }
    let (shown_low, shown_high) = (low, high);
    if high - low < 1e-9 {
        low -= 1.0;
        high += 1.0;
    }
    let (top, bottom) = (y + 6.0, y + PLOT - 6.0);
    let py = |v: f64| bottom - (v - low) / (high - low) * (bottom - top);
    // Whole numbers are so in the trace, too: a value table knows only them.
    let text = |v: f64| {
        let v = match v {
            v if v.fract() == 0.0 && v.abs() < 1e15 => Value::from(v as i64),
            v => Value::from(v),
        };
        match row.compared {
            true => store.show_signal(&row.variable, &v),
            false => show(&row.variable, &v),
        }
    };
    let apart = if row.compared {
        apart(&own, &reference, end)
    } else {
        Vec::new()
    };
    view! {
        <g class="plot">
            {apart.into_iter().map(|(from, to)| view! {
                <rect class="apart" x=s.x(from) width=(s.x(to) - s.x(from)).max(2.0)
                    y=y + 1.0 height=PLOT - 2.0/>
            }).collect_view()}
            <line class="grid" x1="0" x2=s.width y1=bottom y2=bottom/>
            {row.compared.then(|| view! {
                <path class="reference" d=path_of(&reference, end, s, py)/>
            })}
            <path d=path_of(&own, end, s, py)/>
            {(!empty).then(|| view! {
                <text class="scale" x="4" y=top + 6.0>{text(shown_high)}</text>
                {(shown_high - shown_low > 1e-9).then(|| view! {
                    <text class="scale" x="4" y=bottom - 2.0>{text(shown_low)}</text>
                })}
            })}
        </g>
    }
}

/// What is seen of a row at `t`, and whether that is a difference.
fn value_at(store: Store, trace: &Trace, row: &Row, t: f64) -> (String, bool) {
    if !row.compared {
        let v = trace.value(&row.ecu, &row.variable, t);
        return (v.map(|v| show(&row.variable, v)).unwrap_or_default(), false);
    }
    let at = |ecu: &str| {
        let series = trace.sent(ecu, &row.variable);
        let i = series.partition_point(|p| p.0 <= t + 1e-9).checked_sub(1)?;
        Some(series[i].1.clone())
    };
    let (own, reference) = (at(&row.ecu), at(&format!("{}{REFERENCE_SUFFIX}", row.ecu)));
    let text = |v: &Option<Value>| match v {
        Some(v) => store.show_signal(&row.variable, v),
        None => "–".to_owned(),
    };
    match own == reference {
        true => (text(&own), false),
        false => (format!("{} ≠ {}", text(&own), text(&reference)), true),
    }
}

/// The input of the reference that an input of a report is.
fn input_of(name: &str) -> String {
    match name.strip_suffix(TX_ENABLE) {
        // One that is not sent is seen by its age.
        Some(message) if message.ends_with('.') => format!("{message}{RX_AGE}"),
        _ => name.to_owned(),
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
    // All of a difference is on show: it is short.
    Effect::new(move |_| {
        let is_short = store.difference.with(Option::is_some);
        span.set((!is_short).then_some(20.0));
        chosen.set(None);
    });
    let plotted = Memo::new(move |_| {
        chosen.get().unwrap_or_else(|| {
            if let Some(d) = store.difference.get() {
                // The inputs that lead to it.
                return store.report.with(|r| {
                    let Some((_, r)) = r else {
                        return BTreeSet::new();
                    };
                    let inputs = r.differences.get(d).map_or(&[][..], |d| &d.inputs);
                    let names = inputs.iter().flat_map(|i| i.set.keys());
                    names
                        .map(|n| (format!("{}{REFERENCE_SUFFIX}", r.ecu), input_of(n)))
                        .collect()
                });
            }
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
                <select on:change:target=move |e| span.set(e.target().value().parse().ok())
                    prop:value=move || span.get().map_or("all".to_owned(), |s| s.to_string())>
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
                            let (v, differs) = store.with_trace(|x| value_at(store, x, &r, t));
                            view! {
                                <div style:height=format!("{}px", r.height()) title=r.label()
                                    class:tall=r.states.is_empty()>
                                    <span>{r.label()}</span>
                                    <b class:differs=differs>{v}" "<small>{r.unit.clone()}</small></b>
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
                        let digits = (-step.log10().floor()).max(0.0) as usize;
                        let mut y = 0.0;
                        let drawn = store.with_trace(|t| {
                            rows.iter().map(|r| {
                                let at = y;
                                y += r.height();
                                if r.states.is_empty() {
                                    draw_plot(store, t, r, at, &s).into_any()
                                } else {
                                    draw_lane(t, r, at, &s).into_any()
                                }
                            }).collect_view()
                        });
                        // Where an ECU failed or stopped being as its reference.
                        let problems: BTreeSet<i64> = store.with_trace(|t| {
                            t.log
                                .iter()
                                .filter(|e| ["mismatch", "error"].contains(&e.category.as_str()))
                                .filter(|e| e.t >= s.from && e.t <= s.to)
                                .map(|e| s.x(e.t).round() as i64)
                                .collect()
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
                                {problems.into_iter().map(|x| view! {
                                    <line class="failed" x1=x x2=x y1="0" y2=height/>
                                }).collect_view()}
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
    view! {
        <table class="frames">
            <thead><tr>
                <th>"Bus"</th><th>"Message"</th><th>"From"</th><th>"To"</th><th>"Count"</th>
                <th>"Period"</th><th>"Age"</th><th>"Signals"</th>
            </tr></thead>
            <tbody>
                {move || list().into_iter().map(|(bus, name, from, to, count, period, age, fields)| {
                    let signals = fields.iter().map(|(k, v)| {
                        let (choice, unit) = store.named(&name, k, v).unwrap_or_default();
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

/// What a difference is, in a line.
fn describe(store: Store, d: &Difference) -> String {
    let signal = format!("{}.{}", d.message, d.signal.as_deref().unwrap_or_default());
    match d.kind.as_str() {
        "error" => d.error.clone().unwrap_or_default(),
        "missing" => format!("{} is not sent, but the reference sends it", d.message),
        "extra" => format!("{} is sent, but not by the reference", d.message),
        _ => format!(
            "{signal} is {}, not {}",
            store.show_signal(&signal, &d.actual),
            store.show_signal(&signal, &d.expected)
        ),
    }
}

/// The address of a report as a file.
fn link_to(report: &Value) -> String {
    let text = serde_json::to_string_pretty(report).unwrap_or_default();
    format!(
        "data:application/json,{}",
        js_sys::encode_uri_component(&text)
    )
}

/// When which input is set.
fn show_inputs(store: Store, inputs: &[Inputs]) -> impl IntoView {
    let inputs = inputs.iter().map(|c| {
        let set = c.set.iter();
        let set = set.map(|(k, v)| format!("{k} = {}", store.show_signal(k, v)));
        let set = set.collect::<Vec<_>>().join(", ");
        view! { <li><time>{format!("{} s", c.at)}</time>" "{set}</li> }
    });
    view! { <ol>{inputs.collect_view()}</ol> }
}

/// How long to search.
#[component]
fn Within(seconds: RwSignal<f64>) -> impl IntoView {
    let all = [
        ("10", "10 s"),
        ("30", "30 s"),
        ("120", "2 min"),
        ("600", "10 min"),
    ];
    view! {
        <label>"within "
            <select on:change:target=move |e| {
                seconds.set(e.target().value().parse().unwrap_or(30.0));
            }>
                {all.map(|(v, name)| view! {
                    <option value=v selected=v == "30">{name}</option>
                }).collect_view()}
            </select>
        </label>
    }
}

/// What a search found of one transition, in a line.
fn outcome(t: &Explored) -> String {
    match &t.found {
        Some(f) => format!(" at {} s", f.at),
        None if t.was_active => " not found".into(),
        None => format!(" not found: {} was never active", t.from),
    }
}

/// How each transition of a chart happens: a search for it, and its report.
#[component]
fn Fuzzing() -> impl IntoView {
    let store = store();
    let seconds = RwSignal::new(30.0);
    let thorough = RwSignal::new(false);
    let searches = StoredValue::new(0u64);
    let model = Memo::new(move |_| store.model().filter(|_| store.chart().is_some()));
    let idle = move || store.busy.with(Option::is_none);
    let search = move |_| {
        let Some(model) = model.get_untracked() else {
            return;
        };
        // Another way each time.
        let seed = searches.get_value();
        searches.set_value(seed + 1);
        let search = json!({
            "seconds": seconds.get_untracked(),
            "seed": seed,
            "thorough": thorough.get_untracked(),
        });
        spawn_local(async move {
            if let Err(e) = store.explore(model, search).await {
                store.fail(e);
            }
        });
    };
    let again = move |_| {
        let Some(e) = store.exploration.get_untracked() else {
            return;
        };
        spawn_local(async move {
            if let Err(e) = store.replay_chart(e.model, e.report).await {
                store.fail(e);
            }
        });
    };
    let summary = move || {
        store.exploration.with(|e| {
            let e = e.as_ref()?;
            let ChartReport {
                runs,
                transitions,
                error,
                ..
            } = &e.read;
            let found = transitions.iter().filter(|t| t.found.is_some()).count();
            Some(match error {
                Some(_) => e.model.clone(),
                None => format!(
                    "{}: {found} of {} transitions found in {runs} runs",
                    e.model,
                    transitions.len()
                ),
            })
        })
    };
    let replayed = move || {
        store.exploration.with(|e| {
            let failed = e.as_ref()?.failed.as_ref()?;
            let all = failed
                .iter()
                .map(|f| view! { <li class="bad">{f.what.clone()}</li> })
                .collect_view();
            let fine = failed.is_empty();
            Some(view! {
                {fine.then(|| view! { <li class="good">"Run again: as in the report."</li> })}
                {all}
            })
        })
    };
    let crash = move || {
        store.exploration.with(|e| {
            let read = &e.as_ref()?.read;
            let error = read.error.clone()?;
            Some(view! {
                <li class="bad"><b>{error}</b>{show_inputs(store, &read.inputs)}</li>
            })
        })
    };
    let list = move || {
        store.exploration.with(|e| {
            let of = e.iter().flat_map(|e| {
                let all = e.read.transitions.iter().enumerate();
                all.map(|(i, t)| (e.model.clone(), i, t))
            });
            of.map(|(model, i, t)| {
                let inputs = t.found.as_ref().map(|f| show_inputs(store, &f.inputs));
                view! {
                    <li class:bad=t.found.is_none()>
                        <button title="Show it in the chart"
                            on:click=move |_| go_to_problem(store, &model, "transition", i)>
                            {format!("{} → {}", t.from, t.to)}
                        </button>
                        " "<code>{t.guard.clone()}</code>
                        <small>{outcome(t)}</small>
                        {inputs}
                    </li>
                }
            })
            .collect_view()
        })
    };
    view! {
        <div class="filters">
            <button class="primary" disabled=move || !idle() || model.with(Option::is_none)
                on:click=search title="Try inputs until every transition has happened">
                {move || store.busy.get().unwrap_or("Find every transition")}
            </button>
            <Within seconds=seconds/>
            <label title="Go on when all are found, for code that crashes or never returns">
                <input type="checkbox" on:change:target=move |e| thorough.set(e.target().checked())/>
                " look for crashes, too"
            </label>
            <label class="button" title="A file of python -m hilspy.fuzz --output">
                "Open report…"
                <input class="chart-report" type="file" accept=".json" on:change=move |e| {
                    read_file(store, &e, |store, name, text| {
                        let Some(model) = untrack(|| store.model()) else {
                            return store.fail("choose the ECU that it is of first");
                        };
                        let report = serde_json::from_str(&text).map_err(|e| e.to_string());
                        if let Err(e) = report.and_then(|r| store.show_exploration(model, r)) {
                            store.fail(format!("{name}: {e}"));
                        }
                    });
                }/>
            </label>
            {move || store.exploration.with(|e| e.as_ref().map(|e| link_to(&e.report))).map(|url| view! {
                <a class="button" href=url download="found.json"
                    title="For python -m hilspy.fuzz --replay, as a regression test">"Save report"</a>
                <button disabled=move || !idle() on:click=again
                    title="Does the chart, as it is now, still do this?">"Run it again"</button>
            })}
            <span class="hint">{summary}</span>
        </div>
        <Show when=move || store.exploration.with(Option::is_some) fallback=move || view! {
            <p class="hint">
                {move || match model.get() {
                    Some(_) => "Looks for the shortest inputs that make each transition of the chart happen.",
                    None => "Choose an ECU with a chart on the left, to look for the inputs of its transitions.",
                }}
            </p>
        }>
            <ul class="findings">{replayed}{crash}{list}</ul>
        </Show>
    }
}

/// Where a compared ECU is not as its reference: a search for it, what was
/// found, and one of them over time.
#[component]
fn Differences() -> impl IntoView {
    let store = store();
    let ecus = Memo::new(move |_| {
        store
            .system
            .with(|s| s.compare.keys().cloned().collect::<Vec<_>>())
    });
    let ecu = RwSignal::new(None::<String>);
    let seconds = RwSignal::new(30.0);
    let searches = StoredValue::new(0u64);
    let search = move |_| {
        let Some(name) = ecu
            .get_untracked()
            .or_else(|| ecus.get_untracked().first().cloned())
        else {
            return;
        };
        // Another way each time.
        let seed = searches.get_value();
        searches.set_value(seed + 1);
        spawn_local(async move {
            if let Err(e) = store.search(name, seconds.get_untracked(), seed).await {
                store.fail(e);
            }
        });
    };
    let save = move || {
        store.report.with(|r| {
            let (report, _) = r.as_ref()?;
            Some(link_to(report))
        })
    };
    let summary = move || {
        store.report.with(|r| {
            let (_, r) = r.as_ref()?;
            let taken = r.transitions.iter().filter(|t| t.taken).count();
            Some(format!(
                "{}: {} difference(s) in {} runs, {} frames; {taken} of {} transitions taken",
                r.ecu,
                r.differences.len(),
                r.runs,
                r.frames,
                r.transitions.len()
            ))
        })
    };
    let list = move || {
        store.report.with(|r| {
            let differences = r.iter().flat_map(|(_, r)| &r.differences);
            differences
                .enumerate()
                .map(|(i, d)| {
                    view! {
                        <li class:on=move || store.difference.get() == Some(i)>
                            <button disabled=move || store.busy.with(Option::is_some)
                                title="Run it again and show it"
                                on:click=move |_| spawn_local(store.show_difference(i))>
                                {describe(store, d)}
                                <small>{format!(" at {} s", d.at)}</small>
                            </button>
                            {show_inputs(store, &d.inputs)}
                        </li>
                    }
                })
                .collect_view()
        })
    };
    // Nothing is known about these.
    let untaken = move || {
        store.report.with(|r| {
            let transitions = r.iter().flat_map(|(_, r)| {
                // It ends at the first difference: the rest says nothing.
                let all = if r.differences.is_empty() { &r.transitions[..] } else { &[] };
                all.iter().filter(|t| !t.taken)
            });
            transitions
                .map(|t| view! {
                    <li>{format!("Not compared: {} → {} ", t.from, t.to)}<code>{t.guard.clone()}</code></li>
                })
                .collect_view()
        })
    };
    view! {
        <div class="filters">
            <Show when=move || ecus.with(|e| e.len() > 1)>
                <select aria-label="ECU" on:change:target=move |e| ecu.set(Some(e.target().value()))>
                    {move || ecus.get().into_iter().map(|e| view! {
                        <option value=e.clone()>{e.clone()}</option>
                    }).collect_view()}
                </select>
            </Show>
            <button class="primary" disabled=move || store.busy.with(Option::is_some) on:click=search
                title="Try inputs until the ECU is not as its reference">
                {move || store.busy.get().unwrap_or("Find a difference")}
            </button>
            <Within seconds=seconds/>
            <label class="button" title="A file of python -m hilspy.fuzz --output">
                "Open report…"
                <input class="differences-report" type="file" accept=".json" on:change=move |e| {
                    read_file(store, &e, |store, name, text| store.open_report(&name, &text));
                }/>
            </label>
            {move || save().map(|url| view! {
                <a class="button" href=url download="found.json"
                    title="For python -m hilspy.fuzz --replay, as a regression test">"Save report"</a>
            })}
            <span class="hint">{summary}</span>
        </div>
        <Show when=move || store.report.with(Option::is_some) fallback=|| view! {
            <p class="hint">
                "Looks for inputs with which an ECU does not do what its reference does, "
                "or shows those that python -m hilspy.fuzz has found."
            </p>
        }>
            <div class="differences">
                <ul>{list}{untaken}</ul>
                <div>
                    <Show when=move || store.difference.with(Option::is_some)>
                        <p class="legend">
                            <span class="own">"the ECU"</span>
                            <span class="reference">"its reference"</span>
                        </p>
                        <Timeline/>
                    </Show>
                </div>
            </div>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_where_two_lines_are_apart() {
        let a = [(0.0, 1.0), (2.0, 5.0)];
        let b = [(0.0, 1.0), (1.0, 3.0), (3.0, 5.0)];
        assert_eq!(apart(&a, &b, 4.0), [(1.0, 3.0)]);
        assert_eq!(apart(&a, &a, 4.0), []);
        // One that is not sent (yet).
        assert_eq!(apart(&a, &[], 4.0), [(0.0, 4.0)]);
    }
}
