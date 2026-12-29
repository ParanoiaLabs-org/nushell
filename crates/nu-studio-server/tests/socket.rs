//! The conformance suite and media range requests over a real socket.

use nu_studio_kernel::{Client, KernelOptions, Session, conformance};
use nu_studio_protocol::{Display, Request, Response};
use nu_studio_server::{AppState, ClientMessage, ServerConfig, ServerMessage, router};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};

const TOKEN: &str = "test-token";

fn start() -> SocketAddr {
    let session = Arc::new(Session::spawn(KernelOptions::default()).expect("kernel starts"));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("runtime");
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            let addr = listener.local_addr().expect("addr");
            let config = ServerConfig {
                addr,
                token: TOKEN.into(),
                notebook: None,
                ui_dir: None,
            };
            let state = AppState::new(session, &config, addr);
            tx.send(addr).expect("send addr");
            axum::serve(listener, router(state)).await.expect("serve");
        });
    });
    rx.recv().expect("server address")
}

struct SocketClient {
    ws: Mutex<tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>>,
    next: Mutex<u64>,
}

impl SocketClient {
    fn connect(addr: SocketAddr, token: &str) -> Result<Self, tungstenite::Error> {
        let (ws, _) = tungstenite::connect(format!("ws://{addr}/ws?token={token}"))?;
        Ok(SocketClient {
            ws: Mutex::new(ws),
            next: Mutex::new(0),
        })
    }
}

impl Client for SocketClient {
    fn call(&self, request: Request) -> Response {
        let id = {
            let mut n = self.next.lock().expect("lock");
            *n += 1;
            *n
        };
        let mut ws = self.ws.lock().expect("lock");
        let msg = serde_json::to_string(&ClientMessage { id, request }).expect("json");
        ws.send(tungstenite::Message::text(msg)).expect("send");
        loop {
            let text = match ws.read().expect("read") {
                tungstenite::Message::Text(t) => t.to_string(),
                _ => continue,
            };
            match serde_json::from_str::<ServerMessage>(&text).expect("server json") {
                ServerMessage::Reply { id: got, response } if got == id => return response,
                _ => continue,
            }
        }
    }
}

#[test]
fn conformance_passes_over_the_websocket() {
    let addr = start();
    let client = SocketClient::connect(addr, TOKEN).expect("connects");
    let report = conformance::run(&client);
    eprintln!("{}", report.summary());
    assert!(report.all_passed(), "{}", report.summary());
}

#[test]
fn the_socket_refuses_a_wrong_token() {
    let addr = start();
    assert!(SocketClient::connect(addr, "nope").is_err());
}

fn http_get(addr: SocketAddr, path: &str, host: &str, extra: &str) -> (u16, String, Vec<u8>) {
    let mut s = TcpStream::connect(addr).expect("connect");
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n{extra}\r\n"
    )
    .expect("write");
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).expect("read");
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("headers end");
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .expect("status");
    (status, head, raw[split + 4..].to_vec())
}

#[test]
fn media_is_served_by_range_and_guarded() {
    let addr = start();
    let client = SocketClient::connect(addr, TOKEN).expect("connects");
    let handle = match client.call(Request::RunCell {
        cell: "png".into(),
        source: "0x[89504E470D0A1A0A0000000D49484452]".into(),
    }) {
        Response::CellDone(r) => match r.display {
            Display::Media { handle, .. } => handle,
            other => panic!("expected media, got {other:?}"),
        },
        other => panic!("{other:?}"),
    };
    let host = addr.to_string();
    let path = format!("/blob/{}?token={TOKEN}", handle.0);

    let (status, head, body) = http_get(addr, &path, &host, "Range: bytes=1-3\r\n");
    assert_eq!(status, 206, "{head}");
    assert_eq!(body, b"PNG");
    assert!(
        head.to_ascii_lowercase()
            .contains("content-range: bytes 1-3/16"),
        "{head}"
    );
    assert!(
        head.to_ascii_lowercase()
            .contains("content-type: image/png"),
        "{head}"
    );

    let (status, _, body) = http_get(addr, &path, &host, "");
    assert_eq!((status, body.len()), (200, 16));

    let (status, _, _) = http_get(addr, &format!("/blob/{}", handle.0), &host, "");
    assert_eq!(status, 401, "no token");
    let (status, _, _) = http_get(addr, &path, "evil.example:80", "");
    assert_eq!(status, 421, "rebinding Host refused");
    let (status, _, _) = http_get(addr, &path, &host, "Range: bytes=99-\r\n");
    assert_eq!(status, 416);
}
