//! A state chart as a drawing: edited, or watched as it runs.

use std::collections::HashSet;

use hilspy_chart::{Chart, State, Transition};
use leptos::prelude::*;
use leptos::svg;
use wasm_bindgen::JsCast;

use crate::geometry::{self, bend_to, bounds, hit, index, line, order, within, Rect, MIN_H, MIN_W};
use crate::store::{fix_initials, fresh, reparent, store, Selection, Store};

/// What shows of code in a box of this width.
fn clip(text: &str, width: f64) -> String {
    let one = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let room = (width / 6.3).max(4.0) as usize;
    if one.chars().count() <= room {
        return one;
    }
    one.chars().take(room - 1).chain(['…']).collect()
}

fn draw_state(
    chart: &Chart,
    i: usize,
    active: &HashSet<String>,
    selected: bool,
    wrong: bool,
    editable: bool,
) -> impl IntoView {
    let s = &chart.states[i];
    let r = Rect::of(s);
    let parent = |x: &State| x.parent.as_deref() == Some(s.id.as_str());
    let composite = chart.states.iter().any(parent);
    let on = active.contains(&s.id);
    let region = match s.parent.as_deref() {
        Some(p) => index(chart, p).is_some_and(|p| chart.states[p].parallel),
        None => chart.parallel,
    };
    let class = format!(
        "state{}{}{}{}{}",
        if composite { " composite" } else { "" },
        if on { " active" } else { "" },
        if selected { " selected" } else { "" },
        if wrong { " wrong" } else { "" },
        if region { " region" } else { "" },
    );
    let mut code = Vec::new();
    for (name, text) in [
        ("entry", &s.entry),
        ("during", &s.during),
        ("exit", &s.exit),
    ] {
        if !text.trim().is_empty() {
            code.push(clip(&format!("{name}: {text}"), r.w - 16.0));
        }
    }
    let (title_y, code_y) = if composite || !code.is_empty() {
        (r.y + 19.0, r.y + 36.0)
    } else {
        (r.y + r.h / 2.0 + 5.0, 0.0)
    };
    let lines = if composite {
        1
    } else {
        (((r.h - 30.0) / 14.0) as usize).max(1)
    };
    let (tx, ty) = (r.x + r.w / 2.0, title_y);
    view! {
        <g class=class data-state=s.id.clone()>
            <rect x=r.x y=r.y width=r.w height=r.h rx="10"/>
            <text class="title" x=tx y=ty>
                {format!("{}{}", if on { "● " } else { "" }, s.id)}
            </text>
            {code
                .into_iter()
                .take(lines)
                .enumerate()
                .map(|(n, l)| view! {
                    <text class="code" x=r.x + 9.0 y=code_y + 14.0 * n as f64>{l}</text>
                })
                .collect_view()}
            {editable.then(|| view! {
                <circle class="port" cx=r.x + r.w cy=r.y + r.h / 2.0 r="6">
                    <title>"Drag to a state to add a transition"</title>
                </circle>
            })}
            {(editable && selected).then(|| view! {
                <rect class="handle" x=r.x + r.w - 7.0 y=r.y + r.h - 7.0 width="10" height="10"/>
            })}
        </g>
    }
}

/// The dot and arrow of the state entered first.
fn draw_initial(chart: &Chart, id: &Option<String>) -> Option<impl IntoView> {
    let r = Rect::of(&chart.states[index(chart, id.as_deref()?)?]);
    let (x, y) = (r.x + 16.0, r.y);
    Some(view! {
        <g class="initial">
            <circle cx=x cy=y - 18.0 r="4"/>
            <path d=format!("M{x} {} L{x} {}", y - 18.0, y - 1.0) marker-end="url(#arrow)"/>
        </g>
    })
}

fn line_of(chart: &Chart, t: &Transition) -> Option<geometry::Line> {
    let (a, b) = (index(chart, &t.from)?, index(chart, &t.to)?);
    let nested = within(chart, a, b) || within(chart, b, a);
    Some(line(
        Rect::of(&chart.states[a]),
        Rect::of(&chart.states[b]),
        nested,
        t.bend,
    ))
}

