//! Runs cells against one Nushell engine and keeps their results.

use crate::diagnostics::{self, CellSource};
use crate::mime;
use crate::print::{PrintSink, StudioPrint};
use crate::store::{Content, Entry, HandleStore, Origin, display_entry, entry_for_value};
use crossbeam_channel::Sender;
use nu_protocol::{
    ByteStreamSource, ByteStreamType, Config, DataSource, PipelineData, PipelineMetadata,
    ShellError, Signals, Span, Type, UseAnsiColoring, Value, VarId,
    debugger::WithoutDebug,
    engine::{EngineState, Stack, StateWorkingSet},
};
use nu_studio_protocol::{
    CellResult, CellSummary, CheckResult, Diagnostic, Display, Event, HandleId, Severity,
};
use nu_utils::time::Instant;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Rows pulled from a stream between progress events and interrupt checks.
const BATCH: usize = 1024;
/// Bytes read from the front of binary data to recognise its type.
const SNIFF_BYTES: usize = 8192;

#[derive(Debug, Clone)]
pub struct KernelOptions {
    /// Load the standard library (`use std ...`). Costs about a hundred
    /// milliseconds at start.
    pub load_std: bool,
    /// Working directory for the session.
    pub cwd: Option<PathBuf>,
    /// Copy the process's environment variables into the session.
    pub inherit_env: bool,
    /// External commands get no stdin, so a prompt fails instead of
    /// hanging. For the MCP server and the headless runner.
    pub non_interactive: bool,
}

impl Default for KernelOptions {
    fn default() -> Self {
        KernelOptions {
            load_std: true,
            cwd: None,
            inherit_env: true,
            non_interactive: false,
        }
    }
}

struct CellRecord {
    cell: String,
    var: Option<String>,
    handle: Option<HandleId>,
    /// Results too small for a handle (numbers, dates ...).
    value: Option<Value>,
    ok: bool,
}

pub struct Kernel {
    engine_state: EngineState,
    stack: Stack,
    store: Arc<HandleStore>,
    sink: Arc<Mutex<PrintSink>>,
    interrupt: Arc<AtomicBool>,
    events: Option<Sender<Event>>,
    cells: Vec<CellRecord>,
    out_vars: HashMap<String, VarId>,
    next_out: u32,
}

fn eval_error_diagnostic(
    engine_state: &EngineState,
    stack: &Stack,
    error: &ShellError,
    cell: Option<CellSource<'_>>,
) -> Diagnostic {
    let working_set = StateWorkingSet::new(engine_state);
    diagnostics::from_miette(Some(stack), &working_set, error, cell)
}

impl Kernel {
    pub fn new(options: KernelOptions) -> Result<Self, String> {
        Self::with_store(options, Arc::new(HandleStore::default()), None)
    }

