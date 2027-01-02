//! Requests to the server (`hilspy.studio`), or to what is in its place in a
//! page without one (`web/backend.js`): the same, answered in the browser.

use gloo_net::http::{Request, Response};
use serde::de::DeserializeOwned;
use serde_json::Value;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

#[wasm_bindgen]
extern "C" {
    pub type Backend;
    #[wasm_bindgen(thread_local_v2, js_name = hilspyBackend)]
    static BACKEND: Option<Backend>;

    #[wasm_bindgen(method, catch)]
    async fn request(this: &Backend, path: &str, body: Option<String>) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method, js_name = listen)]
    fn on_message(this: &Backend, receive: &Closure<dyn Fn(String)>);
    /// Call `show` with how much of the compiler is here, from 0 to 1.
    #[wasm_bindgen(method, js_name = onLoading)]
    fn on_loading(this: &Backend, show: &Closure<dyn Fn(f64)>);
    /// These take the place of the project, if the user agrees.
    #[wasm_bindgen(method, catch)]
    pub async fn open(this: &Backend, files: &web_sys::FileList) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method, catch)]
    pub async fn example(this: &Backend) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method, catch)]
    pub async fn empty(this: &Backend) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(method, catch)]
    async fn archive(this: &Backend) -> Result<JsValue, JsValue>;
}

/// What is in the place of a server, if there is none.
pub fn backend() -> Option<Backend> {
    BACKEND.with(|b| {
        let b: &JsValue = b.as_ref()?;
        Some(b.clone().unchecked_into())
    })
}

/// The text of a JavaScript error.
pub fn text_of(e: &JsValue) -> String {
    match e.dyn_ref::<js_sys::Error>() {
        Some(e) => e.message().into(),
        None => format!("{e:?}"),
    }
}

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

async fn fetch(path: &str) -> Result<Response, String> {
    if let Some(b) = backend() {
        return here(b, path, None).await;
    }
    checked(Request::get(path).send().await).await
}

/// Have the page's own backend answer.
async fn here(b: Backend, path: &str, body: Option<String>) -> Result<Response, String> {
    let response = b.request(path, body).await.map_err(|e| text_of(&e))?;
    let response: web_sys::Response = response.unchecked_into();
    checked(Ok(response.into())).await
}

pub async fn get<T: DeserializeOwned>(path: &str) -> Result<T, String> {
    let response = fetch(path).await?;
    response.json().await.map_err(|e| e.to_string())
}

async fn send(path: &str, body: &Value) -> Result<Response, String> {
    if let Some(b) = backend() {
        return here(b, path, Some(body.to_string())).await;
    }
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

/// Send `body` and save the answer as the file `name`; returns its size.
pub async fn download(path: &str, body: &Value, name: &str) -> Result<usize, String> {
    save(send(path, body).await?, name).await
}

/// Save everything kept of the last run, as JSON lines.
pub async fn download_log(name: &str) -> Result<usize, String> {
    save(fetch("/api/log").await?, name).await
}

/// Save the project of the page's own backend.
pub async fn download_project(b: Backend, name: &str) -> Result<(), String> {
    let bytes = b.archive().await.map_err(|e| text_of(&e))?;
    save_bytes(&bytes.unchecked_into(), name)
}

async fn save(response: Response, name: &str) -> Result<usize, String> {
    let bytes = response.binary().await.map_err(|e| e.to_string())?;
    save_bytes(&js_sys::Uint8Array::from(bytes.as_slice()), name)?;
    Ok(bytes.len())
}

fn save_bytes(bytes: &js_sys::Uint8Array, name: &str) -> Result<(), String> {
    let parts = js_sys::Array::of1(bytes);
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
    if let Some(b) = backend() {
        connected(true);
        let receive = Closure::<dyn Fn(String)>::new(receive);
        b.on_message(&receive);
        return receive.forget();
    }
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

/// Call `show` with how much of what the page's own backend needs is here.
pub fn watch_loading(show: impl Fn(f64) + 'static) {
    if let Some(b) = backend() {
        let show = Closure::<dyn Fn(f64)>::new(show);
        b.on_loading(&show);
        show.forget();
    }
}
