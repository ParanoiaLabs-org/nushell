//! Protocol-level checks any kernel transport must pass.
//!
//! The suite drives a [`Client`] with [`Request`]s only, so the same checks
//! run against the in-process session today and against the WebSocket
//! server later. Run it on a fresh session: it relies on cell numbering.

use crate::session::Client;
use nu_studio_protocol::{
    CellResult, Display, ErrorKind, HandleId, MediaSource, PathMember, Preview, PrintStream,
    Request, Response,
};
use std::fmt::Write as _;

#[derive(Debug, Clone)]
pub struct Outcome {
    pub name: &'static str,
    pub passed: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub outcomes: Vec<Outcome>,
}

impl Report {
    pub fn passed(&self) -> usize {
        self.outcomes.iter().filter(|o| o.passed).count()
    }

    pub fn failed(&self) -> Vec<&Outcome> {
        self.outcomes.iter().filter(|o| !o.passed).collect()
    }

    pub fn all_passed(&self) -> bool {
        self.failed().is_empty()
    }

    pub fn summary(&self) -> String {
        let mut s = format!("{}/{} passed\n", self.passed(), self.outcomes.len());
        for o in &self.outcomes {
            let mark = if o.passed { "ok  " } else { "FAIL" };
            let _ = write!(s, "{mark} {}", o.name);
            if !o.passed {
                let _ = write!(s, ": {}", o.detail);
            }
            s.push('\n');
        }
        s
    }
}

type Check = Result<(), String>;

struct Ctx<'a> {
    client: &'a dyn Client,
    n: u32,
}

impl Ctx<'_> {
    fn run(&mut self, source: &str) -> Result<CellResult, String> {
        self.n += 1;
        match self.client.call(Request::RunCell {
            cell: format!("c{}", self.n),
            source: source.to_string(),
        }) {
            Response::CellDone(r) => Ok(r),
            other => Err(format!("RunCell answered {other:?}")),
        }
    }

    fn ok(&mut self, source: &str) -> Result<CellResult, String> {
        let r = self.run(source)?;
        if let Display::Error { diagnostic } = &r.display {
            return Err(format!("`{source}` failed: {}", diagnostic.message));
        }
        Ok(r)
    }
}

fn int_of(d: &Display) -> Result<i64, String> {
    match d {
        Display::Scalar {
            value: Preview::Int { v },
        } => Ok(*v),
        other => Err(format!("expected an int, got {other:?}")),
    }
}

fn handle_of(d: &Display) -> Result<HandleId, String> {
    d.handle()
        .ok_or_else(|| format!("expected a handle, got {d:?}"))
}

fn field_int(p: &Preview, name: &str) -> Result<i64, String> {
    match p {
        Preview::Record { fields, .. } => fields
            .iter()
            .find(|f| f.name == name)
            .and_then(|f| match f.value {
                Preview::Int { v } => Some(v),
                _ => None,
            })
            .ok_or_else(|| format!("no int field {name} in {p:?}")),
        other => Err(format!("expected a record row, got {other:?}")),
    }
}

fn scalars_and_bindings(c: &mut Ctx) -> Check {
    let a = c.ok("1 + 2")?;
    if int_of(&a.display)? != 3 {
        return Err(format!("1 + 2 gave {:?}", a.display));
    }
    let var = a.var.ok_or("no variable bound for a scalar result")?;
    let b = c.ok(&format!("${var} * 10"))?;
    match int_of(&b.display)? {
        30 => Ok(()),
        v => Err(format!("${var} * 10 gave {v}")),
    }
}