    pub fn with_store(
        options: KernelOptions,
        store: Arc<HandleStore>,
        events: Option<Sender<Event>>,
    ) -> Result<Self, String> {
        let mut engine_state = nu_cmd_lang::create_default_context();
        engine_state = nu_command::add_shell_command_context(engine_state);
        engine_state = nu_cmd_extra::add_extra_command_context(engine_state);

        let sink = Arc::new(Mutex::new(PrintSink {
            events: events.clone(),
            ..PrintSink::default()
        }));
        {
            let mut working_set = StateWorkingSet::new(&engine_state);
            working_set.add_decl(Box::new(StudioPrint { sink: sink.clone() }));
            let delta = working_set.render();
            engine_state
                .merge_delta(delta)
                .map_err(|e| format!("adding print: {e}"))?;
        }

        let here = std::env::current_dir().map_err(|e| format!("current dir: {e}"))?;
        // $env.PWD must be absolute.
        let cwd = match options.cwd {
            Some(dir) if dir.is_absolute() => dir,
            Some(dir) => here.join(dir),
            None => here,
        };
        if options.inherit_env {
            for (key, val) in std::env::vars() {
                engine_state.add_env_var(key, Value::string(val, Span::unknown()));
            }
        }
        engine_state.add_env_var(
            "PWD".into(),
            Value::string(cwd.to_string_lossy(), Span::unknown()),
        );

        let mut config = Config::clone(engine_state.get_config());
        config.use_ansi_coloring = UseAnsiColoring::False;
        engine_state.set_config(config);

        let interrupt = Arc::new(AtomicBool::new(false));
        engine_state.set_signals(Signals::new(interrupt.clone()));
        engine_state.generate_nu_constant();
        engine_state.is_mcp = options.non_interactive;

        if options.load_std {
            nu_std::load_standard_library(&mut engine_state)
                .map_err(|e| format!("loading the standard library: {e:?}"))?;
        }

        store.set_config(engine_state.get_config().clone());

        Ok(Kernel {
            engine_state,
            // The last statement's output is collected for the cell. Externals
            // in earlier statements write to stderr, because stdout may carry
            // a protocol (the MCP server speaks JSON-RPC on stdio).
            stack: Stack::new().collect_value().stdout_to_stderr(),
            store,
            sink,
            interrupt,
            events,
            cells: Vec::new(),
            out_vars: HashMap::new(),
            next_out: 1,
        })
    }

    pub fn store(&self) -> &Arc<HandleStore> {
        &self.store
    }

    /// Set this flag to interrupt the running cell, from any thread.
    pub fn interrupt_flag(&self) -> Arc<AtomicBool> {
        self.interrupt.clone()
    }

    fn emit(&self, event: Event) {
        if let Some(tx) = &self.events {
            let _ = tx.send(event);
        }
    }

    /// Bind `$outN` for every earlier result the source mentions.
    fn bind_outputs(&mut self, source: &str) -> Result<(), String> {
        for name in referenced_outputs(source) {
            let Some(&var_id) = self.out_vars.get(&name) else {
                continue;
            };
            let Some(record) = self
                .cells
                .iter()
                .rev()
                .find(|c| c.var.as_deref() == Some(name.as_str()))
            else {
                continue;
            };
            let value = match (&record.value, record.handle) {
                (Some(v), _) => v.clone(),
                (None, Some(h)) => self
                    .store
                    .materialize(h)
                    .map_err(|e| format!("${name}: {e}"))?,
                (None, None) => Value::nothing(Span::unknown()),
            };
            self.stack.add_var(var_id, value);
        }
        Ok(())
    }

    fn register_out_var(&mut self) -> String {
        let name = format!("out{}", self.next_out);
        self.next_out += 1;
        let mut working_set = StateWorkingSet::new(&self.engine_state);
        let var_id =
            working_set.add_variable(name.as_bytes().to_vec(), Span::unknown(), Type::Any, false);
        let delta = working_set.render();
        if self.engine_state.merge_delta(delta).is_ok() {
            self.out_vars.insert(name.clone(), var_id);
        }
        name
    }

    /// Parse and type-check without running.
    pub fn check(&mut self, source: &str) -> CheckResult {
        let base = self.engine_state.next_span_start();
        let mut working_set = StateWorkingSet::new(&self.engine_state);
        let block = nu_parser::parse(&mut working_set, Some("check"), source.as_bytes(), false);
        let cell = Some(CellSource { base, text: source });
        let mut diagnostics: Vec<Diagnostic> = working_set
            .parse_errors
            .iter()
            .map(|e| diagnostics::from_miette(None, &working_set, e, cell))
            .collect();
        diagnostics.extend(
            working_set
                .compile_errors
                .iter()
                .map(|e| diagnostics::from_miette(None, &working_set, e, cell)),
        );
        diagnostics.extend(
            working_set
                .parse_warnings
                .iter()
                .map(|e| diagnostics::from_miette(None, &working_set, e, cell)),
        );
        let ok = !diagnostics.iter().any(|d| d.severity == Severity::Error);
        CheckResult {
            ok,
            diagnostics,
            output_type: Some(block.output_type().to_string()),
        }
    }

