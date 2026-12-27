//! Bounded, control-sanitized, same-document validated LSP DTOs for native UIs.
//!
//! Keeps `lsp-types` and `serde_json` encapsulated inside `axon-lsp` so UI
//! crates never interpret raw server payloads, snippets, commands, or external URIs.

use crate::position::Encoding;
use lsp_types::{
    CompletionItem, CompletionResponse, CompletionTextEdit, Diagnostic, DiagnosticSeverity,
    GotoDefinitionResponse, InsertTextFormat, Location, Uri,
};
use std::io;
use std::path::Path;

/// Maximum sanitized diagnostic / completion message length in bytes.
pub const MAX_LSP_TEXT_BYTES: usize = 240;

/// Maximum completion items surfaced in the UI.
pub const MAX_COMPLETION_ITEMS: usize = 32;

/// Maximum diagnostics retained per document revision.
pub const MAX_DIAGNOSTIC_ITEMS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LspSeverity {
    Error,
    Warning,
    Info,
    Hint,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspDiagnostic {
    pub line: usize,
    pub start_byte: usize,
    pub end_byte: usize,
    pub severity: LspSeverity,
    pub message: String,
}

/// Validated, plain-text completion item.
///
/// If `replace_range` is `Some((lf_start, lf_end))`, both offsets were validated
/// against the LF shadow document on UTF-8 character boundaries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspCompletionItem {
    pub label: String,
    pub new_text: String,
    pub replace_range: Option<(usize, usize)>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspDefinition {
    pub lf_byte_offset: usize,
    pub line: usize,
    pub col_byte: usize,
}

/// Neutralize C0/DEL control bytes (including ESC/CR/LF) and truncate safely
/// on a UTF-8 character boundary. Used for display-only messages/labels.
pub fn sanitize_lsp_text(input: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(input.len().min(max_bytes));
    for ch in input.chars() {
        let replacement = if ch.is_control() { ' ' } else { ch };
        let next_len = out.len() + replacement.len_utf8();
        if next_len > max_bytes {
            break;
        }
        out.push(replacement);
    }
    out.trim().to_string()
}

/// Convert a canonical absolute filesystem path to a validated `file://` [`Uri`].
pub fn path_to_file_uri(path: &Path) -> io::Result<Uri> {
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "LSP path must be absolute",
        ));
    }
    let raw = path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "LSP path is not valid UTF-8"))?;
    let mut uri = String::from("file://");
    let normalized = raw.replace('\\', "/");
    if !normalized.starts_with('/') {
        uri.push('/');
    }
    for byte in normalized.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                uri.push(byte as char);
            }
            _ => {
                uri.push('%');
                uri.push_str(&format!("{byte:02X}"));
            }
        }
    }
    uri.parse::<Uri>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid file URI"))
}

/// Validate and convert LSP diagnostics against the LF-normalized shadow text.
/// Out-of-bounds positions are clamped safely; messages are control-sanitized and capped.
pub fn parse_diagnostics_for_doc(
    diags: &[Diagnostic],
    lf_text: &str,
    encoding: Encoding,
    max_items: usize,
) -> Vec<LspDiagnostic> {
    let mut out = Vec::with_capacity(diags.len().min(max_items));
    for d in diags.iter().take(max_items) {
        let start_byte = encoding.offset(lf_text, d.range.start).unwrap_or_else(|| {
            lf_text
                .len()
                .min(offset_of_line_start(lf_text, d.range.start.line))
        });
        let end_byte = encoding
            .offset(lf_text, d.range.end)
            .unwrap_or(start_byte)
            .max(start_byte);
        let severity = match d.severity {
            Some(DiagnosticSeverity::ERROR) | None => LspSeverity::Error,
            Some(DiagnosticSeverity::WARNING) => LspSeverity::Warning,
            Some(DiagnosticSeverity::INFORMATION) => LspSeverity::Info,
            Some(DiagnosticSeverity::HINT) => LspSeverity::Hint,
            Some(_) => LspSeverity::Info,
        };
        let message = sanitize_lsp_text(&d.message, MAX_LSP_TEXT_BYTES);
        if message.is_empty() {
            continue;
        }
        out.push(LspDiagnostic {
            line: d.range.start.line as usize,
            start_byte,
            end_byte,
            severity,
            message,
        });
    }
    out
}

/// Validate a go-to-definition response strictly against `doc_uri` and `lf_text`.
///
/// Rejects any external URI, non-matching document target, or out-of-bounds position.
pub fn parse_definition_for_doc(
    resp: Option<GotoDefinitionResponse>,
    doc_uri: &Uri,
    lf_text: &str,
    encoding: Encoding,
) -> Option<LspDefinition> {
    let loc: Location = match resp? {
        GotoDefinitionResponse::Scalar(l) => l,
        GotoDefinitionResponse::Array(arr) => arr.into_iter().find(|l| &l.uri == doc_uri)?,
        GotoDefinitionResponse::Link(links) => {
            let link = links.into_iter().find(|l| &l.target_uri == doc_uri)?;
            Location {
                uri: link.target_uri,
                range: link.target_selection_range,
            }
        }
    };
    if &loc.uri != doc_uri {
        return None;
    }
    let lf_byte_offset = encoding.offset(lf_text, loc.range.start)?;
    let line_start = offset_of_line_start(lf_text, loc.range.start.line);
    Some(LspDefinition {
        lf_byte_offset,
        line: loc.range.start.line as usize,
        col_byte: lf_byte_offset.saturating_sub(line_start),
    })
}

