//! `nu-studio run`: run a notebook file top to bottom without a UI.
//!
//! Exits non-zero when any cell fails, so a notebook can be a check in CI or
//! in `nix flake check`.

use crate::render::display_text;
use nu_studio_kernel::{Client, KernelOptions, Session};
use nu_studio_protocol::{
    Display, Request, Response,
    notebook::{CellKind, Notebook},
};
use std::path::Path;

pub struct RunOptions {
    pub json: bool,
    pub check_only: bool,
}

pub fn run_notebook(path: &Path, opts: &RunOptions) -> Result<bool, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let notebook = Notebook::parse(&text);
    let cwd = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf);
    let session = Session::spawn(KernelOptions {
        cwd,
        non_interactive: true,
        ..KernelOptions::default()
    })?;

    let mut all_ok = true;
    for (i, cell) in notebook.cells.iter().enumerate() {
        let id = format!("{}", i + 1);
        let title = cell.title.clone().unwrap_or_default();
        match &cell.kind {
            CellKind::Markdown => continue,
            CellKind::Nu => {}
            other => {
                let note = format!(
                    "{} cells aren't supported yet (Nix comes in milestone 4, Rust in 5); skipped",
                    other.word()
                );
                if opts.json {
                    println!("{}", serde_json::json!({"cell": id, "skipped": note}));
                } else {
                    println!("# %% [{id}] {} {title}\n{note}\n", other.word());
                }
                continue;
            }
        }
        let code = cell.code();
        if code.is_empty() {
            continue;
        }
        if opts.check_only {
            let resp = session.call(Request::Check {
                source: code.to_string(),
            });
            if let Response::Checked(r) = &resp {
                all_ok &= r.ok;
                if opts.json {
                    println!(
                        "{}",
                        serde_json::to_string(&resp).map_err(|e| e.to_string())?
                    );
                } else {
                    let status = if r.ok { "ok" } else { "FAILED" };
                    println!("# %% [{id}] {title}: {status}");
                    for d in &r.diagnostics {
                        println!("{}", d.rendered);
                    }
                }
            }
            continue;
        }
        let resp = session.call(Request::RunCell {
            cell: id.clone(),
            source: code.to_string(),
        });
        let Response::CellDone(result) = &resp else {
            return Err(format!("cell {id}: {resp:?}"));
        };
        if matches!(result.display, Display::Error { .. }) {
            all_ok = false;
        }
        if opts.json {
            println!(
                "{}",
                serde_json::to_string(&resp).map_err(|e| e.to_string())?
            );
            continue;
        }
        let var = result
            .var
            .as_deref()
            .map(|v| format!(" → ${v}"))
            .unwrap_or_default();
        println!("# %% [{id}] {title}{var}  ({:.0} ms)", result.duration_ms);
        for p in &result.prints {
            print!("{}", p.text);
        }
        let body = display_text(&session, &result.display);
        if !body.is_empty() {
            println!("{body}");
        }
        println!();
    }
    Ok(all_ok)
}