    pub fn cells(&self) -> Vec<CellSummary> {
        self.cells
            .iter()
            .map(|c| CellSummary {
                cell: c.cell.clone(),
                var: c.var.clone(),
                handle: c.handle,
                ok: c.ok,
            })
            .collect()
    }

    /// Run one cell. Blocks until its output has been fully collected or it
    /// is interrupted.
    pub fn run_cell(&mut self, cell: &str, source: &str) -> CellResult {
        let started = Instant::now();
        self.engine_state.signals().reset();
        self.sink.lock().start(cell);
        self.emit(Event::CellStarted {
            cell: cell.to_string(),
        });

        let (display, handle, value, interrupted) = self.run_inner(cell, source);
        let ok = !matches!(display, Display::Error { .. });

        let var = if ok && (handle.is_some() || value.is_some()) {
            let name = self.register_out_var();
            if let Some(h) = handle
                && let Some(entry) = self.store.get(h)
            {
                entry.write().origin = Origin::Cell { var: name.clone() };
            }
            Some(name)
        } else {
            None
        };

        self.engine_state.cleanup_stack_variables(&mut self.stack);
        self.store
            .set_config(self.engine_state.get_config().clone());
        self.cells.push(CellRecord {
            cell: cell.to_string(),
            var: var.clone(),
            handle,
            value,
            ok,
        });
        let prints = std::mem::take(&mut self.sink.lock().lines);
        self.emit(Event::CellFinished {
            cell: cell.to_string(),
            ok,
        });
        CellResult {
            cell: cell.to_string(),
            var,
            display,
            prints,
            duration_ms: started.elapsed().as_secs_f64() * 1000.0,
            interrupted,
        }
    }

    fn error_display(&self, message: String) -> Display {
        Display::Error {
            diagnostic: Diagnostic {
                code: None,
                message: message.clone(),
                severity: Severity::Error,
                help: None,
                labels: Vec::new(),
                rendered: format!("Error: {message}"),
            },
        }
    }

    fn run_inner(
        &mut self,
        cell: &str,
        source: &str,
    ) -> (Display, Option<HandleId>, Option<Value>, bool) {
        if let Err(e) = self.bind_outputs(source) {
            return (self.error_display(e), None, None, false);
        }

        let base = self.engine_state.next_span_start();
        let cell_src = Some(CellSource { base, text: source });
        let (block, delta) = {
            let mut working_set = StateWorkingSet::new(&self.engine_state);
            let fname = format!("cell {cell}");
            let block = nu_parser::parse(&mut working_set, Some(&fname), source.as_bytes(), false);
            if let Some(err) = working_set.parse_errors.first() {
                let d = diagnostics::from_miette(None, &working_set, err, cell_src);
                return (Display::Error { diagnostic: d }, None, None, false);
            }
            if let Some(err) = working_set.compile_errors.first() {
                let d = diagnostics::from_miette(None, &working_set, err, cell_src);
                return (Display::Error { diagnostic: d }, None, None, false);
            }
            (block, working_set.render())
        };
        if let Err(e) = self.engine_state.merge_delta(delta) {
            let d = eval_error_diagnostic(&self.engine_state, &self.stack, &e, cell_src);
            return (Display::Error { diagnostic: d }, None, None, false);
        }

        let output = nu_engine::eval_block::<WithoutDebug>(
            &self.engine_state,
            &mut self.stack,
            &block,
            PipelineData::empty(),
        );
        // Keep `$env` changes and `cd` for the next cell, as the REPL does.
        if let Err(e) = self.engine_state.merge_env(&mut self.stack) {
            let d = eval_error_diagnostic(&self.engine_state, &self.stack, &e, cell_src);
            return (Display::Error { diagnostic: d }, None, None, false);
        }

        let data = match output {
            Ok(exec) => exec.body,
            Err(e) => {
                let interrupted = matches!(e, ShellError::Interrupted { .. });
                let d = eval_error_diagnostic(&self.engine_state, &self.stack, &e, cell_src);
                return (Display::Error { diagnostic: d }, None, None, interrupted);
            }
        };
        self.collect(cell, data, cell_src)
    }

