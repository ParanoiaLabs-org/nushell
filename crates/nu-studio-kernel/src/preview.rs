//! Bounded, display-ready renderings of Nushell values.

use crate::mime;
use nu_protocol::{Config, Value};
use nu_studio_protocol::{Field, Preview};

/// How much of a value a preview may show.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Nesting depth before lists and records collapse to a count.
    pub depth: usize,
    /// Items shown per list or record.
    pub items: usize,
    /// Characters shown per string.
    pub chars: usize,
}

impl Limits {
    /// For one row of a table or one item of a list.
    pub const ROW: Limits = Limits {
        depth: 2,
        items: 8,
        chars: 256,
    };
    /// For a cell's top-level result.
    pub const TOP: Limits = Limits {
        depth: 3,
        items: 20,
        chars: 4096,
    };
}

pub fn preview(value: &Value, config: &Config, limits: Limits) -> Preview {
    preview_at(value, config, limits, 0)
}

fn truncate(s: &str, chars: usize) -> (String, bool) {
    match s.char_indices().nth(chars) {
        Some((idx, _)) => (s[..idx].to_string(), true),
        None => (s.to_string(), false),
    }
}

fn preview_at(value: &Value, config: &Config, limits: Limits, depth: usize) -> Preview {
    match value {
        Value::Nothing { .. } => Preview::Nothing,
        Value::Bool { val, .. } => Preview::Bool { v: *val },
        Value::Int { val, .. } => Preview::Int { v: *val },
        Value::Float { val, .. } => Preview::Float { v: *val },
        Value::Filesize { val, .. } => Preview::Filesize {
            bytes: val.get(),
            text: value.to_abbreviated_string(config),
        },
        Value::Duration { val, .. } => Preview::Duration {
            nanos: *val,
            text: value.to_abbreviated_string(config),
        },
        Value::Date { val, .. } => Preview::Date {
            rfc3339: val.to_rfc3339(),
            text: value.to_abbreviated_string(config),
        },
        Value::String { val, .. } => {
            let s: &str = val.as_ref();
            let (text, truncated) = truncate(s, limits.chars);
            Preview::String {
                text,
                len: s.len() as u64,
                truncated,
            }
        }
        Value::Binary { val, .. } => {
            let bytes: &[u8] = val.as_ref();
            Preview::Binary {
                len: bytes.len() as u64,
                mime: mime::sniff(bytes).map(str::to_string),
            }
        }
        Value::Record { val, .. } => {
            let total = val.len() as u64;
            let fields = if depth >= limits.depth {
                Vec::new()
            } else {
                val.iter()
                    .take(limits.items)
                    .map(|(k, v)| Field {
                        name: k.clone(),
                        value: preview_at(v, config, limits, depth + 1),
                    })
                    .collect()
            };
            Preview::Record { fields, total }
        }
        Value::List { vals, .. } => {
            let total = vals.len() as u64;
            let items = if depth >= limits.depth {
                Vec::new()
            } else {
                vals.iter()
                    .take(limits.items)
                    .map(|v| preview_at(v, config, limits, depth + 1))
                    .collect()
            };
            Preview::List { items, total }
        }
        Value::Custom { val, .. } => Preview::Custom {
            type_name: val.type_name(),
            text: truncate(&value.to_abbreviated_string(config), limits.chars).0,
        },
        Value::Error { error, .. } => Preview::Error {
            message: error.to_string(),
        },
        Value::Glob { .. }
        | Value::Range { .. }
        | Value::Closure { .. }
        | Value::CellPath { .. } => Preview::Other {
            ty: value.get_type().to_string(),
            text: truncate(&value.to_abbreviated_string(config), limits.chars).0,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nu_protocol::{Span, record};

    #[test]
    fn nested_values_are_cut_at_the_limits() {
        let config = Config::default();
        let span = Span::test_data();
        let inner = Value::list((0..50).map(|i| Value::int(i, span)).collect(), span);
        let v = Value::record(
            record! { "a" => Value::string("x".repeat(1000), span), "b" => inner },
            span,
        );
        let limits = Limits {
            depth: 2,
            items: 3,
            chars: 10,
        };
        match preview(&v, &config, limits) {
            Preview::Record { fields, total } => {
                assert_eq!(total, 2);
                match &fields[0].value {
                    Preview::String {
                        text,
                        len,
                        truncated,
                    } => {
                        assert_eq!(text.len(), 10);
                        assert_eq!(*len, 1000);
                        assert!(truncated);
                    }
                    other => panic!("expected string, got {other:?}"),
                }
                match &fields[1].value {
                    Preview::List { items, total } => {
                        assert_eq!(items.len(), 3);
                        assert_eq!(*total, 50);
                    }
                    other => panic!("expected list, got {other:?}"),
                }
            }
            other => panic!("expected record, got {other:?}"),
        }
    }

    #[test]
    fn truncation_respects_char_boundaries() {
        let (s, cut) = truncate("héllo wörld", 2);
        assert_eq!(s, "hé");
        assert!(cut);
    }
}