fn tables_page(c: &mut Ctx) -> Check {
    let r = c.ok("0..9999 | each {|i| {i: $i, sq: ($i * $i)}}")?;
    let Display::Table {
        handle,
        columns,
        len,
        done,
    } = &r.display
    else {
        return Err(format!("expected a table, got {:?}", r.display));
    };
    let names: Vec<_> = columns
        .iter()
        .map(|c| (c.name.as_str(), c.ty.as_str()))
        .collect();
    if names != [("i", "int"), ("sq", "int")] || *len != Some(10_000) || !done {
        return Err(format!("columns {names:?}, len {len:?}, done {done}"));
    }
    match c.client.call(Request::Rows {
        handle: *handle,
        start: 9_995,
        count: 10,
    }) {
        Response::Rows(page) if page.rows.len() == 5 && page.total == Some(10_000) => {
            match field_int(&page.rows[0], "i")? {
                9_995 => Ok(()),
                v => Err(format!("row 9995 has i = {v}")),
            }
        }
        other => Err(format!("rows answered {other:?}")),
    }
}

fn follow_writes_code_that_reproduces(c: &mut Ctx) -> Check {
    let r = c.ok("0..99 | each {|i| {i: $i, sq: ($i * $i)}}")?;
    let var = r.var.clone().ok_or("table result got no variable")?;
    let handle = handle_of(&r.display)?;
    let followed = match c.client.call(Request::Follow {
        handle,
        path: vec![PathMember::Index(42), PathMember::Name("sq".into())],
    }) {
        Response::Followed(f) => f,
        other => return Err(format!("follow answered {other:?}")),
    };
    if int_of(&followed.display)? != 1764 {
        return Err(format!("42.sq gave {:?}", followed.display));
    }
    let expected = format!("${var} | get 42.sq");
    if followed.code != expected {
        return Err(format!(
            "code was {:?}, expected {expected:?}",
            followed.code
        ));
    }
    let again = c.ok(&followed.code)?;
    match int_of(&again.display)? {
        1764 => Ok(()),
        v => Err(format!("running the code gave {v}")),
    }
}

fn records(c: &mut Ctx) -> Check {
    let r = c.ok("{a: 1, b: 'x', c: [1 2 3]}")?;
    let Display::Record { handle, len, .. } = &r.display else {
        return Err(format!("expected a record, got {:?}", r.display));
    };
    if *len != 3 {
        return Err(format!("len {len}"));
    }
    match c.client.call(Request::Rows {
        handle: *handle,
        start: 1,
        count: 5,
    }) {
        Response::Rows(page) if page.rows.len() == 2 && page.total == Some(3) => Ok(()),
        other => Err(format!("rows answered {other:?}")),
    }
}

fn lists_of_scalars(c: &mut Ctx) -> Check {
    let r = c.ok("[1 'a' 2.5]")?;
    match r.display {
        Display::List {
            len: Some(3),
            done: true,
            ..
        } => Ok(()),
        other => Err(format!("expected a 3-item list, got {other:?}")),
    }
}

fn text_mime_from_metadata(c: &mut Ctx) -> Check {
    let r = c.ok("'# Title' | metadata set --content-type text/markdown")?;
    match &r.display {
        Display::Text { mime, preview, .. } if mime == "text/markdown" && preview == "# Title" => {
            Ok(())
        }
        other => Err(format!("expected markdown text, got {other:?}")),
    }
}

