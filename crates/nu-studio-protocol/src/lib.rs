//! The contract between a Nushell notebook kernel and its clients.
//!
//! Every client (the Dioxus UI, the MCP tools, the headless runner, the
//! conformance suite) talks to a kernel only through [`Request`],
//! [`Response`] and [`Event`]. A cell's result is never sent whole: the
//! kernel keeps the value and hands out a [`HandleId`]; clients ask for the
//! rows, fields or bytes they are about to show. That is the fix for the
//! problem that stalled Nana, which serialised every result in full.
//!
//! This crate has no Nushell dependencies so that it compiles to wasm.

use serde::{Deserialize, Serialize};

pub mod notebook;

/// Bumped on any incompatible change to the types in this crate.
pub const PROTOCOL_VERSION: u32 = 1;

/// A value held by the kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HandleId(pub u64);

impl std::fmt::Display for HandleId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "h{}", self.0)
    }
}

/// One step of a cell path: a column or field name, or a row index.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PathMember {
    Index(u64),
    Name(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// Run Nushell source as cell `cell`. Blocks until the cell's output has
    /// been fully collected; [`Event`]s report progress meanwhile.
    RunCell { cell: String, source: String },
    /// Parse and type-check source without running it.
    Check { source: String },
    /// Shape of a held value: kind, columns and their types, length.
    Schema { handle: HandleId },
    /// A page of rows (list or table) or fields (record).
    Rows {
        handle: HandleId,
        start: u64,
        count: u32,
    },
    /// Drill into a held value. Returns a new handle and the Nushell code
    /// that produces the same value, so the client can insert it as a cell.
    Follow {
        handle: HandleId,
        path: Vec<PathMember>,
    },
    /// Bytes of a binary, string or file-backed media value.
    Blob {
        handle: HandleId,
        start: u64,
        len: u32,
    },
    /// Interrupt the running cell.
    Cancel,
    /// Forget a handle the client no longer shows.
    DropHandle { handle: HandleId },
    /// The cells run so far, in order.
    ListCells,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    CellDone(CellResult),
    Checked(CheckResult),
    Schema(Schema),
    Rows(RowsPage),
    Followed(Followed),
    Blob(BlobChunk),
    Cells { cells: Vec<CellSummary> },
    Ok,
    Error(ProtocolError),
}

