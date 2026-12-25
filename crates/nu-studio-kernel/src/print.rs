//! A `print` that writes into the running cell's output instead of the
//! process's stdout.
//!
//! Nushell's own `print` lives in nu-cli and writes to stdout, which belongs
//! to the transport here (the MCP server speaks JSON-RPC on stdio), and a
//! notebook wants printed lines under the cell that printed them anyway.
//! Values render through the `table` command, as Nushell's `print` does.

use crossbeam_channel::Sender;
use nu_engine::{command_prelude::*, eval_ir_call};
use nu_protocol::ir;
use nu_studio_protocol::{Event, PrintLine, PrintStream};
use parking_lot::Mutex;
use std::sync::Arc;

/// Collects printed lines for the cell that is running.
#[derive(Default)]
pub struct PrintSink {
    pub cell: String,
    pub lines: Vec<PrintLine>,
    pub events: Option<Sender<Event>>,
}

impl PrintSink {
    pub fn start(&mut self, cell: &str) {
        self.cell = cell.to_string();
        self.lines.clear();
    }

    fn push(&mut self, stream: PrintStream, text: String) {
        let line = PrintLine { stream, text };
        if let Some(tx) = &self.events {
            // A client that went away is not an error for the cell.
            let _ = tx.send(Event::Print {
                cell: self.cell.clone(),
                line: line.clone(),
            });
        }
        self.lines.push(line);
    }
}

#[derive(Clone)]
pub struct StudioPrint {
    pub sink: Arc<Mutex<PrintSink>>,
}

impl Command for StudioPrint {
    fn name(&self) -> &str {
        "print"
    }

    fn description(&self) -> &str {
        "Print the given values under the running notebook cell."
    }

    fn signature(&self) -> Signature {
        Signature::build("print")
            .input_output_types(vec![
                (Type::Nothing, Type::Nothing),
                (Type::Any, Type::Nothing),
            ])
            .allow_variants_without_examples(true)
            .rest("rest", SyntaxShape::Any, "The values to print.")
            .switch(
                "no-newline",
                "Print without inserting a newline for the line ending.",
                Some('n'),
            )
            .switch("stderr", "Print to stderr instead of stdout.", Some('e'))
            .switch(
                "raw",
                "Print without formatting (including binary data).",
                Some('r'),
            )
            .category(Category::Strings)
    }

    fn run(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let args: Vec<Value> = call.rest(engine_state, stack, 0)?;
        let no_newline = call.has_flag(engine_state, stack, "no-newline")?;
        let raw = call.has_flag(engine_state, stack, "raw")?;
        let stream = if call.has_flag(engine_state, stack, "stderr")? {
            PrintStream::Stderr
        } else {
            PrintStream::Stdout
        };
        if args.is_empty() {
            if !matches!(input, PipelineData::Empty) {
                self.emit(engine_state, stack, call, input, raw, no_newline, stream)?;
            }
        } else {
            for arg in args {
                self.emit(
                    engine_state,
                    stack,
                    call,
                    arg.into_pipeline_data(),
                    raw,
                    no_newline,
                    stream,
                )?;
            }
        }
        Ok(PipelineData::empty())
    }
}

impl StudioPrint {
    #[allow(clippy::too_many_arguments)]
    fn emit(
        &self,
        engine_state: &EngineState,
        stack: &mut Stack,
        call: &Call,
        data: PipelineData,
        raw: bool,
        no_newline: bool,
        stream: PrintStream,
    ) -> Result<(), ShellError> {
        let data = match (raw, engine_state.table_decl_id) {
            (false, Some(decl_id)) => eval_ir_call(
                engine_state,
                stack,
                ir::Call::build(decl_id, call.head),
                data,
            )?,
            _ => data,
        };
        let config = engine_state.get_config();
        for value in data {
            let mut text = match value {
                Value::Error { error, .. } => return Err(*error),
                Value::Binary { val, .. } if raw => String::from_utf8_lossy(&val).into_owned(),
                v => v.to_expanded_string("\n", config),
            };
            if !no_newline {
                text.push('\n');
            }
            self.sink.lock().push(stream, text);
        }
        Ok(())
    }
}
