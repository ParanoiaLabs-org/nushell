# nu-studio

A notebook for Nushell, built in Paranoia Labs' Nushell fork. Milestone 1 is
the engine core; the Dioxus UI comes next.

## Crates

- `nu-studio-protocol`: the messages between kernel and clients, plus the
  `# %%` notebook file format. No Nushell dependencies, so the UI can compile
  it to wasm.
- `nu-studio-kernel`: runs cells on one Nushell engine and keeps each result
  behind a handle. Clients page rows, read schemas, drill in with `follow`
  (which returns the Nushell code for the value), and read media bytes by
  range. Files opened as media stay on disk. `print` goes to the cell.
- `nu-studio`: the binary.

## Use

```console
$ nu-studio run crates/nu-studio/examples/tour.nu        # run a notebook
$ nu-studio run notebook.nu --check --json                # parse and type-check only
$ nu-studio mcp                                           # MCP tools on stdio for agents
$ nix build .#nu-studio                                   # package; checks run the suite
```

MCP tools: `run_cell`, `check`, `schema`, `rows`, `follow`, `list_cells`,
`cancel`.

## Notebook files

```text
# %% md Load the logs
# Markdown lines are comments.
# %%
open build.log | lines
# %% Count them
$out1 | length
```

Each result is bound to `$outN` for later cells. A file with only Nushell and
markdown cells is also a plain Nushell script. `nix` and `rust` cells parse
today and run in milestones 4 and 5.

## Tests

```console
$ cargo test -p nu-studio-protocol -p nu-studio-kernel -p nu-studio
$ cargo run --release -p nu-studio-kernel --example bench_1m
```

The conformance suite (`nu_studio_kernel::conformance`) drives a kernel
through the protocol only, so the WebSocket server will run the same checks.