/// Pushed by the kernel while a cell runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    CellStarted {
        cell: String,
    },
    /// The cell produced a stream; rows can be read from `handle` while it
    /// is still being collected.
    CellStreaming {
        cell: String,
        handle: HandleId,
    },
    Progress {
        cell: String,
        rows: u64,
    },
    Print {
        cell: String,
        line: PrintLine,
    },
    CellFinished {
        cell: String,
        ok: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CellResult {
    pub cell: String,
    /// The variable the result is bound to in later cells, like `out3`.
    pub var: Option<String>,
    pub display: Display,
    pub prints: Vec<PrintLine>,
    pub duration_ms: f64,
    /// True when the cell was interrupted; `display` holds what was
    /// collected before that.
    #[serde(default)]
    pub interrupted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrintLine {
    pub stream: PrintStream,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrintStream {
    Stdout,
    Stderr,
}

/// How a client should show a cell's result. Big values come as a handle
/// plus enough to draw the first screen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Display {
    Empty,
    Scalar {
        value: Preview,
    },
    /// A string. `mime` is `text/plain` unless metadata or content says
    /// otherwise (markdown, HTML, SVG, JSON ...).
    Text {
        handle: HandleId,
        mime: String,
        len: u64,
        preview: String,
        truncated: bool,
    },
    Record {
        handle: HandleId,
        len: u64,
        fields: Vec<Field>,
    },
    /// A list whose items are records.
    Table {
        handle: HandleId,
        columns: Vec<Column>,
        len: Option<u64>,
        done: bool,
    },
    List {
        handle: HandleId,
        len: Option<u64>,
        done: bool,
    },
    /// Binary with a recognised media type (image, audio, video, PDF ...).
    Media {
        handle: HandleId,
        mime: String,
        size: u64,
        source: MediaSource,
    },
    Binary {
        handle: HandleId,
        size: u64,
        mime: Option<String>,
    },
    Custom {
        handle: HandleId,
        type_name: String,
        preview: Preview,
    },
    Error {
        diagnostic: Diagnostic,
    },
}

impl Display {
    pub fn handle(&self) -> Option<HandleId> {
        match self {
            Display::Text { handle, .. }
            | Display::Record { handle, .. }
            | Display::Table { handle, .. }
            | Display::List { handle, .. }
            | Display::Media { handle, .. }
            | Display::Binary { handle, .. }
            | Display::Custom { handle, .. } => Some(*handle),
            Display::Empty | Display::Scalar { .. } | Display::Error { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum MediaSource {
    /// Bytes held in memory by the kernel.
    Memory,
    /// Still on disk; the kernel reads ranges on demand.
    File { path: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    /// Nushell type name of the column so far, like `int` or `string`.
    pub ty: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Field {
    pub name: String,
    pub value: Preview,
}

/// A bounded, display-ready rendering of a value. Nested lists and records
/// are cut off after a few levels and items; `total` says how many there
/// really are, and the client follows the path to see more.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Preview {
    Nothing,
    Bool {
        v: bool,
    },
    Int {
        v: i64,
    },
    Float {
        v: f64,
    },
    Filesize {
        bytes: i64,
        text: String,
    },
    Duration {
        nanos: i64,
        text: String,
    },
    Date {
        rfc3339: String,
        text: String,
    },
    String {
        text: String,
        len: u64,
        truncated: bool,
    },
    Binary {
        len: u64,
        mime: Option<String>,
    },
    Record {
        fields: Vec<Field>,
        total: u64,
    },
    List {
        items: Vec<Preview>,
        total: u64,
    },
    /// Anything else, shown as text: ranges, closures, globs, cell paths.
    Other {
        ty: String,
        text: String,
    },
    Custom {
        type_name: String,
        text: String,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub code: Option<String>,
    pub message: String,
    pub severity: Severity,
    pub help: Option<String>,
    pub labels: Vec<Label>,
    /// The full report as plain text, as Nushell would print it.
    pub rendered: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Error,
    Warning,
    Advice,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Label {
    pub text: Option<String>,
    /// 1-based line and column within the cell's source.
    pub line: u32,
    pub column: u32,
    /// Byte offsets within the cell's source.
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckResult {
    pub ok: bool,
    pub diagnostics: Vec<Diagnostic>,
    /// The type the source would produce, when the parser can tell.
    pub output_type: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueKind {
    Table,
    List,
    Record,
    String,
    Binary,
    Scalar,
    Custom,
    Nothing,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Schema {
    pub handle: HandleId,
    pub kind: ValueKind,
    /// Nushell's own type name for the whole value.
    pub ty: String,
    pub columns: Vec<Column>,
    pub len: Option<u64>,
    pub done: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowsPage {
    pub handle: HandleId,
    pub start: u64,
    pub rows: Vec<Preview>,
    /// Known once the value is fully collected.
    pub total: Option<u64>,
    pub done: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Followed {
    pub parent: HandleId,
    pub path: Vec<PathMember>,
    pub handle: Option<HandleId>,
    pub display: Display,
    /// Nushell code that yields the same value, like `$out3 | get 41.files`.
    pub code: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlobChunk {
    pub handle: HandleId,
    pub start: u64,
    pub total: u64,
    pub mime: Option<String>,
    /// Base64 of the bytes in this chunk. HTTP clients use Range requests
    /// instead and get raw bytes.
    pub data: String,
}

impl BlobChunk {
    pub fn bytes(&self) -> Result<Vec<u8>, base64::DecodeError> {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.decode(&self.data)
    }

    pub fn encode(bytes: &[u8]) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CellSummary {
    pub cell: String,
    pub var: Option<String>,
    pub handle: Option<HandleId>,
    pub ok: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProtocolError {
    pub kind: ErrorKind,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    UnknownHandle,
    BadPath,
    NotBinary,
    Busy,
    Io,
    Internal,
}

impl Response {
    pub fn error(kind: ErrorKind, message: impl Into<String>) -> Self {
        Response::Error(ProtocolError {
            kind,
            message: message.into(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_as_tagged_json() {
        let req = Request::Follow {
            handle: HandleId(7),
            path: vec![PathMember::Index(41), PathMember::Name("files".into())],
        };
        let json = serde_json::to_string(&req).expect("serialize");
        assert_eq!(json, r#"{"type":"follow","handle":7,"path":[41,"files"]}"#);
        let back: Request = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, req);
    }

    #[test]
    fn display_reports_its_handle() {
        let d = Display::Table {
            handle: HandleId(3),
            columns: vec![],
            len: None,
            done: false,
        };
        assert_eq!(d.handle(), Some(HandleId(3)));
        assert_eq!(Display::Empty.handle(), None);
    }

    #[test]
    fn blob_chunk_base64_round_trips() {
        let data = BlobChunk::encode(&[0, 1, 2, 255]);
        let chunk = BlobChunk {
            handle: HandleId(1),
            start: 0,
            total: 4,
            mime: None,
            data,
        };
        assert_eq!(chunk.bytes().expect("decode"), vec![0, 1, 2, 255]);
    }
}
