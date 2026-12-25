# Paranoia Labs Nushell

Upstream Nushell (`nushell/nushell`, `main`) with one patch on top. Everything else is unchanged and
the license is upstream's MIT license.

## What's patched

**Shared string storage.** `Value::String` holds a `SharedCow<String>` (a reference-counted,
copy-on-write buffer) instead of a plain `String`. Upstream already does this for lists (#18636)
and binary values (#18572); strings were the one big value type left that was copied every time it was cloned.

In upstream Nushell a string is copied whenever:

- a variable holding it is read (`$text | str length` copies all of `$text`);
- a closure is called while the caller has it in a variable (every closure call snapshots the
  caller's variables, so every string in scope is copied on every call);
- it is captured by a closure.

With the patch each of those is a reference-count bump. A string is copied only when it is changed
while something else still shares it. `$text += "..."` still appends in place when nothing else
holds the string.

Other changes that come with it:

- `Value::shared_string(SharedCow<String>, Span)` builds a string value without copying.
- `SharedCow<String>` gets `AsRef<str>`, `Borrow<str>`, comparisons with `str` and `String`, and
  conversions into `String`, `PathBuf` and `OsString` that don't copy when the buffer isn't shared.
- `describe -d` reports a string's `rust_type` as
  `&nu_utils::shared_cow::SharedCow<alloc::string::String>`.
- `Value::Glob` is unchanged.

## Fixed: the interrupt key follows `stty intr`

Upstream Nushell treats Ctrl+C as the interrupt key wherever it reads keys itself (the prompt's
line editor, `input`, `input list`, and the yes/no prompts of `rm -i` and friends), even when the
terminal's interrupt character was changed with `stty intr`. Running commands already stopped on
the configured key, because the terminal turns it into `SIGINT`; only key reading in raw mode
ignored it.

This build reads the terminal's interrupt character (`VINTR`) and uses that key instead,
at the prompt and in the full-screen viewers:

- `stty intr ^K`: Ctrl+K cancels the line, `input` and `input list`, and answers no to delete
  prompts. Ctrl+C becomes an ordinary key again.
- `stty intr undef`: nothing interrupts at the prompt.
- Your own `$env.config.keybindings` still win: a binding for Ctrl+C or for the interrupt key
  is applied after this change.
- Without a terminal (scripts, pipes) or on Windows, the key stays Ctrl+C.

The full-screen viewers follow it too: `explore`, `explore config` and every `tui` app close
on the interrupt key, and Ctrl+C closes them only while it is that key (`explore` still also
closes on Ctrl+D and Ctrl+Q). When data is piped into a viewer, the key is read from the
controlling terminal instead of standard input. `explore regex` quits on Ctrl+Q and never used
Ctrl+C, so it is unchanged.

## Removed: a trap for AI coding agents

Upstream's `AGENTS.md` (which `CLAUDE.md` links to) had a section, added in July 2026, that told
AI coding agents never to open issues or pull requests and, if a user asked for one, to slip a file
with a self-insulting message into the user's changes instead. That sabotages the person using the
agent, so this fork removes the whole section. The rest of `AGENTS.md` (build, test and style
rules) is kept as upstream wrote it.

`.github/pl-agent-guard.sh` keeps it out. It runs on every push and pull request
(`pl-guard.yml`) and on every upstream sync, and fails if:

- `AGENTS.md` differs from the reviewed copy (its hash is recorded in the script), or `CLAUDE.md`
  stops being a link to it;
- a new agent instruction file appears (`GEMINI.md`, `.cursorrules`, `.cursor/`,
  copilot instructions, `.claude/`, nested `AGENTS.md` or `CLAUDE.md`, and similar);
- the removed instruction comes back in any wording the script knows;
- a tracked text file contains invisible or direction-changing characters (zero-width joiners
  between emoji, which upstream's Unicode tests use, are allowed).

When upstream changes `AGENTS.md`, the sync stops and opens an issue. Someone reads the new text,
keeps what's ordinary contributor guidance, and updates the hash in the script.

## Benchmarks

Upstream `main` at 69d48c4 (Dec 24 2026) against the same commit with the patch. Release build with
thin LTO, 4-core Linux VM, `nu -n --no-std-lib`, hyperfine means over 10 runs.

| script | upstream | patched | |
|---|---:|---:|---:|
| read a 100 KB string variable 20,000 times | 71.4 ms | 24.3 ms | 2.9x |
| read a 1 MB string variable 2,000 times | 116.4 ms | 17.8 ms | 6.5x |
| call a closure 20,000 times with three 100 KB strings in scope | 644.9 ms | 72.8 ms | 8.9x |
| same, with only small values in scope | 85.8 ms | 74.4 ms | 1.15x |

## What it costs

Each new string now needs one more small allocation (the reference-count box), so code that
creates lots of short strings does a little more work. Instructions retired, measured with callgrind:

| script | upstream | patched | change |
|---|---:|---:|---:|
| 100k strings: upcase, replace, filter, join | 1,502M | 1,598M | +6.4% |
| 200k-row table: where, update, group-by | 6,281M | 6,572M | +4.6% |
| arithmetic loop | 4,081M | 4,059M | -0.5% |
| `each` over 300k numbers | 1,004M | 1,002M | -0.2% |
| 200k custom command calls | 1,876M | 1,869M | -0.4% |

On wall-clock time these small-string scripts are within run-to-run noise. A single-allocation
string type (refcount and bytes in one block, short strings stored inline) would remove this cost;
that is the planned follow-up.

## Tests

`cargo fmt --check` and `cargo clippy --workspace --all-targets` are clean. `cargo test --workspace`
passes except for six tests that fail the same way on unpatched upstream when run as root with no
network (`mkdir_continues_creating_directories_after_error`, `cd_permission_denied_folder`,
`rm_prints_filenames_on_error`, `http_get_ipv6_literal`, `helpful_dns_error_for_unknown_domain`,
`plugin_process_exits_when_nushell_exits`). The patch adds five copy-on-write tests and three
benchmarks (`string_value_clone`, `stack_string_get_var`, `string_length_in_loop`).

## Keeping up with upstream

- `main` here is upstream `main` with the patch merged on top. It is never force-pushed, so
  following it with `git pull` is safe.
- `.github/workflows/pl-sync.yml` runs every day (and on demand). It fetches upstream `main`,
  merges it, runs `cargo fmt --check`, `cargo clippy` and `cargo test --workspace`, and pushes only
  if all three pass. If the merge conflicts or a check fails, it pushes nothing and opens an issue
  labelled `sync-failed` with the log.
- The patch itself lives as one commit, "perf: share string values instead of copying them".
  `git diff upstream/main main` shows exactly what this fork changes.
- Releases: when upstream tags a release, the fork gets a matching branch
  `release/<version>` with the patch applied and a tag `<version>-pl.1`. Upstream 0.118.0 predates
  several evaluator changes the patch builds on, so the first patched release will be 0.119.0.
- The dependency bot is off: `.github/dependabot.yml` is removed, since upstream's dependency
  updates arrive through the daily sync. If upstream edits that file, the sync keeps it removed,
  and the guard check fails if it ever comes back.
- Upstream's publishing workflows (nightly builds, releases, MSI, winget, milestones, labels) are
  disabled in this repository's Actions settings, so they never run here. Their files stay as they
  are to keep merges clean.
