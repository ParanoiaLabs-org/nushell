//! Values held behind handles.
//!
//! The store is shared between the thread that runs cells and the threads
//! that answer clients, so a client can page through a table while the cell
//! that makes it is still streaming rows in.

use crate::mime;
use crate::preview::{Limits, preview};
use nu_protocol::{Config, Span, Type, Value, ast, casing::Casing};
use nu_studio_protocol::{
    BlobChunk, Column, Display, ErrorKind, Field, HandleId, MediaSource, PathMember, Preview,
    Response, RowsPage, Schema, ValueKind,
};
use parking_lot::RwLock;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Largest page of rows or bytes one request may ask for.
pub const MAX_ROWS_PER_PAGE: u32 = 10_000;
pub const MAX_BLOB_CHUNK: u32 = 8 * 1024 * 1024;
/// Characters of a string sent with its first display.
const TEXT_PREVIEW_CHARS: usize = 64 * 1024;
/// Largest file bound whole to `$outN` when a later cell uses it.
pub const MAX_FILE_BIND: u64 = 512 * 1024 * 1024;

/// Columns seen so far in a stream of records, in first-seen order, with the
/// type each column has had across all rows.
#[derive(Debug, Default, Clone)]
pub struct Columns {
    order: Vec<(String, Type)>,
    index: HashMap<String, usize>,
}

impl Columns {
    fn observe(&mut self, row: &Value) {
        if let Value::Record { val, .. } = row {
            for (k, v) in val.iter() {
                let ty = v.get_type();
                match self.index.get(k) {
                    Some(&i) => {
                        let slot = &mut self.order[i].1;
                        if *slot != ty {
                            *slot = Type::supertype_of([slot.clone(), ty]).unwrap_or(Type::Any);
                        }
                    }
                    None => {
                        self.index.insert(k.clone(), self.order.len());
                        self.order.push((k.clone(), ty));
                    }
                }
            }
        }
    }

    pub fn to_protocol(&self) -> Vec<Column> {
        self.order
            .iter()
            .map(|(name, ty)| Column {
                name: name.clone(),
                ty: ty.to_string(),
            })
            .collect()
    }
}

#[derive(Debug)]
pub enum Content {
    /// A list or table, possibly still streaming.
    List {
        rows: Vec<Value>,
        done: bool,
        columns: Columns,
        /// Every row so far is a record.
        all_records: bool,
    },
    /// Any other value held in memory.
    Value(Value),
    /// Bytes still on disk, from `open` of a file that wasn't parsed.
    File { path: PathBuf, size: u64 },
}

#[derive(Debug, Clone)]
pub enum Origin {
    /// The result of a cell, bound to `$<var>`.
    Cell { var: String },
    Follow {
        parent: HandleId,
        path: Vec<PathMember>,
    },
}

#[derive(Debug)]
pub struct Entry {
    pub content: Content,
    pub mime: Option<String>,
    pub origin: Origin,
}

impl Entry {
    pub fn new_list(origin: Origin) -> Self {
        Entry {
            content: Content::List {
                rows: Vec::new(),
                done: false,
                columns: Columns::default(),
                all_records: true,
            },
            mime: None,
            origin,
        }
    }

    /// Append streamed rows.
    pub fn push_rows(&mut self, batch: impl IntoIterator<Item = Value>) {
        if let Content::List {
            rows,
            columns,
            all_records,
            ..
        } = &mut self.content
        {
            for row in batch {
                if matches!(row, Value::Record { .. }) {
                    columns.observe(&row);
                } else {
                    *all_records = false;
                }
                rows.push(row);
            }
        }
    }

    pub fn finish(&mut self) {
        if let Content::List { done, .. } = &mut self.content {
            *done = true;
        }
    }

