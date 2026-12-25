//! The notebook file: plain source with `# %%` cell markers.
//!
//! ```text
//! # %% md Load the logs
//! # Logs come from the build server.
//! # %%
//! open build.log | lines | parse "{level} {msg}"
//! # %% nix
//! (import <nixpkgs> {}).hello.version
//! ```
//!
//! A marker line is `# %%`, optionally followed by a cell kind (`nu`, `md`,
//! `nix` or `rust`) and a title. Any other text after `# %%` is the title of
//! a Nushell cell. Text before the first
//! marker is kept as a preamble. A file with only Nushell and markdown cells
//! is a valid Nushell script, because markers and markdown are comments.
//!
//! Parsing then printing gives back the exact original text.

use serde::{Deserialize, Serialize};

const MARKER: &str = "# %%";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CellKind {
    Nu,
    Markdown,
    Nix,
    Rust,
    Other(String),
}

impl CellKind {
    fn from_word(word: &str) -> Option<Self> {
        Some(match word {
            "" => return None,
            "nu" | "nushell" => CellKind::Nu,
            "md" | "markdown" => CellKind::Markdown,
            "nix" => CellKind::Nix,
            "rust" | "rs" => CellKind::Rust,
            other => CellKind::Other(other.to_string()),
        })
    }

    pub fn word(&self) -> &str {
        match self {
            CellKind::Nu => "nu",
            CellKind::Markdown => "md",
            CellKind::Nix => "nix",
            CellKind::Rust => "rust",
            CellKind::Other(w) => w,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cell {
    pub kind: CellKind,
    pub title: Option<String>,
    /// The marker line as written, without its line ending.
    pub marker: String,
    /// Everything after the marker line up to the next marker, line endings
    /// included.
    pub source: String,
}

impl Cell {
    pub fn new(kind: CellKind, title: Option<String>, source: impl Into<String>) -> Self {
        let mut marker = MARKER.to_string();
        if kind != CellKind::Nu || title.is_some() {
            marker.push(' ');
            marker.push_str(kind.word());
        }
        if let Some(t) = &title {
            marker.push(' ');
            marker.push_str(t);
        }
        let mut source = source.into();
        if !source.is_empty() && !source.ends_with('\n') {
            source.push('\n');
        }
        Cell {
            kind,
            title,
            marker,
            source,
        }
    }

    /// The code to run, without trailing blank lines.
    pub fn code(&self) -> &str {
        self.body().trim_end()
    }

    /// For markdown cells: the text with the leading `# ` of each line
    /// removed.
    pub fn markdown(&self) -> String {
        self.body()
            .lines()
            .map(|l| {
                l.strip_prefix("# ")
                    .or_else(|| l.strip_prefix('#'))
                    .unwrap_or(l)
            })
            .collect::<Vec<_>>()
            .join("\n")
            .trim_end()
            .to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Notebook {
    pub preamble: String,
    pub cells: Vec<Cell>,
}

fn parse_marker(line: &str) -> Option<(CellKind, Option<String>)> {
    let rest = line.strip_prefix(MARKER)?;
    if !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        return None;
    }
    let rest = rest.trim();
    let (word, title) = match rest.split_once(char::is_whitespace) {
        Some((w, t)) => (w, Some(t.trim().to_string()).filter(|t| !t.is_empty())),
        None => (rest, None),
    };
    // Only a known kind word sets the kind; any other text is the title of
    // a Nushell cell, so `# %% Load the logs` reads the way it looks.
    match CellKind::from_word(word) {
        Some(CellKind::Other(_)) => Some((
            CellKind::Nu,
            Some(rest.to_string()).filter(|t| !t.is_empty()),
        )),
        Some(kind) => Some((kind, title)),
        None => Some((CellKind::Nu, title)),
    }
}

impl Notebook {
    pub fn parse(text: &str) -> Self {
        let mut nb = Notebook::default();
        let mut current: Option<Cell> = None;
        for line in text.split_inclusive('\n') {
            let bare = line.trim_end_matches(['\n', '\r']);
            if let Some((kind, title)) = parse_marker(bare) {
                if let Some(cell) = current.take() {
                    nb.cells.push(cell);
                }
                current = Some(Cell {
                    kind,
                    title,
                    marker: line.to_string(),
                    source: String::new(),
                });
                continue;
            }
            match &mut current {
                Some(cell) => cell.source.push_str(line),
                None => nb.preamble.push_str(line),
            }
        }
        if let Some(cell) = current {
            nb.cells.push(cell);
        }
        // Marker lines keep their own line ending inside `marker` while
        // parsing; split it back off so `marker` is the bare line.
        for cell in &mut nb.cells {
            let ending_len = cell.marker.len() - cell.marker.trim_end_matches(['\n', '\r']).len();
            let ending = cell.marker.split_off(cell.marker.len() - ending_len);
            cell.source.insert_str(0, &ending);
        }
        nb
    }

    pub fn render(&self) -> String {
        let mut out = self.preamble.clone();
        let last = self.cells.len().saturating_sub(1);
        for (i, cell) in self.cells.iter().enumerate() {
            out.push_str(&cell.marker);
            // Parsed cells carry the line ending after their marker at the
            // start of `source`; a cell built in code has none stored. A
            // parsed marker on the file's last line has neither.
            let has_ending = cell.source.starts_with('\n') || cell.source.starts_with("\r\n");
            if !has_ending && (!cell.source.is_empty() || i != last) {
                out.push('\n');
            }
            out.push_str(&cell.source);
        }
        out
    }
}

impl Cell {
    /// The cell's body without the line ending that follows the marker.
    pub fn body(&self) -> &str {
        self.source
            .strip_prefix("\r\n")
            .or_else(|| self.source.strip_prefix('\n'))
            .unwrap_or(&self.source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "#!/usr/bin/env nu\n# %% md Load the logs\n# Logs come from the build server.\n# %%\nopen build.log | lines\n\n# %% nix\n(import <nixpkgs> {}).hello.version\n# %% rust parse helper\nfn f() {}\n";

    #[test]
    fn parses_kinds_titles_and_preamble() {
        let nb = Notebook::parse(SAMPLE);
        assert_eq!(nb.preamble, "#!/usr/bin/env nu\n");
        let kinds: Vec<_> = nb.cells.iter().map(|c| c.kind.clone()).collect();
        assert_eq!(
            kinds,
            vec![
                CellKind::Markdown,
                CellKind::Nu,
                CellKind::Nix,
                CellKind::Rust
            ]
        );
        assert_eq!(nb.cells[0].title.as_deref(), Some("Load the logs"));
        assert_eq!(nb.cells[3].title.as_deref(), Some("parse helper"));
        assert_eq!(nb.cells[1].body().trim_end(), "open build.log | lines");
        assert_eq!(nb.cells[0].markdown(), "Logs come from the build server.");
    }

    #[test]
    fn round_trips_exactly() {
        for text in [
            SAMPLE,
            "",
            "no markers at all\n",
            "# %%\n",
            "# %%",
            "# %%\r\nls\r\n# %% md\r\n# hi\r\n",
            "# %%x is not a marker\n# %% nu\nls",
        ] {
            assert_eq!(Notebook::parse(text).render(), text, "for {text:?}");
        }
    }

    #[test]
    fn unknown_words_are_titles_of_nushell_cells() {
        let nb = Notebook::parse("# %% Use the previous result\n$out1\n# %% Markdown text\n1\n");
        assert_eq!(nb.cells[0].kind, CellKind::Nu);
        assert_eq!(
            nb.cells[0].title.as_deref(),
            Some("Use the previous result")
        );
        assert_eq!(nb.cells[1].kind, CellKind::Nu);
        assert_eq!(nb.cells[1].title.as_deref(), Some("Markdown text"));
    }

    #[test]
    fn marker_needs_space_or_end() {
        let nb = Notebook::parse("# %%x\n# %% nu\nls\n");
        assert_eq!(nb.preamble, "# %%x\n");
        assert_eq!(nb.cells.len(), 1);
    }

    #[test]
    fn cells_built_in_code_render_as_markers() {
        let nb = Notebook {
            preamble: String::new(),
            cells: vec![
                Cell::new(CellKind::Nu, None, "ls"),
                Cell::new(CellKind::Nix, Some("version".into()), "1 + 1"),
            ],
        };
        let text = nb.render();
        assert_eq!(text, "# %%\nls\n# %% nix version\n1 + 1\n");
        let back = Notebook::parse(&text);
        assert_eq!(back.cells[1].kind, CellKind::Nix);
        assert_eq!(back.cells[1].body(), "1 + 1\n");
    }
}