fn draw_transition(
    chart: &Chart,
    i: usize,
    recent: bool,
    selected: bool,
    wrong: bool,
) -> Option<impl IntoView> {
    let t = &chart.transitions[i];
    let l = line_of(chart, t)?;
    let siblings: Vec<usize> = (0..chart.transitions.len())
        .filter(|&k| chart.transitions[k].from == t.from)
        .collect();
    let rank = siblings.iter().position(|&k| k == i).unwrap_or(0) + 1;
    let mut label = t.guard.trim().to_owned();
    if !t.action.trim().is_empty() {
        label = format!("{label} / {}", t.action.trim());
    }
    let class = format!(
        "transition{}{}{}",
        if recent { " recent" } else { "" },
        if selected { " selected" } else { "" },
        if wrong { " wrong" } else { "" },
    );
    let marker = if recent {
        "url(#arrow-recent)"
    } else if selected {
        "url(#arrow-selected)"
    } else {
        "url(#arrow)"
    };
    Some(view! {
        <g class=class data-transition=i.to_string()>
            <path class="hit" d=l.path.clone()/>
            <path class="line" d=l.path.clone() marker-end=marker/>
            {(siblings.len() > 1).then(|| view! {
                <g class="rank">
                    <circle cx=l.start.0 cy=l.start.1 r="7"/>
                    <text x=l.start.0 y=l.start.1 + 3.5>{rank}</text>
                </g>
            })}
            <text class="label" x=l.label.0 y=l.label.1 text-anchor=l.anchor>
                {if selected { label.clone() } else { clip(&label, l.room) }}
                <title>{label.clone()}</title>
            </text>
            {selected.then(|| view! {
                <circle class="handle" cx=l.middle.0 cy=l.middle.1 r="5"/>
            })}
        </g>
    })
}

/// The active states of an ECU, and the transitions it just took.
type Live = (HashSet<String>, Vec<usize>);

/// Changes only when they do, not with every value of the trace.
fn live(store: Store, ecu: String) -> Memo<Live> {
    Memo::new(move |_| {
        let now = store.now();
        // Long enough to notice, whatever the speed.
        let within = 0.4 * store.status.with(|s| s.speed.max(0.25));
        store
            .with_chart_of(&ecu, |c| {
                store.with_trace(|t| (t.active(&ecu, c, now), t.recent(&ecu, now, within)))
            })
            .unwrap_or_default()
    })
}

/// The states and transitions, for any drawing of a chart.
fn draw(
    store: Store,
    chart: &Chart,
    model: &str,
    live: &Live,
    selection: Selection,
    editable: bool,
) -> impl IntoView {
    let (active, recent) = live;
    let wrong: HashSet<(&'static str, usize)> = store.problems.with(|p| {
        p.get(model)
            .map(|p| p.iter().map(|p| (p.kind, p.index)).collect())
            .unwrap_or_default()
    });
    let states = order(chart)
        .into_iter()
        .map(|i| {
            draw_state(
                chart,
                i,
                active,
                selection == Selection::State(i),
                wrong.contains(&("state", i)),
                editable,
            )
        })
        .collect_view();
    let initials = std::iter::once(&chart.initial)
        .chain(chart.states.iter().map(|s| &s.initial))
        .map(|i| draw_initial(chart, i))
        .collect_view();
    let transitions = (0..chart.transitions.len())
        .map(|i| {
            draw_transition(
                chart,
                i,
                recent.contains(&i),
                selection == Selection::Transition(i),
                wrong.contains(&("transition", i)),
            )
        })
        .collect_view();
    view! { <g>{states}{initials}{transitions}</g> }
}

fn arrows() -> impl IntoView {
    ["arrow", "arrow-recent", "arrow-selected"]
        .map(|id| {
            view! {
                <marker id=id viewBox="0 0 10 10" refX="9" refY="5" markerWidth="9"
                    markerHeight="9" markerUnits="userSpaceOnUse" orient="auto-start-reverse">
                    <path d="M0 0 L10 5 L0 10 z"/>
                </marker>
            }
        })
        .collect_view()
}