/// Extract safe, plain-text completion candidates from an LSP response.
///
/// Strictly **rejects** (rather than silently truncating or transforming):
/// - snippet items (`InsertTextFormat::SNIPPET` or `$` placeholders in `insert_text`/`new_text`)
/// - items with a server `command` or non-empty `additional_text_edits`
/// - inserted text containing C0/DEL control bytes (including ESC/CR/LF) or exceeding [`MAX_LSP_TEXT_BYTES`]
/// - ambiguous, invalid or multiline ranges and edits away from the request caret
pub fn parse_completions(
    resp: Option<CompletionResponse>,
    lf_text: &str,
    encoding: Encoding,
    request_lf_byte: usize,
    max_items: usize,
) -> Vec<LspCompletionItem> {
    if !lf_text.is_char_boundary(request_lf_byte) {
        return Vec::new();
    }
    let mut raw_items: Vec<CompletionItem> = match resp {
        Some(CompletionResponse::Array(items)) => items,
        Some(CompletionResponse::List(list)) => list.items,
        None => return Vec::new(),
    };
    // Servers can return the whole scope in arbitrary order. Prefer the
    // typed identifier before capping the list, preserving ties.
    let prefix = lf_text[..request_lf_byte]
        .rsplit(|ch: char| !(ch.is_alphanumeric() || ch == '_'))
        .next()
        .unwrap_or_default();
    if !prefix.is_empty() {
        raw_items.sort_by_key(|item| !item.label.starts_with(prefix));
    }
    let mut out = Vec::with_capacity(raw_items.len().min(max_items));
    for item in raw_items {
        if out.len() >= max_items {
            break;
        }
        // Reject snippets, server commands, and multi-range additional edits.
        if item.insert_text_format == Some(InsertTextFormat::SNIPPET)
            || item.command.is_some()
            || item
                .additional_text_edits
                .as_ref()
                .is_some_and(|e| !e.is_empty())
        {
            continue;
        }

        let (raw_new_text, replace_range) = match item.text_edit {
            Some(CompletionTextEdit::Edit(edit)) => {
                let Some(start) = encoding.offset(lf_text, edit.range.start) else {
                    continue;
                };
                let Some(end) = encoding.offset(lf_text, edit.range.end) else {
                    continue;
                };
                if edit.range.start.line != edit.range.end.line
                    || !(start..=end).contains(&request_lf_byte)
                    || end > lf_text.len()
                    || !lf_text.is_char_boundary(start)
                    || !lf_text.is_char_boundary(end)
                {
                    continue;
                }
                (edit.new_text, Some((start, end)))
            }
            Some(CompletionTextEdit::InsertAndReplace(_)) => {
                // Reject ambiguous insert-and-replace payloads.
                continue;
            }
            None => {
                let text = item
                    .insert_text
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| item.label.clone());
                (text, None)
            }
        };

        // Never silently truncate or strip control bytes from code to be inserted.
        if raw_new_text.is_empty()
            || raw_new_text.len() > MAX_LSP_TEXT_BYTES
            || raw_new_text.chars().any(char::is_control)
            || raw_new_text.contains('$')
        {
            continue;
        }

        let label = sanitize_lsp_text(&item.label, MAX_LSP_TEXT_BYTES);
        if label.is_empty() {
            continue;
        }
        let detail = item
            .detail
            .as_deref()
            .map(|d| sanitize_lsp_text(d, 80))
            .filter(|s| !s.is_empty());

        out.push(LspCompletionItem {
            label,
            new_text: raw_new_text,
            replace_range,
            detail,
        });
    }
    out
}