    fn collect(
        &mut self,
        cell: &str,
        data: PipelineData,
        cell_src: Option<CellSource<'_>>,
    ) -> (Display, Option<HandleId>, Option<Value>, bool) {
        let pending = Origin::Cell {
            var: String::from("pending"),
        };
        match data {
            PipelineData::Empty => (Display::Empty, None, None, false),
            PipelineData::Value(value, meta) => {
                self.hold_value(value, meta.as_ref(), pending, cell_src)
            }
            PipelineData::ListStream(stream, _meta) => {
                let (handle, entry) = self.store.insert(Entry::new_list(pending));
                self.emit(Event::CellStreaming {
                    cell: cell.to_string(),
                    handle,
                });
                let mut iter = stream.into_inner();
                let mut total: u64 = 0;
                let mut interrupted = false;
                let mut failure = None;
                loop {
                    if self.engine_state.signals().interrupted() {
                        interrupted = true;
                        break;
                    }
                    let mut batch = Vec::with_capacity(BATCH);
                    let mut end = false;
                    for _ in 0..BATCH {
                        match iter.next() {
                            Some(Value::Error { error, .. }) => {
                                // An interrupt surfaces as an error row from
                                // commands that watch the signal; keep what
                                // was collected and report the interrupt.
                                if matches!(*error, ShellError::Interrupted { .. }) {
                                    interrupted = true;
                                } else {
                                    failure = Some(*error);
                                }
                                end = true;
                                break;
                            }
                            Some(v) => batch.push(v),
                            None => {
                                end = true;
                                break;
                            }
                        }
                    }
                    total += batch.len() as u64;
                    entry.write().push_rows(batch);
                    self.emit(Event::Progress {
                        cell: cell.to_string(),
                        rows: total,
                    });
                    if end {
                        break;
                    }
                }
                entry.write().finish();
                // Streams that watch the signal themselves just end early.
                interrupted |= self.engine_state.signals().interrupted();
                if let Some(error) = failure {
                    self.store.remove(handle);
                    let d =
                        eval_error_diagnostic(&self.engine_state, &self.stack, &error, cell_src);
                    return (Display::Error { diagnostic: d }, None, None, false);
                }
                let display = display_entry(handle, &entry.read(), &self.store.config());
                (display, Some(handle), None, interrupted)
            }
            PipelineData::ByteStream(stream, meta) => {
                // An unparsed file from `open`: leave the bytes on disk.
                let file_path = match (&meta, stream.source()) {
                    (
                        Some(PipelineMetadata {
                            data_source: DataSource::FilePath(path),
                            ..
                        }),
                        ByteStreamSource::File(_),
                    ) => Some(path.to_path_buf()),
                    _ => None,
                };
                if let Some(path) = file_path {
                    let size = stream
                        .known_size()
                        .or_else(|| std::fs::metadata(&path).ok().map(|m| m.len()))
                        .unwrap_or(0);
                    let head = read_head(&path);
                    let mime = mime::classify(
                        meta.as_ref().and_then(|m| m.content_type.as_deref()),
                        &head,
                        Some(&path),
                    );
                    drop(stream);
                    let (handle, entry) = self.store.insert(Entry {
                        content: Content::File { path, size },
                        mime,
                        origin: pending,
                    });
                    let display = display_entry(handle, &entry.read(), &self.store.config());
                    return (display, Some(handle), None, false);
                }
                let ty = stream.type_();
                let value = match ty {
                    ByteStreamType::String => stream
                        .into_string()
                        .map(|s| Value::string(s, Span::unknown())),
                    _ => stream.into_bytes().map(|bytes| {
                        if ty == ByteStreamType::Unknown {
                            match String::from_utf8(bytes) {
                                Ok(s) => Value::string(s, Span::unknown()),
                                Err(e) => Value::binary(e.into_bytes(), Span::unknown()),
                            }
                        } else {
                            Value::binary(bytes, Span::unknown())
                        }
                    }),
                };
                match value {
                    Ok(v) => self.hold_value(v, meta.as_ref(), pending, cell_src),
                    Err(e) => {
                        let d =
                            eval_error_diagnostic(&self.engine_state, &self.stack, &e, cell_src);
                        (Display::Error { diagnostic: d }, None, None, false)
                    }
                }
            }
        }
    }