/// A chart to look at, as large as its box allows.
#[component]
pub fn MiniChart(ecu: String) -> impl IntoView {
    let store = store();
    let live = live(store, ecu.clone());
    let chart = Memo::new(move |_| {
        let chart = store.with_chart_of(&ecu, Clone::clone)?;
        Some((chart, store.model_of(&ecu)?))
    });
    move || {
        chart.get().map(|(c, model)| {
            let b = bounds(&c);
            view! {
                <svg class="chart mini" viewBox=format!("{} {} {} {}", b.x, b.y, b.w, b.h)>
                    <defs>{arrows()}</defs>
                    {live.with(|l| draw(store, &c, &model, l, Selection::Nothing, false))}
                </svg>
            }
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
    Pan {
        x: f64,
        y: f64,
    },
    /// A state and all inside it; from where, and whether it has moved.
    Move {
        state: usize,
        x: f64,
        y: f64,
        moved: bool,
    },
    Resize {
        state: usize,
    },
    /// A new transition from a state to the pointer.
    Link {
        state: usize,
        x: f64,
        y: f64,
    },
    Bend {
        transition: usize,
    },
}

/// Coordinates of the drawing at the pane's corner, and its scale.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Camera {
    x: f64,
    y: f64,
    k: f64,
}

/// The index in `data-state` / `data-transition` of what was clicked.
fn clicked(e: &web_sys::PointerEvent, attribute: &str) -> Option<String> {
    let target: web_sys::Element = e.target()?.dyn_into().ok()?;
    target
        .closest(&format!("[{attribute}]"))
        .ok()??
        .get_attribute(attribute)
}

fn has_class(e: &web_sys::PointerEvent, class: &str) -> bool {
    e.target()
        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
        .is_some_and(|t| {
            t.get_attribute("class")
                .is_some_and(|c| c.split(' ').any(|c| c == class))
        })
}

fn add_state(store: Store, x: f64, y: f64) {
    let mut added = 0;
    store.edit("", |c| {
        let parent = hit(c, x, y, None);
        let id = fresh("State", |n| c.states.iter().any(|s| s.id == n));
        let grid = |v: f64| (v / 10.0).round() * 10.0;
        c.states.push(State {
            id,
            parent: parent.map(|p| c.states[p].id.clone()),
            x: grid(x - 70.0),
            y: grid(y - 25.0),
            w: 140.0,
            h: 60.0,
            ..State::default()
        });
        added = c.states.len() - 1;
        fix_initials(c);
        geometry::grow_parents(c, added);
    });
    store.selection.set(Selection::State(added));
}

pub fn remove_selected(store: Store) {
    let selection = store.selection.get_untracked();
    if selection == Selection::Nothing || !untrack(|| store.editable()) {
        return;
    }
    store.selection.set(Selection::Nothing);
    store.edit("", |c| match selection {
        Selection::State(i) if i < c.states.len() => crate::store::remove_state(c, i),
        Selection::Transition(i) if i < c.transitions.len() => {
            c.transitions.remove(i);
        }
        _ => {}
    });
}

/// The chart of the ECU shown, with its tools.
#[component]
pub fn Editor(ecu: String) -> impl IntoView {
    let store = store();
    let live = live(store, ecu);
    let svg: NodeRef<svg::Svg> = NodeRef::new();
    let camera = RwSignal::new(Camera {
        x: 0.0,
        y: 0.0,
        k: 1.0,
    });
    let drag = RwSignal::new(None::<Drag>);

    let size = move || {
        svg.get_untracked().map_or((800.0, 500.0), |s| {
            let r = s.get_bounding_client_rect();
            (r.width().max(1.0), r.height().max(1.0))
        })
    };
    let fit = move || {
        let Some(c) = untrack(|| store.chart()) else {
            return;
        };
        let (b, (w, h)) = (bounds(&c), size());
        let k = (w / b.w).min(h / b.h).clamp(0.2, 1.25);
        camera.set(Camera {
            x: b.x - (w / k - b.w) / 2.0,
            y: b.y - (h / k - b.h) / 2.0,
            k,
        });
    };
    // Once it is on the page and has a size.
    Effect::new(move |_| {
        if svg.get().is_some() {
            request_animation_frame(fit);
        }
    });
    let place = move |x: f64, y: f64| {
        let c = camera.get_untracked();
        let r = svg.get_untracked().map(|s| s.get_bounding_client_rect());
        let (left, top) = r.map_or((0.0, 0.0), |r| (r.left(), r.top()));
        (c.x + (x - left) / c.k, c.y + (y - top) / c.k)
    };
    let zoom = move |x: f64, y: f64, by: f64| {
        let (px, py) = place(x, y);
        camera.update(|c| {
            let k = (c.k * by).clamp(0.15, 4.0);
            c.x = px - (px - c.x) * c.k / k;
            c.y = py - (py - c.y) * c.k / k;
            c.k = k;
        });
    };
    let zoom_middle = move |by: f64| {
        if let Some(s) = svg.get_untracked() {
            let r = s.get_bounding_client_rect();
            zoom(r.left() + r.width() / 2.0, r.top() + r.height() / 2.0, by);
        }
    };

    let down = move |e: web_sys::PointerEvent| {
        if e.button() > 1 {
            return;
        }
        // Commits the field being edited.
        if let Some(f) = document()
            .active_element()
            .and_then(|f| f.dyn_into::<web_sys::HtmlElement>().ok())
        {
            let _ = f.blur();
        }
        let (x, y) = place(f64::from(e.client_x()), f64::from(e.client_y()));
        let editable = untrack(|| store.editable());
        let chart = untrack(|| store.chart());
        let state = clicked(&e, "data-state").and_then(|s| index(chart.as_ref()?, &s));
        let transition = clicked(&e, "data-transition").and_then(|t| t.parse::<usize>().ok());
        let started = if let Some(state) = state.filter(|_| e.button() == 0) {
            if editable && has_class(&e, "port") {
                Drag::Link { state, x, y }
            } else {
                let handle = has_class(&e, "handle");
                store.selection.set(Selection::State(state));
                match (editable, handle) {
                    (false, _) => Drag::Pan { x, y },
                    (true, true) => Drag::Resize { state },
                    (true, false) => Drag::Move {
                        state,
                        x,
                        y,
                        moved: false,
                    },
                }
            }
        } else if let Some(transition) = transition.filter(|_| e.button() == 0) {
            store.selection.set(Selection::Transition(transition));
            if editable {
                Drag::Bend { transition }
            } else {
                Drag::Pan { x, y }
            }
        } else {
            store.selection.set(Selection::Nothing);
            Drag::Pan { x, y }
        };
        if matches!(started, Drag::Resize { .. }) {
            store.remember("");
        }
        if let Some(s) = svg.get_untracked() {
            let _ = s.set_pointer_capture(e.pointer_id());
        }
        drag.set(Some(started));
    };

    let moved = move |e: web_sys::PointerEvent| {
        let Some(d) = drag.get_untracked() else {
            return;
        };
        let (px, py) = place(f64::from(e.client_x()), f64::from(e.client_y()));
        let grid = |v: f64| (v / 5.0).round() * 5.0;
        match d {
            Drag::Pan { x, y } => camera.update(|c| {
                c.x += x - px;
                c.y += y - py;
            }),
            Drag::Move { state, x, y, moved } => {
                let (dx, dy) = (grid(px - x), grid(py - y));
                if dx == 0.0 && dy == 0.0 {
                    return;
                }
                if !moved {
                    store.remember("");
                }
                store.change(|c| {
                    for i in 0..c.states.len() {
                        if within(c, i, state) {
                            c.states[i].x += dx;
                            c.states[i].y += dy;
                        }
                    }
                });
                drag.set(Some(Drag::Move {
                    state,
                    x: x + dx,
                    y: y + dy,
                    moved: true,
                }));
            }
            Drag::Resize { state } => store.change(|c| {
                let s = &mut c.states[state];
                s.w = grid(px - s.x).max(MIN_W);
                s.h = grid(py - s.y).max(MIN_H);
            }),
            Drag::Link { state, .. } => drag.set(Some(Drag::Link {
                state,
                x: px,
                y: py,
            })),
            Drag::Bend { transition } => {
                store.edit(&format!("bend {transition}"), |c| {
                    let t = &c.transitions[transition];
                    if let (Some(a), Some(b)) = (index(c, &t.from), index(c, &t.to)) {
                        let (a, b) = (Rect::of(&c.states[a]), Rect::of(&c.states[b]));
                        c.transitions[transition].bend = bend_to(a, b, (px, py));
                    }
                });
            }
        }
    };

    let up = move |e: web_sys::PointerEvent| {
        let Some(d) = drag.get_untracked() else {
            return;
        };
        drag.set(None);
        let (x, y) = place(f64::from(e.client_x()), f64::from(e.client_y()));
        match d {
            // Dropped into another state: it goes inside.
            Drag::Move {
                state, moved: true, ..
            } => store.change(|c| {
                let (cx, cy) = Rect::of(&c.states[state]).center();
                let parent = hit(c, cx, cy, Some(state)).map(|p| c.states[p].id.clone());
                reparent(c, state, parent);
                geometry::grow_parents(c, state);
            }),
            Drag::Resize { state } => store.change(|c| {
                // Not smaller than what is inside.
                let children: Vec<usize> = (0..c.states.len())
                    .filter(|&i| i != state && within(c, i, state))
                    .collect();
                for i in children {
                    geometry::grow_parents(c, i);
                }
                geometry::grow_parents(c, state);
            }),
            Drag::Link { state, .. } => {
                let mut added = None;
                if let Some(chart) = untrack(|| store.chart()) {
                    if let Some(to) = hit(&chart, x, y, None) {
                        store.edit("", |c| {
                            c.transitions.push(Transition {
                                from: c.states[state].id.clone(),
                                to: c.states[to].id.clone(),
                                ..Transition::default()
                            });
                            added = Some(c.transitions.len() - 1);
                        });
                    }
                }
                if let Some(i) = added {
                    store.selection.set(Selection::Transition(i));
                }
            }
            _ => {}
        }
    };

    let editable = move || store.editable();
    view! {
        <div class="canvas">
            <div class="tools">
                <Show when=editable fallback=|| view! {
                    <span class="hint">"This chart is part of an FMU and cannot be changed here"</span>
                }>
                    <button on:click=move |_| {
                        let ((w, h), c) = (size(), camera.get_untracked());
                        // Free space below what is there.
                        let chart = untrack(|| store.chart()).unwrap_or_default();
                        let b = bounds(&chart);
                        let y = (c.y + h / c.k / 2.0).max(b.y + b.h + 25.0);
                        let x = c.x + w / c.k / 2.0;
                        add_state(store, x, if chart.states.is_empty() { c.y + 80.0 } else { y });
                        fit();
                    }>"＋ State"</button>
                    <button
                        on:click=move |_| remove_selected(store)
                        disabled=move || store.selection.get() == Selection::Nothing
                    >"Delete"</button>
                </Show>
                <span class="space"></span>
                <button title="Zoom out" on:click=move |_| zoom_middle(0.8)>"−"</button>
                <button title="Zoom in" on:click=move |_| zoom_middle(1.25)>"＋"</button>
                <button on:click=move |_| fit()>"Fit"</button>
            </div>
            <svg
                node_ref=svg
                class="chart"
                on:pointerdown=down
                on:pointermove=moved
                on:pointerup=up
                on:pointercancel=move |_| drag.set(None)
                on:dblclick=move |e: web_sys::MouseEvent| {
                    let (x, y) = place(f64::from(e.client_x()), f64::from(e.client_y()));
                    if untrack(editable) {
                        add_state(store, x, y);
                    }
                }
                on:wheel=move |e: web_sys::WheelEvent| {
                    e.prevent_default();
                    let by = (-e.delta_y() * 0.0015).exp();
                    zoom(f64::from(e.client_x()), f64::from(e.client_y()), by);
                }
            >
                <defs>{arrows()}</defs>
                <g transform=move || {
                    let c = camera.get();
                    format!("scale({}) translate({} {})", c.k, -c.x, -c.y)
                }>
                    {move || {
                        let model = store.model().unwrap_or_default();
                        store.chart().map(|c| {
                            live.with(|l| {
                                draw(store, &c, &model, l, store.selection.get(), store.editable())
                            })
                        })
                    }}
                    {move || match drag.get() {
                        Some(Drag::Link { state, x, y }) => {
                            let r = Rect::of(store.chart()?.states.get(state)?);
                            let d = format!("M{} {} L{x} {y}", r.x + r.w, r.y + r.h / 2.0);
                            Some(view! {
                                <path class="link" d=d marker-end="url(#arrow-selected)"/>
                            })
                        }
                        _ => None,
                    }}
                </g>
            </svg>
            <Show when=editable>
                <p class="hint">
                    "Double-click: new state · drag the dot on a state's right: transition · \
                     drop a state into another: nest it · Del: delete"
                </p>
            </Show>
        </div>
    }
}
