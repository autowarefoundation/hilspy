//! What a page without a server (GitHub Pages) cannot do: told when it is
//! opened, and again for what the project has of it.

use hilspy_chart::System;
use leptos::prelude::*;

use crate::api;
use crate::store::store;

const KEY: &str = "hilspy-studio.limits-read";

/// What of the system does not run in a browser, each in a line.
fn cannot_run(system: &System) -> Vec<String> {
    let references = system.compare.iter().map(|(n, c)| (n, &c.reference, true));
    let ecus = system.ecus.iter().map(|(n, e)| (n, e, false));
    let ecus = ecus
        .chain(references)
        .filter_map(|(name, e, is_reference)| {
            let what = if !e.command.is_empty() {
                "is embedded code (\"command\")".to_owned()
            } else if e.model.ends_with(".fmu") {
                format!("is an FMU ({}), not a chart", e.model)
            } else {
                return None;
            };
            let of = if is_reference {
                "The reference of "
            } else {
                ""
            };
            Some(format!("{of}{name} {what}"))
        });
    let buses = system.buses.iter().filter_map(|(name, b)| {
        // Any other is a device or a network of the computer.
        let here = ["mem://", "file://"].iter().any(|s| b.url.starts_with(s));
        (!here).then(|| format!("Bus {name} is {}, not mem://", b.url))
    });
    ecus.chain(buses).collect()
}

fn storage() -> Option<web_sys::Storage> {
    window().local_storage().ok().flatten()
}

#[component]
pub fn Limits() -> impl IntoView {
    let store = store();
    let here = api::backend().is_some();
    let read = storage().and_then(|s| s.get_item(KEY).ok().flatten());
    let open = RwSignal::new(here && read.is_none());
    let never = move |_| {
        if let Some(s) = storage() {
            // Without it they are shown the next time, too.
            let _ = s.set_item(KEY, "yes");
        }
        open.set(false);
    };
    let wrong = Memo::new(move |_| {
        if here {
            store.system.with(cannot_run)
        } else {
            Vec::new()
        }
    });
    view! {
        <Show when=move || open.get()>
            <section class="limits" aria-label="Limits of this page">
                <div>
                    <b>"⚠ This page runs in the browser alone. It cannot do everything:"</b>
                    <ul>
                        <li>"FMUs of other tools and embedded code (\"command\") do not run, only charts."</li>
                        <li>"It reaches no real CAN bus or other device: buses are mem://."</li>
                        <li>"FMUs for macOS have the C source only, no library. Those for Linux and Windows are complete."</li>
                        <li>"It fetches a C compiler when it opens: about 100 MB before compression."</li>
                    </ul>
                    "For all of it, run "<code>"python -m hilspy.studio"</code>" on your computer."
                </div>
                <button on:click=move |_| open.set(false)>"Close"</button>
                <button on:click=never>"Don't show again"</button>
            </section>
        </Show>
        <Show when=move || wrong.with(|w| !w.is_empty())>
            <section class="limits unsupported" role="alert">
                <div>
                    <b>"⚠ This project does not run on this page:"</b>
                    <ul>{move || wrong.get().into_iter().map(|w| view! { <li>{w}</li> }).collect_view()}</ul>
                    "Use "<code>"python -m hilspy.studio"</code>" on your computer. Charts can be edited and fuzzed here."
                </div>
            </section>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_code_and_real_buses_do_not_run() {
        let system = System::parse(
            r#"{
                "buses": {"a": {"url": "mem://a"}, "b": {"url": "can://can0"}},
                "ecus": {
                    "A": {"model": "a.chart.json"},
                    "B": {"model": "b.fmu"},
                    "C": {"command": ["./c"]}
                },
                "compare": {"A": {"reference": {"model": "old.fmu"}}}
            }"#,
        )
        .unwrap();
        assert_eq!(
            cannot_run(&system),
            [
                "B is an FMU (b.fmu), not a chart",
                "C is embedded code (\"command\")",
                "The reference of A is an FMU (old.fmu), not a chart",
                "Bus b is can://can0, not mem://",
            ]
        );
    }
}
