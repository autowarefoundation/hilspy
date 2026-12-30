//! Requests to the server (`hilspy.studio`).

use gloo_net::http::{Request, Response};
use serde::de::DeserializeOwned;
use serde_json::Value;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

async fn checked(response: Result<Response, gloo_net::Error>) -> Result<Response, String> {
    let response = response.map_err(|_| "the server does not answer (is it running?)")?;
    if response.ok() {
        return Ok(response);
    }
    let answer: Value = response.json().await.unwrap_or_default();
    Err(match answer["error"].as_str() {
        Some(e) => e.to_owned(),
        None => format!("the server answered {}", response.status()),
    })
}

pub async fn get<T: DeserializeOwned>(path: &str) -> Result<T, String> {
    let response = checked(Request::get(path).send().await).await?;
    response.json().await.map_err(|e| e.to_string())
}

async fn send(path: &str, body: &Value) -> Result<Response, String> {
    let request = Request::post(path).json(body).map_err(|e| e.to_string())?;
    checked(request.send().await).await
}

pub async fn post(path: &str, body: &Value) -> Result<(), String> {
    send(path, body).await.map(|_| ())
}

pub async fn ask<T: DeserializeOwned>(path: &str, body: &Value) -> Result<T, String> {
    let response = send(path, body).await?;
    response.json().await.map_err(|e| e.to_string())
}

/// Send `body` and save the answer as the file `name`.
pub async fn download(path: &str, body: &Value, name: &str) -> Result<(), String> {
    let bytes = send(path, body)
        .await?
        .binary()
        .await
        .map_err(|e| e.to_string())?;
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(bytes.as_slice()));
    let failed = |_: JsValue| "the browser cannot save the file".to_owned();
    let blob = web_sys::Blob::new_with_u8_array_sequence(&parts).map_err(failed)?;
    let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(failed)?;
    let link: web_sys::HtmlAnchorElement = leptos::prelude::document()
        .create_element("a")
        .map_err(failed)?
        .unchecked_into();
    link.set_href(&url);
    link.set_download(name);
    link.click();
    web_sys::Url::revoke_object_url(&url).map_err(failed)
}

/// Call `receive` with every message of the event stream. The browser
/// connects again by itself when the server restarts.
pub fn listen(receive: impl Fn(String) + 'static, connected: impl Fn(bool) + Clone + 'static) {
    let Ok(source) = web_sys::EventSource::new("/api/events") else {
        return connected(false);
    };
    let on_message = Closure::<dyn Fn(_)>::new(move |e: web_sys::MessageEvent| {
        if let Some(text) = e.data().as_string() {
            receive(text);
        }
    });
    source.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    let up = connected.clone();
    let on_open = Closure::<dyn Fn()>::new(move || up(true));
    source.set_onopen(Some(on_open.as_ref().unchecked_ref()));
    let on_error = Closure::<dyn Fn()>::new(move || connected(false));
    source.set_onerror(Some(on_error.as_ref().unchecked_ref()));
    // They live as long as the page.
    on_message.forget();
    on_open.forget();
    on_error.forget();
}
