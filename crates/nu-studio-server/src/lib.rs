//! The notebook over HTTP: protocol messages on a WebSocket, media bytes by
//! HTTP range, the notebook file, and the UI's static files.
//!
//! Serve mode runs code by design, so the server is careful about who can
//! reach it:
//! - it binds to loopback unless told otherwise;
//! - every request needs the launch token, from the `?token=` in the URL the
//!   server prints or from the cookie set when that URL is opened;
//! - the `Host` header must name the bound address (no DNS rebinding);
//! - WebSocket upgrades must come from the server's own origin;
//! - pages carry a strict content security policy. HTML produced by cells is
//!   shown by the UI in a sandboxed iframe without same-origin rights.

use axum::{
    Router,
    body::Body,
    extract::{
        Path as UrlPath, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response as HttpResponse},
    routing::get,
};
use nu_studio_kernel::{Client, Session};
use nu_studio_protocol::{Event, HandleId, Request, Response};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{broadcast, mpsc};

pub const TOKEN_COOKIE: &str = "nu_studio_token";
/// Largest body a single range response carries.
const MAX_RANGE: u64 = 8 * 1024 * 1024;

/// What a client sends on the socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientMessage {
    pub id: u64,
    pub request: Request,
}

/// What the server sends: an answer to request `id`, or an event.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ServerMessage {
    Reply { id: u64, response: Response },
    Event { event: Event },
}

pub struct ServerConfig {
    pub addr: SocketAddr,
    pub token: String,
    /// The notebook file the UI opens and saves.
    pub notebook: Option<PathBuf>,
    /// Built UI (index.html, wasm, js). Without it `/` shows a short notice.
    pub ui_dir: Option<PathBuf>,
}

pub struct AppState {
    session: Arc<Session>,
    events: broadcast::Sender<Event>,
    token: String,
    /// `Host` header values that are allowed, like `127.0.0.1:8737`.
    hosts: Vec<String>,
    notebook: Option<PathBuf>,
    ui_dir: Option<PathBuf>,
}

/// A random token for one launch, 32 bytes as hex.
pub fn new_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("random token: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

impl AppState {
    pub fn new(session: Arc<Session>, config: &ServerConfig, bound: SocketAddr) -> Arc<Self> {
        let (tx, _) = broadcast::channel(4096);
        // The session's event channel hands each event to one receiver;
        // fan it out to every connected socket.
        let rx = session.events();
        let fan_out = tx.clone();
        std::thread::Builder::new()
            .name("nu-studio-events".into())
            .spawn(move || {
                while let Ok(event) = rx.recv() {
                    let _ = fan_out.send(event);
                }
            })
            .ok();
        let port = bound.port();
        let mut hosts = vec![format!("{}:{port}", bound.ip())];
        if bound.ip().is_loopback() {
            hosts.push(format!("localhost:{port}"));
            hosts.push(format!("127.0.0.1:{port}"));
            hosts.push(format!("[::1]:{port}"));
        }
        Arc::new(AppState {
            session,
            events: tx,
            token: config.token.clone(),
            hosts,
            notebook: config.notebook.clone(),
            ui_dir: config.ui_dir.clone(),
        })
    }

    fn host_ok(&self, headers: &HeaderMap) -> bool {
        headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .is_some_and(|h| self.hosts.iter().any(|ok| ok == h))
    }

    fn token_ok(&self, headers: &HeaderMap, query: &HashMap<String, String>) -> bool {
        if query
            .get("token")
            .is_some_and(|t| constant_eq(t, &self.token))
        {
            return true;
        }
        headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(';'))
            .filter_map(|kv| kv.trim().split_once('='))
            .any(|(k, v)| k == TOKEN_COOKIE && constant_eq(v, &self.token))
    }

    fn origin_ok(&self, headers: &HeaderMap) -> bool {
        match headers.get(header::ORIGIN).and_then(|o| o.to_str().ok()) {
            // Non-browser clients send no Origin; they still need the token.
            None => true,
            Some(origin) => {
                let host = origin
                    .strip_prefix("http://")
                    .or_else(|| origin.strip_prefix("https://"))
                    .unwrap_or("");
                self.hosts.iter().any(|ok| ok == host)
            }
        }
    }

    fn guard(
        &self,
        headers: &HeaderMap,
        query: &HashMap<String, String>,
    ) -> Result<(), HttpResponse> {
        if !self.host_ok(headers) {
            return Err((StatusCode::MISDIRECTED_REQUEST, "unexpected Host header").into_response());
        }
        if !self.token_ok(headers, query) {
            return Err((StatusCode::UNAUTHORIZED, "missing or wrong token").into_response());
        }
        Ok(())
    }
}

fn constant_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

const CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; \
style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; \
frame-src 'self' blob: data:; connect-src 'self'; object-src 'none'; base-uri 'none'";

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/ws", get(ws_upgrade))
        .route("/blob/{handle}", get(blob))
        .route("/api/notebook", get(read_notebook).put(write_notebook))
        .route("/assets/{*path}", get(asset))
        .with_state(state)
}

async fn index(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> HttpResponse {
    if let Err(resp) = state.guard(&headers, &query) {
        return resp;
    }
    // Opening the printed URL sets the cookie and drops the token from the
    // address bar, so it doesn't end up in history or screenshots.
    if query.contains_key("token") {
        let cookie = format!(
            "{TOKEN_COOKIE}={}; HttpOnly; SameSite=Strict; Path=/",
            state.token
        );
        let mut resp = (StatusCode::SEE_OTHER, [(header::LOCATION, "/")]).into_response();
        if let Ok(v) = HeaderValue::from_str(&cookie) {
            resp.headers_mut().insert(header::SET_COOKIE, v);
        }
        return resp;
    }
    let body = match &state.ui_dir {
        Some(dir) => match tokio::fs::read_to_string(dir.join("index.html")).await {
            Ok(html) => html,
            Err(e) => format!("<p>The UI files could not be read: {e}</p>"),
        },
        None => "<!doctype html><title>nu-studio</title><p>The notebook server is running. \
                 This build has no UI files; use the WebSocket at /ws.</p>"
            .to_string(),
    };
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CONTENT_SECURITY_POLICY, CSP),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        body,
    )
        .into_response()
}

fn content_type_for(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("wasm") => "application/wasm",
        Some("js") => "text/javascript",
        Some("css") => "text/css",
        Some("html") => "text/html; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("json") => "application/json",
        _ => "application/octet-stream",
    }
}

