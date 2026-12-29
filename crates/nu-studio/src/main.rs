//! `nu-studio`: the Nushell notebook.
//!
//! Milestone 1 ships the parts without a UI:
//!
//! - `nu-studio run NOTEBOOK.nu [--json] [--check]` runs a notebook file
//!   top to bottom and exits non-zero if a cell fails.
//! - `nu-studio mcp` serves the kernel as MCP tools on stdio, for agents.
//! - `nu-studio serve [NOTEBOOK.nu]` serves the notebook UI to a browser.

mod mcp;
mod render;
mod run;
mod serve;

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "\
nu-studio: a Nushell notebook

Usage:
  nu-studio run <notebook.nu> [--json] [--check]
      Run every Nushell cell in order. --json prints one protocol response
      per cell; --check only parses and type-checks. Exits 1 if a cell fails.
  nu-studio mcp
      Serve the notebook kernel as MCP tools on stdin/stdout.
  nu-studio serve [notebook.nu] [--port N] [--bind ADDR] [--ui DIR]
      Serve the notebook to a browser on 127.0.0.1 (port 8737 by default)
      and print the URL to open, with its one-time token. --bind 0.0.0.0
      exposes it to the network: anyone with the token can run code.
  nu-studio help
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("run") => {
            let mut file = None;
            let mut opts = run::RunOptions {
                json: false,
                check_only: false,
            };
            for a in &args[1..] {
                match a.as_str() {
                    "--json" => opts.json = true,
                    "--check" => opts.check_only = true,
                    flag if flag.starts_with("--") => {
                        eprintln!("unknown flag {flag}\n\n{USAGE}");
                        return ExitCode::from(2);
                    }
                    path => file = Some(PathBuf::from(path)),
                }
            }
            let Some(file) = file else {
                eprintln!("run needs a notebook file\n\n{USAGE}");
                return ExitCode::from(2);
            };
            run::run_notebook(&file, &opts).map(|ok| if ok { 0 } else { 1 })
        }
        Some("mcp") => mcp::serve().map(|()| 0),
        Some("serve") => match serve::parse(&args[1..]) {
            Ok(opts) => serve::run(opts).map(|()| 0),
            Err(e) => {
                eprintln!("{e}\n\n{USAGE}");
                return ExitCode::from(2);
            }
        },
        Some("help" | "--help" | "-h") | None => {
            print!("{USAGE}");
            Ok(0)
        }
        Some(other) => {
            eprintln!("unknown command {other}\n\n{USAGE}");
            Ok(2)
        }
    };
    match result {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("nu-studio: {e}");
            ExitCode::from(1)
        }
    }
}