    fn hold_value(
        &mut self,
        value: Value,
        meta: Option<&PipelineMetadata>,
        origin: Origin,
        cell_src: Option<CellSource<'_>>,
    ) -> (Display, Option<HandleId>, Option<Value>, bool) {
        if let Value::Error { error, .. } = &value {
            let d = eval_error_diagnostic(&self.engine_state, &self.stack, error, cell_src);
            return (Display::Error { diagnostic: d }, None, None, false);
        }
        let content_type = meta.and_then(|m| m.content_type.as_deref());
        let path = meta.and_then(|m| match &m.data_source {
            DataSource::FilePath(p) => Some(p.clone()),
            _ => None,
        });
        let mime = match &value {
            Value::Binary { val, .. } => {
                let bytes: &[u8] = val.as_ref();
                mime::classify(
                    content_type,
                    &bytes[..bytes.len().min(SNIFF_BYTES)],
                    path.as_deref(),
                )
            }
            Value::String { .. } => content_type
                .map(|ct| ct.split(';').next().unwrap_or(ct).trim().to_string())
                .filter(|ct| !ct.is_empty() && ct != "application/octet-stream"),
            _ => None,
        };
        match &value {
            Value::Nothing { .. } => (Display::Empty, None, None, false),
            Value::Record { .. }
            | Value::List { .. }
            | Value::String { .. }
            | Value::Binary { .. }
            | Value::Custom { .. } => {
                let (handle, entry) = self.store.insert(entry_for_value(value, mime, origin));
                let display = display_entry(handle, &entry.read(), &self.store.config());
                (display, Some(handle), None, false)
            }
            _ => {
                let config = self.store.config();
                let display = Display::Scalar {
                    value: crate::preview::preview(&value, &config, crate::preview::Limits::TOP),
                };
                (display, None, Some(value), false)
            }
        }
    }
}

fn read_head(path: &Path) -> Vec<u8> {
    use std::io::Read;
    let mut buf = Vec::with_capacity(SNIFF_BYTES);
    if let Ok(f) = std::fs::File::open(path) {
        let _ = f.take(SNIFF_BYTES as u64).read_to_end(&mut buf);
    }
    buf
}

/// Names like `out3` for every `$out3` in the source.
fn referenced_outputs(source: &str) -> Vec<String> {
    let bytes = source.as_bytes();
    let mut names = Vec::new();
    let mut i = 0;
    while let Some(pos) = source[i..].find("$out") {
        let start = i + pos + 1;
        let mut end = start + 3;
        while end < bytes.len() && bytes[end].is_ascii_digit() {
            end += 1;
        }
        let followed_by_ident = end < bytes.len()
            && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'-');
        if end > start + 3 && !followed_by_ident {
            let name = source[start..end].to_string();
            if !names.contains(&name) {
                names.push(name);
            }
        }
        i = end;
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_output_references() {
        assert_eq!(
            referenced_outputs("$out1 | append $out12 | where $out1x > $out_2 and $out3"),
            vec!["out1", "out12", "out3"]
        );
        assert!(referenced_outputs("$outside").is_empty());
    }
}
