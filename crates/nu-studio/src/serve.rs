//! `nu-studio serve`: the notebook UI over HTTP.

use nu_studio_kernel::{KernelOptions, Session};
use nu_studio_server::{ServerConfig, new_token, serve};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

pub struct ServeOptions {
    notebook: Option<PathBuf>,
    addr: SocketAddr,
    ui: Option<PathBuf>,
}

pub fn parse(args: &[String]) -> Result<ServeOptions, String> {
    let mut notebook = None;
    let mut port: u16 = 8737;
    let mut ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut ui = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--port" => {
                port = it
                    .next()
                    .and_then(|p| p.parse().ok())
                    .ok_or("--port needs a number")?;
            }
            "--bind" => {
                ip = it
                    .next()
                    .and_then(|p| p.parse().ok())
                    .ok_or("--bind needs an IP address")?;
            }
            "--ui" => ui = Some(PathBuf::from(it.next().ok_or("--ui needs a folder")?)),
            flag if flag.starts_with("--") => return Err(format!("unknown flag {flag}")),
            path => notebook = Some(PathBuf::from(path)),
        }
    }
    Ok(ServeOptions {
        notebook,
        addr: SocketAddr::new(ip, port),
        ui: ui.or_else(default_ui_dir),
    })
}

/// `$NU_STUDIO_UI`, or `share/nu-studio/ui` next to the binary's `bin/`, as
/// the Nix package installs it.
fn default_ui_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("NU_STUDIO_UI") {
        return Some(PathBuf::from(dir));
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.parent()?.join("share/nu-studio/ui");
    dir.join("index.html").exists().then_some(dir)
}

pub fn run(opts: ServeOptions) -> Result<(), String> {
    let notebook = match opts.notebook {
        Some(p) if p.is_absolute() => Some(p),
        Some(p) => Some(std::env::current_dir().map_err(|e| e.to_string())?.join(p)),
        None => None,
    };
    if !opts.addr.ip().is_loopback() {
        eprintln!(
            "nu-studio: listening on {} — anyone who can reach it and has the token can run code as you",
            opts.addr.ip()
        );
    }
    let session = Session::spawn(KernelOptions {
        cwd: notebook
            .as_ref()
            .and_then(|p| p.parent())
            .map(PathBuf::from),
        non_interactive: true,
        ..KernelOptions::default()
    })?;
    let config = ServerConfig {
        addr: opts.addr,
        token: new_token()?,
        notebook,
        ui_dir: opts.ui,
    };
    let runtime = tokio::runtime::Runtime::new().map_err(|e| format!("tokio: {e}"))?;
    runtime.block_on(serve(Arc::new(session), config))
}
