# nu-studio: where it stands (paused Dec 29, 2026)

Everything below is merged on `main`, builds, and passes its tests. The plan
is a Dioxus UI, then Nix and Rust cells and an AI assistant later.

## Done

**Milestone 1, engine core**
- `nu-studio-protocol`: request/response/event types, handles, bounded
  previews, the `# %%` notebook format. No Nushell dependencies, so it
  builds for wasm.
- `nu-studio-kernel`: runs cells, keeps results behind handles, pages rows,
  `follow` returns reproducing code, detects media types, keeps file media on
  disk, captures `print`, and keeps partial rows when a cell is cancelled.
  The conformance suite has 19 checks. The 1M-row benchmark is
  `cargo run --release -p nu-studio-kernel --example bench_1m`.
- `nu-studio run` (headless runner) and `nu-studio mcp` (7 MCP tools).
- Flake: `packages.nu-studio` and `checks.nu-studio`.

**Milestone 2, started**
- `nu-studio-server` (done): WebSocket `/ws` for protocol messages and
  events, `/blob/{handle}` with HTTP ranges, and `/api/notebook` to read
  and save the file. Requests are guarded by a launch token (in the URL,
  then an HttpOnly cookie), a Host check and a same-origin check, with a
  CSP, bound to loopback.
- The conformance suite passes over the socket (`tests/socket.rs`).
- `nu-studio serve [notebook.nu] [--port] [--bind] [--ui DIR]` prints the
  URL to open. Without UI files, `/` shows a notice.

## Not started

1. **Dioxus UI (`crates/nu-studio-ui`).** Plan: give it its own Cargo
   workspace and lockfile, listed in the root `exclude`, so Dioxus never
   enters the root `Cargo.lock` and the daily upstream sync doesn't
   conflict on it. Use Dioxus 0.7 (nixpkgs `dioxus-cli` is 0.7.12; 0.8 is
   still alpha) and the wasm32 target. It depends on `nu-studio-protocol`
   by path. `serve --ui` (or `$NU_STUDIO_UI`) points at the built folder
   (`index.html` + `assets/`).
   - The client sends `{"id", "request"}` on `/ws`, matches
     `{"id", "response"}`, and gets `{"event"}` pushes. Media elements use
     `/blob/{handle}` URLs directly (the cookie authenticates them).
   - Views to build: cells with Shift+Enter to run, a virtual-scrolling
     table that fetches `Rows` pages, a click on a value that calls `Follow`
     and inserts `code` as a new cell, a record view, text (plain, markdown,
     HTML in a sandboxed iframe, SVG), media, and errors with their labels.
2. **Completions:** a protocol `Complete` request, backed by nu-lsp or
   nu-cli's completer.
3. **Desktop window:** a wry window on the same local server.
4. **Nix:** a UI build (crane or dx) installed to `share/nu-studio/ui`, and
   a headless-browser test in `checks`.
5. **Later milestones:** media polish (hayro PDF), Nix cells on ironix,
   Rust cells, the assistant, and `tui` widgets.

## Known rough edges

- Stderr from external commands goes to the process, not the cell.
- `nu-studio run | head` panics on the broken pipe.
- A 1M-row, 3-column table holds about 490 MiB.
- Dropping a cell's own handle breaks its `$outN`.
- `$outN` of file media loads the file (512 MiB cap).

## Resume

```console
$ cargo test -p nu-studio-protocol -p nu-studio-kernel -p nu-studio-server -p nu-studio
$ cargo run -p nu-studio -- serve crates/nu-studio/examples/tour.nu
```