fn offset_of_line_start(text: &str, line: u32) -> usize {
    let mut start = 0usize;
    for _ in 0..line {
        match text.get(start..).and_then(|s| s.find('\n')) {
            Some(rel) => start += rel + 1,
            None => return text.len(),
        }
    }
    start
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::{Command, Position, Range, TextEdit};

    #[test]
    fn definition_rejects_external_uri_and_oob_positions() {
        let doc_uri: Uri = "file:///ws/main.rs".parse().unwrap();
        let ext_uri: Uri = "file:///etc/passwd".parse().unwrap();
        let text = "fn foo() {}\nfn main() { foo(); }\n";

        let external = Some(GotoDefinitionResponse::Scalar(Location {
            uri: ext_uri,
            range: Range::new(Position::new(0, 0), Position::new(0, 1)),
        }));
        assert!(parse_definition_for_doc(external, &doc_uri, text, Encoding::Utf16).is_none());

        let oob = Some(GotoDefinitionResponse::Scalar(Location {
            uri: doc_uri.clone(),
            range: Range::new(Position::new(99, 0), Position::new(99, 1)),
        }));
        assert!(parse_definition_for_doc(oob, &doc_uri, text, Encoding::Utf16).is_none());

        let valid = Some(GotoDefinitionResponse::Scalar(Location {
            uri: doc_uri.clone(),
            range: Range::new(Position::new(0, 3), Position::new(0, 6)),
        }));
        let def = parse_definition_for_doc(valid, &doc_uri, text, Encoding::Utf16).unwrap();
        assert_eq!(def.lf_byte_offset, 3);
        assert_eq!(def.line, 0);
    }

    #[test]
    fn completions_strictly_reject_snippets_commands_controls_and_oversized() {
        let text = "fn main() { app }\n";
        let resp = Some(CompletionResponse::Array(vec![
            CompletionItem {
                label: "apple".to_string(),
                detail: Some("fn()\x1b[31m".to_string()),
                ..CompletionItem::default()
            },
            CompletionItem {
                label: "edited".to_string(),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range: Range::new(Position::new(0, 12), Position::new(0, 15)),
                    new_text: "apply_fn".to_string(),
                })),
                ..CompletionItem::default()
            },
            CompletionItem {
                label: "snip".to_string(),
                insert_text: Some("snip(${1:arg})".to_string()),
                insert_text_format: Some(InsertTextFormat::SNIPPET),
                ..CompletionItem::default()
            },
            CompletionItem {
                label: "hidden_snip".to_string(),
                insert_text: Some("foo($0)".to_string()),
                ..CompletionItem::default()
            },
            CompletionItem {
                label: "with_cmd".to_string(),
                command: Some(Command::new("exec".into(), "workspace.run".into(), None)),
                ..CompletionItem::default()
            },
            CompletionItem {
                label: "with_ctrl".to_string(),
                insert_text: Some("bad\x1b[31mcode".to_string()),
                ..CompletionItem::default()
            },
            CompletionItem {
                label: "oversized".to_string(),
                insert_text: Some("x".repeat(MAX_LSP_TEXT_BYTES + 1)),
                ..CompletionItem::default()
            },
            CompletionItem {
                label: "oob_edit".to_string(),
                text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                    range: Range::new(Position::new(10, 0), Position::new(10, 3)),
                    new_text: "nope".to_string(),
                })),
                ..CompletionItem::default()
            },
        ]));
        let items = parse_completions(resp, text, Encoding::Utf16, 15, MAX_COMPLETION_ITEMS);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].label, "apple");
        assert_eq!(items[0].new_text, "apple");
        assert_eq!(items[0].replace_range, None);
        assert!(!items[0].detail.as_deref().unwrap().contains('\x1b'));
        assert_eq!(items[1].new_text, "apply_fn");
        assert_eq!(items[1].replace_range, Some((12, 15)));
    }

    #[test]
    fn typed_prefix_takes_priority_before_candidate_cap() {
        let items = ["self::", "apple", "apply"]
            .into_iter()
            .map(|label| CompletionItem {
                label: label.into(),
                ..CompletionItem::default()
            })
            .collect();
        let result = parse_completions(
            Some(CompletionResponse::Array(items)),
            "    app",
            Encoding::Utf16,
            7,
            1,
        );
        assert_eq!(result[0].new_text, "apple");
    }

    #[test]
    fn completion_edit_must_contain_utf16_request_on_one_line() {
        let text = "😀abc\nxyz";
        let items = [
            (0, 2, 0, 2),
            (0, 4, 0, 5),
            (1, 0, 1, 2),
            (0, 2, 1, 1),
            (0, 3, 0, 3),
            (0, 2, 0, 4),
        ]
        .into_iter()
        .map(|(a, b, c, d)| CompletionItem {
            label: "ok".into(),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                range: Range::new(Position::new(a, b), Position::new(c, d)),
                new_text: "ok".into(),
            })),
            ..CompletionItem::default()
        })
        .collect();
        let result = parse_completions(
            Some(CompletionResponse::Array(items)),
            text,
            Encoding::Utf16,
            5,
            10,
        );
        assert_eq!(
            result
                .iter()
                .map(|item| item.replace_range)
                .collect::<Vec<_>>(),
            [Some((5, 5)), Some((4, 6))]
        );
    }

    #[test]
    fn diagnostics_sanitize_control_chars_and_handle_unicode() {
        let text = "let x = \"界\"; bad\n";
        let diags = vec![Diagnostic {
            range: Range::new(Position::new(0, 12), Position::new(0, 15)),
            severity: Some(DiagnosticSeverity::ERROR),
            message: "bad\x1b[2Jtoken\nline2".to_string(),
            ..Diagnostic::default()
        }];
        let out = parse_diagnostics_for_doc(&diags, text, Encoding::Utf16, MAX_DIAGNOSTIC_ITEMS);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].line, 0);
        assert!(!out[0].message.contains('\x1b'));
        assert!(!out[0].message.contains('\n'));
    }
}