fn svg_is_sniffed(c: &mut Ctx) -> Check {
    let r = c.ok(r#"'<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"></svg>'"#)?;
    match &r.display {
        Display::Text { mime, .. } if mime == "image/svg+xml" => Ok(()),
        other => Err(format!("expected svg text, got {other:?}")),
    }
}

fn binary_media_in_memory(c: &mut Ctx) -> Check {
    let r = c.ok("0x[89504E470D0A1A0A0000000D49484452]")?;
    let Display::Media {
        handle,
        mime,
        size,
        source: MediaSource::Memory,
    } = &r.display
    else {
        return Err(format!("expected in-memory media, got {:?}", r.display));
    };
    if mime != "image/png" || *size != 16 {
        return Err(format!("mime {mime}, size {size}"));
    }
    match c.client.call(Request::Blob {
        handle: *handle,
        start: 0,
        len: 4,
    }) {
        Response::Blob(chunk) => match chunk.bytes() {
            Ok(b) if b == [0x89, b'P', b'N', b'G'] => Ok(()),
            other => Err(format!("blob bytes {other:?}")),
        },
        other => Err(format!("blob answered {other:?}")),
    }
}

fn file_media_stays_on_disk(c: &mut Ctx) -> Check {
    let dir = std::env::temp_dir().join(format!(
        "nu-studio-conformance-{}-{}",
        std::process::id(),
        c.n
    ));
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join("clip.mp4");
    let mut mp4 = vec![
        0, 0, 0, 0x18, b'f', b't', b'y', b'p', b'i', b's', b'o', b'm',
    ];
    mp4.extend(std::iter::repeat_n(0u8, 1000));
    std::fs::write(&path, &mp4).map_err(|e| e.to_string())?;
    let quoted = serde_json::to_string(&path.display().to_string()).map_err(|e| e.to_string())?;
    let result = (|| {
        let r = c.ok(&format!("open {quoted}"))?;
        let Display::Media {
            handle,
            mime,
            size,
            source: MediaSource::File { .. },
        } = &r.display
        else {
            return Err(format!("expected file-backed media, got {:?}", r.display));
        };
        if mime != "video/mp4" || *size != mp4.len() as u64 {
            return Err(format!("mime {mime}, size {size}"));
        }
        match c.client.call(Request::Blob {
            handle: *handle,
            start: 4,
            len: 4,
        }) {
            Response::Blob(chunk) if chunk.bytes().ok().as_deref() == Some(b"ftyp") => Ok(()),
            other => Err(format!("blob answered {other:?}")),
        }
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn parse_errors_point_into_the_cell(c: &mut Ctx) -> Check {
    let r = c.run("let x = 1\nls | where")?;
    match &r.display {
        Display::Error { diagnostic } if r.var.is_none() => match diagnostic.labels.first() {
            Some(l) if l.line == 2 => Ok(()),
            other => Err(format!("label {other:?} in {}", diagnostic.rendered)),
        },
        other => Err(format!("expected a parse error, got {other:?}")),
    }
}

fn runtime_errors(c: &mut Ctx) -> Check {
    let r = c.run("error make {msg: 'boom'}")?;
    match &r.display {
        Display::Error { diagnostic } if diagnostic.message.contains("boom") => Ok(()),
        other => Err(format!("expected boom, got {other:?}")),
    }
}

fn errors_inside_streams(c: &mut Ctx) -> Check {
    let r = c.run("1..5 | each {|i| if $i == 3 { error make {msg: 'three'} } else { $i } }")?;
    match &r.display {
        Display::Error { diagnostic } if diagnostic.message.contains("three") => Ok(()),
        other => Err(format!("expected the stream's error, got {other:?}")),
    }
}

fn prints_are_captured(c: &mut Ctx) -> Check {
    let r = c.ok("print 'hello'; print -e 'warn'; 5")?;
    if int_of(&r.display)? != 5 {
        return Err(format!("result {:?}", r.display));
    }
    let out: Vec<_> = r
        .prints
        .iter()
        .map(|p| (p.stream, p.text.as_str()))
        .collect();
    if out
        == [
            (PrintStream::Stdout, "hello\n"),
            (PrintStream::Stderr, "warn\n"),
        ]
    {
        Ok(())
    } else {
        Err(format!("prints {out:?}"))
    }
}

fn env_and_defs_persist(c: &mut Ctx) -> Check {
    c.ok("$env.STUDIO_CONFORMANCE = 'yes'")?;
    let r = c.ok("$env.STUDIO_CONFORMANCE")?;
    match &r.display {
        Display::Text { preview, .. } if preview == "yes" => {}
        other => return Err(format!("env var gave {other:?}")),
    }
    c.ok("def twice [x: int] { $x * 2 }")?;
    let r = c.ok("twice 21")?;
    match int_of(&r.display)? {
        42 => Ok(()),
        v => Err(format!("twice 21 gave {v}")),
    }
}

fn externals_are_captured(c: &mut Ctx) -> Check {
    let r = c.ok("^echo studio")?;
    match &r.display {
        Display::Text { preview, .. } if preview.trim_end() == "studio" => Ok(()),
        other => Err(format!("expected echo's output, got {other:?}")),
    }
}

fn check_without_running(c: &mut Ctx) -> Check {
    match c.client.call(Request::Check {
        source: "[1 2 3] | math sum".into(),
    }) {
        Response::Checked(r) if r.ok => {}
        other => return Err(format!("good source: {other:?}")),
    }
    match c.client.call(Request::Check {
        source: "ls | where".into(),
    }) {
        Response::Checked(r) if !r.ok && !r.diagnostics.is_empty() => {}
        other => return Err(format!("bad source: {other:?}")),
    }
    // Checking must not run anything or bind variables.
    match c.client.call(Request::Check {
        source: "$env.STUDIO_CHECKED = 1".into(),
    }) {
        Response::Checked(r) if r.ok => {}
        other => return Err(format!("assignment check: {other:?}")),
    }
    let r = c.run("$env.STUDIO_CHECKED? | default 'unset'")?;
    match &r.display {
        Display::Text { preview, .. } if preview == "unset" => Ok(()),
        other => Err(format!("check ran the code: {other:?}")),
    }
}

fn handles_can_be_dropped(c: &mut Ctx) -> Check {
    let r = c.ok("[[a]; [1] [2]]")?;
    let h = handle_of(&r.display)?;
    let followed = match c.client.call(Request::Follow {
        handle: h,
        path: vec![PathMember::Index(1)],
    }) {
        Response::Followed(f) => f,
        other => return Err(format!("follow answered {other:?}")),
    };
    let fh = followed.handle.ok_or("a record follow got no handle")?;
    if c.client.call(Request::DropHandle { handle: fh }) != Response::Ok {
        return Err("drop failed".into());
    }
    match c.client.call(Request::Schema { handle: fh }) {
        Response::Error(e) if e.kind == ErrorKind::UnknownHandle => Ok(()),
        other => Err(format!("schema after drop answered {other:?}")),
    }
}

fn nothing_is_empty(c: &mut Ctx) -> Check {
    let r = c.ok("null")?;
    match (&r.display, &r.var) {
        (Display::Empty, None) => Ok(()),
        other => Err(format!("null gave {other:?}")),
    }
}

fn cells_are_listed(c: &mut Ctx) -> Check {
    match c.client.call(Request::ListCells) {
        Response::Cells { cells } if cells.len() as u32 == c.n => Ok(()),
        Response::Cells { cells } => Err(format!("{} cells listed, {} run", cells.len(), c.n)),
        other => Err(format!("list answered {other:?}")),
    }
}

/// Run every check against a fresh client.
pub fn run(client: &dyn Client) -> Report {
    type CheckFn = fn(&mut Ctx) -> Check;
    let checks: &[(&'static str, CheckFn)] = &[
        ("scalars and $outN bindings", scalars_and_bindings),
        ("tables page by handle", tables_page),
        (
            "follow writes code that reproduces",
            follow_writes_code_that_reproduces,
        ),
        ("records page as name/value", records),
        ("lists of scalars", lists_of_scalars),
        ("text MIME from metadata", text_mime_from_metadata),
        ("SVG is sniffed", svg_is_sniffed),
        ("binary media in memory", binary_media_in_memory),
        ("file media stays on disk", file_media_stays_on_disk),
        (
            "parse errors point into the cell",
            parse_errors_point_into_the_cell,
        ),
        ("runtime errors", runtime_errors),
        ("errors inside streams", errors_inside_streams),
        ("prints are captured", prints_are_captured),
        ("env and defs persist", env_and_defs_persist),
        ("externals are captured", externals_are_captured),
        ("check without running", check_without_running),
        ("handles can be dropped", handles_can_be_dropped),
        ("nothing is empty", nothing_is_empty),
        ("cells are listed", cells_are_listed),
    ];
    let mut ctx = Ctx { client, n: 0 };
    let mut report = Report::default();
    for (name, check) in checks {
        let (passed, detail) = match check(&mut ctx) {
            Ok(()) => (true, String::new()),
            Err(e) => (false, e),
        };
        report.outcomes.push(Outcome {
            name,
            passed,
            detail,
        });
    }
    report
}
