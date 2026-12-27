//! Native, presentation-only Rust highlighting. The caller owns the document.
#![cfg(not(target_arch = "wasm32"))]

use axon_buffer::TextBuffer;
use std::{
    ops::{ControlFlow, Range},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};
use streaming_iterator::StreamingIterator;
use tree_sitter::{
    InputEdit, ParseOptions, Parser, Point, Query, QueryCursor, QueryCursorOptions, Tree,
};

pub const MAX_BYTES: usize = 512 * 1024;
const MAX_SPANS: usize = 32_768;
const BUDGET: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Keyword,
    Type,
    Function,
    Comment,
    String,
    Number,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    pub bytes: Range<usize>,
    pub role: Role,
}

fn point(prefix: &str) -> Point {
    Point::new(
        prefix.bytes().filter(|&b| b == b'\n').count(),
        prefix.rsplit('\n').next().map_or(0, str::len),
    )
}

// Coalesce any number of intervening transactions into one replacement of the
// differing middle. Tree-sitter columns count bytes since LF, including CR.
fn edit(old: &str, new: &str) -> InputEdit {
    let start = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    let suffix = old[start..]
        .chars()
        .rev()
        .zip(new[start..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    let before = old.len() - suffix;
    let after = new.len() - suffix;
    InputEdit {
        start_byte: start,
        old_end_byte: before,
        new_end_byte: after,
        start_position: point(&old[..start]),
        old_end_position: point(&old[..before]),
        new_end_position: point(&new[..after]),
    }
}

struct Engine {
    parser: Parser,
    query: Query,
    previous: Option<(u64, u64, String, Tree)>,
}

impl Engine {
    fn new() -> Option<Self> {
        let language = tree_sitter_rust::LANGUAGE.into();
        let mut parser = Parser::new();
        parser.set_language(&language).ok()?;
        let query = Query::new(&language, tree_sitter_rust::HIGHLIGHTS_QUERY).ok()?;
        Some(Self {
            parser,
            query,
            previous: None,
        })
    }

    fn highlight(&mut self, id: u64, revision: u64, text: String) -> Option<Vec<Span>> {
        if text.len() > MAX_BYTES {
            return None;
        }
        let start = Instant::now();
        let budget = || {
            if start.elapsed() >= BUDGET {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        };
        let old = self
            .previous
            .take()
            .and_then(|(doc, rev, source, mut tree)| {
                if doc != id || revision <= rev {
                    return None;
                }
                tree.edit(&edit(&source, &text));
                Some(tree)
            });
        let mut progress = |_: &tree_sitter::ParseState| budget();
        let options = ParseOptions::new().progress_callback(&mut progress);
        let Some(tree) = self.parser.parse_with_options(
            &mut |i, _| text.as_bytes().get(i..).unwrap_or_default(),
            old.as_ref(),
            Some(options),
        ) else {
            self.parser.reset();
            return None;
        };
        let mut cursor = QueryCursor::new();
        cursor.set_match_limit(256);
        let mut spans: Vec<Span> = Vec::new();
        {
            let mut progress = |_: &tree_sitter::QueryCursorState| budget();
            let options = QueryCursorOptions::new().progress_callback(&mut progress);
            let mut captures = cursor.captures_with_options(
                &self.query,
                tree.root_node(),
                text.as_bytes(),
                options,
            );
            while let Some((m, i)) = captures.next() {
                if spans.len() >= MAX_SPANS || budget().is_break() {
                    return None;
                }
                let capture = m.captures[*i];
                let role = match self.query.capture_names()[capture.index as usize]
                    .split('.')
                    .next()?
                {
                    "keyword" => Role::Keyword,
                    "type" | "constructor" => Role::Type,
                    "function" => Role::Function,
                    "comment" => Role::Comment,
                    "string" | "character" => Role::String,
                    "constant" | "number" => Role::Number,
                    _ => continue,
                };
                let bytes = capture.node.byte_range();
                if !bytes.is_empty() && spans.last().is_none_or(|s| s.bytes.end <= bytes.start) {
                    spans.push(Span { bytes, role });
                }
            }
        }
        if cursor.did_exceed_match_limit() || budget().is_break() {
            return None;
        }
        self.previous = Some((id, revision, text, tree));
        Some(spans)
    }
}

#[derive(Clone)]
struct Job {
    id: u64,
    revision: u64,
    buffer: TextBuffer,
}
impl Job {
    fn matches(&self, id: u64, revision: u64, buffer: &TextBuffer) -> bool {
        self.id == id && self.revision == revision && self.buffer.rope().is_instance(buffer.rope())
    }
}

/// One pending snapshot and one pending result. A busy worker is retried next frame.
pub struct Worker {
    submit: SyncSender<Job>,
    results: Receiver<(Job, Vec<Span>)>,
    requested: Option<Job>,
    current: Option<(Job, Vec<Span>)>,
}
impl Worker {
    pub fn start() -> std::io::Result<Self> {
        let (submit, jobs) = mpsc::sync_channel::<Job>(1);
        let (send, results) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("axon-rust-syntax".into())
            .spawn(move || {
                let Some(mut engine) = Engine::new() else {
                    return;
                };
                for job in jobs {
                    let spans = engine
                        .highlight(job.id, job.revision, job.buffer.to_string())
                        .unwrap_or_default();
                    if send.send((job, spans)).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            submit,
            results,
            requested: None,
            current: None,
        })
    }

    pub fn poll(&mut self, id: u64, revision: u64, buffer: &TextBuffer) -> &[Span] {
        self.poll_ready(id, revision, buffer).unwrap_or(&[])
    }

    /// Distinguish pending work from a completed empty highlight set; never
    /// return spans for another rope instance, document or revision.
    pub fn poll_ready(&mut self, id: u64, revision: u64, buffer: &TextBuffer) -> Option<&[Span]> {
        if buffer.len_bytes() > MAX_BYTES {
            return Some(&[]);
        }
        if let Ok(result) = self.results.try_recv() {
            if result.0.matches(id, revision, buffer) {
                self.current = Some(result);
            }
        }
        if !self
            .requested
            .as_ref()
            .is_some_and(|j| j.matches(id, revision, buffer))
        {
            self.current = None;
            let job = Job {
                id,
                revision,
                buffer: buffer.clone(),
            };
            if self.submit.try_send(job.clone()).is_ok() {
                self.requested = Some(job);
            }
        }
        self.current
            .as_ref()
            .filter(|(j, _)| j.matches(id, revision, buffer))
            .map(|(_, v)| v.as_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_crlf_incremental_matches_full() {
        let diff = edit("界\r\n🦀x", "界\r\nα\r\nyx");
        assert_eq!(diff.start_position, Point::new(1, 0));
        assert_eq!(diff.old_end_position, Point::new(1, 4));
        assert_eq!(diff.new_end_position, Point::new(2, 1));
        let mut engine = Engine::new().unwrap();
        let language: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
        assert_eq!(language.abi_version(), 15);
        let mut oracle = Engine::new().unwrap();
        for (rev, text) in [
            "fn main() { let s = \"🦀\"; }\r\n",
            "// 界e\u{301}\r\nfn main() { let s = \"🦀\"; }\r\n",
            "// 界\r\nfn main() { let s = \"🦀\"; }\r\n",
            "fn broken(\r\n",
            "",
            "fn main() {}\n",
            "fn main() {}\n",
        ]
        .into_iter()
        .enumerate()
        {
            let spans = engine.highlight(1, rev as u64, text.into()).unwrap();
            oracle.previous = None;
            assert_eq!(spans, oracle.highlight(1, rev as u64, text.into()).unwrap());
            assert_eq!(
                engine.previous.as_ref().unwrap().3.root_node().to_sexp(),
                oracle.previous.as_ref().unwrap().3.root_node().to_sexp()
            );
            if rev == 0 {
                assert!(spans
                    .iter()
                    .any(|s| s.role == Role::Keyword && &text[s.bytes.clone()] == "fn"));
            }
        }
        assert!(engine.highlight(2, 0, "x".repeat(MAX_BYTES + 1)).is_none());
    }

    #[test]
    fn stale_and_saturated_inbox_fall_back_to_plain_text() {
        let (submit, requests) = mpsc::sync_channel(1);
        let (send, results) = mpsc::sync_channel(1);
        let mut worker = Worker {
            submit,
            results,
            requested: None,
            current: None,
        };
        let buf = TextBuffer::new("fn f() {}".into());
        let reopened = TextBuffer::new("fn g() {}".into());
        let spans = vec![Span {
            bytes: 0..2,
            role: Role::Keyword,
        }];
        assert!(worker.poll(1, 0, &buf).is_empty());
        assert!(worker.poll(1, 1, &buf).is_empty());
        let first = requests.try_recv().unwrap();
        send.try_send((first, spans.clone())).unwrap();
        assert!(worker.poll(1, 1, &buf).is_empty());
        let second = requests.try_recv().unwrap();
        send.try_send((second, spans.clone())).unwrap();
        assert!(worker.poll(2, 1, &buf).is_empty());
        let third = requests.try_recv().unwrap();
        send.try_send((third, spans.clone())).unwrap();
        assert!(worker.poll(2, 1, &reopened).is_empty());
        send.try_send((requests.try_recv().unwrap(), spans.clone()))
            .unwrap();
        assert_eq!(worker.poll(2, 1, &reopened), spans);
        assert!(worker.poll(2, 2, &reopened).is_empty());
    }
    #[test]
    fn ready_empty_is_distinct_from_pending_and_stale() {
        let (submit, requests) = mpsc::sync_channel(1);
        let (send, results) = mpsc::sync_channel(1);
        let mut worker = Worker {
            submit,
            results,
            requested: None,
            current: None,
        };
        let buffer = TextBuffer::new(String::new());
        assert_eq!(worker.poll_ready(1, 0, &buffer), None);
        let requested = requests.try_recv().unwrap();
        send.try_send((requested, Vec::new())).unwrap();
        assert_eq!(worker.poll_ready(1, 0, &buffer), Some([].as_slice()));
        assert_eq!(worker.poll_ready(1, 1, &buffer), None);
        let requested = requests.try_recv().unwrap();
        send.try_send((requested, Vec::new())).unwrap();
        let replacement = TextBuffer::new("x".into());
        assert_eq!(worker.poll_ready(1, 1, &replacement), None);
    }
}
