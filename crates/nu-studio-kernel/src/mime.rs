//! Working out what kind of media a value holds.
//!
//! Order of trust: the pipeline's `content_type` metadata (set by `open`,
//! `http get` and `metadata set --content-type`), then the bytes' magic
//! numbers, then the file extension.

use std::path::Path;

/// MIME type from the leading bytes of binary data.
pub fn sniff(bytes: &[u8]) -> Option<&'static str> {
    // Text formats first: `infer` calls any `<?xml` document text/xml,
    // which would hide SVG.
    sniff_text(bytes).or_else(|| infer::get(bytes).map(|t| t.mime_type()))
}

/// Text formats that `infer` doesn't know, recognised by how they start.
pub fn sniff_text(bytes: &[u8]) -> Option<&'static str> {
    let head = &bytes[..bytes.len().min(512)];
    let head = String::from_utf8_lossy(head);
    let start = head.trim_start_matches('\u{feff}').trim_start();
    let lower = start.to_ascii_lowercase();
    if lower.starts_with("<svg") || (lower.starts_with("<?xml") && lower.contains("<svg")) {
        Some("image/svg+xml")
    } else if lower.starts_with("<!doctype html") || lower.starts_with("<html") {
        Some("text/html")
    } else {
        None
    }
}

pub fn from_path(path: &Path) -> Option<String> {
    mime_guess::from_path(path)
        .first()
        .map(|m| m.essence_str().to_string())
}

/// The best guess at a MIME type, or `None` when nothing says anything.
pub fn classify(content_type: Option<&str>, head: &[u8], path: Option<&Path>) -> Option<String> {
    if let Some(ct) = content_type {
        let essence = ct.split(';').next().unwrap_or(ct).trim();
        if !essence.is_empty() && essence != "application/octet-stream" {
            return Some(essence.to_string());
        }
    }
    if let Some(m) = sniff(head) {
        return Some(m.to_string());
    }
    path.and_then(from_path)
}

/// Types a client shows as media rather than as a hex dump.
pub fn is_media(mime: &str) -> bool {
    mime.starts_with("image/")
        || mime.starts_with("audio/")
        || mime.starts_with("video/")
        || mime == "application/pdf"
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d,
    ];

    #[test]
    fn metadata_wins_over_bytes() {
        assert_eq!(
            classify(Some("text/markdown; charset=utf-8"), PNG, None).as_deref(),
            Some("text/markdown")
        );
    }

    #[test]
    fn octet_stream_falls_through_to_sniffing() {
        assert_eq!(
            classify(Some("application/octet-stream"), PNG, None).as_deref(),
            Some("image/png")
        );
    }

    #[test]
    fn svg_and_html_are_recognised_as_text() {
        assert_eq!(
            sniff(b"  <?xml version=\"1.0\"?>\n<svg xmlns=...>"),
            Some("image/svg+xml")
        );
        assert_eq!(sniff(b"<!DOCTYPE html><html>"), Some("text/html"));
        assert_eq!(sniff(b"plain words"), None);
    }

    #[test]
    fn extension_is_the_last_resort() {
        assert_eq!(
            classify(None, b"", Some(Path::new("clip.mp4"))).as_deref(),
            Some("video/mp4")
        );
        assert!(is_media("video/mp4"));
        assert!(!is_media("text/plain"));
    }
}
