//! Original GPUI native desktop vertical slice. The shared workspace model
//! owns all text, selections, undo, tabs, splits and persistence.
mod find;
mod ime;
use axon_core::{
    move_offset, CloseTab, Command, CompletedWorkspaceSave, DocumentId, LineEnding, Movement,
    PositionEncoding, Revision, Selection, ViewId, WorkspaceEditor, MAX_LOCAL_CLIPBOARD_BYTES,
    MAX_WORKSPACE_FILE_BYTES,
};
use axon_platform::{
    memory::MemoryFileSystem, native::NativeFileSystem, FileSystem, LoadError, LoadedFile,
};
use gpui::{
    div, prelude::*, px, rgb, size, App, Bounds, ClipboardEntry, ClipboardItem, ClipboardReadError,
    Context, FocusHandle, KeyDownEvent, Keystroke, Modifiers, PathPromptOptions, PlatformInput,
    Window, WindowBounds, WindowOptions,
};
use gpui_platform::application;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

const DEMO: &str =
    "// Axon native desktop preview\nfn main() {\n    println!(\"Hello, Unicode: 界🦀\");\n}\n";
fn smoke_demo() -> String {
    format!("{DEMO}{}", "// scroll fixture\n".repeat(100))
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Theme {
    light: bool,
    bg: u32,
    panel: u32,
    border: u32,
    text: u32,
    muted: u32,
    accent: u32,
    focused: u32,
    selected: u32,
    danger: u32,
}
const DARK_THEME: Theme = Theme {
    light: false,
    bg: 0x10151c,
    panel: 0x17202b,
    border: 0x33465d,
    text: 0xe4edf5,
    muted: 0x9fafbd,
    accent: 0x83c9ff,
    focused: 0x1c3045,
    selected: 0x284b67,
    danger: 0x713a3a,
};
const LIGHT_THEME: Theme = Theme {
    light: true,
    bg: 0xf8fafc,
    panel: 0xe8edf4,
    border: 0xc4d1df,
    text: 0x182433,
    muted: 0x43576b,
    accent: 0x185da7,
    focused: 0xe1ebf5,
    selected: 0xc4ddf5,
    danger: 0xffdada,
};
const DEFAULT_FONT: u8 = 14;
const MIN_FONT: u8 = 11;
const MAX_FONT: u8 = 24;
const CHROME_HEIGHT: f32 = 42. + 38. + 64. + 2.;
const MAX_ROWS: usize = 256;
fn row_height(font: u8) -> f32 {
    f32::from(font) + 9.
}
fn visible_rows(height: f32, row: f32) -> usize {
    if !height.is_finite() || !row.is_finite() || row <= 0. {
        return 0;
    }
    ((height - CHROME_HEIGHT).max(0.) / row)
        .floor()
        .min(MAX_ROWS as f32) as usize
}
fn scroll_step(remainder: &mut f32, delta_pixels: f32, row: f32) -> isize {
    if !delta_pixels.is_finite() || !row.is_finite() || row <= 0. {
        return 0;
    }
    let next = (*remainder - delta_pixels / row).clamp(-256., 256.);
    let whole = next.trunc();
    *remainder = next - whole;
    whole as isize
}
const OPEN_PATH_LIMIT: usize = 4096;
const SMOKE_OPEN_TEXT: &str = "new desktop file\r\n界🦀\r\n";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenPhase {
    Idle,
    Entry,
    Choosing,
    Loading,
}
struct OpenGate {
    generation: u64,
    phase: OpenPhase,
}
impl OpenGate {
    fn new() -> Self {
        Self {
            generation: 0,
            phase: OpenPhase::Idle,
        }
    }
    fn begin(&mut self, phase: OpenPhase) -> Option<u64> {
        self.generation = self.generation.checked_add(1)?;
        self.phase = phase;
        Some(self.generation)
    }
    fn is_current(&self, generation: u64, phase: OpenPhase) -> bool {
        self.generation == generation && self.phase == phase
    }
    fn cancel(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.phase = OpenPhase::Idle;
    }
}
struct SmokeFile {
    dir: PathBuf,
    path: PathBuf,
}
impl SmokeFile {
    fn create() -> Self {
        let dir = std::env::temp_dir().join(format!("axon-native-smoke-{}", std::process::id()));
        std::fs::create_dir(&dir).expect("fresh synthetic fixture directory");
        let path = dir.join("opened.rs");
        std::fs::write(&path, SMOKE_OPEN_TEXT.as_bytes()).expect("synthetic UTF-8 fixture");
        Self { dir, path }
    }
}
impl Drop for SmokeFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
/// Explicit opt-in synthetic native performance fixture. No user path can
/// enter this mode; the fixture is created and removed by the process.
struct NativeBenchmark {
    started: Instant,
    dir: PathBuf,
    path: PathBuf,
    text: String,
    startup_us: u64,
    open_started: Option<Instant>,
    open_us: u64,
    waiting_open: bool,
    samples: Vec<u64>,
}
impl NativeBenchmark {
    fn create() -> Self {
        let dir = std::env::temp_dir().join(format!("axon-native-bench-{}", std::process::id()));
        std::fs::create_dir(&dir).expect("fresh synthetic benchmark directory");
        let path = dir.join("benchmark.rs");
        let line = "// Việt Nam 界🦀 e\u{301}\r\nfn sample() { let value = \"Unicode\"; }\r\n";
        let text = line.repeat((256 * 1024) / line.len());
        std::fs::write(&path, text.as_bytes()).expect("synthetic UTF-8 benchmark file");
        Self {
            started: Instant::now(),
            dir,
            path,
            text,
            startup_us: 0,
            open_started: None,
            open_us: 0,
            waiting_open: false,
            samples: Vec::with_capacity(40),
        }
    }
}
impl Drop for NativeBenchmark {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
fn elapsed_us(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)
}

fn absolute_path(path: &str) -> Option<String> {
    if path.trim().is_empty() || path.contains('\0') || path.len() > OPEN_PATH_LIMIT {
        return None;
    }
    std::path::absolute(path).ok()?.to_str().map(str::to_owned)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PasteTarget {
    view: ViewId,
    document: DocumentId,
    revision: Revision,
    selection: Selection,
}
impl PasteTarget {
    fn capture(model: &WorkspaceEditor) -> Option<Self> {
        let view = model.active_view()?;
        let state = model.editor().view(view).ok()?;
        if state.selections.as_slice().len() != 1 {
            return None;
        }
        let doc = model.editor().document(state.document).ok()?;
        Some(Self {
            view,
            document: state.document,
            revision: doc.revision(),
            selection: state.selections.primary(),
        })
    }
}

fn plain_clipboard(item: ClipboardItem) -> Result<String, &'static str> {
    if item.entries.len() != 1 {
        return Err("Paste requires one plain-text clipboard item");
    }
    let Some(ClipboardEntry::String(text)) = item.into_entries().next() else {
        return Err("Only plain text can be pasted; images and paths are not imported");
    };
    let text = text.into_text();
    if text.is_empty() {
        return Err("Clipboard is empty");
    }
    if text.len() > MAX_LOCAL_CLIPBOARD_BYTES {
        return Err("Clipboard exceeds 1 MiB text limit");
    }
    Ok(text)
}

/// Display transformation with reversible scalar-boundary mapping. Never
/// infer byte offsets from codepoint count, fixed cells or escaped text length.
struct VisualLine {
    text: String,
    boundaries: Vec<(usize, usize)>,
}
impl VisualLine {
    fn new(raw: &str) -> Self {
        let mut text = String::new();
        let mut boundaries = vec![(0, 0)];
        for (at, ch) in raw.char_indices() {
            match ch {
                '\t' => text.push_str("    "),
                ch if ch.is_control()
                    || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') =>
                {
                    text.extend(ch.escape_default())
                }
                ch => text.push(ch),
            }
            boundaries.push((at + ch.len_utf8(), text.len()));
        }
        Self { text, boundaries }
    }
    fn display_for_raw(&self, raw: usize) -> Option<usize> {
        self.boundaries
            .binary_search_by_key(&raw, |&(r, _)| r)
            .ok()
            .map(|at| self.boundaries[at].1)
    }
    fn raw_for_display(&self, display: usize) -> usize {
        let at = self.boundaries.partition_point(|&(_, d)| d < display);
        let Some(&(right, rd)) = self.boundaries.get(at) else {
            return self.boundaries.last().unwrap().0;
        };
        if at == 0 || rd == display {
            return right;
        }
        let (left, ld) = self.boundaries[at - 1];
        if display - ld <= rd - display {
            left
        } else {
            right
        }
    }
}
struct RowHit {
    bounds: Bounds<gpui::Pixels>,
    document: DocumentId,
    revision: Revision,
    line_start: usize,
    visual: VisualLine,
    layout: gpui::ShapedLine,
    projection_epoch: Option<u64>,
    painted_theme: bool,
}
#[derive(Clone, Copy)]
struct PointerDrag {
    view: ViewId,
    document: DocumentId,
    revision: Revision,
    anchor: usize,
}

struct SyntaxSnapshot {
    document: DocumentId,
    revision: Revision,
    spans: Vec<axon_syntax::Span>,
}
fn syntax_color(role: axon_syntax::Role, theme: Theme) -> u32 {
    use axon_syntax::Role::*;
    if theme.light {
        return match role {
            Keyword => 0x6b2797,
            Type => 0x00675e,
            Function => 0x185da7,
            Comment => 0x465f46,
            String => 0x2d6420,
            Number => 0x835208,
        };
    }
    match role {
        Keyword => 0xd2b4ff,
        Type => 0x80d5d1,
        Function => 0x8ecaff,
        Comment => 0xb7c1b7,
        String => 0xb6da8b,
        Number => 0xefc57a,
    }
}
fn syntax_runs(
    visual: &VisualLine,
    line_start: usize,
    raw_len: usize,
    spans: &[axon_syntax::Span],
    theme: Theme,
) -> Vec<gpui::TextRun> {
    let mut runs = Vec::new();
    let mut at = 0;
    let line_end = line_start.saturating_add(raw_len);
    let push = |runs: &mut Vec<gpui::TextRun>, len: usize, color: u32| {
        if len > 0 {
            runs.push(gpui::TextRun {
                len,
                font: gpui::font("monospace"),
                color: rgb(color).into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            });
        }
    };
    for span in &spans[spans.partition_point(|span| span.bytes.end <= line_start)..] {
        if span.bytes.start >= line_end {
            break;
        }
        let raw_a = span.bytes.start.saturating_sub(line_start);
        let raw_b = span.bytes.end.saturating_sub(line_start).min(raw_len);
        let Some((a, b)) = visual
            .display_for_raw(raw_a)
            .zip(visual.display_for_raw(raw_b))
        else {
            continue;
        };
        if a < at || a >= b {
            continue;
        }
        push(&mut runs, a - at, theme.text);
        push(&mut runs, b - a, syntax_color(span.role, theme));
        at = b;
    }
    push(&mut runs, visual.text.len() - at, theme.text);
    if runs.is_empty() {
        runs.push(gpui::TextRun {
            len: 0,
            font: gpui::font("monospace"),
            color: rgb(theme.text).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }
    runs
}

/// An immutable bridge owner is captured at paint. A callback retained by the
/// platform after changing pane or canceling composition cannot target a new buffer.
struct NativeInputBridge {
    owner: gpui::WeakEntity<Desktop>,
    view: ViewId,
    document: DocumentId,
    epoch: u64,
}
impl NativeInputBridge {
    fn with<T>(
        &self,
        window: &mut Window,
        cx: &mut App,
        f: impl FnOnce(&mut Desktop, &mut Window, &mut Context<Desktop>) -> T,
    ) -> Option<T> {
        self.owner
            .update(cx, |desktop, cx| {
                if desktop.focus.is_focused(window)
                    && desktop.input_epoch == self.epoch
                    && desktop.input_target == Some((self.view, self.document))
                    && desktop.model.active_view() == Some(self.view)
                    && desktop.model.active_document() == Some(self.document)
                    && desktop.open_gate.phase == OpenPhase::Idle
                    && desktop.pending_close.is_none()
                    && desktop.find_panel.is_none()
                {
                    Some(f(desktop, window, cx))
                } else {
                    None
                }
            })
            .ok()
            .flatten()
    }
}
impl gpui::InputHandler for NativeInputBridge {
    fn selected_text_range(
        &mut self,
        ignore_disabled: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<gpui::UTF16Selection> {
        self.with(window, cx, |d, _, _| {
            if !ignore_disabled && !d.input_editable() {
                return None;
            }
            if let Some(c) = d.active_composition() {
                return Some(gpui::UTF16Selection {
                    range: c.selected.clone(),
                    reversed: false,
                });
            }
            let target = PasteTarget::capture(&d.model)?;
            let doc = d.model.editor().document(target.document).ok()?;
            Some(gpui::UTF16Selection {
                range: ime::utf16_range(doc.buffer(), target.selection.range())?,
                reversed: target.selection.anchor > target.selection.head,
            })
        })
        .flatten()
    }
    fn marked_text_range(&mut self, window: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        self.with(window, cx, |d, _, _| {
            d.active_composition().map(|c| c.marked.clone())
        })
        .flatten()
    }
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<String> {
        *adjusted = None;
        let text = self
            .with(window, cx, |d, _, _| {
                if !d.input_range_allowed(&range) {
                    return None;
                }
                ime::text_for_range(d.input_buffer()?, range.clone())
            })
            .flatten()?;
        *adjusted = Some(range);
        Some(text)
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.with(window, cx, |d, window, cx| {
            d.native_commit(range, text);
            window.notify_text_input_changed(&d.focus);
            cx.notify();
        });
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.with(window, cx, |d, window, cx| {
            d.native_mark(range, text, selection);
            window.notify_text_input_changed(&d.focus);
            cx.notify();
        });
    }
    fn unmark_text(&mut self, window: &mut Window, cx: &mut App) {
        self.with(window, cx, |d, window, cx| {
            if let Some(text) = d.active_composition().map(|c| c.text.clone()) {
                d.native_commit(None, &text);
            }
            window.notify_text_input_changed(&d.focus);
            cx.notify();
        });
    }
    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut App) {
        self.with(window, cx, |d, window, cx| {
            match plain_clipboard(item) {
                Ok(text) => d.native_commit(None, &text),
                Err(m) => d.notice = m.into(),
            }
            window.notify_text_input_changed(&d.focus);
            cx.notify();
        });
    }
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Bounds<gpui::Pixels>> {
        self.with(window, cx, |d, _, _| d.input_bounds(range))
            .flatten()
    }
    fn character_index_for_point(
        &mut self,
        point: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<usize> {
        self.with(window, cx, |d, _, _| d.input_index_for_point(point))
            .flatten()
    }
    fn set_selected_text_range(&mut self, range: Range<usize>, window: &mut Window, cx: &mut App) {
        self.with(window, cx, |d, window, cx| {
            d.native_selection(range);
            window.notify_text_selection_changed(&d.focus);
            cx.notify();
        });
    }
    fn text_length_utf16(&mut self, window: &mut Window, cx: &mut App) -> Option<usize> {
        self.with(window, cx, |d, _, _| {
            d.input_buffer().map(|b| b.rope().len_utf16_cu())
        })
        .flatten()
    }
    fn accepts_text_input(&mut self, window: &mut Window, cx: &mut App) -> bool {
        self.with(window, cx, |d, _, _| d.input_editable())
            .unwrap_or(false)
    }
    fn prefers_ime_for_printable_keys(&mut self, window: &mut Window, cx: &mut App) -> bool {
        self.with(window, cx, |d, _, _| d.input_editable())
            .unwrap_or(false)
    }
    fn text_input_editable_range(
        &mut self,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Range<usize>> {
        self.with(window, cx, |d, _, _| d.native_editable_context())
            .flatten()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ChromeControl {
    Open,
    FontDown,
    FontUp,
    Theme,
    ClosePane,
    Tab(DocumentId),
}
const TOOLBAR: [ChromeControl; 5] = [
    ChromeControl::Open,
    ChromeControl::FontDown,
    ChromeControl::FontUp,
    ChromeControl::Theme,
    ChromeControl::ClosePane,
];
const FIND_BAR_HEIGHT: f32 = 72.;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FindPhase {
    Empty,
    Scanning,
    Ready { capped: bool },
    Failed,
}
struct FindPanel {
    target: PasteTarget,
    first_line: usize,
    query: String,
    cursor: usize,
    select_all: bool,
    epoch: u64,
    phase: FindPhase,
    ranges: Vec<Range<usize>>,
    selected: Option<usize>,
}
impl FindPanel {
    fn status(&self) -> String {
        match self.phase {
            FindPhase::Empty => "Enter literal text to find".into(),
            FindPhase::Scanning => "Searching current file…".into(),
            FindPhase::Failed => "Search canceled or unavailable".into(),
            FindPhase::Ready { capped } => {
                if self.ranges.is_empty() {
                    if capped {
                        "Too many raw matches; narrow query".into()
                    } else {
                        "No matches".into()
                    }
                } else {
                    format!(
                        "{} of {}{} grapheme-aligned matches · Enter next, Shift+Enter previous",
                        self.selected.map_or(0, |i| i + 1),
                        self.ranges.len(),
                        if capped { " shown (cap reached)" } else { "" }
                    )
                }
            }
        }
    }
}
struct Desktop {
    model: WorkspaceEditor,
    demo_documents: BTreeSet<DocumentId>,
    open_gate: OpenGate,
    open_text: String,
    find_panel: Option<FindPanel>,
    find_epoch: u64,
    find_input_epoch: u64,
    find_busy: Option<(u64, axon_core::CancelToken)>,
    find_paste_inflight: bool,
    smoke_find_stage: u8,
    local_clipboard: Option<String>,
    paste_epoch: u64,
    pending_paste: Option<(u64, PasteTarget)>,
    composition: Option<(PasteTarget, ime::Composition)>,
    composition_epoch: u64,
    input_target: Option<(ViewId, DocumentId)>,
    input_epoch: u64,
    paste_inflight: bool,
    rows: usize,
    font_size: u8,
    theme: Theme,
    row_hits: Rc<RefCell<BTreeMap<(ViewId, usize), RowHit>>>,
    syntax_worker: Option<axon_syntax::Worker>,
    syntax_cache: Option<SyntaxSnapshot>,
    syntax_attempt: Option<(DocumentId, Revision, Instant)>,
    syntax_timer_pending: bool,
    pointer_drag: Option<PointerDrag>,
    scroll_remainders: BTreeMap<ViewId, f32>,
    smoke_file: Option<SmokeFile>,
    smoke_previous: Option<DocumentId>,
    smoke_stage: u8,
    focus: FocusHandle,
    chrome_focus: BTreeMap<ChromeControl, FocusHandle>,
    notice: String,
    pending_close: Option<(DocumentId, Revision)>,
    smoke: bool,
    synthetic_os_probe: bool,
    benchmark: Option<NativeBenchmark>,
    first_frame: bool,
}
impl Drop for Desktop {
    fn drop(&mut self) {
        if let Some((_, token)) = &self.find_busy {
            token.cancel();
        }
    }
}
impl Desktop {
    fn new(
        paths: &[String],
        smoke: bool,
        benchmark: Option<NativeBenchmark>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut model = WorkspaceEditor::new();
        let native = NativeFileSystem::new();
        let mut demo_documents = BTreeSet::new();
        let mut notice = String::new();
        if paths.is_empty() || smoke {
            let mut memory = MemoryFileSystem::new();
            memory.seed_file(
                "notes.txt",
                b"Second tab - local demo, never written to disk.\n".to_vec(),
            );
            memory.seed_file(
                "demo.rs",
                if smoke {
                    smoke_demo().into_bytes()
                } else {
                    DEMO.as_bytes().to_vec()
                },
            );
            demo_documents.insert(
                model
                    .open_path(&memory, "notes.txt")
                    .expect("synthetic tab"),
            );
            demo_documents.insert(
                model
                    .open_path(&memory, "demo.rs")
                    .expect("synthetic document"),
            );
            if smoke {
                let view = model.active_view().unwrap();
                model
                    .dispatch(view, Command::Move(Movement::DocEnd))
                    .unwrap();
            }
        } else {
            for path in paths {
                if let Some(path) = absolute_path(path) {
                    if let Err(error) = model.open_path(&native, &path) {
                        notice = format!("Open refused · {error:?}");
                    }
                } else {
                    notice = "Open refused · invalid UTF-8 path".into();
                }
            }
        }
        Self {
            model,
            demo_documents,
            open_gate: OpenGate::new(),
            open_text: String::new(),
            find_panel: None,
            find_epoch: 0,
            find_input_epoch: 0,
            find_busy: None,
            find_paste_inflight: false,
            smoke_find_stage: 0,
            local_clipboard: None,
            paste_epoch: 0,
            pending_paste: None,
            composition: None,
            composition_epoch: 0,
            input_target: None,
            input_epoch: 0,
            paste_inflight: false,
            rows: 22,
            font_size: DEFAULT_FONT,
            theme: DARK_THEME,
            row_hits: Rc::new(RefCell::new(BTreeMap::new())),
            syntax_worker: axon_syntax::Worker::start().ok(),
            syntax_cache: None,
            syntax_attempt: None,
            syntax_timer_pending: false,
            pointer_drag: None,
            scroll_remainders: BTreeMap::new(),
            smoke_file: smoke.then(SmokeFile::create),
            smoke_previous: None,
            smoke_stage: 0,
            focus: cx.focus_handle(),
            chrome_focus: BTreeMap::new(),
            notice,
            pending_close: None,
            smoke,
            synthetic_os_probe: std::env::var("AXON_SYNTHETIC_OS_PROBE").ok().as_deref()
                == Some("1"),
            benchmark,
            first_frame: true,
        }
    }

    fn active_composition(&self) -> Option<&ime::Composition> {
        self.composition
            .as_ref()
            .filter(|(target, _)| PasteTarget::capture(&self.model) == Some(*target))
            .map(|(_, c)| c)
    }
    fn input_editable(&self) -> bool {
        self.open_gate.phase == OpenPhase::Idle
            && self.pending_close.is_none()
            && self.find_panel.is_none()
            && self.model.active_document().is_some_and(|id| {
                self.model
                    .tabs()
                    .iter()
                    .any(|t| t.document == id && !t.readonly)
            })
    }
    fn input_buffer(&self) -> Option<&axon_core::TextBuffer> {
        if let Some(c) = self.active_composition() {
            return Some(&c.projection);
        }
        let id = self.model.active_document()?;
        Some(self.model.editor().document(id).ok()?.buffer())
    }
    fn native_editable_context(&self) -> Option<Range<usize>> {
        let buffer = self.input_buffer()?;
        let selection = if let Some(c) = self.active_composition() {
            c.selected.clone()
        } else {
            let target = PasteTarget::capture(&self.model)?;
            ime::utf16_range(buffer, target.selection.range())?
        };
        if selection.len() > ime::MAX_QUERY_UTF16 {
            return Some(selection.start..selection.start);
        }
        let mut a = selection.start.saturating_sub(2048);
        let mut b = selection
            .end
            .saturating_add(2048)
            .min(buffer.rope().len_utf16_cu());
        while a < selection.start && ime::utf16_to_byte(buffer, a).is_none() {
            a += 1;
        }
        while b > selection.end && ime::utf16_to_byte(buffer, b).is_none() {
            b -= 1;
        }
        if b - a > ime::MAX_QUERY_UTF16 {
            return Some(selection);
        }
        Some(a..b)
    }
    fn input_range_allowed(&self, range: &Range<usize>) -> bool {
        self.native_editable_context().is_some_and(|ctx| {
            range.start >= ctx.start && range.end <= ctx.end && range.start <= range.end
        })
    }
    fn refresh_input_target(&mut self) {
        let next = self.model.active_view().zip(self.model.active_document());
        if next != self.input_target {
            self.composition = None;
            self.input_epoch = self.input_epoch.saturating_add(1);
            self.input_target = next;
        }
    }
    fn cancel_composition(&mut self) -> bool {
        if self.composition.take().is_some() {
            self.input_epoch = self.input_epoch.saturating_add(1);
            self.composition_epoch = self.composition_epoch.saturating_add(1);
            self.notice = "Composition canceled · original text retained".into();
            if self.synthetic_os_probe {
                println!("AXON_OS_INPUT_CANCEL");
            }
            true
        } else {
            false
        }
    }
    fn native_mark(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
    ) {
        self.cancel_paste();
        self.pointer_drag = None;
        if !self.input_editable() {
            return;
        }
        if text.is_empty()
            && (range.is_none()
                || self.active_composition().is_some_and(|c| {
                    c.replacement_text(range.clone(), text)
                        .is_some_and(|(next, _)| next.is_empty())
                }))
        {
            self.cancel_composition();
            return;
        }
        let Some(target) = PasteTarget::capture(&self.model) else {
            return;
        };
        if self.active_composition().is_none()
            && range.as_ref().is_some_and(|r| !self.input_range_allowed(r))
        {
            self.notice = "Composition refused · outside native editable context".into();
            return;
        }
        let Ok(doc) = self.model.editor().document(target.document) else {
            return;
        };
        let next = if let Some(c) = self.active_composition() {
            c.update(doc.buffer(), range, text, selection)
        } else {
            let raw = match range {
                Some(range) => ime::raw_range(doc.buffer(), range),
                None => Some(target.selection.range()),
            };
            raw.and_then(|raw| ime::Composition::new(doc.buffer(), raw, text.to_owned(), selection))
        };
        if let Some(c) = next {
            self.composition = Some((target, c));
            if self.synthetic_os_probe {
                println!("AXON_OS_INPUT_MARK");
            }
            self.composition_epoch = self.composition_epoch.saturating_add(1);
            self.notice = "Composing · Enter via input method commits, Esc cancels".into();
            self.follow_caret();
        } else {
            self.notice =
                "Composition refused · invalid range, line break or size; original retained".into();
        }
    }
    fn native_commit(&mut self, range: Option<Range<usize>>, text: &str) {
        if self.composition.is_some() && self.active_composition().is_none() {
            self.cancel_composition();
            return;
        }
        self.cancel_paste();
        self.pointer_drag = None;
        if !self.input_editable() {
            return;
        }
        let Some(target) = PasteTarget::capture(&self.model) else {
            return;
        };
        if self.active_composition().is_none()
            && range.as_ref().is_some_and(|r| !self.input_range_allowed(r))
        {
            self.notice = "Native input refused · outside editable context".into();
            return;
        }
        let (raw, replacement) = if let Some(c) = self.active_composition() {
            let Some((next, _)) = c.replacement_text(range, text) else {
                self.notice = "Composition commit refused · stale range".into();
                return;
            };
            if next.is_empty() {
                self.cancel_composition();
                return;
            }
            (c.original_range.clone(), next)
        } else {
            let Ok(doc) = self.model.editor().document(target.document) else {
                return;
            };
            if range.is_none() && text.is_empty() {
                return;
            }
            let Some(raw) = range.map_or_else(
                || Some(target.selection.range()),
                |r| ime::raw_range(doc.buffer(), r),
            ) else {
                self.notice = "Input refused · invalid UTF-16 range".into();
                return;
            };
            (raw, text.to_owned())
        };
        let had_mark = self.active_composition().is_some();
        match self.model.replace_input_range(
            target.view,
            target.revision,
            target.selection,
            raw,
            replacement,
        ) {
            Ok(()) => {
                if self.synthetic_os_probe {
                    println!("AXON_OS_INPUT_COMMIT marked={had_mark}");
                }
                self.composition = None;
                self.composition_epoch = self.composition_epoch.saturating_add(1);
                self.notice = String::new();
                self.follow_caret();
            }
            Err(e) => self.notice = format!("Input refused · {e:?}"),
        }
    }
    fn native_selection(&mut self, range: Range<usize>) {
        self.cancel_paste();
        if let Some((target, c)) = &mut self.composition {
            if PasteTarget::capture(&self.model) == Some(*target)
                && range.start >= c.marked.start
                && range.end <= c.marked.end
                && ime::raw_range(&c.projection, range.clone()).is_some()
            {
                c.selected = range;
                self.composition_epoch = self.composition_epoch.saturating_add(1);
            }
            return;
        }
        let Some(view) = self.model.active_view() else {
            return;
        };
        let Some(buffer) = self.input_buffer() else {
            return;
        };
        let Some(raw) = ime::raw_range(buffer, range) else {
            return;
        };
        if buffer.is_grapheme_boundary(raw.start) && buffer.is_grapheme_boundary(raw.end) {
            let _ = self.model.dispatch(
                view,
                Command::SetSelection(Selection::new(raw.start, raw.end)),
            );
            self.follow_caret();
        }
    }
    fn input_bounds(&self, range: Range<usize>) -> Option<Bounds<gpui::Pixels>> {
        let buffer = self.input_buffer()?;
        let raw = ime::raw_range(buffer, range)?;
        let view = self.model.active_view()?;
        let doc = self
            .model
            .editor()
            .document(self.model.active_document()?)
            .ok()?;
        let index = buffer.byte_to_line(raw.start).ok()?;
        let hits = self.row_hits.borrow();
        let hit = hits.get(&(view, index))?;
        let projected = self
            .active_composition()
            .filter(|c| c.line == index)
            .map(|_| self.composition_epoch);
        if hit.revision != doc.revision()
            || hit.document != doc.id()
            || hit.projection_epoch != projected
        {
            return None;
        }
        let a = hit
            .visual
            .display_for_raw(raw.start.checked_sub(hit.line_start)?)?;
        let end = raw
            .end
            .min(hit.line_start + hit.visual.boundaries.last()?.0);
        let b = hit
            .visual
            .display_for_raw(end.checked_sub(hit.line_start)?)?;
        let x1 = hit.layout.x_for_index(a);
        let x2 = hit.layout.x_for_index(b);
        Some(Bounds::new(
            gpui::point(hit.bounds.left() + x1.min(x2), hit.bounds.top()),
            size((x2 - x1).abs().max(px(2.)), hit.bounds.size.height),
        ))
    }
    fn input_index_for_point(&self, point: gpui::Point<gpui::Pixels>) -> Option<usize> {
        if self.active_composition().is_some() {
            return None;
        }
        let (_, _, byte) = self.hit_offset(self.model.active_view()?, point, false)?;
        ime::byte_to_utf16(self.input_buffer()?, byte)
    }

    fn begin_open(&mut self) {
        if self.find_panel.is_some() {
            self.notice = "Close Find before opening a file".into();
            return;
        }
        if self.composition.is_some() {
            self.notice = "Finish composition or Esc before opening files".into();
            return;
        }
        self.cancel_paste();
        self.pointer_drag = None;
        if self.pending_close.is_some() || self.open_gate.phase != OpenPhase::Idle {
            return;
        }
        if self.open_gate.begin(OpenPhase::Entry).is_some() {
            self.input_epoch = self.input_epoch.saturating_add(1);
            self.open_text.clear();
            self.notice = "Enter an explicit file path or Browse; Esc cancels".into();
        }
    }

    fn cancel_open(&mut self) {
        self.open_gate.cancel();
        self.open_text.clear();
        self.notice = "Open cancelled · existing tabs retained".into();
    }

    fn start_load(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(path) = absolute_path(&path) else {
            self.open_gate.phase = OpenPhase::Entry;
            self.notice = "Invalid or empty file path".into();
            return;
        };
        if self.model.activate_open_path(&path).is_some() {
            self.open_gate.cancel();
            self.notice = "Activated already-open tab · edits retained".into();
            return;
        }
        let Some(generation) = self.open_gate.begin(OpenPhase::Loading) else {
            self.cancel_open();
            return;
        };
        self.open_text = path.clone();
        self.notice = "Loading bounded UTF-8 file · Esc cancels result".into();
        let task = cx.background_executor().spawn(async move {
            NativeFileSystem::new().load(&path, Some(MAX_WORKSPACE_FILE_BYTES as u64))
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                view.finish_load(generation, result);
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_load(&mut self, generation: u64, result: Result<LoadedFile, LoadError>) {
        if !self.open_gate.is_current(generation, OpenPhase::Loading) {
            return;
        }
        self.open_gate.cancel();
        self.notice = match result {
            Ok(loaded) => match self.model.accept_loaded(loaded) {
                Ok(_) => "Opened · existing tabs and dirty buffers retained".into(),
                Err(error) => format!("Open refused · {error:?}"),
            },
            Err(error) => format!("Open refused · {error:?}"),
        };
        self.open_text.clear();
    }

    fn browse(&mut self, cx: &mut Context<Self>) {
        if self.open_gate.phase != OpenPhase::Entry {
            return;
        }
        let Some(epoch) = self.open_gate.begin(OpenPhase::Choosing) else {
            return;
        };
        self.notice = "Waiting for native file chooser · Esc cancels result".into();
        let answer = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open UTF-8 file".into()),
        });
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |view, cx| {
                if !view.open_gate.is_current(epoch, OpenPhase::Choosing) {
                    return;
                }
                match answer {
                    Ok(Ok(Some(paths))) if paths.len() == 1 => {
                        if let Some(path) = paths[0].to_str() {
                            view.start_load(path.to_owned(), cx);
                        } else {
                            view.open_gate.phase = OpenPhase::Entry;
                            view.notice = "Non-UTF-8 path refused · enter a path".into();
                        }
                    }
                    Ok(Ok(None)) => {
                        view.open_gate.phase = OpenPhase::Entry;
                        view.notice = "Chooser cancelled · enter a path or Esc".into();
                    }
                    _ => {
                        view.open_gate.phase = OpenPhase::Entry;
                        view.notice = "Native chooser unavailable · enter a path instead".into();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_active(&mut self, cx: &mut Context<Self>) {
        if let Some(document) = self.model.active_document() {
            self.start_save(document, cx);
        }
    }

    fn start_save(&mut self, document: DocumentId, cx: &mut Context<Self>) {
        if self.demo_documents.contains(&document) {
            self.notice = "Demo is memory-only; no disk save".into();
            return;
        }
        let job = match self.model.prepare_save(document) {
            Ok(job) => job,
            Err(error) => {
                self.notice = format!("Save unavailable · {error:?}");
                return;
            }
        };
        self.notice = "Saving snapshot… · newer edits remain unsaved".into();
        let task = cx
            .background_executor()
            .spawn(async move { job.execute(&mut NativeFileSystem::new()) });
        cx.spawn(async move |this, cx| {
            let completed = task.await;
            let _ = this.update(cx, |view, cx| {
                view.finish_save(document, completed);
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_save(&mut self, document: DocumentId, completed: CompletedWorkspaceSave) {
        self.notice = match self.model.finish_save(completed) {
            Ok(_) => {
                let dirty = self
                    .model
                    .tabs()
                    .iter()
                    .any(|tab| tab.document == document && tab.dirty);
                if self.pending_close.is_some_and(|(id, _)| id == document) {
                    self.pending_close = None;
                    if !dirty && matches!(self.model.request_close(document), Ok(CloseTab::Closed))
                    {
                        "Saved and closed".into()
                    } else {
                        "Saved snapshot · newer edits retained; review again before closing".into()
                    }
                } else if dirty {
                    "Saved snapshot · newer edits remain unsaved".into()
                } else {
                    "Saved".into()
                }
            }
            Err(error) => format!("Save refused · edits retained · {error:?}"),
        };
    }

    fn close_active(&mut self) {
        let Some(document) = self.model.active_document() else {
            return;
        };
        match self.model.request_close(document) {
            Ok(CloseTab::Closed) => {
                self.demo_documents.remove(&document);
                self.notice = "Tab closed".into();
            }
            Ok(CloseTab::NeedsConfirmation { document, revision }) => {
                self.pending_close = Some((document, revision));
                self.notice =
                    "Unsaved edits · choose Keep editing, Save and close, or Discard".into();
            }
            Err(error) => self.notice = format!("Close refused · {error:?}"),
        }
    }

    fn cancel_close(&mut self) {
        self.pending_close = None;
        self.notice = "Kept editing · no data discarded".into();
    }

    fn discard_close(&mut self) {
        if self
            .model
            .saving_document()
            .is_some_and(|id| self.pending_close.is_some_and(|(doc, _)| doc == id))
        {
            self.notice = "Save in progress · wait before discarding".into();
            return;
        }
        let Some((document, revision)) = self.pending_close.take() else {
            return;
        };
        self.notice = match self.model.confirm_discard(document, revision) {
            Ok(()) => {
                self.demo_documents.remove(&document);
                "Discarded reviewed revision · tab closed".into()
            }
            Err(error) => format!("Close refused · edits retained · {error:?}"),
        };
    }

    fn save_close(&mut self, cx: &mut Context<Self>) {
        let Some((document, revision)) = self.pending_close else {
            return;
        };
        if self.demo_documents.contains(&document) {
            self.notice = "Demo is memory-only · Keep editing or Discard".into();
            return;
        }
        if self
            .model
            .editor()
            .document(document)
            .ok()
            .is_none_or(|doc| doc.revision() != revision)
        {
            self.cancel_close();
            self.notice = "Review stale · edits retained".into();
            return;
        }
        self.start_save(document, cx);
    }

    fn next_tab_direction(&mut self, reverse: bool) {
        let tabs = self.model.tabs();
        if tabs.is_empty() {
            return;
        }
        let at = tabs
            .iter()
            .position(|tab| Some(tab.document) == self.model.active_document())
            .unwrap_or(0);
        let _ = self.model.activate(
            tabs[if reverse {
                (at + tabs.len() - 1) % tabs.len()
            } else {
                (at + 1) % tabs.len()
            }]
            .document,
        );
    }

    fn caret_visible(&self, rows: usize) -> bool {
        let Some(view) = self.model.active_view() else {
            return false;
        };
        let Ok(state) = self.model.editor().view(view) else {
            return false;
        };
        let Ok(doc) = self.model.editor().document(state.document) else {
            return false;
        };
        let Ok(line) = doc.buffer().byte_to_line(state.selections.primary().head) else {
            return false;
        };
        self.model
            .tabs()
            .iter()
            .flat_map(|tab| &tab.panes)
            .find(|pane| pane.view == view)
            .is_some_and(|pane| {
                line >= pane.first_line && line < pane.first_line.saturating_add(rows)
            })
    }

    fn resize_rows(&mut self, height: f32) {
        let adjusted = if self.find_panel.is_some() {
            height - FIND_BAR_HEIGHT
        } else {
            height
        };
        let rows = visible_rows(adjusted, row_height(self.font_size));
        if rows != self.rows {
            let was_visible = self.caret_visible(self.rows);
            self.rows = rows;
            // Preserve manual scroll if its caret was deliberately offscreen.
            if was_visible && rows > 0 {
                self.follow_caret();
            }
        }
    }

    fn scroll_pane(&mut self, view: ViewId, delta: f32) {
        if self.pending_close.is_some() || self.open_gate.phase != OpenPhase::Idle {
            return;
        }
        let Some(pane) = self
            .model
            .tabs()
            .iter()
            .filter(|tab| Some(tab.document) == self.model.active_document())
            .flat_map(|tab| &tab.panes)
            .find(|pane| pane.view == view)
            .copied()
        else {
            return;
        };
        let step = scroll_step(
            self.scroll_remainders.entry(view).or_default(),
            delta,
            row_height(self.font_size),
        );
        if step != 0 {
            let _ = self
                .model
                .scroll_to(view, pane.first_line.saturating_add_signed(step));
        }
    }

    fn close_focused_split(&mut self) {
        if self.find_panel.is_some() {
            self.notice = "Close Find before closing a pane".into();
            return;
        }
        if self.composition.is_some() {
            self.notice = "Finish composition or Esc before closing a pane".into();
            return;
        }
        self.cancel_paste();
        if self.pending_close.is_some() || self.open_gate.phase != OpenPhase::Idle {
            return;
        }
        if let Some(view) = self.model.active_view() {
            self.notice = match self.model.close_split(view) {
                Ok(()) => {
                    self.scroll_remainders.remove(&view);
                    "Closed pane · document and edits retained".into()
                }
                Err(error) => format!("Close pane unavailable · {error:?}"),
            };
        }
    }

    fn follow_caret(&mut self) {
        if self.rows == 0 {
            return;
        }
        let Some(view) = self.model.active_view() else {
            return;
        };
        let Some(document) = self.model.active_document() else {
            return;
        };
        let Ok(state) = self.model.editor().view(view) else {
            return;
        };
        let Ok(doc) = self.model.editor().document(document) else {
            return;
        };
        let Ok(line) = doc.buffer().byte_to_line(state.selections.primary().head) else {
            return;
        };
        let tabs = self.model.tabs();
        let Some(pane) = tabs
            .iter()
            .flat_map(|tab| &tab.panes)
            .find(|pane| pane.view == view)
        else {
            return;
        };
        if line < pane.first_line {
            let _ = self.model.scroll_to(view, line);
        } else if line >= pane.first_line.saturating_add(self.rows) {
            let _ = self
                .model
                .scroll_to(view, line.saturating_sub(self.rows - 1));
        }
    }

    fn command(&mut self, command: Command) {
        let Some(view) = self.model.active_view() else {
            return;
        };
        self.notice = match self.model.dispatch(view, command) {
            Ok(()) => String::new(),
            Err(error) => format!("Edit refused · {error:?}"),
        };
        self.follow_caret();
    }

    fn cancel_paste(&mut self) -> bool {
        if self.pending_paste.take().is_some() {
            self.notice = "Paste cancelled · editor state retained".into();
            true
        } else {
            false
        }
    }

    fn copy_or_cut(&mut self, cut: bool, cx: &mut Context<Self>) {
        let Some(view) = self.model.active_view() else {
            return;
        };
        let result = if cut {
            self.model.cut_selection(view)
        } else {
            self.model.copy_selection(view)
        };
        match result {
            Ok(text) => {
                // OS clipboard writes are best-effort in GPUI. Keep a recovery
                // copy in RAM, never silently rely on successful OS ownership.
                self.local_clipboard = Some(text.clone());
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                self.notice = if cut {
                    "Cut · local recovery copy retained (Ctrl+Shift+V)"
                } else {
                    "Copied · local copy retained (Ctrl+Shift+V)"
                }
                .into();
                if cut {
                    self.follow_caret();
                }
            }
            Err(error) => self.notice = format!("Clipboard edit refused · {error:?}"),
        }
    }

    fn paste_local(&mut self) {
        let Some(view) = self.model.active_view() else {
            return;
        };
        let Some(text) = self.local_clipboard.clone() else {
            self.notice = "Local clipboard is empty".into();
            return;
        };
        self.notice = match self.model.paste_text(view, text) {
            Ok(()) => {
                self.follow_caret();
                "Pasted local recovery copy".into()
            }
            Err(error) => format!("Paste refused · {error:?}"),
        };
    }

    fn begin_paste(&mut self, cx: &mut Context<Self>) {
        if self.paste_inflight {
            self.notice = "Previous clipboard read still resolving · try again shortly".into();
            return;
        }
        let Some(target) = PasteTarget::capture(&self.model) else {
            self.notice = "Paste requires one active selection".into();
            return;
        };
        if self
            .model
            .tabs()
            .iter()
            .any(|tab| tab.document == target.document && tab.readonly)
        {
            self.notice = "Paste refused · read-only file".into();
            return;
        }
        let Some(epoch) = self.paste_epoch.checked_add(1) else {
            self.notice = "Paste request limit reached".into();
            return;
        };
        self.paste_epoch = epoch;
        self.pending_paste = Some((epoch, target));
        self.paste_inflight = true;
        self.notice = "Reading clipboard… · Esc cancels".into();
        // Read the platform clipboard only on an explicit paste gesture.
        let task = cx.read_from_clipboard_async();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |desktop, cx| {
                desktop.finish_paste(epoch, result);
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_paste(
        &mut self,
        epoch: u64,
        result: Result<Option<ClipboardItem>, ClipboardReadError>,
    ) {
        self.paste_inflight = false;
        let Some((pending_epoch, target)) = self.pending_paste else {
            return;
        };
        if epoch != pending_epoch {
            return;
        }
        self.pending_paste = None;
        if self.pending_close.is_some()
            || self.open_gate.phase != OpenPhase::Idle
            || PasteTarget::capture(&self.model) != Some(target)
        {
            self.notice = "Paste cancelled · target changed".into();
            return;
        }
        let text = match result {
            Ok(Some(item)) => match plain_clipboard(item) {
                Ok(text) => text,
                Err(message) => {
                    self.notice = message.into();
                    return;
                }
            },
            _ => {
                self.notice =
                    "Clipboard unavailable or empty · Ctrl+Shift+V uses local recovery copy".into();
                return;
            }
        };
        self.notice = match self.model.paste_text(target.view, text) {
            Ok(()) => {
                self.follow_caret();
                "Pasted plain text".into()
            }
            Err(error) => format!("Paste refused · {error:?}"),
        };
    }

    fn toolbar_controls(&self) -> Vec<ChromeControl> {
        let split = self
            .model
            .tabs()
            .iter()
            .any(|t| Some(t.document) == self.model.active_document() && t.panes.len() == 2);
        TOOLBAR
            .into_iter()
            .filter(|c| *c != ChromeControl::ClosePane || split)
            .collect()
    }
    fn tab_controls(&self) -> Vec<ChromeControl> {
        self.model
            .tabs()
            .iter()
            .map(|t| ChromeControl::Tab(t.document))
            .collect()
    }
    fn refresh_chrome_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let controls = self
            .toolbar_controls()
            .into_iter()
            .chain(self.tab_controls())
            .collect::<BTreeSet<_>>();
        if self
            .chrome_focus
            .iter()
            .any(|(control, focus)| !controls.contains(control) && focus.is_focused(window))
        {
            self.focus.focus(window, cx);
        }
        self.chrome_focus
            .retain(|control, _| controls.contains(control));
        for control in controls {
            self.chrome_focus
                .entry(control)
                .or_insert_with(|| cx.focus_handle());
        }
    }
    fn focused_control(&self, window: &Window) -> Option<ChromeControl> {
        self.chrome_focus
            .iter()
            .find_map(|(control, handle)| handle.is_focused(window).then_some(*control))
    }
    fn focus_control(
        &mut self,
        control: ChromeControl,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.input_epoch = self.input_epoch.saturating_add(1);
        if let Some(handle) = self.chrome_focus.get(&control) {
            handle.focus(window, cx);
        }
    }
    fn focus_chrome_cycle(&mut self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        let tabs = self.tab_controls();
        let toolbar = self.toolbar_controls();
        let active = self
            .model
            .active_document()
            .map(ChromeControl::Tab)
            .or_else(|| tabs.first().copied());
        let target = match (self.focused_control(window), reverse) {
            (None, false) => toolbar.first().copied(),
            (None, true) => active.or_else(|| toolbar.last().copied()),
            (Some(ChromeControl::Tab(_)), false) => None,
            (Some(ChromeControl::Tab(_)), true) => toolbar.first().copied(),
            (Some(_), false) => active,
            (Some(_), true) => None,
        };
        if let Some(control) = target {
            self.focus_control(control, window, cx);
        } else {
            self.focus.focus(window, cx);
        }
    }
    fn activate_control(
        &mut self,
        control: ChromeControl,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match control {
            ChromeControl::Open => {
                self.begin_open();
                self.focus.focus(window, cx);
            }
            ChromeControl::FontDown => self.set_font(self.font_size.saturating_sub(1)),
            ChromeControl::FontUp => self.set_font(self.font_size.saturating_add(1)),
            ChromeControl::Theme => self.toggle_theme(),
            ChromeControl::ClosePane => {
                self.close_focused_split();
                self.focus.focus(window, cx);
            }
            ChromeControl::Tab(id) => {
                self.cancel_paste();
                self.pointer_drag = None;
                let _ = self.model.activate(id);
            }
        }
    }
    fn route_chrome_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.open_gate.phase != OpenPhase::Idle
            || self.pending_close.is_some()
            || self.composition.is_some()
        {
            return false;
        }
        let k = &event.keystroke;
        let m = k.modifiers;
        if k.key == "f6" && !m.alt && !m.control && !m.platform {
            self.focus_chrome_cycle(m.shift, window, cx);
            cx.stop_propagation();
            cx.notify();
            return true;
        }
        let Some(control) = self.focused_control(window) else {
            return false;
        };
        let mut handled = true;
        match k.key.as_str() {
            "escape" => self.focus.focus(window, cx),
            "enter" | "space" if !m.control && !m.alt && !m.platform => {
                self.activate_control(control, window, cx)
            }
            "tab" if m.control && !m.alt && !m.platform => {
                self.next_tab_direction(m.shift);
                if let Some(id) = self.model.active_document() {
                    self.focus_control(ChromeControl::Tab(id), window, cx);
                }
            }
            "left" | "right" | "tab" if !m.control && !m.alt && !m.platform => {
                let group = if matches!(control, ChromeControl::Tab(_)) {
                    self.tab_controls()
                } else {
                    self.toolbar_controls()
                };
                if let Some(i) = group.iter().position(|c| *c == control) {
                    let back = k.key == "left" || (k.key == "tab" && m.shift);
                    let next = if back {
                        (i + group.len() - 1) % group.len()
                    } else {
                        (i + 1) % group.len()
                    };
                    self.focus_control(group[next], window, cx);
                }
            }
            _ => {
                handled = false;
            }
        }
        // Do not route ordinary characters to the editor when a chrome control
        // holds actual keyboard focus. Unhandled system shortcuts can propagate.
        if handled {
            cx.stop_propagation();
            cx.notify();
        }
        true
    }
    fn set_font(&mut self, font: u8) {
        if self.find_panel.is_some() {
            return;
        }
        if self.composition.is_some()
            || self.open_gate.phase != OpenPhase::Idle
            || self.pending_close.is_some()
        {
            self.notice = "Finish active prompt/composition before changing font".into();
            return;
        }
        self.font_size = font.clamp(MIN_FONT, MAX_FONT);
        self.notice = format!("Editor font {} px · Ctrl+=/−/0", self.font_size);
    }
    fn toggle_theme(&mut self) {
        if self.find_panel.is_some() {
            return;
        }
        if self.composition.is_some()
            || self.open_gate.phase != OpenPhase::Idle
            || self.pending_close.is_some()
        {
            self.notice = "Finish active prompt/composition before changing theme".into();
            return;
        }
        self.theme = if self.theme.light {
            DARK_THEME
        } else {
            LIGHT_THEME
        };
        self.notice = if self.theme.light {
            "Light theme"
        } else {
            "Dark theme"
        }
        .into();
    }
    fn find_target_valid(&self, target: PasteTarget) -> bool {
        self.model.active_document() == Some(target.document)
            && self.model.active_view() == Some(target.view)
            && self
                .model
                .editor()
                .document(target.document)
                .is_ok_and(|doc| doc.revision() == target.revision)
    }
    fn begin_find(&mut self, cx: &mut Context<Self>) {
        self.find_input_epoch = self.find_input_epoch.saturating_add(1);
        if self.open_gate.phase != OpenPhase::Idle
            || self.pending_close.is_some()
            || self.composition.is_some()
        {
            return;
        }
        if self.find_panel.is_some() {
            if let Some(panel) = &mut self.find_panel {
                panel.select_all = true;
            }
            return;
        }
        let Some(target) = PasteTarget::capture(&self.model) else {
            return;
        };
        let first_line = self
            .model
            .tabs()
            .iter()
            .flat_map(|t| &t.panes)
            .find(|p| p.view == target.view)
            .map_or(0, |p| p.first_line);
        let query = self
            .model
            .copy_selection(target.view)
            .ok()
            .filter(|s| s.len() <= find::MAX_QUERY_BYTES && !s.chars().any(char::is_control))
            .unwrap_or_default();
        self.input_epoch = self.input_epoch.saturating_add(1);
        self.pointer_drag = None;
        self.cancel_paste();
        self.find_panel = Some(FindPanel {
            target,
            first_line,
            cursor: query.len(),
            select_all: !query.is_empty(),
            query,
            epoch: 0,
            phase: FindPhase::Empty,
            ranges: Vec::new(),
            selected: None,
        });
        self.find_query_changed(cx);
    }
    fn restore_find_origin(&mut self, target: PasteTarget, first_line: usize) {
        if self.find_target_valid(target) {
            let _ = self
                .model
                .dispatch(target.view, Command::SetSelection(target.selection));
            let _ = self.model.scroll_to(target.view, first_line);
        }
    }
    fn close_find(&mut self, keep: bool) {
        self.find_input_epoch = self.find_input_epoch.saturating_add(1);
        if let Some(panel) = self.find_panel.take() {
            if !keep {
                self.restore_find_origin(panel.target, panel.first_line);
            }
            self.notice = if keep {
                "Find closed · selected result retained"
            } else {
                "Find canceled · original selection and scroll restored"
            }
            .into();
        }
        if let Some((_, token)) = &self.find_busy {
            token.cancel();
        }
        self.input_epoch = self.input_epoch.saturating_add(1);
    }
    fn find_query_changed(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.find_panel else {
            return;
        };
        let Some(epoch) = self.find_epoch.checked_add(1) else {
            panel.phase = FindPhase::Failed;
            return;
        };
        self.find_epoch = epoch;
        panel.epoch = epoch;
        panel.ranges.clear();
        panel.selected = None;
        panel.phase = if panel.query.is_empty() {
            FindPhase::Empty
        } else {
            FindPhase::Scanning
        };
        let target = panel.target;
        let first_line = panel.first_line;
        self.restore_find_origin(target, first_line);
        if let Some((_, token)) = &self.find_busy {
            token.cancel();
            return;
        }
        self.start_find_worker(cx);
    }
    fn start_find_worker(&mut self, cx: &mut Context<Self>) {
        if self.find_busy.is_some() {
            return;
        }
        let Some(panel) = &self.find_panel else {
            return;
        };
        if panel.query.is_empty() || !self.find_target_valid(panel.target) {
            return;
        }
        let epoch = panel.epoch;
        let query = panel.query.clone();
        let doc = self.model.editor().document(panel.target.document).unwrap();
        let snapshot = doc.buffer().clone();
        let token = axon_core::CancelToken::new();
        self.find_busy = Some((epoch, token.clone()));
        let task = cx
            .background_executor()
            .spawn(async move { find::scan(&snapshot, &query, &token) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |d, cx| {
                d.finish_find_worker(epoch, result, cx);
                cx.notify();
            });
        })
        .detach();
    }
    fn finish_find_worker(
        &mut self,
        epoch: u64,
        result: Result<find::FindResult, axon_core::SearchError>,
        cx: &mut Context<Self>,
    ) {
        if !self.find_busy.as_ref().is_some_and(|(e, _)| *e == epoch) {
            return;
        }
        self.find_busy = None;
        let Some(panel) = &self.find_panel else {
            return;
        };
        if panel.epoch != epoch {
            self.start_find_worker(cx);
            return;
        }
        if !self.find_target_valid(panel.target) {
            self.close_find(false);
            return;
        }
        let Some(panel) = &mut self.find_panel else {
            return;
        };
        match result {
            Ok(result) => {
                panel.phase = FindPhase::Ready {
                    capped: result.capped,
                };
                panel.ranges = result.ranges;
                if !panel.ranges.is_empty() {
                    let at = panel
                        .ranges
                        .partition_point(|r| r.start < panel.target.selection.head)
                        % panel.ranges.len();
                    panel.selected = Some(at);
                }
            }
            Err(_) => panel.phase = FindPhase::Failed,
        }
        self.apply_find_selection();
    }
    fn apply_find_selection(&mut self) {
        let Some(panel) = &self.find_panel else {
            return;
        };
        let Some(index) = panel.selected else {
            return;
        };
        let Some(range) = panel.ranges.get(index).cloned() else {
            return;
        };
        let target = panel.target;
        if self.find_target_valid(target) {
            let _ = self.model.dispatch(
                target.view,
                Command::SetSelection(Selection::new(range.start, range.end)),
            );
            self.follow_caret();
        }
    }
    fn find_next(&mut self, reverse: bool) {
        self.find_input_epoch = self.find_input_epoch.saturating_add(1);
        let Some(panel) = &mut self.find_panel else {
            return;
        };
        let count = panel.ranges.len();
        if count == 0 {
            return;
        }
        let at = panel.selected.unwrap_or(0);
        panel.selected = Some(if reverse {
            (at + count - 1) % count
        } else {
            (at + 1) % count
        });
        self.apply_find_selection();
    }
    fn find_insert(&mut self, text: &str, cx: &mut Context<Self>) {
        if text.chars().any(char::is_control) {
            return;
        }
        let Some(panel) = &mut self.find_panel else {
            return;
        };
        let range = if panel.select_all {
            0..panel.query.len()
        } else {
            panel.cursor..panel.cursor
        };
        if panel.query.len() - range.len() + text.len() > find::MAX_QUERY_BYTES {
            self.notice = "Find query limit is 256 UTF-8 bytes".into();
            return;
        }
        let start = range.start;
        panel.query.replace_range(range, text);
        panel.cursor = start + text.len();
        panel.select_all = false;
        let buffer = axon_core::TextBuffer::new(panel.query.clone());
        if !buffer.is_grapheme_boundary(panel.cursor) {
            panel.cursor = buffer.next_grapheme_boundary(panel.cursor);
        }
        self.find_query_changed(cx);
    }
    fn find_edit_key(&mut self, k: &Keystroke, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.find_panel else {
            return;
        };
        let buffer = axon_core::TextBuffer::new(panel.query.clone());
        match k.key.as_str() {
            "left" => {
                panel.cursor = if panel.select_all {
                    0
                } else {
                    buffer.prev_grapheme_boundary(panel.cursor)
                };
                panel.select_all = false;
            }
            "right" => {
                panel.cursor = if panel.select_all {
                    panel.query.len()
                } else {
                    buffer.next_grapheme_boundary(panel.cursor)
                };
                panel.select_all = false;
            }
            "home" => {
                panel.cursor = 0;
                panel.select_all = false;
            }
            "end" => {
                panel.cursor = panel.query.len();
                panel.select_all = false;
            }
            "backspace" | "delete" => {
                let range = if panel.select_all {
                    0..panel.query.len()
                } else if k.key == "backspace" {
                    buffer.prev_grapheme_boundary(panel.cursor)..panel.cursor
                } else {
                    panel.cursor..buffer.next_grapheme_boundary(panel.cursor)
                };
                let start = range.start;
                panel.query.replace_range(range, "");
                panel.cursor = start;
                panel.select_all = false;
                self.find_query_changed(cx);
            }
            _ => {
                if let Some(text) = &k.key_char {
                    self.find_insert(text, cx);
                }
            }
        }
    }
    fn find_paste(&mut self, cx: &mut Context<Self>) {
        if self.find_paste_inflight {
            return;
        }
        let Some(panel) = &self.find_panel else {
            return;
        };
        let snapshot = (
            panel.epoch,
            panel.cursor,
            panel.select_all,
            self.find_input_epoch,
        );
        self.find_paste_inflight = true;
        let task = cx.read_from_clipboard_async();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |d, cx| {
                d.find_paste_inflight = false;
                if d.find_panel.as_ref().is_some_and(|p| {
                    (p.epoch, p.cursor, p.select_all, d.find_input_epoch) == snapshot
                }) {
                    match result {
                        Ok(Some(item)) => match plain_clipboard(item) {
                            Ok(text) => d.find_insert(&text, cx),
                            Err(message) => d.notice = message.into(),
                        },
                        _ => d.notice = "Clipboard unavailable or empty".into(),
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn find_key(&mut self, k: &Keystroke, cx: &mut Context<Self>) {
        self.find_input_epoch = self.find_input_epoch.saturating_add(1);
        let control = k.modifiers.control && !k.modifiers.alt && !k.modifiers.platform;
        match k.key.as_str() {
            "escape" => self.close_find(false),
            "enter" if control => self.close_find(true),
            "enter" | "f3" => self.find_next(k.modifiers.shift),
            "a" if control => {
                if let Some(panel) = &mut self.find_panel {
                    panel.select_all = true;
                }
            }
            "f" if control => {
                if let Some(panel) = &mut self.find_panel {
                    panel.select_all = true;
                }
            }
            "v" if control && k.modifiers.shift => {
                if let Some(text) = self.local_clipboard.clone() {
                    self.find_insert(&text, cx);
                }
            }
            "v" if control => self.find_paste(cx),
            _ if !k.modifiers.control && !k.modifiers.alt && !k.modifiers.platform => {
                self.find_edit_key(k, cx)
            }
            _ => {}
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        let m = k.modifiers;
        let control = m.control && !m.alt && !m.platform;
        if self.composition.is_some() {
            if k.key == "escape" {
                self.cancel_composition();
                window.notify_text_input_changed(&self.focus);
                cx.stop_propagation();
                cx.notify();
            } else if control || m.platform {
                self.notice = "Finish composition or Esc before shortcuts".into();
                cx.stop_propagation();
                cx.notify();
            }
            // Otherwise the native input method owns the composing keystroke.
            return;
        }
        // Any subsequent keystroke cancels the prior paste request, including
        // navigation away and back before a slow platform reply.
        self.pointer_drag = None;
        let cancelled = self.cancel_paste();
        if self.find_panel.is_some() {
            self.find_key(k, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if control
            && k.key == "f"
            && self.open_gate.phase == OpenPhase::Idle
            && self.pending_close.is_none()
        {
            self.begin_find(cx);
            self.focus.focus(window, cx);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.route_chrome_key(event, window, cx) {
            if cancelled {
                cx.notify();
            }
            return;
        }
        if m.alt
            && !m.control
            && !m.platform
            && k.key == "t"
            && self.open_gate.phase == OpenPhase::Idle
            && self.pending_close.is_none()
        {
            self.toggle_theme();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if cancelled && k.key == "escape" {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let handled = if self.open_gate.phase != OpenPhase::Idle {
            if k.key == "escape" {
                self.cancel_open();
                true
            } else if self.open_gate.phase == OpenPhase::Entry {
                match k.key.as_str() {
                    "enter" => {
                        self.start_load(self.open_text.clone(), cx);
                        true
                    }
                    "backspace" => {
                        self.open_text.pop();
                        true
                    }
                    _ if !m.control && !m.alt && !m.platform => {
                        if let Some(text) = &k.key_char {
                            if !text.chars().any(char::is_control)
                                && self.open_text.len() + text.len() <= OPEN_PATH_LIMIT
                            {
                                self.open_text.push_str(text);
                            }
                            true
                        } else {
                            false
                        }
                    }
                    _ => false,
                }
            } else {
                false
            }
        } else if self.pending_close.is_some() {
            if k.key == "escape" {
                self.cancel_close();
                true
            } else if control && k.key == "s" {
                self.save_close(cx);
                true
            } else if control && m.shift && k.key == "d" {
                self.discard_close();
                true
            } else {
                false
            }
        } else if control {
            match k.key.as_str() {
                "=" | "equal" | "+" | "plus" => {
                    self.set_font(self.font_size.saturating_add(1));
                    true
                }
                "-" | "minus" => {
                    self.set_font(self.font_size.saturating_sub(1));
                    true
                }
                "0" => {
                    self.set_font(DEFAULT_FONT);
                    true
                }
                "o" => {
                    self.begin_open();
                    true
                }
                "c" => {
                    self.copy_or_cut(false, cx);
                    true
                }
                "x" => {
                    self.copy_or_cut(true, cx);
                    true
                }
                "v" if m.shift => {
                    self.paste_local();
                    true
                }
                "v" => {
                    self.begin_paste(cx);
                    true
                }
                "s" => {
                    self.save_active(cx);
                    true
                }
                "z" if m.shift => {
                    self.command(Command::Redo);
                    true
                }
                "z" => {
                    self.command(Command::Undo);
                    true
                }
                "y" => {
                    self.command(Command::Redo);
                    true
                }
                "tab" => {
                    self.next_tab_direction(m.shift);
                    true
                }
                "w" => {
                    self.close_active();
                    true
                }
                "\\" | "backslash" if m.shift => {
                    self.close_focused_split();
                    true
                }
                "\\" | "backslash" => {
                    self.notice = match self.model.split_active() {
                        Ok(_) => "Split · same document".into(),
                        Err(error) => format!("Split unavailable · {error:?}"),
                    };
                    true
                }
                "a" => {
                    if let Some(id) = self.model.active_document() {
                        if let Ok(doc) = self.model.editor().document(id) {
                            let len = doc.buffer().len_bytes();
                            self.command(Command::SetSelection(Selection::new(0, len)));
                        }
                    };
                    true
                }
                "home" => {
                    self.command(Command::Move(Movement::DocStart));
                    true
                }
                "end" => {
                    self.command(Command::Move(Movement::DocEnd));
                    true
                }
                _ => false,
            }
        } else if !m.control && !m.alt && !m.platform {
            let movement = match k.key.as_str() {
                "left" => Some(Movement::Left),
                "right" => Some(Movement::Right),
                "up" => Some(Movement::Up),
                "down" => Some(Movement::Down),
                "home" => Some(Movement::LineStart),
                "end" => Some(Movement::LineEnd),
                _ => None,
            };
            if let Some(movement) = movement {
                if m.shift {
                    if let Some(view) = self.model.active_view() {
                        if let Ok(state) = self.model.editor().view(view) {
                            if let Ok(doc) = self.model.editor().document(state.document) {
                                let selection = state.selections.primary();
                                let (head, _) = move_offset(
                                    doc.buffer(),
                                    selection.head,
                                    movement,
                                    state.preferred_col,
                                    state.tab_width,
                                );
                                self.command(Command::SetSelection(Selection::new(
                                    selection.anchor,
                                    head,
                                )));
                            }
                        }
                    }
                } else {
                    self.command(Command::Move(movement));
                }
                true
            } else {
                match k.key.as_str() {
                    "backspace" => {
                        self.command(Command::DeleteBackward);
                        true
                    }
                    "delete" => {
                        self.command(Command::DeleteForward);
                        true
                    }
                    "enter" => {
                        let eol = if self
                            .model
                            .active_document()
                            .and_then(|id| self.model.editor().document(id).ok())
                            .is_some_and(|doc| doc.line_ending() == LineEnding::Crlf)
                        {
                            "\r\n"
                        } else {
                            "\n"
                        };
                        self.command(Command::Insert(eol.into()));
                        true
                    }
                    "tab" => {
                        self.command(Command::Insert("\t".into()));
                        true
                    }
                    _ => {
                        if let Some(text) = &k.key_char {
                            if !text.chars().any(char::is_control) {
                                if self.synthetic_os_probe && !text.is_ascii() {
                                    println!("AXON_OS_UNICODE_KEY");
                                }
                                self.command(Command::Insert(text.clone()));
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    }
                }
            }
        } else {
            false
        };
        if handled {
            cx.stop_propagation();
            window.notify_text_input_changed(&self.focus);
        }
        if handled || cancelled {
            cx.notify();
        }
    }

    fn hit_offset(
        &self,
        view: ViewId,
        point: gpui::Point<gpui::Pixels>,
        drag: bool,
    ) -> Option<(DocumentId, Revision, usize)> {
        let state = self.model.editor().view(view).ok()?;
        let doc = self.model.editor().document(state.document).ok()?;
        let hits = self.row_hits.borrow();
        let hit = hits
            .iter()
            .find(|((v, _), hit)| {
                *v == view
                    && hit.document == state.document
                    && hit.revision == doc.revision()
                    && hit.projection_epoch.is_none()
                    && point.y >= hit.bounds.top()
                    && point.y < hit.bounds.bottom()
                    && (drag || hit.bounds.contains(&point))
            })?
            .1;
        let x = (point.x - hit.bounds.left()).max(px(0.));
        let raw = hit
            .visual
            .raw_for_display(hit.layout.closest_index_for_x(x));
        let byte = hit.line_start.checked_add(raw)?;
        let buffer = doc.buffer();
        let byte = if buffer.is_grapheme_boundary(byte) {
            byte
        } else {
            let left = buffer.prev_grapheme_boundary(byte);
            let right = buffer.next_grapheme_boundary(byte);
            let lx = hit
                .visual
                .display_for_raw(left.saturating_sub(hit.line_start))
                .map(|i| hit.layout.x_for_index(i));
            let rx = hit
                .visual
                .display_for_raw(right.saturating_sub(hit.line_start))
                .map(|i| hit.layout.x_for_index(i));
            match (lx, rx) {
                (Some(lx), Some(rx)) if f32::from(x - lx).abs() > f32::from(x - rx).abs() => right,
                (Some(_), _) => left,
                (_, Some(_)) => right,
                _ => return None,
            }
        };
        Some((state.document, doc.revision(), byte))
    }
    fn pointer_down(&mut self, view: ViewId, point: gpui::Point<gpui::Pixels>, shift: bool) {
        if self.find_panel.is_some() {
            return;
        }
        if self.composition.is_some() {
            self.cancel_composition();
            return;
        }
        self.cancel_paste();
        self.pointer_drag = None;
        if self.pending_close.is_some() || self.open_gate.phase != OpenPhase::Idle {
            return;
        }
        if self.model.focus_view(view).is_err() {
            return;
        }
        let Some((document, revision, byte)) = self.hit_offset(view, point, false) else {
            return;
        };
        let anchor = if shift {
            self.model
                .editor()
                .view(view)
                .unwrap()
                .selections
                .primary()
                .anchor
        } else {
            byte
        };
        if self
            .model
            .dispatch(view, Command::SetSelection(Selection::new(anchor, byte)))
            .is_ok()
        {
            self.pointer_drag = Some(PointerDrag {
                view,
                document,
                revision,
                anchor,
            });
        }
    }
    fn pointer_move(&mut self, view: ViewId, event: &gpui::MouseMoveEvent) -> bool {
        let Some(drag) = self.pointer_drag else {
            return false;
        };
        if !event.dragging() {
            self.pointer_drag = None;
            return false;
        }
        if drag.view != view || self.model.active_view() != Some(view) {
            return false;
        }
        let Some((document, revision, byte)) = self.hit_offset(view, event.position, true) else {
            return false;
        };
        if document != drag.document || revision != drag.revision {
            self.pointer_drag = None;
            return false;
        }
        let next = Selection::new(drag.anchor, byte);
        if self
            .model
            .editor()
            .view(view)
            .ok()
            .is_some_and(|state| state.selections.primary() == next)
        {
            return false;
        }
        self.model
            .dispatch(view, Command::SetSelection(next))
            .is_ok()
    }

    fn refresh_syntax(&mut self, cx: &mut Context<Self>) {
        let Some(document) = self.model.active_document() else {
            self.syntax_cache = None;
            self.syntax_attempt = None;
            return;
        };
        let rust = self
            .model
            .tabs()
            .iter()
            .any(|tab| tab.document == document && tab.path.ends_with(".rs"));
        let Ok(doc) = self.model.editor().document(document) else {
            return;
        };
        let revision = doc.revision();
        if !rust || doc.buffer().len_bytes() > axon_syntax::MAX_BYTES {
            self.syntax_cache = None;
            self.syntax_attempt = None;
            return;
        }
        if self
            .syntax_cache
            .as_ref()
            .is_some_and(|s| s.document == document && s.revision == revision)
        {
            return;
        }
        self.syntax_cache = None;
        let Some(worker) = &mut self.syntax_worker else {
            assert!(
                !(self.smoke && self.first_frame),
                "syntax worker did not start"
            );
            return;
        };
        if !self
            .syntax_attempt
            .is_some_and(|(id, rev, _)| id == document && rev == revision)
        {
            self.syntax_attempt = Some((document, revision, Instant::now()));
        }
        if let Some(spans) = worker.poll_ready(document.0, revision.get(), doc.buffer()) {
            self.syntax_cache = Some(SyntaxSnapshot {
                document,
                revision,
                spans: spans.to_vec(),
            });
            return;
        }
        if self
            .syntax_attempt
            .is_some_and(|(_, _, start)| start.elapsed() >= Duration::from_secs(2))
        {
            assert!(
                !(self.smoke && self.first_frame),
                "native Rust syntax result timed out"
            );
            return;
        }
        if self.syntax_timer_pending {
            return;
        }
        self.syntax_timer_pending = true;
        let timer = cx.background_executor().timer(Duration::from_millis(25));
        cx.spawn(async move |this, cx| {
            timer.await;
            let _ = this.update(cx, |view, cx| {
                view.syntax_timer_pending = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn line_row(
        &self,
        view: ViewId,
        index: usize,
        line: &str,
        a11y_active: bool,
    ) -> impl IntoElement {
        let state = self.model.editor().view(view).expect("rendered view");
        let doc = self
            .model
            .editor()
            .document(state.document)
            .expect("rendered document");
        let composition = self
            .active_composition()
            .filter(|c| self.model.active_view() == Some(view) && c.line == index);
        let projected_line = composition.and_then(|c| {
            c.projection
                .line_without_eol(index)
                .ok()
                .map(|value| value.to_string())
        });
        let line = projected_line.as_deref().unwrap_or(line);
        let source = composition.map_or(doc.buffer(), |c| &c.projection);
        let sel = composition
            .and_then(|c| ime::raw_range(&c.projection, c.selected.clone()))
            .map(|r| Selection::new(r.start, r.end))
            .unwrap_or(state.selections.primary());
        let caret = source
            .byte_to_position(sel.head, PositionEncoding::Utf8)
            .ok();
        let active_line =
            caret.is_some_and(|p| p.line == index) && self.model.active_view() == Some(view);
        let line_start = source.line_byte_range(index).expect("visible line").start;
        let range = sel.range();
        let selected_start = range.start.saturating_sub(line_start).min(line.len());
        let selected_end = range.end.saturating_sub(line_start).min(line.len());
        let caret_col = if active_line && sel.is_empty() {
            caret.map(|p| p.column.min(line.len()))
        } else {
            None
        };
        let mark_raw = composition.and_then(|c| ime::raw_range(&c.projection, c.marked.clone()));
        let projection_epoch = composition.map(|_| self.composition_epoch);
        let visual = VisualLine::new(line);
        let accessible_line = a11y_active.then(|| format!("Line {}: {}", index + 1, visual.text));
        let selection = visual
            .display_for_raw(selected_start)
            .zip(visual.display_for_raw(selected_end))
            .filter(|(a, b)| a < b);
        let caret_index = caret_col.and_then(|col| visual.display_for_raw(col));
        let mark = mark_raw.and_then(|r| {
            visual
                .display_for_raw(r.start.saturating_sub(line_start))
                .zip(visual.display_for_raw(r.end.saturating_sub(line_start)))
        });
        let document = doc.id();
        let revision = doc.revision();
        let hits = self.row_hits.clone();
        let smoke = self.smoke;
        let spans = self
            .syntax_cache
            .as_ref()
            .filter(|s| {
                projection_epoch.is_none() && s.document == document && s.revision == revision
            })
            .map_or(&[][..], |s| s.spans.as_slice());
        let theme = self.theme;
        let font = self.font_size;
        let row = row_height(font);
        let gutter_width =
            (f32::from(font) * 0.65 * doc.buffer().len_lines().to_string().len() as f32 + 14.)
                .max(48.);
        let runs = syntax_runs(&visual, line_start, line.len(), spans, theme);
        let content = gpui::canvas(
            move |_, window, _| {
                let layout = window.text_system().shape_line(
                    visual.text.clone().into(),
                    px(f32::from(font)),
                    &runs,
                    None,
                );
                (visual, layout)
            },
            move |bounds, (visual, layout), window, cx| {
                if let Some((a, b)) = selection {
                    let x1 = layout.x_for_index(a);
                    let x2 = layout.x_for_index(b);
                    window.paint_quad(gpui::fill(
                        Bounds::new(
                            gpui::point(bounds.left() + x1.min(x2), bounds.top()),
                            size((x1 - x2).abs(), bounds.size.height),
                        ),
                        rgb(theme.selected),
                    ));
                }
                if layout
                    .paint(
                        bounds.origin,
                        px(row),
                        gpui::TextAlign::Left,
                        None,
                        window,
                        cx,
                    )
                    .is_err()
                {
                    assert!(!smoke, "native synthetic shaped row paint failed");
                    // Refuse input for a failed paint rather than placing a caret
                    // against invisible text. No document contents in logs.
                    eprintln!("Axon: native row paint unavailable");
                    return;
                }
                if let Some((a, b)) = mark {
                    let x1 = layout.x_for_index(a);
                    let x2 = layout.x_for_index(b);
                    window.paint_quad(gpui::fill(
                        Bounds::new(
                            gpui::point(bounds.left() + x1.min(x2), bounds.bottom() - px(2.)),
                            size((x2 - x1).abs().max(px(2.)), px(2.)),
                        ),
                        rgb(theme.accent),
                    ));
                }
                if let Some(caret) = caret_index {
                    window.paint_quad(gpui::fill(
                        Bounds::new(
                            gpui::point(
                                bounds.left() + layout.x_for_index(caret),
                                bounds.top() + px(2.),
                            ),
                            size(px(2.), px(row - 4.)),
                        ),
                        rgb(theme.accent),
                    ));
                }
                hits.borrow_mut().insert(
                    (view, index),
                    RowHit {
                        bounds,
                        document,
                        revision,
                        line_start,
                        visual,
                        layout,
                        projection_epoch,
                        painted_theme: theme.light,
                    },
                );
            },
        )
        .flex_1()
        .h(px(row))
        .min_w(px(0.));
        div()
            .id(format!("editor-line-{}-{}", view.0, index))
            .when_some(accessible_line, |row, label| {
                // AccessKit Label names come from the value, not the label.
                // Keep visible text readable to external AT-SPI consumers.
                row.role(gpui::Role::Label).aria_value(label)
            })
            .flex()
            .h(px(row))
            .flex_shrink_0()
            .items_center()
            .bg(rgb(if active_line { theme.focused } else { theme.bg }))
            .child(
                div()
                    .w(px(gutter_width))
                    .font_family("monospace")
                    .text_size(px(f32::from(font)))
                    .flex_shrink_0()
                    .text_color(rgb(theme.muted))
                    .child(format!("{:>4}", index + 1)),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .cursor(gpui::CursorStyle::IBeam)
                    .child(content),
            )
    }
}
fn visible(line: &str) -> String {
    let mut out = String::new();
    for ch in line.chars() {
        match ch {
            '\t' => out.push_str("    "),
            ch if ch.is_control() => out.extend(ch.escape_default()),
            ch => out.push(ch),
        }
    }
    out
}

fn smoke_key(key: &str, text: Option<&str>, control: bool) -> PlatformInput {
    PlatformInput::KeyDown(KeyDownEvent {
        keystroke: Keystroke {
            modifiers: Modifiers {
                control,
                ..Default::default()
            },
            key: key.into(),
            key_char: text.map(str::to_owned),
        },
        is_held: false,
        prefer_character_input: !control,
    })
}

/// The platform resize is asynchronous. Wait for an actual changed, rendered
/// viewport (bounded by the CI process timeout), rather than assuming its size.
fn smoke_after_resize(
    window: &mut Window,
    entity: gpui::Entity<Desktop>,
    old_rows: usize,
    prior_scroll: usize,
    frames_left: usize,
) {
    window.on_next_frame(move |window, app| {
        let desktop = entity.read(app);
        let actual_rows = visible_rows(f32::from(window.viewport_size().height),row_height(desktop.font_size));
        if actual_rows >= old_rows || desktop.rows != actual_rows {
            assert!(frames_left > 0, "native resize did not produce a smaller viewport");
            window.refresh();
            smoke_after_resize(window, entity, old_rows, prior_scroll, frames_left - 1);
            return;
        }
        let tab = desktop.model.tabs().into_iter().find(|tab| Some(tab.document) == desktop.model.active_document()).unwrap();
        assert_eq!(tab.panes[0].first_line, prior_scroll);
        assert!(tab.dirty);
        assert_eq!(desktop.model.editor().document(tab.document).unwrap().text(), smoke_demo());
        println!("PASS: GPUI native resize changed visible rows and retained manually scrolled dirty pane");
        window.dispatch_event(smoke_key("o", None, true), app);
        assert_eq!(entity.read(app).open_gate.phase, OpenPhase::Entry);
        window.dispatch_event(smoke_key("escape", None, false), app);
        assert_eq!(entity.read(app).open_gate.phase, OpenPhase::Idle);
        window.dispatch_event(smoke_key("o", None, true), app);
        let path = entity.read(app).smoke_file.as_ref().unwrap().path.to_str().unwrap().to_owned();
        entity.update(app, |view, cx| { view.smoke_previous = view.model.active_document(); cx.notify(); });
        window.dispatch_event(smoke_key("x", Some(&path), false), app);
        window.dispatch_event(smoke_key("enter", None, false), app);
    });
}

fn smoke_mouse_selection(window: &mut Window, app: &mut App, entity: gpui::Entity<Desktop>) {
    let desktop = entity.read(app);
    let view = desktop.model.active_view().unwrap();
    let (line0_end, line1_start, line1_end) = {
        let hits = desktop.row_hits.borrow();
        let first = hits.get(&(view, 0)).expect("line 0 actual painted hit map");
        let second = hits.get(&(view, 1)).expect("line 1 actual painted hit map");
        let y0 = first.bounds.top() + first.bounds.size.height / 2.;
        let y1 = second.bounds.top() + second.bounds.size.height / 2.;
        assert!(second.bounds.size.width > second.layout.width() + px(3.));
        (
            gpui::point(first.bounds.left() + first.layout.width() + px(2.), y0),
            gpui::point(second.bounds.left(), y1),
            gpui::point(second.bounds.left() + second.layout.width() + px(2.), y1),
        )
    };
    let down = |position, shift| {
        PlatformInput::MouseDown(gpui::MouseDownEvent {
            button: gpui::MouseButton::Left,
            position,
            modifiers: Modifiers {
                shift,
                ..Default::default()
            },
            click_count: 1,
            first_mouse: false,
        })
    };
    let up = |position| {
        PlatformInput::MouseUp(gpui::MouseUpEvent {
            button: gpui::MouseButton::Left,
            position,
            click_count: 1,
            ..Default::default()
        })
    };
    let drag = |position| {
        PlatformInput::MouseMove(gpui::MouseMoveEvent {
            position,
            pressed_button: Some(gpui::MouseButton::Left),
            ..Default::default()
        })
    };
    window.dispatch_event(down(line1_start, false), app);
    window.dispatch_event(drag(line1_end), app);
    window.dispatch_event(up(line1_end), app);
    assert_eq!(entity.read(app).model.copy_selection(view).unwrap(), "界🦀");
    assert!(entity.read(app).pointer_drag.is_none());
    window.dispatch_event(down(line0_end, false), app);
    window.dispatch_event(drag(line1_end), app);
    window.dispatch_event(up(line1_end), app);
    assert_eq!(
        entity.read(app).model.copy_selection(view).unwrap(),
        "\r\n界🦀"
    );
    window.dispatch_event(down(line1_start, false), app);
    window.dispatch_event(up(line1_start), app);
    window.dispatch_event(down(line1_end, true), app);
    window.dispatch_event(up(line1_end), app);
    assert_eq!(entity.read(app).model.copy_selection(view).unwrap(), "界🦀");
    assert_eq!(
        entity
            .read(app)
            .model
            .editor()
            .document(entity.read(app).model.active_document().unwrap())
            .unwrap()
            .text(),
        format!("xyz{SMOKE_OPEN_TEXT}")
    );
    println!(
        "PASS: GPUI shaped native mouse hit-test drag across Unicode CRLF and shift selection"
    );
    smoke_ime(window, app, entity);
}

fn smoke_ime(window: &mut Window, app: &mut App, entity: gpui::Entity<Desktop>) {
    use gpui::InputHandler as _;
    let desktop = entity.read(app);
    let target = PasteTarget::capture(&desktop.model).unwrap();
    let prior = desktop
        .model
        .editor()
        .document(target.document)
        .unwrap()
        .text();
    assert_eq!(desktop.model.copy_selection(target.view).unwrap(), "界🦀");
    let mut bridge = NativeInputBridge {
        owner: entity.downgrade(),
        view: target.view,
        document: target.document,
        epoch: desktop.input_epoch,
    };
    assert!(bridge.accepts_text_input(window, app));
    let selected = bridge
        .selected_text_range(false, window, app)
        .unwrap()
        .range;
    let mut adjusted = None;
    assert_eq!(
        bridge
            .text_for_range(selected.clone(), &mut adjusted, window, app)
            .as_deref(),
        Some("界🦀")
    );
    assert_eq!(adjusted, Some(selected));
    bridge.replace_and_mark_text_in_range(None, "tie", None, window, app);
    assert_eq!(
        entity
            .read(app)
            .model
            .editor()
            .document(target.document)
            .unwrap()
            .revision(),
        target.revision
    );
    assert_eq!(
        entity
            .read(app)
            .model
            .editor()
            .document(target.document)
            .unwrap()
            .text(),
        prior
    );
    window.on_next_frame(move |window,app|{
        let marked=bridge.marked_text_range(window,app).unwrap();
        assert_eq!(bridge.text_for_range(marked.clone(),&mut None,window,app).as_deref(),Some("tie"));
        assert!(bridge.bounds_for_range(marked,window,app).is_some());
        let d=entity.read(app);assert!(d.row_hits.borrow().values().any(|h|h.projection_epoch==Some(d.composition_epoch)&&h.layout.text.contains("tie")));
        bridge.replace_and_mark_text_in_range(None,"tiếng",None,window,app);
        assert_eq!(entity.read(app).model.editor().document(target.document).unwrap().revision(),target.revision);
        window.on_next_frame(move |window,app|{
            let marked=bridge.marked_text_range(window,app).unwrap();
            assert_eq!(bridge.text_for_range(marked.clone(),&mut None,window,app).as_deref(),Some("tiếng"));
            assert!(bridge.bounds_for_range(marked,window,app).is_some());
            bridge.replace_text_in_range(None,"Tiếng",window,app);
            let expected=prior.replace("界🦀","Tiếng");
            let doc=entity.read(app).model.editor().document(target.document).unwrap();
            assert_eq!(doc.text(),expected);assert_eq!(doc.revision().get(),target.revision.get()+1);
            assert!(bridge.marked_text_range(window,app).is_none());
            window.dispatch_event(smoke_key("z",None,true),app);
            assert_eq!(entity.read(app).model.editor().document(target.document).unwrap().text(),prior);
            assert_eq!(entity.read(app).model.copy_selection(target.view).unwrap(),"界🦀");
            let rev=entity.read(app).model.editor().document(target.document).unwrap().revision();
            bridge.replace_and_mark_text_in_range(None,"vie",None,window,app);
            assert!(bridge.marked_text_range(window,app).is_some());
            window.dispatch_event(smoke_key("escape",None,false),app);
            assert!(entity.read(app).composition.is_none());
            bridge.replace_text_in_range(None,"late",window,app);
            let doc=entity.read(app).model.editor().document(target.document).unwrap();
            assert_eq!(doc.text(),prior);assert_eq!(doc.revision(),rev);
            println!("PASS: GPUI native input handler synthetic Vietnamese preedit geometry commit undo cancel rejects stale callback");
            smoke_font_theme(window,app,entity);
        });
    });
}

fn smoke_font_theme(window: &mut Window, app: &mut App, entity: gpui::Entity<Desktop>) {
    let desktop = entity.read(app);
    let target = PasteTarget::capture(&desktop.model).unwrap();
    let text = desktop
        .model
        .editor()
        .document(target.document)
        .unwrap()
        .text();
    let old_rows = desktop.rows;
    assert_eq!(desktop.font_size, DEFAULT_FONT);
    assert!(!desktop.theme.light);
    for _ in 0..4 {
        window.dispatch_event(smoke_key("equal", None, true), app);
    }
    window.dispatch_event(
        PlatformInput::KeyDown(KeyDownEvent {
            keystroke: Keystroke {
                modifiers: Modifiers {
                    alt: true,
                    ..Default::default()
                },
                key: "t".into(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        }),
        app,
    );
    window.on_next_frame(move |window,app|{
        let desktop=entity.read(app);assert_eq!(desktop.font_size,DEFAULT_FONT+4);assert!(desktop.theme.light);assert!(desktop.rows<old_rows);
        assert_eq!(PasteTarget::capture(&desktop.model),Some(target));assert_eq!(desktop.model.editor().document(target.document).unwrap().text(),text);
        let hits=desktop.row_hits.borrow();assert!(!hits.is_empty());assert!(hits.values().all(|hit|hit.painted_theme&&hit.layout.font_size==px(f32::from(DEFAULT_FONT+4))));drop(hits);
        window.dispatch_event(smoke_key("0",None,true),app);
        window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent{keystroke:Keystroke{modifiers:Modifiers{alt:true,..Default::default()},key:"t".into(),key_char:None},is_held:false,prefer_character_input:false}),app);
        window.on_next_frame(move |window,app|{
            let desktop=entity.read(app);assert_eq!(desktop.font_size,DEFAULT_FONT);assert!(!desktop.theme.light);assert_eq!(desktop.rows,old_rows);assert_eq!(PasteTarget::capture(&desktop.model),Some(target));
            assert!(desktop.row_hits.borrow().values().all(|hit|!hit.painted_theme&&hit.layout.font_size==px(f32::from(DEFAULT_FONT))));
            println!("PASS: GPUI font size and theme shortcuts repaint actual shaped rows without changing document or selection");smoke_focus(window,app,entity);
        });
    });
}

fn smoke_focus(window: &mut Window, app: &mut App, entity: gpui::Entity<Desktop>) {
    let desktop = entity.read(app);
    let target = PasteTarget::capture(&desktop.model).unwrap();
    let text = desktop
        .model
        .editor()
        .document(target.document)
        .unwrap()
        .text();
    assert!(desktop.focus.is_focused(window));
    let mut stale_bridge = NativeInputBridge {
        owner: entity.downgrade(),
        view: target.view,
        document: target.document,
        epoch: desktop.input_epoch,
    };
    window.dispatch_event(smoke_key("f6", None, false), app);
    assert_eq!(
        entity.read(app).focused_control(window),
        Some(ChromeControl::Open)
    );
    gpui::InputHandler::replace_text_in_range(&mut stale_bridge, None, "stale", window, app);
    window.dispatch_event(smoke_key("q", Some("q"), false), app);
    assert_eq!(PasteTarget::capture(&entity.read(app).model), Some(target));
    window.dispatch_event(smoke_key("right", None, false), app);
    assert_eq!(
        entity.read(app).focused_control(window),
        Some(ChromeControl::FontDown)
    );
    window.dispatch_event(smoke_key("enter", None, false), app);
    assert_eq!(entity.read(app).font_size, DEFAULT_FONT - 1);
    assert_eq!(
        entity.read(app).focused_control(window),
        Some(ChromeControl::FontDown)
    );
    window.dispatch_event(smoke_key("f6", None, false), app);
    assert_eq!(
        entity.read(app).focused_control(window),
        Some(ChromeControl::Tab(target.document))
    );
    window.dispatch_event(smoke_key("left", None, false), app);
    let Some(ChromeControl::Tab(other)) = entity.read(app).focused_control(window) else {
        panic!("tab traversal")
    };
    assert_ne!(other, target.document);
    assert_eq!(
        entity.read(app).model.active_document(),
        Some(target.document)
    );
    window.dispatch_event(smoke_key("enter", None, false), app);
    assert_eq!(entity.read(app).model.active_document(), Some(other));
    window.dispatch_event(smoke_key("tab", None, true), app);
    assert_eq!(
        entity.read(app).model.active_document(),
        Some(target.document)
    );
    assert_eq!(
        entity.read(app).focused_control(window),
        Some(ChromeControl::Tab(target.document))
    );
    window.dispatch_event(smoke_key("f6", None, false), app);
    assert!(entity.read(app).focus.is_focused(window));
    window.dispatch_event(smoke_key("0", None, true), app);
    assert_eq!(PasteTarget::capture(&entity.read(app).model), Some(target));
    window.dispatch_event(smoke_key("tab", None, false), app);
    assert_ne!(
        entity
            .read(app)
            .model
            .editor()
            .document(target.document)
            .unwrap()
            .text(),
        text
    );
    window.dispatch_event(smoke_key("z", None, true), app);
    assert_eq!(
        entity
            .read(app)
            .model
            .editor()
            .document(target.document)
            .unwrap()
            .text(),
        text
    );
    window.on_next_frame(move |window,app|{
        if window.is_a11y_active(){
            let tree=window.debug_a11y_tree_json().expect("active accessibility tree");
            assert!(tree.contains("Axon editor")&&tree.contains("Editor controls")&&tree.contains("Open files"));
            println!("PASS: GPUI active accessibility tree contains synthetic editor/control labels");
        }else{println!("INFO: OS assistive technology inactive; native screen-reader acceptance not claimed");}
        assert!(entity.read(app).focus.is_focused(window));
        println!("PASS: GPUI real keyboard focus toolbar and tabs, editor text protected and indentation restored");window.dispatch_event(smoke_key("f",None,true),app);
        assert!(entity.read(app).find_panel.is_some());
        entity.update(app,|d,cx|{d.smoke_find_stage=1;cx.notify();});
    });
}

fn bench_has_painted(desktop: &Desktop, target: PasteTarget) -> bool {
    desktop.row_hits.borrow().iter().any(|((view, _), hit)| {
        *view == target.view
            && hit.document == target.document
            && hit.revision == target.revision
            && hit.projection_epoch.is_none()
            && hit.bounds.size.width > px(0.)
            && hit.bounds.size.height > px(0.)
    })
}
fn benchmark_begin(window: &mut Window, app: &mut App, entity: gpui::Entity<Desktop>) {
    let desktop = entity.read(app);
    assert!(desktop.focus.is_focused(window));
    let target = PasteTarget::capture(&desktop.model).expect("first editable frame target");
    assert!(bench_has_painted(desktop, target));
    let bench = desktop.benchmark.as_ref().unwrap();
    let startup = elapsed_us(bench.started);
    let path = bench.path.to_str().unwrap().to_owned();
    println!("AXON_BENCH_READY app_to_editable_us={startup}");
    let start = Instant::now();
    window.dispatch_event(smoke_key("o", None, true), app);
    window.dispatch_event(smoke_key("x", Some(&path), false), app);
    window.dispatch_event(smoke_key("enter", None, false), app);
    entity.update(app, |desktop, cx| {
        let bench = desktop.benchmark.as_mut().unwrap();
        bench.startup_us = startup;
        bench.open_started = Some(start);
        bench.waiting_open = true;
        cx.notify();
    });
}
fn benchmark_open_painted(window: &mut Window, app: &mut App, entity: gpui::Entity<Desktop>) {
    let desktop = entity.read(app);
    let target = PasteTarget::capture(&desktop.model).expect("opened benchmark document");
    assert!(bench_has_painted(desktop, target));
    let bench = desktop.benchmark.as_ref().unwrap();
    let duration = elapsed_us(bench.open_started.unwrap());
    assert_eq!(
        desktop
            .model
            .tabs()
            .iter()
            .find(|t| t.document == target.document)
            .unwrap()
            .path,
        bench.path.to_str().unwrap()
    );
    assert_eq!(
        desktop
            .model
            .editor()
            .document(target.document)
            .unwrap()
            .text(),
        bench.text
    );
    println!(
        "AXON_BENCH_OPEN unicode_bytes={} open_to_paint_us={duration}",
        bench.text.len()
    );
    entity.update(app, |desktop, _cx| {
        desktop.benchmark.as_mut().unwrap().open_us = duration;
    });
    window.dispatch_event(smoke_key("home", None, true), app);
    window.on_next_frame(move |window, app| benchmark_next_key(window, app, entity));
}
fn benchmark_next_key(window: &mut Window, app: &mut App, entity: gpui::Entity<Desktop>) {
    let desktop = entity.read(app);
    let bench = desktop.benchmark.as_ref().unwrap();
    let target = PasteTarget::capture(&desktop.model).unwrap();
    if bench.samples.len() == 40 {
        let text = desktop
            .model
            .editor()
            .document(target.document)
            .unwrap()
            .text();
        let prefix = "x界".repeat(20);
        assert_eq!(text, format!("{prefix}{}", bench.text));
        assert_eq!(std::fs::read(&bench.path).unwrap(), bench.text.as_bytes());
        println!("AXON_BENCH_RESULT app_to_editable_us={} open_to_paint_us={} unicode_bytes={} key_to_paint_us={:?}",bench.startup_us,bench.open_us,bench.text.len(),bench.samples);
        app.quit();
        return;
    }
    let key_text = if bench.samples.len() % 2 == 0 {
        "x"
    } else {
        "界"
    };
    let old_rev = target.revision;
    let start = Instant::now();
    window.dispatch_event(smoke_key("x", Some(key_text), false), app);
    let next = PasteTarget::capture(&entity.read(app).model).unwrap();
    assert_eq!(next.document, target.document);
    assert_eq!(next.revision.get(), old_rev.get() + 1);
    window.on_next_frame(move |window, app| {
        let duration = elapsed_us(start);
        let desktop = entity.read(app);
        assert!(bench_has_painted(desktop, next));
        entity.update(app, |d, _cx| {
            d.benchmark.as_mut().unwrap().samples.push(duration);
        });
        benchmark_next_key(window, app, entity);
    });
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        self.row_hits.borrow_mut().clear();
        self.refresh_input_target();
        self.refresh_chrome_focus(window, cx);
        self.resize_rows(f32::from(window.viewport_size().height));
        self.refresh_syntax(cx);
        if self.first_frame && (!self.smoke || self.syntax_cache.is_some()) {
            if self.smoke {
                let syntax = self.syntax_cache.as_ref().unwrap();
                let doc = self.model.editor().document(syntax.document).unwrap();
                assert_eq!(doc.revision(), syntax.revision);
                assert!(syntax
                    .spans
                    .iter()
                    .any(|span| span.role == axon_syntax::Role::Keyword
                        && doc
                            .buffer()
                            .slice(&span.bytes)
                            .is_ok_and(|text| text == "fn")));
            }
            self.first_frame = false;
            let focus = self.focus.clone();
            let smoke = self.smoke;
            let benchmark = self.benchmark.is_some();
            let entity = cx.entity().downgrade();
            window.on_next_frame(move |window, app| {
                focus.focus(window, app);
                if benchmark {
                    let entity=entity.clone();window.on_next_frame(move |window,app|benchmark_begin(window,app,entity.upgrade().expect("benchmark live")));
                }
                if smoke {
                    println!("PASS: GPUI native Rust syntax spans from shared revision-bound worker rendered");
                    let entity = entity.clone();
                    window.on_next_frame(move |window, app| {
                        let entity = entity.upgrade().expect("desktop live entity");
                        let key = |key: &str, text: Option<&str>, control: bool| PlatformInput::KeyDown(KeyDownEvent {
                            keystroke: Keystroke { modifiers: Modifiers { control, ..Default::default() }, key: key.into(), key_char: text.map(str::to_owned) },
                            is_held: false, prefer_character_input: !control,
                        });
                        window.dispatch_event(key("x", Some("x"), false), app);
                        assert_eq!(entity.read(app).model.editor().document(entity.read(app).model.active_document().unwrap()).unwrap().text(), format!("{}x", smoke_demo()));
                        window.dispatch_event(key("z", None, true), app);
                        assert_eq!(entity.read(app).model.editor().document(entity.read(app).model.active_document().unwrap()).unwrap().text(), smoke_demo());
                        window.dispatch_event(key("\\", None, true), app);
                        assert_eq!(entity.read(app).model.tabs().iter().find(|t| Some(t.document)==entity.read(app).model.active_document()).unwrap().panes.len(), 2);
                        println!("PASS: GPUI native frame and focused synthetic keyboard edit/undo/split");
                        // Render both panes before routing a real scroll input to the left hitbox.
                        window.on_next_frame(move |window, app| {
                            let desktop = entity.read(app);
                            let tab = desktop.model.tabs().into_iter().find(|t| Some(t.document)==desktop.model.active_document()).unwrap();
                            let left = tab.panes[0];
                            let right = tab.panes[1];
                            assert!(left.first_line >= 3);
                            assert_eq!(desktop.model.active_view(), Some(right.view));
                            assert_eq!(desktop.rows, visible_rows(f32::from(window.viewport_size().height),row_height(desktop.font_size)));
                            window.dispatch_event(PlatformInput::Scroll(gpui::ScrollEvent {
                                position: gpui::point(px(120.), px(150.)),
                                delta: gpui::ScrollDelta::Lines(gpui::point(0., 3.)),
                                ..Default::default()
                            }), app);
                            let desktop = entity.read(app);
                            let tab = desktop.model.tabs().into_iter().find(|t| Some(t.document)==desktop.model.active_document()).unwrap();
                            assert_eq!(tab.panes[0].first_line, left.first_line - 3);
                            assert_eq!(tab.panes[1].first_line, right.first_line);
                            assert_eq!(desktop.model.active_view(), Some(right.view));
                            let close = KeyDownEvent { keystroke: Keystroke {
                                modifiers: Modifiers { control: true, shift: true, ..Default::default() },
                                key: "backslash".into(), key_char: None }, is_held: false, prefer_character_input: false };
                            window.dispatch_event(PlatformInput::KeyDown(close), app);
                            let desktop = entity.read(app);
                            let tab = desktop.model.tabs().into_iter().find(|t| Some(t.document)==desktop.model.active_document()).unwrap();
                            assert_eq!(tab.panes.len(), 1);
                            assert_eq!(tab.panes[0].view, left.view);
                            assert_eq!(tab.panes[0].first_line, left.first_line - 3);
                            assert!(tab.dirty);
                            assert_eq!(desktop.model.editor().document(tab.document).unwrap().text(), smoke_demo());
                            println!("PASS: GPUI independent native scroll hitbox and keyboard close pane preserve dirty document");
                            let old_rows = desktop.rows;
                            let prior_scroll = tab.panes[0].first_line;
                            window.resize(size(px(900.), px(460.)));
                            smoke_after_resize(window, entity.clone(), old_rows, prior_scroll, 120);
                        });
                    });
                }
            });
        }
        if self.smoke
            && self.smoke_stage == 0
            && self.smoke_previous.is_some()
            && self.open_gate.phase == OpenPhase::Idle
        {
            let previous = self.smoke_previous.unwrap();
            let active = self.model.active_document().expect("opened file active");
            assert_ne!(active, previous);
            assert_eq!(
                self.model.editor().document(active).unwrap().text(),
                SMOKE_OPEN_TEXT
            );
            assert!(
                self.model
                    .tabs()
                    .iter()
                    .find(|tab| tab.document == previous)
                    .unwrap()
                    .dirty
            );
            assert_eq!(
                std::fs::read(&self.smoke_file.as_ref().unwrap().path).unwrap(),
                SMOKE_OPEN_TEXT.as_bytes()
            );
            self.smoke_stage = 255;
            let entity = cx.entity().downgrade();
            window.on_next_frame(move |window, app| {
                println!("PASS: GPUI Open File keyboard cancel and async exact UTF-8/CRLF open; prior dirty tab retained");
                let entity = entity.upgrade().expect("desktop live entity");
                window.dispatch_event(smoke_key("x", Some("x"), false), app);
                window.dispatch_event(smoke_key("s", None, true), app);
                assert!(entity.read(app).model.saving_document().is_some());
                window.dispatch_event(smoke_key("y", Some("y"), false), app);
                window.dispatch_event(smoke_key("w", None, true), app);
                assert!(entity.read(app).pending_close.is_none());
                // Dispatch may synchronously trigger a native redraw. Publish the
                // completion-wait stage only AFTER the entire input batch.
                entity.update(app, |view, cx| { view.smoke_stage = 1; cx.notify(); });
            });
        } else if self.smoke
            && self.model.saving_document().is_none()
            && self.pending_paste.is_none()
            && (1..=4).contains(&self.smoke_stage)
        {
            let path = &self.smoke_file.as_ref().unwrap().path;
            let active = self.model.active_document().unwrap();
            let dirty = self
                .model
                .tabs()
                .iter()
                .find(|tab| tab.document == active)
                .unwrap()
                .dirty;
            let text = self.model.editor().document(active).unwrap().text();
            let stage = self.smoke_stage;
            self.smoke_stage = 255;
            let entity = cx.entity().downgrade();
            match stage {
                1 => {
                    assert_eq!(
                        std::fs::read(path).unwrap(),
                        format!("x{SMOKE_OPEN_TEXT}").as_bytes()
                    );
                    assert_eq!(text, format!("xy{SMOKE_OPEN_TEXT}"));
                    assert!(dirty);
                    window.on_next_frame(move |window, app| {
                        let entity = entity.upgrade().unwrap();
                        window.dispatch_event(smoke_key("s", None, true), app);
                        assert!(entity.read(app).model.saving_document().is_some());
                        entity.update(app, |view, cx| {
                            view.smoke_stage = 2;
                            cx.notify();
                        });
                    });
                }
                2 => {
                    assert_eq!(std::fs::read(path).unwrap(), text.as_bytes());
                    assert!(!dirty);
                    std::fs::write(path, "external edit").unwrap();
                    window.on_next_frame(move |window, app| {
                        let entity = entity.upgrade().unwrap();
                        window.dispatch_event(smoke_key("z", Some("z"), false), app);
                        window.dispatch_event(smoke_key("s", None, true), app);
                        assert!(entity.read(app).model.saving_document().is_some());
                        entity.update(app, |view, cx| {
                            view.smoke_stage = 3;
                            cx.notify();
                        });
                    });
                }
                3 => {
                    assert_eq!(std::fs::read(path).unwrap(), b"external edit");
                    assert_eq!(text, format!("xyz{SMOKE_OPEN_TEXT}"));
                    assert!(dirty);
                    assert!(self.notice.contains("Save refused"));
                    window.on_next_frame(move |window, app| {
                        println!("PASS: GPUI async save preserves newer edits, blocks in-flight close, and refuses external conflict");
                        let entity = entity.upgrade().unwrap();
                        window.dispatch_event(smoke_key("a", None, true), app);
                        let revision = entity.read(app).model.editor().document(entity.read(app).model.active_document().unwrap()).unwrap().revision();
                        window.dispatch_event(smoke_key("c", None, true), app);
                        assert_eq!(entity.read(app).model.editor().document(entity.read(app).model.active_document().unwrap()).unwrap().revision(), revision);
                        assert_eq!(app.read_from_clipboard().and_then(|item| plain_clipboard(item).ok()), Some(format!("xyz{SMOKE_OPEN_TEXT}")));
                        window.dispatch_event(smoke_key("x", None, true), app);
                        assert_eq!(entity.read(app).model.editor().document(entity.read(app).model.active_document().unwrap()).unwrap().text(), "");
                        assert_eq!(entity.read(app).local_clipboard.as_deref(), Some(format!("xyz{SMOKE_OPEN_TEXT}").as_str()));
                        window.dispatch_event(smoke_key("v", None, true), app);
                        assert!(entity.read(app).pending_paste.is_some());
                        entity.update(app, |view, cx| { view.smoke_stage = 4; cx.notify(); });
                    });
                }
                4 => {
                    let expected = format!("xyz{SMOKE_OPEN_TEXT}");
                    assert_eq!(text, expected);
                    assert!(dirty);
                    assert_eq!(self.notice, "Pasted plain text");
                    assert_eq!(std::fs::read(path).unwrap(), b"external edit");
                    window.on_next_frame(move |window, app| {
                        let entity = entity.upgrade().unwrap();
                        window.dispatch_event(smoke_key("z", None, true), app);
                        assert_eq!(
                            entity
                                .read(app)
                                .model
                                .editor()
                                .document(entity.read(app).model.active_document().unwrap())
                                .unwrap()
                                .text(),
                            ""
                        );
                        // Explicit local fallback also works without re-reading the OS clipboard.
                        window.dispatch_event(
                            PlatformInput::KeyDown(KeyDownEvent {
                                keystroke: Keystroke {
                                    modifiers: Modifiers {
                                        control: true,
                                        shift: true,
                                        ..Default::default()
                                    },
                                    key: "v".into(),
                                    key_char: None,
                                },
                                is_held: false,
                                prefer_character_input: false,
                            }),
                            app,
                        );
                        assert_eq!(
                            entity
                                .read(app)
                                .model
                                .editor()
                                .document(entity.read(app).model.active_document().unwrap())
                                .unwrap()
                                .text(),
                            expected
                        );
                        // Issue an OS paste then cancel with Escape before any completion.
                        window.dispatch_event(smoke_key("v", None, true), app);
                        assert!(entity.read(app).pending_paste.is_some());
                        window.dispatch_event(smoke_key("escape", None, false), app);
                        assert!(entity.read(app).pending_paste.is_none());
                        entity.update(app, |view, cx| {
                            view.smoke_stage = 5;
                            cx.notify();
                        });
                    });
                }
                _ => unreachable!(),
            }
        }
        if self.smoke
            && self.smoke_stage == 5
            && self.pending_paste.is_none()
            && !self.paste_inflight
        {
            let active = self.model.active_document().unwrap();
            assert_eq!(
                self.model.editor().document(active).unwrap().text(),
                format!("xyz{SMOKE_OPEN_TEXT}")
            );
            assert_eq!(
                std::fs::read(&self.smoke_file.as_ref().unwrap().path).unwrap(),
                b"external edit"
            );
            // The canceled platform request has returned; verify its stale
            // result never edits the document before ending the fixture.
            self.smoke_stage = 255;
            let entity = cx.entity().downgrade();
            window.on_next_frame(move |window, app| {
                println!("PASS: GPUI native clipboard copy cut paste Unicode CRLF undo local fallback and cancel");
                smoke_mouse_selection(window, app, entity.upgrade().expect("desktop live"));
            });
        }
        if self.smoke
            && (1..=3).contains(&self.smoke_find_stage)
            && self
                .find_panel
                .as_ref()
                .is_some_and(|p| matches!(p.phase, FindPhase::Ready { .. }))
        {
            let stage = self.smoke_find_stage;
            self.smoke_find_stage = 255;
            let panel = self.find_panel.as_ref().unwrap();
            let target = panel.target;
            let original_scroll = panel.first_line;
            assert_eq!(
                self.model
                    .editor()
                    .document(target.document)
                    .unwrap()
                    .revision(),
                target.revision
            );
            assert_eq!(
                self.model
                    .editor()
                    .document(target.document)
                    .unwrap()
                    .text(),
                format!("xyz{SMOKE_OPEN_TEXT}")
            );
            assert_eq!(panel.ranges.len(), 1);
            let expected = match stage {
                1 => "界🦀",
                2 => "desktop",
                3 => "file",
                _ => unreachable!(),
            };
            assert_eq!(panel.query, expected);
            assert_eq!(self.model.copy_selection(target.view).unwrap(), expected);
            let entity = cx.entity().downgrade();
            window.on_next_frame(move|window,app|{
                let entity=entity.upgrade().unwrap();
                if stage==1 {
                    // Two queries dispatched as a single input batch: only the
                    // newest revision/epoch may publish its result.
                    window.dispatch_event(smoke_key("a",None,true),app);
                    window.dispatch_event(smoke_key("x",Some("not found"),false),app);
                    window.dispatch_event(smoke_key("a",None,true),app);
                    window.dispatch_event(smoke_key("x",Some("desktop"),false),app);
                    entity.update(app,|d,cx|{d.smoke_find_stage=2;cx.notify();});
                }else if stage==2{
                    window.dispatch_event(smoke_key("escape",None,false),app);
                    assert!(entity.read(app).find_panel.is_none());
                    assert_eq!(entity.read(app).model.copy_selection(target.view).unwrap(),"界🦀");
                    assert_eq!(entity.read(app).model.tabs().iter().flat_map(|t|&t.panes).find(|p|p.view==target.view).unwrap().first_line,original_scroll);
                    window.dispatch_event(smoke_key("f",None,true),app);
                    window.dispatch_event(smoke_key("a",None,true),app);
                    window.dispatch_event(smoke_key("x",Some("file"),false),app);
                    entity.update(app,|d,cx|{d.smoke_find_stage=3;cx.notify();});
                }else{
                    window.dispatch_event(smoke_key("enter",None,true),app);
                    assert!(entity.read(app).find_panel.is_none());
                    assert_eq!(entity.read(app).model.copy_selection(target.view).unwrap(),"file");
                    assert_eq!(entity.read(app).model.editor().document(target.document).unwrap().revision(),target.revision);
                    assert_eq!(std::fs::read(&entity.read(app).smoke_file.as_ref().unwrap().path).unwrap(),b"external edit");
                    println!("PASS: GPUI native find Unicode literal queries stale result cancellation escape restoration and confirmed navigation");app.quit();
                }
            });
        }
        if self.benchmark.as_ref().is_some_and(|b| b.waiting_open)
            && self.open_gate.phase == OpenPhase::Idle
        {
            self.benchmark.as_mut().unwrap().waiting_open = false;
            let entity = cx.entity().downgrade();
            window.on_next_frame(move |window, app| {
                benchmark_open_painted(window, app, entity.upgrade().expect("benchmark opened"))
            });
        }
        let tabs = self.model.tabs();
        self.scroll_remainders.retain(|view, _| {
            tabs.iter()
                .any(|tab| tab.panes.iter().any(|pane| pane.view == *view))
        });
        let active = self.model.active_document();
        let focused = self.model.active_view();
        let mut tab_bar = div()
            .id("axon-tabs")
            .role(gpui::Role::TabList)
            .aria_label("Open files")
            .flex()
            .h(px(38.))
            .flex_shrink_0()
            .gap_1()
            .items_center()
            .px_2()
            .bg(rgb(theme.panel));
        for tab in &tabs {
            let id = tab.document;
            let label = format!(
                "{}{}",
                tab.path.rsplit(['/', '\\']).next().unwrap_or(&tab.path),
                if tab.dirty { " *" } else { "" }
            );
            tab_bar = tab_bar.child(
                div()
                    .id(format!("tab-{}", id.0))
                    .role(gpui::Role::Tab)
                    .aria_selected(Some(id) == active)
                    .aria_label(label.clone())
                    .track_focus(
                        self.chrome_focus
                            .get(&ChromeControl::Tab(id))
                            .expect("tab focus"),
                    )
                    .border_1()
                    .border_color(rgb(theme.panel))
                    .focus_visible(move |style| style.border_color(rgb(theme.accent)))
                    .px_3()
                    .py_2()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(rgb(if Some(id) == active {
                        theme.focused
                    } else {
                        theme.panel
                    }))
                    .child(if self.model.saving_document() == Some(id) {
                        format!("{label} · Saving…")
                    } else {
                        label
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.pending_close.is_none() && this.open_gate.phase == OpenPhase::Idle {
                            if this.composition.is_some() {
                                this.notice =
                                    "Finish composition or Esc before switching tabs".into();
                                cx.notify();
                                return;
                            }
                            if this.find_panel.is_some() {
                                this.notice = "Close Find before switching tabs".into();
                                cx.notify();
                                return;
                            }
                            this.cancel_paste();
                            this.pointer_drag = None;
                            let _ = this.model.activate(id);
                        }
                        this.focus.focus(window, cx);
                        cx.notify();
                    })),
            );
        }
        let mut panes = div().flex().flex_1().min_h(px(0.)).overflow_hidden();
        if let Some(tab) = tabs.iter().find(|tab| Some(tab.document) == active) {
            for pane in &tab.panes {
                let view = pane.view;
                let mut panel = div()
                    .id(format!("pane-{}", view.0))
                    .role(gpui::Role::Pane)
                    .aria_label(format!(
                        "Editor pane {}: {}",
                        view.0,
                        tab.path.rsplit(['/', '\\']).next().unwrap_or(&tab.path)
                    ))
                    .aria_description(if tab.readonly {
                        "Read-only editor. Visible lines only."
                    } else {
                        "Editable source. Visible lines only."
                    })
                    .when(
                        Some(view) == focused
                            && self.open_gate.phase == OpenPhase::Idle
                            && self.pending_close.is_none()
                            && self.find_panel.is_none(),
                        |p| p.aria_active_descendant(),
                    )
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .border_1()
                    .border_color(rgb(if Some(view) == focused {
                        theme.accent
                    } else {
                        theme.border
                    }))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                            this.pointer_down(view, event.position, event.modifiers.shift);
                            this.focus.focus(window, cx);
                            cx.notify();
                        }),
                    )
                    .on_mouse_move(
                        cx.listener(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                            if this.pointer_move(view, event) {
                                cx.notify();
                            }
                        }),
                    )
                    .on_mouse_up(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, _, _| {
                            this.pointer_drag = None;
                        }),
                    )
                    .on_mouse_up_out(
                        gpui::MouseButton::Left,
                        cx.listener(|this, _, _, _| {
                            this.pointer_drag = None;
                        }),
                    )
                    .on_scroll(cx.listener(move |this, event: &gpui::ScrollEvent, _, cx| {
                        this.scroll_pane(
                            view,
                            f32::from(event.delta.pixel_delta(px(row_height(this.font_size))).y),
                        );
                        cx.notify();
                    }));
                if Some(view) == focused
                    && self.input_epoch < u64::MAX
                    && self.pending_close.is_none()
                    && self.find_panel.is_none()
                    && self.open_gate.phase == OpenPhase::Idle
                {
                    let owner = cx.entity().downgrade();
                    let document = tab.document;
                    let epoch = self.input_epoch;
                    let focus = self.focus.clone();
                    panel = panel.child(
                        gpui::canvas(
                            |_, _, _| (),
                            move |_, _, window, app| {
                                window.handle_input(
                                    &focus,
                                    NativeInputBridge {
                                        owner,
                                        view,
                                        document,
                                        epoch,
                                    },
                                    app,
                                );
                            },
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .w(px(1.))
                        .h(px(1.)),
                    );
                }
                match self.model.snapshot(view, self.rows) {
                    Ok(snapshot) => {
                        for (i, line) in snapshot.lines.iter().enumerate() {
                            panel = panel.child(self.line_row(
                                view,
                                snapshot.line_range.start + i,
                                line,
                                window.is_a11y_active(),
                            ));
                        }
                    }
                    Err(error) => {
                        panel = panel.child(format!("Viewport unavailable · {error:?}"));
                    }
                }
                panes = panes.child(panel);
            }
        } else {
            panes = panes
                .child("No document · open an explicit UTF-8 path as a command-line argument.");
        }
        let status = if let Some(view) = focused {
            let state = self.model.editor().view(view).ok();
            let pos = state.and_then(|v| {
                self.model
                    .editor()
                    .document(v.document)
                    .ok()
                    .and_then(|doc| {
                        doc.buffer()
                            .byte_to_position(v.selections.primary().head, PositionEncoding::Utf32)
                            .ok()
                    })
            });
            let tab = tabs.iter().find(|tab| Some(tab.document) == active);
            let syntax_label = if tab.is_some_and(|tab| tab.path.ends_with(".rs")) {
                if self
                    .syntax_cache
                    .as_ref()
                    .is_some_and(|cache| Some(cache.document) == active)
                {
                    " · Rust syntax"
                } else if self.syntax_worker.is_none() {
                    " · Plain (syntax unavailable)"
                } else if state
                    .and_then(|v| self.model.editor().document(v.document).ok())
                    .is_some_and(|doc| doc.buffer().len_bytes() > axon_syntax::MAX_BYTES)
                {
                    " · Plain (syntax size limit)"
                } else if self
                    .syntax_attempt
                    .is_some_and(|(_, _, start)| start.elapsed() >= Duration::from_secs(2))
                {
                    " · Plain (syntax timed out)"
                } else {
                    " · Syntax loading…"
                }
            } else {
                " · Plain text"
            };
            format!(
                "{}{} · {}{}",
                pos.map(|p| format!("Ln {}, Col {}", p.line + 1, p.column + 1))
                    .unwrap_or_default(),
                if tab.is_some_and(|t| t.readonly) {
                    " [RO]"
                } else {
                    ""
                },
                if active.is_some_and(|document| self.demo_documents.contains(&document)) {
                    "RAM demo"
                } else {
                    "Native file"
                },
                syntax_label
            )
        } else {
            "No document".into()
        };
        let mut root = div()
            .id("axon-root")
            .role(gpui::Role::Application)
            .aria_label("Axon editor")
            .aria_description("F6 switches keyboard focus between editor, toolbar and tabs")
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(theme.bg))
            .text_color(rgb(theme.text))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .child(
                div()
                    .id("axon-toolbar")
                    .role(gpui::Role::Toolbar)
                    .aria_label("Editor controls")
                    .flex()
                    .items_center()
                    .h(px(42.))
                    .flex_shrink_0()
                    .px_3()
                    .gap_2()
                    .bg(rgb(theme.panel))
                    .child("Axon")
                    .child(
                        div()
                            .id("open-file")
                            .role(gpui::Role::Button)
                            .aria_label("Open file")
                            .aria_keyshortcuts("Control+O")
                            .track_focus(
                                self.chrome_focus
                                    .get(&ChromeControl::Open)
                                    .expect("toolbar focus"),
                            )
                            .border_1()
                            .border_color(rgb(theme.border))
                            .focus_visible(move |style| style.border_color(rgb(theme.accent)))
                            .px_3()
                            .py_2()
                            .bg(rgb(theme.border))
                            .cursor_pointer()
                            .child("Open [Ctrl+O]")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.begin_open();
                                this.focus.focus(window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("font-down")
                            .role(gpui::Role::Button)
                            .aria_label("Decrease editor font size")
                            .aria_keyshortcuts("Control+-")
                            .track_focus(
                                self.chrome_focus
                                    .get(&ChromeControl::FontDown)
                                    .expect("toolbar focus"),
                            )
                            .border_1()
                            .border_color(rgb(theme.border))
                            .focus_visible(move |style| style.border_color(rgb(theme.accent)))
                            .px_2()
                            .py_1()
                            .bg(rgb(theme.border))
                            .cursor_pointer()
                            .child("A−")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_font(this.font_size.saturating_sub(1));
                                this.focus.focus(window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("font-up")
                            .role(gpui::Role::Button)
                            .aria_label("Increase editor font size")
                            .aria_keyshortcuts("Control+=")
                            .track_focus(
                                self.chrome_focus
                                    .get(&ChromeControl::FontUp)
                                    .expect("toolbar focus"),
                            )
                            .border_1()
                            .border_color(rgb(theme.border))
                            .focus_visible(move |style| style.border_color(rgb(theme.accent)))
                            .px_2()
                            .py_1()
                            .bg(rgb(theme.border))
                            .cursor_pointer()
                            .child(format!("A+ {}", self.font_size))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.set_font(this.font_size.saturating_add(1));
                                this.focus.focus(window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("theme-toggle")
                            .role(gpui::Role::Button)
                            .aria_label("Toggle light or dark theme")
                            .aria_keyshortcuts("Alt+T")
                            .track_focus(
                                self.chrome_focus
                                    .get(&ChromeControl::Theme)
                                    .expect("toolbar focus"),
                            )
                            .border_1()
                            .border_color(rgb(theme.border))
                            .focus_visible(move |style| style.border_color(rgb(theme.accent)))
                            .px_2()
                            .py_1()
                            .bg(rgb(theme.border))
                            .cursor_pointer()
                            .child(if theme.light {
                                "Light · Alt+T"
                            } else {
                                "Dark · Alt+T"
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_theme();
                                this.focus.focus(window, cx);
                                cx.notify();
                            })),
                    )
                    .when(
                        tabs.iter()
                            .any(|tab| Some(tab.document) == active && tab.panes.len() == 2),
                        |bar| {
                            bar.child(
                                div()
                                    .id("close-pane")
                                    .role(gpui::Role::Button)
                                    .aria_label("Close focused editor pane")
                                    .aria_keyshortcuts("Control+Shift+\\")
                                    .track_focus(
                                        self.chrome_focus
                                            .get(&ChromeControl::ClosePane)
                                            .expect("toolbar focus"),
                                    )
                                    .border_1()
                                    .border_color(rgb(theme.border))
                                    .focus_visible(move |style| {
                                        style.border_color(rgb(theme.accent))
                                    })
                                    .px_3()
                                    .py_2()
                                    .bg(rgb(theme.border))
                                    .cursor_pointer()
                                    .child("Close pane")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_focused_split();
                                        this.focus.focus(window, cx);
                                        cx.notify();
                                    })),
                            )
                        },
                    ),
            )
            .child(tab_bar);
        if let Some(panel) = &self.find_panel {
            let shown = if panel.query.is_empty() {
                "Type literal query…".into()
            } else {
                let mut text = panel.query.clone();
                text.insert(panel.cursor, '▏');
                VisualLine::new(&text).text
            };
            root = root.child(
                div()
                    .id("find-panel")
                    .role(gpui::Role::Dialog)
                    .aria_label("Find in active file")
                    .h(px(FIND_BAR_HEIGHT))
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .px_3()
                    .py_1()
                    .bg(rgb(theme.panel))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child("Find")
                            .child(
                                div()
                                    .id("find-query")
                                    .role(gpui::Role::TextInput)
                                    .aria_label("Find literal query")
                                    .aria_value(panel.query.clone())
                                    .aria_active_descendant()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .overflow_hidden()
                                    .bg(rgb(if panel.select_all {
                                        theme.selected
                                    } else {
                                        theme.bg
                                    }))
                                    .border_1()
                                    .border_color(rgb(theme.accent))
                                    .px_2()
                                    .child(shown),
                            )
                            .child(
                                div()
                                    .id("find-prev")
                                    .role(gpui::Role::Button)
                                    .aria_label("Previous match")
                                    .px_2()
                                    .cursor_pointer()
                                    .child("↑")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.find_next(true);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("find-next")
                                    .role(gpui::Role::Button)
                                    .aria_label("Next match")
                                    .px_2()
                                    .cursor_pointer()
                                    .child("↓")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.find_next(false);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("find-go")
                                    .role(gpui::Role::Button)
                                    .aria_label("Go to selected match")
                                    .px_2()
                                    .cursor_pointer()
                                    .child("Go [Ctrl+Enter]")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_find(true);
                                        this.focus.focus(window, cx);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("find-cancel")
                                    .role(gpui::Role::Button)
                                    .aria_label("Cancel find")
                                    .px_2()
                                    .cursor_pointer()
                                    .child("Esc")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_find(false);
                                        this.focus.focus(window, cx);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(div().text_color(rgb(theme.muted)).child(panel.status())),
            );
        }
        root = root.child(panes);
        if self.open_gate.phase != OpenPhase::Idle {
            let mut overlay = div()
                .id("open-dialog")
                .role(gpui::Role::Dialog)
                .aria_label("Open UTF-8 file")
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .bg(rgb(theme.focused))
                .child("Open UTF-8 file · explicit path")
                .child(
                    div()
                        .id("open-path-entry")
                        .role(gpui::Role::TextInput)
                        .aria_label("File path")
                        .aria_value(self.open_text.clone())
                        .when(self.open_gate.phase == OpenPhase::Entry, |el| {
                            el.aria_active_descendant()
                        })
                        .border_1()
                        .border_color(rgb(theme.accent))
                        .p_2()
                        .child(if self.open_text.is_empty() {
                            "Type a path…".into()
                        } else {
                            visible(&self.open_text)
                        }),
                );
            let mut actions = div().flex().gap_2().items_center();
            if self.open_gate.phase == OpenPhase::Entry {
                actions = actions
                    .child(
                        div()
                            .id("open-enter")
                            .role(gpui::Role::Button)
                            .aria_label("Open entered path")
                            .px_3()
                            .py_2()
                            .bg(rgb(theme.border))
                            .cursor_pointer()
                            .child("Open [Enter]")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.start_load(this.open_text.clone(), cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("open-browse")
                            .role(gpui::Role::Button)
                            .aria_label("Browse files")
                            .px_3()
                            .py_2()
                            .bg(rgb(theme.border))
                            .cursor_pointer()
                            .child("Browse…")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.browse(cx);
                                cx.notify();
                            })),
                    );
            } else {
                actions = actions.child(if self.open_gate.phase == OpenPhase::Loading {
                    "Loading…"
                } else {
                    "Waiting for file chooser…"
                });
            }
            actions = actions.child(
                div()
                    .id("open-cancel")
                    .role(gpui::Role::Button)
                    .aria_label("Cancel open")
                    .px_3()
                    .py_2()
                    .bg(rgb(theme.border))
                    .cursor_pointer()
                    .child("Cancel [Esc]")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.cancel_open();
                        this.focus.focus(window, cx);
                        cx.notify();
                    })),
            );
            overlay = overlay.child(actions);
            root = root.child(overlay);
        }
        if self.pending_close.is_some() {
            root = root.child(
                div()
                    .id("dirty-dialog")
                    .role(gpui::Role::Dialog)
                    .aria_label("Unsaved edits")
                    .aria_active_descendant()
                    .flex()
                    .gap_3()
                    .items_center()
                    .p_3()
                    .bg(rgb(theme.focused))
                    .child("Unsaved edits")
                    .child(
                        div()
                            .id("keep")
                            .role(gpui::Role::Button)
                            .aria_label("Keep editing")
                            .px_3()
                            .py_2()
                            .bg(rgb(theme.border))
                            .cursor_pointer()
                            .child("Keep editing [Esc]")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel_close();
                                this.focus.focus(window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("save-close")
                            .role(gpui::Role::Button)
                            .aria_label("Save and close")
                            .px_3()
                            .py_2()
                            .bg(rgb(theme.border))
                            .cursor_pointer()
                            .child("Save & close [Ctrl+S]")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.save_close(cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("discard")
                            .role(gpui::Role::Button)
                            .aria_label("Discard reviewed edits")
                            .px_3()
                            .py_2()
                            .bg(rgb(theme.danger))
                            .cursor_pointer()
                            .child("Discard [Ctrl+Shift+D]")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.discard_close();
                                cx.notify();
                            })),
                    ),
            );
        }
        root.child(div().id("axon-status").role(gpui::Role::Status).aria_label(format!("{status} {}",self.notice)).flex().flex_col().h(px(64.)).flex_shrink_0().bg(rgb(theme.panel)).px_3().py_2().text_color(rgb(theme.muted))
            .child(format!("{status}   F6 focus · Ctrl+F find · Ctrl+O open · Ctrl+S save · Ctrl+C/X/V clipboard · Ctrl+Z undo · Ctrl+Tab tab · Ctrl+\\ split · Ctrl+W close"))
            .child(self.notice.clone()))
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let smoke = args.len() == 1 && args[0] == "--smoke";
    let benchmark = (args.len() == 1 && args[0] == "--benchmark").then(NativeBenchmark::create);
    let paths = if smoke || benchmark.is_some() {
        Vec::new()
    } else {
        args
    };
    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1120.), px(760.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(640.), px(320.))),
                ..Default::default()
            },
            move |window, cx| {
                window.set_window_title("Axon");
                let entity = cx.new(|cx| Desktop::new(&paths, smoke, benchmark, cx));
                let close_entity = entity.clone();
                window.on_window_should_close(cx, move |_, app| {
                    close_entity.update(app, |view, cx| {
                        if !view.smoke
                            && view.benchmark.is_none()
                            && (view.composition.is_some()
                                || view.model.saving_document().is_some()
                                || view.model.tabs().iter().any(|tab| tab.dirty))
                        {
                            view.notice =
                                "Unsaved tabs, pending composition or save · finish before exiting"
                                    .into();
                            cx.notify();
                            false
                        } else {
                            true
                        }
                    })
                });
                entity
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn open_generation_fences_cancel_and_new_requests() {
        let mut gate = OpenGate::new();
        let a = gate.begin(OpenPhase::Loading).unwrap();
        assert!(gate.is_current(a, OpenPhase::Loading));
        gate.cancel();
        assert!(!gate.is_current(a, OpenPhase::Loading));
        let b = gate.begin(OpenPhase::Choosing).unwrap();
        assert!(gate.is_current(b, OpenPhase::Choosing));
        let c = gate.begin(OpenPhase::Loading).unwrap();
        assert!(!gate.is_current(b, OpenPhase::Choosing));
        assert!(gate.is_current(c, OpenPhase::Loading));
    }
    #[test]
    fn bounded_rows_and_fractional_scroll() {
        assert_eq!(visible_rows(0., row_height(DEFAULT_FONT)), 0);
        assert_eq!(
            visible_rows(
                CHROME_HEIGHT + row_height(DEFAULT_FONT) * 4. + 2.,
                row_height(DEFAULT_FONT)
            ),
            4
        );
        assert_eq!(visible_rows(100000., row_height(DEFAULT_FONT)), MAX_ROWS);
        assert_eq!(visible_rows(f32::NAN, row_height(DEFAULT_FONT)), 0);
        let mut remainder = 0.;
        for _ in 0..3 {
            assert_eq!(
                scroll_step(
                    &mut remainder,
                    -row_height(DEFAULT_FONT) / 4.,
                    row_height(DEFAULT_FONT)
                ),
                0
            );
        }
        assert_eq!(
            scroll_step(
                &mut remainder,
                -row_height(DEFAULT_FONT) / 4.,
                row_height(DEFAULT_FONT)
            ),
            1
        );
        assert_eq!(
            scroll_step(
                &mut remainder,
                row_height(DEFAULT_FONT) * 2.,
                row_height(DEFAULT_FONT)
            ),
            -2
        );
        assert_eq!(
            scroll_step(&mut remainder, f32::INFINITY, row_height(DEFAULT_FONT)),
            0
        );
    }
    #[test]
    fn plain_clipboard_only_single_bounded_text() {
        assert_eq!(
            plain_clipboard(ClipboardItem::new_string("界\r\n🦀".into())).unwrap(),
            "界\r\n🦀"
        );
        assert!(plain_clipboard(ClipboardItem::new_string(String::new())).is_err());
        assert!(plain_clipboard(ClipboardItem::new_string(
            "x".repeat(MAX_LOCAL_CLIPBOARD_BYTES + 1)
        ))
        .is_err());
        assert!(plain_clipboard(ClipboardItem {
            entries: vec!["a".to_owned().into(), "b".to_owned().into()]
        })
        .is_err());
    }
    #[test]
    fn paste_target_detects_selection_revision_and_view_changes() {
        let mut fs = MemoryFileSystem::new();
        fs.seed_file("a", b"abc".to_vec());
        fs.seed_file("b", b"def".to_vec());
        let mut workspace = WorkspaceEditor::new();
        let a = workspace.open_path(&fs, "a").unwrap();
        let view = workspace.active_view().unwrap();
        let original = PasteTarget::capture(&workspace).unwrap();
        workspace
            .dispatch(view, Command::Move(Movement::Right))
            .unwrap();
        assert_ne!(PasteTarget::capture(&workspace), Some(original));
        workspace
            .dispatch(view, Command::Move(Movement::DocStart))
            .unwrap();
        assert_eq!(PasteTarget::capture(&workspace), Some(original));
        workspace
            .dispatch(view, Command::Insert("x".into()))
            .unwrap();
        workspace.dispatch(view, Command::Undo).unwrap();
        assert_ne!(PasteTarget::capture(&workspace), Some(original));
        workspace.open_path(&fs, "b").unwrap();
        assert_ne!(PasteTarget::capture(&workspace).unwrap().document, a);
    }
    #[test]
    fn visual_mapping_is_reversible_for_raw_boundaries() {
        let raw = "a\t界🦀e\u{301}\u{202e}";
        let line = VisualLine::new(raw);
        assert!(line.text.starts_with("a    界🦀"));
        assert!(line.text.ends_with("\\u{202e}"));
        for raw_index in raw
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(raw.len()))
        {
            let visual = line.display_for_raw(raw_index).unwrap();
            assert_eq!(line.raw_for_display(visual), raw_index);
        }
        assert_eq!(line.raw_for_display(2), 1);
        assert_eq!(line.raw_for_display(4), 2);
        assert!(line.display_for_raw(3).is_none());
    }
    #[test]
    fn syntax_spans_map_across_visible_escapes_and_clip_to_line() {
        let visual = VisualLine::new("a\t界");
        let spans = [
            axon_syntax::Span {
                bytes: 9..12,
                role: axon_syntax::Role::Comment,
            },
            axon_syntax::Span {
                bytes: 12..18,
                role: axon_syntax::Role::String,
            },
        ];
        let runs = syntax_runs(&visual, 10, "a\t界".len(), &spans, DARK_THEME);
        assert_eq!(runs.iter().map(|r| r.len).collect::<Vec<_>>(), vec![5, 3]);
        assert_eq!(runs.iter().map(|r| r.len).sum::<usize>(), visual.text.len());
        assert_ne!(runs[0].color, runs[1].color);
    }
    #[test]
    fn semantic_theme_text_and_syntax_contrast() {
        fn luminance(color: u32) -> f64 {
            let channel = |shift| {
                let n = f64::from((color >> shift) & 255u32) / 255.;
                if n <= 0.04045 {
                    n / 12.92
                } else {
                    ((n + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
        }
        fn contrast(a: u32, b: u32) -> f64 {
            let a = luminance(a);
            let b = luminance(b);
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        }
        for theme in [DARK_THEME, LIGHT_THEME] {
            for bg in [
                theme.bg,
                theme.panel,
                theme.border,
                theme.focused,
                theme.selected,
                theme.danger,
            ] {
                assert!(contrast(theme.text, bg) >= 4.5);
            }
            for bg in [theme.bg, theme.panel] {
                assert!(contrast(theme.muted, bg) >= 4.5);
            }
            for role in [
                axon_syntax::Role::Keyword,
                axon_syntax::Role::Type,
                axon_syntax::Role::Function,
                axon_syntax::Role::Comment,
                axon_syntax::Role::String,
                axon_syntax::Role::Number,
            ] {
                for bg in [theme.bg, theme.focused, theme.selected] {
                    assert!(contrast(syntax_color(role, theme), bg) >= 4.5);
                }
            }
        }
        assert!(
            visible_rows(460., row_height(MAX_FONT)) < visible_rows(460., row_height(DEFAULT_FONT))
        );
    }
}
