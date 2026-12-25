//! Nushell errors as protocol [`Diagnostic`]s, with positions inside the
//! cell that caused them.

use nu_protocol::{
    engine::{Stack, StateWorkingSet},
    format_cli_error,
};
use nu_studio_protocol::{Diagnostic, Label, Severity};

/// Where a cell's source sits in the engine's global span space.
#[derive(Debug, Clone, Copy)]
pub struct CellSource<'a> {
    pub base: usize,
    pub text: &'a str,
}

impl CellSource<'_> {
    fn locate(&self, global: usize, len: usize) -> Option<Label> {
        let start = global.checked_sub(self.base)?;
        if start > self.text.len() {
            return None;
        }
        let end = (start + len).min(self.text.len());
        let before = &self.text.as_bytes()[..start];
        let line = before.iter().filter(|b| **b == b'\n').count() as u32 + 1;
        let line_start = before
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |i| i + 1);
        let column = String::from_utf8_lossy(&before[line_start..])
            .chars()
            .count() as u32
            + 1;
        Some(Label {
            text: None,
            line,
            column,
            start: start as u32,
            end: end as u32,
        })
    }
}

pub fn from_miette(
    stack: Option<&Stack>,
    working_set: &StateWorkingSet,
    error: &dyn miette::Diagnostic,
    cell: Option<CellSource<'_>>,
) -> Diagnostic {
    let severity = match error.severity() {
        Some(miette::Severity::Warning) => Severity::Warning,
        Some(miette::Severity::Advice) => Severity::Advice,
        Some(miette::Severity::Error) | None => Severity::Error,
    };
    let labels = error
        .labels()
        .map(|labels| {
            labels
                .filter_map(|l| {
                    let mut label = cell?.locate(l.offset(), l.len())?;
                    label.text = l.label().map(str::to_string);
                    Some(label)
                })
                .collect()
        })
        .unwrap_or_default();
    Diagnostic {
        code: error.code().map(|c| c.to_string()),
        message: error.to_string(),
        severity,
        help: error.help().map(|h| h.to_string()),
        labels,
        rendered: format_cli_error(stack, working_set, error, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_offsets_map_to_cell_lines_and_columns() {
        let cell = CellSource {
            base: 100,
            text: "ls\n| where size > 1é\n| first",
        };
        let label = cell.locate(100 + 3 + 8, 5).expect("inside the cell");
        assert_eq!((label.line, label.column), (2, 9));
        assert_eq!((label.start, label.end), (11, 16));
        assert!(cell.locate(50, 1).is_none(), "before the cell");
        assert!(cell.locate(10_000, 1).is_none(), "after the cell");
    }
}