    /// True when the value is known to hold nothing.
    pub fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }

    pub fn len(&self) -> Option<u64> {
        match &self.content {
            Content::List { rows, done, .. } => done.then_some(rows.len() as u64),
            Content::Value(Value::Record { val, .. }) => Some(val.len() as u64),
            Content::Value(Value::List { vals, .. }) => Some(vals.len() as u64),
            Content::Value(Value::String { val, .. }) => Some(val.len() as u64),
            Content::Value(Value::Binary { val, .. }) => Some(val.len() as u64),
            Content::File { size, .. } => Some(*size),
            Content::Value(_) => None,
        }
    }
}

/// Turn a held value into an entry, splitting plain lists into the
/// streaming-list shape so tables page the same way however they were made.
pub fn entry_for_value(value: Value, mime: Option<String>, origin: Origin) -> Entry {
    match value {
        Value::List { vals, .. } => {
            let mut entry = Entry::new_list(origin);
            entry.push_rows(vals.into_owned());
            entry.finish();
            entry.mime = mime;
            entry
        }
        other => Entry {
            content: Content::Value(other),
            mime,
            origin,
        },
    }
}

pub struct HandleStore {
    next: AtomicU64,
    entries: RwLock<HashMap<HandleId, Arc<RwLock<Entry>>>>,
    config: RwLock<Arc<Config>>,
}

impl Default for HandleStore {
    fn default() -> Self {
        HandleStore {
            next: AtomicU64::new(1),
            entries: RwLock::new(HashMap::new()),
            config: RwLock::new(Arc::new(Config::default())),
        }
    }
}

fn unknown(handle: HandleId) -> Response {
    Response::error(
        ErrorKind::UnknownHandle,
        format!("no value held as {handle}"),
    )
}

impl HandleStore {
    pub fn set_config(&self, config: Arc<Config>) {
        *self.config.write() = config;
    }

    pub fn config(&self) -> Arc<Config> {
        self.config.read().clone()
    }

    pub fn insert(&self, entry: Entry) -> (HandleId, Arc<RwLock<Entry>>) {
        let id = HandleId(self.next.fetch_add(1, Ordering::Relaxed));
        let shared = Arc::new(RwLock::new(entry));
        self.entries.write().insert(id, shared.clone());
        (id, shared)
    }

    pub fn get(&self, handle: HandleId) -> Option<Arc<RwLock<Entry>>> {
        self.entries.read().get(&handle).cloned()
    }

    pub fn remove(&self, handle: HandleId) -> bool {
        self.entries.write().remove(&handle).is_some()
    }

