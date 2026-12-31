//! The right pane: the properties of what is selected, and the signals.

use hilspy_chart::{Bus, Causality, Chart, Ecu, Type, Variable, RX_AGE, TX_ENABLE};
use leptos::prelude::*;
use serde_json::{json, Value};
use wasm_bindgen_futures::spawn_local;

use crate::api;
use crate::canvas::remove_selected;
use crate::store::{
    ecu_of, fix_initials, fresh, own_name, rename_state, store, variable_of, Selection, Store,
};
use crate::trace::show;

/// The first problem of a field of the chart shown.
fn problem(store: Store, kind: &'static str, index: usize, field: &str) -> Option<String> {
    let model = store.model()?;
    store.problems.with(|p| {
        p.get(&model)?
            .iter()
            .find(|p| (p.kind, p.index, p.field) == (kind, index, field))
            .map(|p| p.message.clone())
    })
}

/// A labelled text field; every keystroke is an edit.
#[component]
fn Text(
    label: &'static str,
    #[prop(into)] get: Signal<String>,
    set: Callback<String>,
    #[prop(optional, into)] error: Option<Signal<Option<String>>>,
    #[prop(optional)] rows: usize,
    #[prop(optional)] disabled: bool,
    #[prop(optional)] list: &'static str,
) -> impl IntoView {
    let wrong = move || error.is_some_and(|e| e.with(Option::is_some));
    let field = if rows > 0 {
        view! {
            <textarea
                rows=rows
                spellcheck="false"
                disabled=disabled
                prop:value=move || get.get()
                class:wrong=wrong
                on:input:target=move |e| set.run(e.target().value())
            ></textarea>
        }
        .into_any()
    } else {
        view! {
            <input
                type="text"
                spellcheck="false"
                disabled=disabled
                list=list
                prop:value=move || get.get()
                class:wrong=wrong
                on:input:target=move |e| set.run(e.target().value())
            />
        }
        .into_any()
    };
    view! {
        <label class="field">
            <span>{label}</span>
            {field}
            {move || error.and_then(|e| e.get()).map(|e| view! { <em class="error">{e}</em> })}
        </label>
    }
}

#[component]
fn Choice(
    label: &'static str,
    #[prop(into)] get: Signal<String>,
    #[prop(into)] options: Signal<Vec<String>>,
    set: Callback<String>,
    #[prop(optional, into)] error: Option<Signal<Option<String>>>,
) -> impl IntoView {
    view! {
        <label class="field">
            <span>{label}</span>
            <select on:change:target=move |e| set.run(e.target().value())>
                {move || {
                    let now = get.get();
                    let mut all = options.get();
                    if !all.contains(&now) {
                        all.insert(0, now.clone());
                    }
                    all.into_iter()
                        .map(|o| view! {
                            <option value=o.clone() selected=o == now>
                                {if o.is_empty() { "–".to_owned() } else { o.clone() }}
                            </option>
                        })
                        .collect_view()
                }}
            </select>
            {move || error.and_then(|e| e.get()).map(|e| view! { <em class="error">{e}</em> })}
        </label>
    }
}

/// A field of state `i`.
fn state_text(
    store: Store,
    i: usize,
    label: &'static str,
    rows: usize,
    get: fn(&hilspy_chart::State) -> &String,
    set: fn(&mut hilspy_chart::State) -> &mut String,
) -> impl IntoView {
    view! {
        <Text
            label=label
            rows=rows
            disabled=!untrack(|| store.editable())
            get=Signal::derive(move || {
                store.chart().and_then(|c| c.states.get(i).map(|s| get(s).clone())).unwrap_or_default()
            })
            set=Callback::new(move |v: String| {
                store.edit(&format!("state {i} {label}"), |c| *set(&mut c.states[i]) = v);
            })
            error=Signal::derive(move || problem(store, "state", i, label))
        />
    }
}

fn state_names(store: Store) -> Vec<String> {
    store
        .chart()
        .map(|c| c.states.into_iter().map(|s| s.id).collect())
        .unwrap_or_default()
}

