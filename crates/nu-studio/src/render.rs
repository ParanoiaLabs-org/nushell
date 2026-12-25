//! Plain-text rendering of cell results, for the headless runner.

use nu_studio_kernel::Client;
use nu_studio_protocol::{Display, MediaSource, Preview, Request, Response};
use std::fmt::Write as _;

/// Rows of a table shown by the runner before "… N more".
const TABLE_ROWS: u32 = 10;
const TEXT_CHARS: usize = 2000;

pub fn preview_text(p: &Preview) -> String {
    match p {
        Preview::Nothing => String::new(),
        Preview::Bool { v } => v.to_string(),
        Preview::Int { v } => v.to_string(),
        Preview::Float { v } => v.to_string(),
        Preview::Filesize { text, .. }
        | Preview::Duration { text, .. }
        | Preview::Date { text, .. }
        | Preview::Other { text, .. }
        | Preview::Custom { text, .. } => text.clone(),
        Preview::String {
            text, truncated, ..
        } => {
            if *truncated {
                format!("{text}…")
            } else {
                text.clone()
            }
        }
        Preview::Binary { len, mime } => match mime {
            Some(m) => format!("<{m}, {len} bytes>"),
            None => format!("<binary, {len} bytes>"),
        },
        Preview::Record { total, .. } => format!("{{record {total} fields}}"),
        Preview::List { total, .. } => format!("[list {total} items]"),
        Preview::Error { message } => format!("error: {message}"),
    }
}

fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

fn grid(headers: &[String], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if let Some(w) = widths.get_mut(i) {
                *w = (*w).max(cell.chars().count().min(40));
            }
        }
    }
    let line = |cells: &[String]| {
        cells
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let c: String = c.chars().take(40).collect();
                format!("{c:<w$}", w = widths.get(i).copied().unwrap_or(0))
            })
            .collect::<Vec<_>>()
            .join(" | ")
    };
    let mut out = line(headers);
    out.push('\n');
    out.push_str(
        &widths
            .iter()
            .map(|w| "-".repeat(*w))
            .collect::<Vec<_>>()
            .join("-|-"),
    );
    for row in rows {
        out.push('\n');
        out.push_str(&line(row));
    }
    out
}

pub fn display_text(client: &dyn Client, display: &Display) -> String {
    match display {
        Display::Empty => String::new(),
        Display::Scalar { value } => preview_text(value),
        Display::Text {
            mime,
            preview,
            truncated,
            len,
            ..
        } => {
            let mut s: String = preview.chars().take(TEXT_CHARS).collect();
            if *truncated || preview.chars().count() > TEXT_CHARS {
                let _ = write!(s, "\n… ({} total)", human_bytes(*len));
            }
            if mime != "text/plain" {
                s = format!("[{mime}]\n{s}");
            }
            s
        }
        Display::Record { fields, len, .. } => {
            let rows: Vec<Vec<String>> = fields
                .iter()
                .map(|f| vec![f.name.clone(), preview_text(&f.value)])
                .collect();
            let mut s = grid(&["field".into(), "value".into()], &rows);
            if *len as usize > fields.len() {
                let _ = write!(s, "\n… {} more fields", *len as usize - fields.len());
            }
            s
        }
        Display::Table {
            handle,
            columns,
            len,
            ..
        } => {
            let headers: Vec<String> = columns.iter().map(|c| c.name.clone()).collect();
            let rows = match client.call(Request::Rows {
                handle: *handle,
                start: 0,
                count: TABLE_ROWS,
            }) {
                Response::Rows(page) => page
                    .rows
                    .iter()
                    .map(|row| match row {
                        Preview::Record { fields, .. } => headers
                            .iter()
                            .map(|h| {
                                fields
                                    .iter()
                                    .find(|f| &f.name == h)
                                    .map(|f| preview_text(&f.value))
                                    .unwrap_or_default()
                            })
                            .collect(),
                        other => vec![preview_text(other)],
                    })
                    .collect(),
                _ => Vec::new(),
            };
            let shown = rows.len() as u64;
            let mut s = grid(&headers, &rows);
            match len {
                Some(n) if *n > shown => {
                    let _ = write!(s, "\n… {} more rows", n - shown);
                }
                None => s.push_str("\n… (still streaming)"),
                _ => {}
            }
            s
        }
        Display::List { handle, len, .. } => {
            let items = match client.call(Request::Rows {
                handle: *handle,
                start: 0,
                count: TABLE_ROWS,
            }) {
                Response::Rows(page) => page.rows.iter().map(preview_text).collect::<Vec<_>>(),
                _ => Vec::new(),
            };
            let mut s = items
                .iter()
                .enumerate()
                .map(|(i, v)| format!("{i}: {v}"))
                .collect::<Vec<_>>()
                .join("\n");
            if let Some(n) = len
                && *n > items.len() as u64
            {
                let _ = write!(s, "\n… {} more items", n - items.len() as u64);
            }
            s
        }
        Display::Media {
            mime, size, source, ..
        } => match source {
            MediaSource::File { path } => format!("[{mime}, {}] {path}", human_bytes(*size)),
            MediaSource::Memory => format!("[{mime}, {}]", human_bytes(*size)),
        },
        Display::Binary { size, mime, .. } => match mime {
            Some(m) => format!("[binary {m}, {}]", human_bytes(*size)),
            None => format!("[binary, {}]", human_bytes(*size)),
        },
        Display::Custom {
            type_name, preview, ..
        } => format!("[{type_name}] {}", preview_text(preview)),
        Display::Error { diagnostic } => diagnostic.rendered.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_read_like_people_write_them() {
        assert_eq!(human_bytes(900), "900 B");
        assert_eq!(human_bytes(1536), "1.5 KiB");
        assert_eq!(human_bytes(5 * 1024 * 1024), "5.0 MiB");
    }

    #[test]
    fn grids_align_columns() {
        let g = grid(
            &["a".into(), "bb".into()],
            &[vec!["xyz".into(), "1".into()]],
        );
        assert_eq!(g, "a   | bb\n----|---\nxyz | 1 ");
    }
}