    pub fn len(&self) -> usize {
        self.entries.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How a client should show the value held as `handle`.
    pub fn display(&self, handle: HandleId) -> Option<Display> {
        let entry = self.get(handle)?;
        let entry = entry.read();
        Some(display_entry(handle, &entry, &self.config()))
    }

    pub fn schema(&self, handle: HandleId) -> Response {
        let Some(entry) = self.get(handle) else {
            return unknown(handle);
        };
        let entry = entry.read();
        let (kind, ty, columns, done) = match &entry.content {
            Content::List {
                columns,
                all_records,
                done,
                rows,
            } => {
                let table = *all_records && !rows.is_empty();
                let cols = columns.to_protocol();
                let ty = if table {
                    Type::Table(
                        columns
                            .order
                            .iter()
                            .map(|(n, t)| (n.clone(), t.clone()))
                            .collect(),
                    )
                    .to_string()
                } else {
                    "list<any>".to_string()
                };
                (
                    if table {
                        ValueKind::Table
                    } else {
                        ValueKind::List
                    },
                    ty,
                    if table { cols } else { Vec::new() },
                    *done,
                )
            }
            Content::Value(v) => {
                let kind = match v {
                    Value::Record { .. } => ValueKind::Record,
                    Value::String { .. } => ValueKind::String,
                    Value::Binary { .. } => ValueKind::Binary,
                    Value::Custom { .. } => ValueKind::Custom,
                    Value::Nothing { .. } => ValueKind::Nothing,
                    _ => ValueKind::Scalar,
                };
                let columns = match v {
                    Value::Record { val, .. } => val
                        .iter()
                        .map(|(k, v)| Column {
                            name: k.clone(),
                            ty: v.get_type().to_string(),
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                (kind, v.get_type().to_string(), columns, true)
            }
            Content::File { .. } => (ValueKind::Binary, "binary".to_string(), Vec::new(), true),
        };
        Response::Schema(Schema {
            handle,
            kind,
            ty,
            columns,
            len: entry.len(),
            done,
        })
    }

    pub fn rows(&self, handle: HandleId, start: u64, count: u32) -> Response {
        let Some(entry) = self.get(handle) else {
            return unknown(handle);
        };
        let config = self.config();
        let count = count.min(MAX_ROWS_PER_PAGE) as usize;
        let entry = entry.read();
        let (rows, total, done) = match &entry.content {
            Content::List { rows, done, .. } => {
                let from = (start as usize).min(rows.len());
                let to = from.saturating_add(count).min(rows.len());
                let page = rows[from..to]
                    .iter()
                    .map(|v| preview(v, &config, Limits::ROW))
                    .collect();
                (page, done.then_some(rows.len() as u64), *done)
            }
            Content::Value(Value::Record { val, .. }) => {
                let page = val
                    .iter()
                    .skip(start as usize)
                    .take(count)
                    .map(|(k, v)| Preview::Record {
                        fields: vec![
                            Field {
                                name: "name".into(),
                                value: Preview::String {
                                    text: k.clone(),
                                    len: k.len() as u64,
                                    truncated: false,
                                },
                            },
                            Field {
                                name: "value".into(),
                                value: preview(v, &config, Limits::ROW),
                            },
                        ],
                        total: 2,
                    })
                    .collect();
                (page, Some(val.len() as u64), true)
            }
            _ => {
                return Response::error(
                    ErrorKind::BadPath,
                    format!("{handle} is not a list, table or record; use blob for its bytes"),
                );
            }
        };
        Response::Rows(RowsPage {
            handle,
            start,
            rows,
            total,
            done,
        })
    }

    /// Raw bytes of a binary, string or file-backed value: the requested
    /// range, the total size and the MIME type. HTTP range requests use
    /// this directly; [`HandleStore::blob`] wraps it for the protocol.
    pub fn bytes_range(
        &self,
        handle: HandleId,
        start: u64,
        len: u64,
    ) -> Result<(Vec<u8>, u64, Option<String>), Response> {
        let entry = self.get(handle).ok_or_else(|| unknown(handle))?;
        let entry = entry.read();
        let mime = entry.mime.clone();
        let slice = |bytes: &[u8]| -> (Vec<u8>, u64) {
            let from = (start as usize).min(bytes.len());
            let to = (start.saturating_add(len) as usize).min(bytes.len());
            (bytes[from..to].to_vec(), bytes.len() as u64)
        };
        let (data, total) = match &entry.content {
            Content::Value(Value::Binary { val, .. }) => slice(val.as_ref()),
            Content::Value(Value::String { val, .. }) => {
                let s: &str = val.as_ref();
                slice(s.as_bytes())
            }
            Content::File { path, size } => match read_range(path, start, len) {
                Ok(data) => (data, *size),
                Err(e) => {
                    return Err(Response::error(
                        ErrorKind::Io,
                        format!("reading {}: {e}", path.display()),
                    ));
                }
            },
            _ => {
                return Err(Response::error(
                    ErrorKind::NotBinary,
                    format!("{handle} holds no bytes; use rows or follow"),
                ));
            }
        };
        Ok((data, total, mime))
    }

    pub fn blob(&self, handle: HandleId, start: u64, len: u32) -> Response {
        let len = len.min(MAX_BLOB_CHUNK) as u64;
        match self.bytes_range(handle, start, len) {
            Ok((data, total, mime)) => Response::Blob(BlobChunk {
                handle,
                start,
                total,
                mime,
                data: BlobChunk::encode(&data),
            }),
            Err(resp) => resp,
        }
    }

    /// The whole value, for binding to `$outN` in a later cell.
    pub fn materialize(&self, handle: HandleId) -> Result<Value, String> {
        let entry = self
            .get(handle)
            .ok_or_else(|| format!("no value held as {handle}"))?;
        let entry = entry.read();
        Ok(match &entry.content {
            Content::List { rows, .. } => Value::list(rows.clone(), Span::unknown()),
            Content::Value(v) => v.clone(),
            Content::File { path, size } => {
                if *size > MAX_FILE_BIND {
                    return Err(format!(
                        "{} is {size} bytes, too big to load into a variable; use `open {}` with a range instead",
                        path.display(),
                        path.display()
                    ));
                }
                let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
                Value::binary(bytes, Span::unknown())
            }
        })
    }

    /// Follow a cell path from a held value. Returns the value it leads to
    /// and the Nushell code that yields it.
    pub fn follow(
        &self,
        handle: HandleId,
        path: &[PathMember],
    ) -> Result<(Value, String), Response> {
        let entry = self.get(handle).ok_or_else(|| unknown(handle))?;
        let code = format!("{} | get {}", self.code_for(handle), render_path(path));
        let entry = entry.read();
        let members = to_ast_path(path);
        let value = match (&entry.content, path.first()) {
            // Index straight into a streamed list without copying it.
            (Content::List { rows, done, .. }, Some(PathMember::Index(i))) => {
                let row = rows.get(*i as usize).ok_or_else(|| {
                    let msg = if *done {
                        format!("row {i} is past the end ({} rows)", rows.len())
                    } else {
                        format!("row {i} hasn't been collected yet")
                    };
                    Response::error(ErrorKind::BadPath, msg)
                })?;
                follow_value(row, &members[1..])?
            }
            (Content::List { rows, .. }, _) => {
                follow_value(&Value::list(rows.clone(), Span::unknown()), &members)?
            }
            (Content::Value(v), _) => follow_value(v, &members)?,
            (Content::File { .. }, _) => {
                return Err(Response::error(
                    ErrorKind::BadPath,
                    "a file's bytes have no fields; use blob",
                ));
            }
        };
        Ok((value, code))
    }

    /// Nushell code that yields the value held as `handle`.
    pub fn code_for(&self, handle: HandleId) -> String {
        let Some(entry) = self.get(handle) else {
            return format!("<{handle}>");
        };
        let origin = entry.read().origin.clone();
        match origin {
            Origin::Cell { var } => format!("${var}"),
            Origin::Follow { parent, path } => {
                format!("{} | get {}", self.code_for(parent), render_path(&path))
            }
        }
    }
}

fn read_range(path: &PathBuf, start: u64, len: u64) -> std::io::Result<Vec<u8>> {
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(start))?;
    let mut buf = Vec::with_capacity(len as usize);
    f.take(len).read_to_end(&mut buf)?;
    Ok(buf)
}

fn follow_value(value: &Value, members: &[ast::PathMember]) -> Result<Value, Response> {
    if members.is_empty() {
        return Ok(value.clone());
    }
    value
        .follow_cell_path(members)
        .map(|v| v.into_owned())
        .map_err(|e| Response::error(ErrorKind::BadPath, e.to_string()))
}

fn to_ast_path(path: &[PathMember]) -> Vec<ast::PathMember> {
    path.iter()
        .map(|m| match m {
            PathMember::Index(i) => ast::PathMember::int(*i as usize, false, Span::unknown()),
            PathMember::Name(n) => {
                ast::PathMember::string(n.clone(), false, Casing::Sensitive, Span::unknown())
            }
        })
        .collect()
}

/// A cell path as Nushell source: `41.files`, `"my col".0`.
pub fn render_path(path: &[PathMember]) -> String {
    path.iter()
        .map(|m| match m {
            PathMember::Index(i) => i.to_string(),
            PathMember::Name(n) => {
                let bare = !n.is_empty()
                    && !n.chars().all(|c| c.is_ascii_digit())
                    && n.chars()
                        .all(|c| c.is_alphanumeric() || c == '_' || c == '-');
                if bare {
                    n.clone()
                } else {
                    serde_json::to_string(n).unwrap_or_else(|_| format!("'{n}'"))
                }
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

pub fn display_entry(handle: HandleId, entry: &Entry, config: &Config) -> Display {
    match &entry.content {
        Content::List {
            rows,
            done,
            columns,
            all_records,
        } => {
            let len = done.then_some(rows.len() as u64);
            if *all_records && !rows.is_empty() {
                Display::Table {
                    handle,
                    columns: columns.to_protocol(),
                    len,
                    done: *done,
                }
            } else {
                Display::List {
                    handle,
                    len,
                    done: *done,
                }
            }
        }
        Content::File { path, size } => {
            let mime = entry.mime.clone();
            match mime {
                Some(m) if mime::is_media(&m) => Display::Media {
                    handle,
                    mime: m,
                    size: *size,
                    source: MediaSource::File {
                        path: path.display().to_string(),
                    },
                },
                other => Display::Binary {
                    handle,
                    size: *size,
                    mime: other,
                },
            }
        }
        Content::Value(v) => match v {
            Value::Record { val, .. } => Display::Record {
                handle,
                len: val.len() as u64,
                fields: val
                    .iter()
                    .take(Limits::TOP.items * 5)
                    .map(|(k, v)| Field {
                        name: k.clone(),
                        value: preview(v, config, Limits::ROW),
                    })
                    .collect(),
            },
            Value::String { val, .. } => {
                let s: &str = val.as_ref();
                let mime = entry
                    .mime
                    .clone()
                    .or_else(|| mime::sniff_text(s.as_bytes()).map(str::to_string))
                    .unwrap_or_else(|| "text/plain".to_string());
                let (preview, truncated) = match s.char_indices().nth(TEXT_PREVIEW_CHARS) {
                    Some((idx, _)) => (s[..idx].to_string(), true),
                    None => (s.to_string(), false),
                };
                Display::Text {
                    handle,
                    mime,
                    len: s.len() as u64,
                    preview,
                    truncated,
                }
            }
            Value::Binary { val, .. } => {
                let bytes: &[u8] = val.as_ref();
                let mime = entry
                    .mime
                    .clone()
                    .or_else(|| mime::sniff(bytes).map(str::to_string));
                match mime {
                    Some(m) if mime::is_media(&m) => Display::Media {
                        handle,
                        mime: m,
                        size: bytes.len() as u64,
                        source: MediaSource::Memory,
                    },
                    other => Display::Binary {
                        handle,
                        size: bytes.len() as u64,
                        mime: other,
                    },
                }
            }
            Value::Custom { val, .. } => Display::Custom {
                handle,
                type_name: val.type_name(),
                preview: preview(v, config, Limits::TOP),
            },
            Value::Nothing { .. } => Display::Empty,
            other => Display::Scalar {
                value: preview(other, config, Limits::TOP),
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::record;

    fn table(n: i64) -> Value {
        let span = Span::test_data();
        Value::list(
            (0..n)
                .map(|i| {
                    Value::record(
                        record! { "i" => Value::int(i, span), "name" => Value::string(format!("r{i}"), span) },
                        span,
                    )
                })
                .collect(),
            span,
        )
    }

    fn cell(var: &str) -> Origin {
        Origin::Cell { var: var.into() }
    }

    #[test]
    fn tables_page_and_report_columns() {
        let store = HandleStore::default();
        let (h, _) = store.insert(entry_for_value(table(100), None, cell("out1")));
        match store.display(h) {
            Some(Display::Table {
                columns, len, done, ..
            }) => {
                assert_eq!(
                    columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
                    vec!["i", "name"]
                );
                assert_eq!(columns[0].ty, "int");
                assert_eq!(len, Some(100));
                assert!(done);
            }
            other => panic!("expected table, got {other:?}"),
        }
        match store.rows(h, 95, 10) {
            Response::Rows(page) => {
                assert_eq!(page.rows.len(), 5);
                assert_eq!(page.total, Some(100));
            }
            other => panic!("expected rows, got {other:?}"),
        }
    }

    #[test]
    fn mixed_column_types_widen() {
        let span = Span::test_data();
        let mut entry = Entry::new_list(cell("out1"));
        entry.push_rows([
            Value::record(record! { "a" => Value::int(1, span) }, span),
            Value::record(record! { "a" => Value::string("x", span) }, span),
        ]);
        let Content::List { columns, .. } = &entry.content else {
            panic!("list")
        };
        let ty = &columns.to_protocol()[0].ty;
        assert!(ty != "int" && ty != "string", "widened to {ty}");
    }

    #[test]
    fn follow_returns_value_and_code() {
        let store = HandleStore::default();
        let (h, _) = store.insert(entry_for_value(table(10), None, cell("out3")));
        let (v, code) = store
            .follow(h, &[PathMember::Index(4), PathMember::Name("name".into())])
            .expect("follow");
        assert_eq!(v.as_str().expect("string"), "r4");
        assert_eq!(code, "$out3 | get 4.name");

        let (col, code) = store
            .follow(h, &[PathMember::Name("i".into())])
            .expect("column");
        assert_eq!(col.as_list().expect("list").len(), 10);
        assert_eq!(code, "$out3 | get i");

        match store.follow(h, &[PathMember::Index(99)]) {
            Err(Response::Error(e)) => assert_eq!(e.kind, ErrorKind::BadPath),
            other => panic!("expected bad path, got {other:?}"),
        }
    }

    #[test]
    fn nested_follow_code_chains() {
        let store = HandleStore::default();
        let (h, _) = store.insert(entry_for_value(table(3), None, cell("out1")));
        let (row, _) = store.follow(h, &[PathMember::Index(2)]).expect("row");
        let (h2, _) = store.insert(entry_for_value(
            row,
            None,
            Origin::Follow {
                parent: h,
                path: vec![PathMember::Index(2)],
            },
        ));
        assert!(
            store
                .follow(h2, &[PathMember::Name("my col".into())])
                .is_err(),
            "missing column is an error"
        );
        assert_eq!(store.code_for(h2), "$out1 | get 2");
    }

    #[test]
    fn paths_render_as_nushell() {
        assert_eq!(
            render_path(&[
                PathMember::Name("my col".into()),
                PathMember::Index(0),
                PathMember::Name("ok_name".into()),
                PathMember::Name("42".into()),
            ]),
            r#""my col".0.ok_name."42""#
        );
    }

    #[test]
    fn binary_media_and_file_blobs() {
        let store = HandleStore::default();
        let png = vec![
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, 1, 2,
        ];
        let (h, _) = store.insert(entry_for_value(
            Value::binary(png.clone(), Span::unknown()),
            None,
            cell("out1"),
        ));
        assert!(matches!(
            store.display(h),
            Some(Display::Media { ref mime, .. }) if mime == "image/png"
        ));
        match store.blob(h, 12, 100) {
            Response::Blob(chunk) => {
                assert_eq!(chunk.bytes().expect("b64"), vec![1, 2]);
                assert_eq!(chunk.total, 14);
            }
            other => panic!("expected blob, got {other:?}"),
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("clip.bin");
        std::fs::write(&path, b"0123456789").expect("write");
        let (hf, _) = store.insert(Entry {
            content: Content::File {
                path: path.clone(),
                size: 10,
            },
            mime: Some("video/mp4".into()),
            origin: cell("out2"),
        });
        assert!(matches!(
            store.display(hf),
            Some(Display::Media {
                source: MediaSource::File { .. },
                ..
            })
        ));
        match store.blob(hf, 3, 4) {
            Response::Blob(chunk) => assert_eq!(chunk.bytes().expect("b64"), b"3456"),
            other => panic!("expected blob, got {other:?}"),
        }
    }
}