#[component]
fn StateFields(i: usize) -> impl IntoView {
    let store = store();
    let state = move || store.chart().and_then(|c| c.states.get(i).cloned());
    let children = move || {
        let id = state().map(|s| s.id);
        store
            .chart()
            .map(|c| {
                c.states
                    .into_iter()
                    .filter(|s| s.parent == id)
                    .map(|s| s.id)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let has_children = Memo::new(move |_| !children().is_empty());
    view! {
        <h3>"State"</h3>
        <Text
            label="name"
            disabled=!untrack(|| store.editable())
            get=Signal::derive(move || state().map(|s| s.id).unwrap_or_default())
            set=Callback::new(move |v: String| {
                store.edit(&format!("state {i} name"), |c| rename_state(c, i, v.trim()));
            })
            error=Signal::derive(move || {
                problem(store, "state", i, "id").or_else(|| problem(store, "state", i, "parent"))
            })
        />
        {state_text(store, i, "entry", 3, |s| &s.entry, |s| &mut s.entry)}
        {state_text(store, i, "during", 4, |s| &s.during, |s| &mut s.during)}
        {state_text(store, i, "exit", 2, |s| &s.exit, |s| &mut s.exit)}
        <Show when=move || has_children.get()>
            <label class="check">
                <input
                    type="checkbox"
                    prop:checked=move || state().is_some_and(|s| s.parallel)
                    on:change:target=move |e| {
                        let on = e.target().checked();
                        store.edit("", |c| {
                            c.states[i].parallel = on;
                            fix_initials(c);
                        });
                    }
                />
                "its inner states are all active at once (parallel)"
            </label>
            <Show when=move || !state().is_some_and(|s| s.parallel)>
                <Choice
                    label="entered first"
                    get=Signal::derive(move || state().and_then(|s| s.initial).unwrap_or_default())
                    options=Signal::derive(children)
                    set=Callback::new(move |v| {
                        store.edit("", |c| c.states[i].initial = Some(v));
                    })
                    error=Signal::derive(move || problem(store, "state", i, "initial"))
                />
            </Show>
        </Show>
        {state_text(store, i, "description", 2, |s| &s.description, |s| &mut s.description)}
        <CodeHelp/>
    }
}

#[component]
fn TransitionFields(i: usize) -> impl IntoView {
    let store = store();
    let get = move |f: fn(&hilspy_chart::Transition) -> &String| {
        Signal::derive(move || {
            store
                .chart()
                .and_then(|c| c.transitions.get(i).map(|t| f(t).clone()))
                .unwrap_or_default()
        })
    };
    let set = move |key: &'static str, f: fn(&mut hilspy_chart::Transition) -> &mut String| {
        Callback::new(move |v: String| {
            store.edit(&format!("transition {i} {key}"), |c| {
                *f(&mut c.transitions[i]) = v;
            });
        })
    };
    let error =
        move |field: &'static str| Signal::derive(move || problem(store, "transition", i, field));
    let disabled = !untrack(|| store.editable());
    // Moves among the transitions of the same state.
    let shift = move |by: isize| {
        let mut to = None;
        store.edit("", |c| {
            let from = c.transitions[i].from.clone();
            let mine: Vec<usize> = (0..c.transitions.len())
                .filter(|&k| c.transitions[k].from == from)
                .collect();
            let at = mine.iter().position(|&k| k == i).unwrap_or(0);
            if let Some(&other) = at.checked_add_signed(by).and_then(|k| mine.get(k)) {
                c.transitions.swap(i, other);
                to = Some(other);
            }
        });
        if let Some(t) = to {
            store.selection.set(Selection::Transition(t));
        }
    };
    view! {
        <h3>"Transition"</h3>
        <Choice label="from" get=get(|t| &t.from) options=Signal::derive(move || state_names(store))
            set=set("from", |t| &mut t.from) error=error("from")/>
        <Choice label="to" get=get(|t| &t.to) options=Signal::derive(move || state_names(store))
            set=set("to", |t| &mut t.to) error=error("to")/>
        <Text label="guard" rows=3 disabled=disabled get=get(|t| &t.guard)
            set=set("guard", |t| &mut t.guard) error=error("guard")/>
        <Text label="action" rows=2 disabled=disabled get=get(|t| &t.action)
            set=set("action", |t| &mut t.action) error=error("action")/>
        <Text label="description" rows=2 disabled=disabled get=get(|t| &t.description)
            set=set("description", |t| &mut t.description)/>
        <div class="row">
            <button disabled=disabled on:click=move |_| shift(-1)>"Try earlier"</button>
            <button disabled=disabled on:click=move |_| shift(1)>"Try later"</button>
        </div>
        <CodeHelp/>
    }
}

#[component]
fn CodeHelp() -> impl IntoView {
    view! {
        <details class="help">
            <summary>"Code"</summary>
            <p>
                "A guard is an expression in C, an action statements in C: "
                <code>"speed > 5.0 && !broken"</code>", "
                <code>"n += 1; if (n > 3) { … }"</code>", with "<code>"<math.h>"</code>
                " ("<code>"fmin fmax fabs"</code>", …)"
            </p>
            <p>
                <code>"Message.Signal"</code>" and the chart's variables are variables of C; an \
                 enumeration's values are constants: "
                <code>"State.Mode == State_Mode_Drive"</code>
            </p>
            <p>
                <code>"after(0.5)"</code>" half a second after the state was entered · "
                <code>"elapsed()"</code>" that time · "<code>"time()"</code>" since the start · "
                <code>"active(State)"</code>
            </p>
            <p>
                <code>"held(brake >= 10.0, 1.0)"</code>" it has been true for a second · "
                <code>"rising(button)"</code>" it has just become true"
            </p>
            <p>
                <code>"Message.rx_age"</code>" (an input) seconds since the message came · "
                <code>"Message.tx_enable"</code>" (a boolean output) whether it is sent"
            </p>
        </details>
    }
}

fn number_or_text(ty: Type, text: &str) -> Value {
    match ty {
        _ if text.trim().is_empty() => Value::Null,
        Type::Enumeration => Value::String(text.to_owned()),
        Type::Boolean => match text.trim() {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            t => Value::String(t.to_owned()),
        },
        Type::Int32 | Type::Float64 => match serde_json::from_str::<Value>(text.trim()) {
            Ok(n) if n.is_number() => n,
            _ => Value::String(text.to_owned()),
        },
    }
}

#[component]
fn VariableRow(i: usize) -> impl IntoView {
    let store = store();
    let variable = Memo::new(move |_| {
        store
            .with_chart(|c| c.variables.get(i).cloned())
            .flatten()
            .unwrap_or_default()
    });
    let get = move || variable.get();
    let edit = move |key: &str, change: Box<dyn FnOnce(&mut Variable)>| {
        store.edit(&format!("variable {i} {key}"), |c| {
            change(&mut c.variables[i]);
        });
    };
    let wrong = move || {
        ["name", "start", "items"]
            .iter()
            .find_map(|f| problem(store, "variable", i, f))
    };
    // What the start field shows while it is typed into.
    let start = move || match get().start {
        Value::Null => String::new(),
        Value::String(s) => s,
        v => v.to_string(),
    };
    let items = move || {
        get()
            .items
            .iter()
            .map(|i| format!("{}={}", i.value, i.name))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let disabled = !untrack(|| store.editable());
    view! {
        <div class="variable" class:wrong=move || wrong().is_some()>
            <input
                class="name" type="text" spellcheck="false" placeholder="name" disabled=disabled
                aria-label="Variable name"
                prop:value=move || get().name
                title=move || get().description
                on:input:target=move |e| {
                    let v = e.target().value().trim().to_owned();
                    edit("name", Box::new(move |x| x.name = v));
                }
            />
            <button
                class="quiet" title="Remove the variable" disabled=disabled
                on:click=move |_| store.edit("", |c| { c.variables.remove(i); })
            >"✕"</button>
            <select
                disabled=disabled
                aria-label="Kind"
                prop:value=move || get().causality.name()
                on:change:target=move |e| {
                    let chosen = e.target().value();
                    let v = Causality::ALL.into_iter().find(|c| c.name() == chosen)
                        .unwrap_or_default();
                    edit("", Box::new(move |x| x.causality = v));
                }
            >
                {Causality::ALL.map(|c| view! {
                    <option value=c.name() selected=move || get().causality == c>{c.name()}</option>
                }).collect_view()}
            </select>
            <select
                disabled=disabled
                aria-label="Type"
                on:change:target=move |e| {
                    let chosen = e.target().value();
                    let v = Type::ALL.into_iter().find(|t| t.name() == chosen).unwrap_or_default();
                    edit("", Box::new(move |x| { x.ty = v; x.start = Value::Null; }));
                }
            >
                {Type::ALL.map(|t| view! {
                    <option value=t.name() selected=move || get().ty == t>{t.name()}</option>
                }).collect_view()}
            </select>
            <input
                class="start" type="text" spellcheck="false" placeholder="start" disabled=disabled
                aria-label="Start value"
                prop:value=start
                on:input:target=move |e| {
                    let v = e.target().value();
                    edit("start", Box::new(move |x| x.start = number_or_text(x.ty, &v)));
                }
            />
            <input
                class="unit" type="text" spellcheck="false" placeholder="unit" disabled=disabled
                aria-label="Unit"
                prop:value=move || get().unit
                on:input:target=move |e| {
                    let v = e.target().value();
                    edit("unit", Box::new(move |x| x.unit = v));
                }
            />
            <Show when=move || get().ty == Type::Enumeration>
                <input
                    class="items" type="text" spellcheck="false" placeholder="0=Off, 1=On"
                    aria-label="Items"
                    disabled=disabled
                    prop:value=items
                    // When it is left: half a list is no list.
                    on:change:target=move |e| {
                        let v: Vec<_> = e.target().value().split(',').enumerate()
                            .filter_map(|(n, item)| {
                                let (value, name) = item.split_once('=')
                                    .map_or((n as i64, item), |(v, name)| {
                                        (v.trim().parse().unwrap_or(n as i64), name)
                                    });
                                let name = name.trim().to_owned();
                                (!name.is_empty()).then_some(hilspy_chart::Item { name, value })
                            })
                            .collect();
                        edit("", Box::new(move |x| x.items = v));
                    }
                />
            </Show>
            {move || wrong().map(|e| view! { <em class="error">{e}</em> })}
        </div>
    }
}

/// Add the signals of the messages the ECU sends or receives.
#[component]
fn FromNetwork() -> impl IntoView {
    let store = store();
    let messages = move || {
        let ecu = store.ecu.get().unwrap_or_default();
        let node = store
            .system
            .with(|s| s.ecus.get(own_name(&ecu)).and_then(|e| e.node.clone()));
        let has = store.chart().unwrap_or_default();
        let mut out = Vec::new();
        for n in store.networks_of(&ecu) {
            for m in n.messages {
                let sends = node.as_ref().is_some_and(|n| m.transmitters.contains(n));
                let causality = if sends {
                    Causality::Output
                } else {
                    Causality::Input
                };
                let mut new: Vec<Variable> = m
                    .signals
                    .iter()
                    .map(|s| variable_of(&m.name, s, causality))
                    .collect();
                new.push(if sends {
                    Variable {
                        name: format!("{}.{TX_ENABLE}", m.name),
                        causality,
                        ty: Type::Boolean,
                        start: json!(true),
                        description: "Whether the message is sent".into(),
                        ..Variable::default()
                    }
                } else {
                    Variable {
                        name: format!("{}.{RX_AGE}", m.name),
                        causality,
                        unit: "s".into(),
                        description: "Time since the message was last received".into(),
                        ..Variable::default()
                    }
                });
                new.retain(|v| !has.variables.iter().any(|x| x.name == v.name));
                if !new.is_empty() {
                    out.push((m.name.clone(), sends, m.cycle, new));
                }
            }
        }
        out
    };
    let add = move |new: Vec<Variable>| store.edit("", |c| c.variables.extend(new));
    view! {
        <details class="network">
            <summary>"Add bus signals"</summary>
            {move || {
                let all = messages();
                if all.is_empty() {
                    return view! {
                        <p class="hint">"No more signals: the ECU's buses have no DBC or FIBEX \
                            file, or every signal is there already."</p>
                    }.into_any();
                }
                all.into_iter().map(|(name, sends, cycle, new)| {
                    let whole = new.iter()
                        .filter(|v| {
                            let signal = v.name.rsplit('.').next();
                            signal != Some(RX_AGE) && signal != Some(TX_ENABLE)
                        })
                        .cloned().collect::<Vec<_>>();
                    view! {
                        <div class="message">
                            <b>{name}</b>
                            <small>
                                {if sends { "sent" } else { "received" }}
                                {cycle.map(|c| format!(", {} ms", c * 1e3))}
                            </small>
                            {(whole.len() > 1).then(|| view! {
                                <button on:click=move |_| add(whole.clone())>"＋ all"</button>
                            })}
                            {new.into_iter().map(|v| {
                                let short = v.name.rsplit('.').next().unwrap_or_default().to_owned();
                                view! {
                                    <button title=v.description.clone()
                                        on:click=move |_| add(vec![v.clone()])>"＋ "{short}</button>
                                }
                            }).collect_view()}
                        </div>
                    }
                }).collect_view().into_any()
            }}
        </details>
    }
}

/// What an ECU is: its model, step and place in the network.
#[component]
fn EcuFields(name: String) -> impl IntoView {
    let store = store();
    let name = StoredValue::new(name);
    let get = move |f: fn(&Ecu) -> String| {
        Signal::derive(move || {
            store
                .system
                .with(|s| ecu_of(s, &name.get_value()).map(f).unwrap_or_default())
        })
    };
    let edit = move |key: &str, change: &dyn Fn(&mut Ecu)| {
        store.edit_system(&format!("ecu {} {key}", name.get_value()), |s| {
            if let Some(e) = s.ecus.get_mut(&name.get_value()) {
                change(e);
            }
        });
    };
    let nodes = Signal::derive(move || {
        let mut all = vec![String::new()];
        for n in store.networks_of(&name.get_value()) {
            all.extend(n.nodes);
        }
        all.dedup();
        all
    });
    let buses = Signal::derive(move || {
        store
            .system
            .with(|s| s.buses.keys().cloned().collect::<Vec<_>>())
    });
    let build = move |_| {
        let Some(chart) = untrack(|| store.chart()) else {
            return;
        };
        spawn_local(async move {
            let file = format!("{}.fmu", chart.name);
            if let Err(e) = api::download("/api/build", &json!({"chart": chart}), &file).await {
                store.fail(e);
            }
        });
    };
    let remove = move |_| {
        store.edit_system("", |s| {
            s.ecus.remove(&name.get_value());
            s.compare.remove(&name.get_value());
        });
        store.select_ecu(None);
    };
    let is_reference = store
        .system
        .with_untracked(|s| !s.ecus.contains_key(&name.get_value()));
    view! {
        <h3>"ECU "{name.get_value()}</h3>
        {is_reference.then(|| view! {
            <p class="hint">"What the ECU is compared with: it runs beside it and sends nothing."</p>
        })}
        <p class="path">{get(|e| if e.command.is_empty() { e.model.clone() } else { e.command.join(" ") })}</p>
        {move || store.model().and_then(|m| store.unreadable.with(|u| u.get(&m).cloned()))
            .map(|e| view! { <em class="error">{e}</em> })}
        <Show when=move || !is_reference>
        <Choice label="network node" get=get(|e| e.node.clone().unwrap_or_default()) options=nodes
            set=Callback::new(move |v: String| {
                edit("", &|e| e.node = (!v.is_empty()).then(|| v.clone()));
            })/>
        <Show when=move || buses.with(|b| b.len() > 1)>
            <div class="field">
                <span>"buses"</span>
                {move || buses.get().into_iter().map(|b| {
                    let (this, other) = (b.clone(), b.clone());
                    view! {
                        <label class="check">
                            <input type="checkbox"
                                prop:checked=move || store.system.with(|s| {
                                    s.ecus.get(&name.get_value()).is_some_and(|e| e.buses.contains(&this))
                                })
                                on:change=move |_| edit("", &|e| {
                                    if !e.buses.contains(&other) {
                                        e.buses.push(other.clone());
                                    } else {
                                        e.buses.retain(|x| *x != other);
                                    }
                                })
                            />
                            {b}
                        </label>
                    }
                }).collect_view()}
            </div>
        </Show>
        </Show>
        <div class="row">
            <button on:click=build disabled=move || store.with_chart(|_| ()).is_none()>"Export FMU"</button>
            {(!is_reference).then(|| view! { <button on:click=remove>"Remove ECU"</button> })}
        </div>
    }
}

#[component]
fn ChartFields() -> impl IntoView {
    let store = store();
    let count = Memo::new(move |_| store.with_chart(|c| c.variables.len()).unwrap_or(0));
    let text = move |f: fn(&Chart) -> String| {
        Signal::derive(move || store.with_chart(f).unwrap_or_default())
    };
    let disabled = !untrack(|| store.editable());
    let top = Signal::derive(move || {
        store
            .with_chart(|c| {
                c.states
                    .iter()
                    .filter(|s| s.parent.is_none())
                    .map(|s| s.id.clone())
                    .collect()
            })
            .unwrap_or_default()
    });
    view! {
        <h3>"Chart"</h3>
        <Text label="model name" disabled=disabled get=text(|c| c.name.clone())
            set=Callback::new(move |v: String| store.edit("name", |c| c.name = v.trim().into()))
            error=Signal::derive(move || problem(store, "chart", 0, "name"))/>
        <Text label="step (s)" disabled=disabled
            get=text(|c| if c.step == 0.0 { String::new() } else { c.step.to_string() })
            // A number being typed ("0.") is not lost: the field keeps its text.
            set=Callback::new(move |v: String| {
                if let Ok(x) = v.trim().parse::<f64>() {
                    if untrack(|| store.with_chart(|c| c.step)) != Some(x) {
                        store.edit("step", |c| c.step = x);
                    }
                }
            })
            error=Signal::derive(move || problem(store, "chart", 0, "step"))/>
        <label class="check">
            <input type="checkbox" disabled=disabled
                prop:checked=move || store.with_chart(|c| c.parallel).unwrap_or(false)
                on:change:target=move |e| {
                    let on = e.target().checked();
                    store.edit("", |c| { c.parallel = on; fix_initials(c); });
                }/>
            "the outermost states are all active at once (parallel)"
        </label>
        <Show when=move || store.with_chart(|c| !c.parallel && !c.states.is_empty()).unwrap_or(true)>
            <Choice label="entered first" get=text(|c| c.initial.clone().unwrap_or_default())
                options=top
                set=Callback::new(move |v| store.edit("", |c| c.initial = Some(v)))
                error=Signal::derive(move || problem(store, "chart", 0, "initial"))/>
        </Show>
        <Text label="description" rows=2 disabled=disabled get=text(|c| c.description.clone())
            set=Callback::new(move |v| store.edit("description", |c| c.description = v))/>
        <h3>"Variables"</h3>
        <Show when=move || !disabled><FromNetwork/></Show>
        <For each=move || 0..count.get() key=|i| *i children=|i| view! { <VariableRow i=i/> }/>
        <Show when=move || !disabled>
            <button on:click=move |_| store.edit("", |c| {
                let name = fresh("x", |n| c.variables.iter().any(|v| v.name == n));
                c.variables.push(Variable { name, ..Variable::default() });
            })>"＋ Variable"</button>
        </Show>
    }
}

/// The buses, when no ECU is chosen.
#[component]
fn SystemFields() -> impl IntoView {
    let store = store();
    let names = Memo::new(move |_| {
        store
            .system
            .with(|s| s.buses.keys().cloned().collect::<Vec<_>>())
    });
    let bus_field = move |bus: String,
                          label: &'static str,
                          get: fn(&Bus) -> &String,
                          set: fn(&mut Bus) -> &mut String| {
        let (read, write) = (bus.clone(), bus);
        view! {
            <Text label=label
                get=Signal::derive(move || store.system.with(|s| {
                    s.buses.get(&read).map(|b| get(b).clone()).unwrap_or_default()
                }))
                set=Callback::new(move |v: String| {
                    store.edit_system(&format!("bus {write} {label}"), |s| {
                        if let Some(b) = s.buses.get_mut(&write) {
                            *set(b) = v.trim().to_owned();
                        }
                    });
                    if label.starts_with("codec") {
                        look_up(store, write.clone());
                    }
                })
            />
        }
    };
    view! {
        <h3>"Buses"</h3>
        {move || names.get().into_iter().map(|name| {
            let (gone, looked) = (name.clone(), name.clone());
            view! {
                <div class="bus">
                    <div class="row">
                        <b>{name.clone()}</b>
                        <button class="quiet" title="Remove the bus" on:click=move |_| {
                            store.edit_system("", |s| {
                                s.buses.remove(&gone);
                                for e in s.ecus.values_mut() {
                                    e.buses.retain(|b| *b != gone);
                                }
                            });
                        }>"✕"</button>
                    </div>
                    {bus_field(name.clone(), "URL (mem://name, can://vcan0, …)",
                        |b| &b.url, |b| &mut b.url)}
                    {bus_field(name.clone(), "codec (dbc:FILE, fibex:FILE, …)",
                        |b| &b.codec, |b| &mut b.codec)}
                    {move || store.networks.with(|n| n.get(&looked).cloned()).map(|n| match n {
                        crate::store::NetworkAnswer { error: Some(e), .. } =>
                            view! { <em class="error">{e}</em> }.into_any(),
                        crate::store::NetworkAnswer { network: Some(n), .. } => view! {
                            <small>{format!("{} nodes, {} messages", n.nodes.len(), n.messages.len())}</small>
                        }.into_any(),
                        _ => ().into_any(),
                    })}
                </div>
            }
        }).collect_view()}
        <button on:click=move |_| store.edit_system("", |s| {
            let name = fresh("can0", |n| s.buses.contains_key(n));
            s.buses.insert(name.clone(), Bus {
                url: format!("mem://{name}"),
                codec: "dbc:network.dbc".into(),
                ..Bus::default()
            });
        })>"＋ Bus"</button>
    }
}

/// Ask the server what a changed bus holds.
fn look_up(store: Store, name: String) {
    let Some(bus) = store.system.with_untracked(|s| s.buses.get(&name).cloned()) else {
        return;
    };
    spawn_local(async move {
        let answer = api::ask("/api/network", &json!({ "bus": bus })).await;
        // Typed on meanwhile: a later answer comes.
        let current = store
            .system
            .with_untracked(|s| s.buses.get(&name) == Some(&bus));
        if let (Ok(answer), true) = (answer, current) {
            store.networks.update(|n| {
                n.insert(name, answer);
            });
        }
    });
}

#[component]
pub fn Properties() -> impl IntoView {
    let store = store();
    let what = Memo::new(move |_| (store.ecu.get(), store.selection.get()));
    let has_chart = Memo::new(move |_| store.with_chart(|_| ()).is_some());
    move || {
        let (Some(ecu), selection) = what.get() else {
            return view! { <SystemFields/> }.into_any();
        };
        if !has_chart.get() {
            return view! {
                <EcuFields name=ecu/>
                <p class="hint">"Embedded code, or an FMU of another tool: its variables are under Signals."</p>
            }
            .into_any();
        }
        let delete = move || {
            view! { <button class="delete" on:click=move |_| remove_selected(store)>"Delete"</button> }
        };
        match selection {
            Selection::State(i) => view! { <StateFields i=i/>{delete()} }.into_any(),
            Selection::Transition(i) => view! { <TransitionFields i=i/>{delete()} }.into_any(),
            Selection::Nothing => view! { <EcuFields name=ecu/><ChartFields/> }.into_any(),
        }
    }
}

/// The value of a variable, with a control if it is set by hand.
#[component]
fn SignalRow(ecu: String, variable: crate::trace::Variable, from_bus: bool) -> impl IntoView {
    let store = store();
    let (e, n) = (ecu.clone(), variable.name.clone());
    let value = Memo::new(move |_| {
        let now = store.now();
        store
            .with_trace(|t| t.value(&e, &n, now).cloned())
            .unwrap_or_default()
    });
    let settable = variable.causality.is_settable() && !variable.fixed && !from_bus;
    let name = variable.name.clone();
    let shown = {
        let name = name.clone();
        move || value.with(|v| show(&name, v))
    };
    let send = Callback::new(move |v: Value| {
        let body = json!({"ecu": ecu, "values": {name.clone(): v}});
        spawn_local(store.command("/api/set", body));
    });
    let live = move || store.status.with(|s| s.running) && store.log_file.with(Option::is_none);
    let label = variable.name.clone();
    let control = if !settable {
        view! { <output>{shown}</output> }.into_any()
    } else if variable.kind == "Boolean" {
        view! {
            <input type="checkbox" aria-label=label
                disabled=move || !live()
                prop:checked=move || value.get() == json!(true)
                on:change:target=move |e| send.run(json!(e.target().checked()))/>
        }
        .into_any()
    } else if !variable.items.is_empty() {
        let items = variable.items.clone();
        view! {
            <select aria-label=label disabled=move || !live()
                on:change:target=move |e| send.run(json!(e.target().value()))>
                {items.into_iter().map(|i| {
                    let name = i.name.clone();
                    view! {
                        <option value=i.name.clone()
                            selected=move || value.get() == json!(name)>{i.name.clone()}</option>
                    }
                }).collect_view()}
            </select>
        }
        .into_any()
    } else {
        view! {
            <input type="number" step="any" aria-label=label
                disabled=move || !live()
                prop:value=shown
                on:change:target=move |e| {
                    if let Ok(x) = e.target().value().parse::<f64>() {
                        send.run(json!(x));
                    }
                }/>
        }
        .into_any()
    };
    view! {
        <div class="signal">
            <span title=variable.causality.name()>{variable.name.clone()}</span>
            {control}
            <small>{variable.unit.clone()}</small>
        </div>
    }
}

/// Every variable of the ECU shown (or the inputs of all) as it is now.
#[component]
pub fn Signals() -> impl IntoView {
    let store = store();
    let groups = Memo::new(move |_| {
        let only = store.ecu.get();
        store.with_trace(|t| {
            t.ecus
                .iter()
                .filter(|(name, _)| only.as_ref().is_none_or(|o| o == *name))
                .map(|(name, e)| (name.clone(), e.variables.clone()))
                .collect::<Vec<_>>()
        })
    });
    move || {
        let all = store.ecu.with(Option::is_none);
        let groups = groups.get();
        if groups.iter().all(|(_, v)| v.is_empty()) {
            return view! { <p class="hint">"Run the system to see and set its signals."</p> }
                .into_any();
        }
        groups
            .into_iter()
            .map(|(ecu, variables)| {
                let mapped = store.system.with_untracked(|s| {
                    s.ecus
                        .get(&ecu)
                        .map(|e| e.signals.clone())
                        .unwrap_or_default()
                });
                let kinds = [
                    (Causality::Input, "Set by hand", false),
                    (Causality::Parameter, "Parameters", false),
                    (Causality::Input, "From the bus", true),
                    (Causality::Output, "Outputs", false),
                    (Causality::Local, "Locals", false),
                ];
                let sections = kinds
                    .into_iter()
                    .filter(|(_, title, _)| !all || *title == "Set by hand")
                    .map(|(causality, title, bus)| {
                        let rows: Vec<_> = variables
                            .iter()
                            .filter(|v| v.causality == causality)
                            .filter(|v| {
                                causality != Causality::Input
                                    || (v.name.contains('.') || mapped.contains_key(&v.name)) == bus
                            })
                            .cloned()
                            .map(|v| view! { <SignalRow ecu=ecu.clone() variable=v from_bus=bus/> })
                            .collect();
                        (!rows.is_empty()).then(|| {
                            view! {
                                {(!all).then(|| view! { <h4>{title}</h4> })}
                                {rows}
                            }
                        })
                    })
                    .collect_view();
                view! { <h3>{ecu.clone()}</h3>{sections} }
            })
            .collect_view()
            .into_any()
    }
}