async fn asset(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    UrlPath(path): UrlPath<String>,
) -> HttpResponse {
    if let Err(resp) = state.guard(&headers, &query) {
        return resp;
    }
    let Some(dir) = &state.ui_dir else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // Only plain relative paths inside the UI folder.
    let rel = Path::new(&path);
    if rel
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let full = dir.join("assets").join(rel);
    match tokio::fs::read(&full).await {
        Ok(bytes) => (
            [
                (header::CONTENT_TYPE, content_type_for(&full)),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn ws_upgrade(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> HttpResponse {
    if let Err(resp) = state.guard(&headers, &query) {
        return resp;
    }
    if !state.origin_ok(&headers) {
        return (StatusCode::FORBIDDEN, "cross-origin socket refused").into_response();
    }
    ws.max_message_size(64 * 1024 * 1024)
        .on_upgrade(move |socket| handle_socket(state, socket))
}

async fn handle_socket(state: Arc<AppState>, socket: WebSocket) {
    use futures::{SinkExt, StreamExt};
    let (mut sink, mut stream) = socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ServerMessage>();
    let mut events = state.events.subscribe();

    let writer = tokio::spawn(async move {
        loop {
            let msg = tokio::select! {
                m = out_rx.recv() => match m { Some(m) => m, None => break },
                e = events.recv() => match e {
                    Ok(event) => ServerMessage::Event { event },
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            };
            let Ok(text) = serde_json::to_string(&msg) else {
                continue;
            };
            if sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(msg)) = stream.next().await {
        let text = match msg {
            Message::Text(t) => t.to_string(),
            Message::Close(_) => break,
            _ => continue,
        };
        let parsed: ClientMessage = match serde_json::from_str(&text) {
            Ok(m) => m,
            Err(e) => {
                let _ = out_tx.send(ServerMessage::Reply {
                    id: 0,
                    response: Response::error(
                        nu_studio_protocol::ErrorKind::Internal,
                        format!("bad message: {e}"),
                    ),
                });
                continue;
            }
        };
        // Each request runs on the blocking pool, so paging a table answers
        // while a cell is still running.
        let session = state.session.clone();
        let out = out_tx.clone();
        tokio::spawn(async move {
            let id = parsed.id;
            let response = tokio::task::spawn_blocking(move || session.call(parsed.request))
                .await
                .unwrap_or_else(|e| {
                    Response::error(
                        nu_studio_protocol::ErrorKind::Internal,
                        format!("request task failed: {e}"),
                    )
                });
            let _ = out.send(ServerMessage::Reply { id, response });
        });
    }
    drop(out_tx);
    writer.abort();
}

/// Parse `bytes=START-END`, `bytes=START-` or `bytes=-SUFFIX`.
fn parse_range(value: &str, total: u64) -> Option<(u64, u64)> {
    let spec = value.strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (start, end) = match (a.trim(), b.trim()) {
        ("", suffix) => {
            let n: u64 = suffix.parse().ok()?;
            (total.saturating_sub(n), total.checked_sub(1)?)
        }
        (s, "") => (s.parse().ok()?, total.checked_sub(1)?),
        (s, e) => (
            s.parse().ok()?,
            e.parse::<u64>().ok()?.min(total.checked_sub(1)?),
        ),
    };
    (start <= end && start < total).then_some((start, end))
}

async fn blob(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    UrlPath(handle): UrlPath<u64>,
) -> HttpResponse {
    if let Err(resp) = state.guard(&headers, &query) {
        return resp;
    }
    let handle = HandleId(handle);
    let store = state.session.store().clone();
    // Ask for zero bytes first to learn the size and type.
    let (total, mime) = match store.bytes_range(handle, 0, 0) {
        Ok((_, total, mime)) => (total, mime),
        Err(Response::Error(e)) => return (StatusCode::NOT_FOUND, e.message).into_response(),
        Err(_) => return StatusCode::NOT_FOUND.into_response(),
    };
    let range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(|v| parse_range(v, total));
    let (start, end, partial) = match range {
        Some(Some((s, e))) => (s, e.min(s + MAX_RANGE - 1), true),
        Some(None) => {
            return (
                StatusCode::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{total}"))],
            )
                .into_response();
        }
        None if total <= MAX_RANGE => (0, total.saturating_sub(1), false),
        // Too big to send whole: answer with the first range so media
        // elements switch to range requests.
        None => (0, MAX_RANGE - 1, true),
    };
    let len = if total == 0 { 0 } else { end - start + 1 };
    let bytes =
        match tokio::task::spawn_blocking(move || store.bytes_range(handle, start, len)).await {
            Ok(Ok((bytes, _, _))) => bytes,
            _ => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
    let mime = mime.unwrap_or_else(|| "application/octet-stream".into());
    let mut resp = HttpResponse::new(Body::from(bytes));
    *resp.status_mut() = if partial {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&mime) {
        h.insert(header::CONTENT_TYPE, v);
    }
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // A cell's HTML or SVG opened directly must not run in our origin.
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox"),
    );
    if partial && let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total}")) {
        h.insert(header::CONTENT_RANGE, v);
    }
    resp
}

#[derive(Serialize)]
struct NotebookFile {
    path: Option<String>,
    text: String,
}

async fn read_notebook(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> HttpResponse {
    if let Err(resp) = state.guard(&headers, &query) {
        return resp;
    }
    let (path, text) = match &state.notebook {
        Some(p) => match tokio::fs::read_to_string(p).await {
            Ok(t) => (Some(p.display().to_string()), t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                (Some(p.display().to_string()), String::new())
            }
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        },
        None => (None, String::new()),
    };
    axum::Json(NotebookFile { path, text }).into_response()
}

async fn write_notebook(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    body: String,
) -> HttpResponse {
    if let Err(resp) = state.guard(&headers, &query) {
        return resp;
    }
    let Some(path) = state.notebook.clone() else {
        return (StatusCode::CONFLICT, "this session has no notebook file").into_response();
    };
    // Write next to the file, then rename over it, so a crash never leaves
    // half a notebook.
    let tmp = path.with_extension("nu.saving");
    let result = async {
        tokio::fs::write(&tmp, body.as_bytes()).await?;
        tokio::fs::rename(&tmp, &path).await
    }
    .await;
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// Bind and serve until the process ends. Prints the URL to open.
pub async fn serve(session: Arc<Session>, config: ServerConfig) -> Result<(), String> {
    let listener = tokio::net::TcpListener::bind(config.addr)
        .await
        .map_err(|e| format!("binding {}: {e}", config.addr))?;
    let bound = listener.local_addr().map_err(|e| e.to_string())?;
    let state = AppState::new(session, &config, bound);
    let host = if bound.ip().is_loopback() {
        format!("127.0.0.1:{}", bound.port())
    } else {
        bound.to_string()
    };
    eprintln!("nu-studio: open http://{host}/?token={}", config.token);
    axum::serve(listener, router(state))
        .await
        .map_err(|e| format!("serving: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_parse_like_browsers_send_them() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_range("bytes=900-", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=0-5000", 1000), Some((0, 999)));
        assert_eq!(parse_range("bytes=1000-", 1000), None);
        assert_eq!(parse_range("bytes=5-1", 1000), None);
        assert_eq!(parse_range("bytes=0-1,5-6", 1000), None);
        assert_eq!(parse_range("items=0-1", 1000), None);
    }

    #[test]
    fn tokens_are_random_hex() {
        let a = new_token().expect("token");
        let b = new_token().expect("token");
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
        assert!(constant_eq(&a, &a.clone()));
        assert!(!constant_eq(&a, &b));
    }
}
