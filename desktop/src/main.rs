//! Original GPUI native desktop vertical slice. The shared workspace model
//! owns all text, selections, undo, tabs, splits and persistence.
use axon_core::{
    move_offset, CloseTab, Command, DocumentId, LineEnding, Movement, PositionEncoding, Revision,
    Selection, ViewId, WorkspaceEditor,
};
use axon_platform::{memory::MemoryFileSystem, native::NativeFileSystem};
use gpui::{
    div, prelude::*, px, rgb, size, App, Bounds, Context, FocusHandle, KeyDownEvent, Keystroke,
    Modifiers, PlatformInput, Window, WindowBounds, WindowOptions,
};
use gpui_platform::application;

const DEMO: &str =
    "// Axon native desktop preview\nfn main() {\n    println!(\"Hello, Unicode: 界🦀\");\n}\n";
const BG: u32 = 0x10151c;
const PANEL: u32 = 0x17202b;
const BORDER: u32 = 0x33465d;
const TEXT: u32 = 0xe4edf5;
const MUTED: u32 = 0x9fafbd;
const ACCENT: u32 = 0x83c9ff;
const FOCUSED: u32 = 0x1c3045;
const SELECTED: u32 = 0x284b67;
const ROWS: usize = 22;

struct Desktop {
    model: WorkspaceEditor,
    native: NativeFileSystem,
    demo: Option<MemoryFileSystem>,
    focus: FocusHandle,
    notice: String,
    pending_close: Option<(DocumentId, Revision)>,
    smoke: bool,
    first_frame: bool,
}
impl Desktop {
    fn new(paths: &[String], smoke: bool, cx: &mut Context<Self>) -> Self {
        let mut model = WorkspaceEditor::new();
        let native = NativeFileSystem::new();
        let mut demo = None;
        let mut notice = String::new();
        if paths.is_empty() || smoke {
            let mut memory = MemoryFileSystem::new();
            memory.seed_file(
                "notes.txt",
                b"Second tab - local demo, never written to disk.\n".to_vec(),
            );
            memory.seed_file("demo.rs", DEMO.as_bytes().to_vec());
            model
                .open_path(&memory, "notes.txt")
                .expect("synthetic tab");
            model
                .open_path(&memory, "demo.rs")
                .expect("synthetic document");
            if smoke {
                let view = model.active_view().unwrap();
                model
                    .dispatch(view, Command::Move(Movement::DocEnd))
                    .unwrap();
            }
            demo = Some(memory);
        } else {
            for path in paths {
                if let Err(error) = model.open_path(&native, path) {
                    notice = format!("Open refused · {error:?}");
                }
            }
        }
        Self {
            model,
            native,
            demo,
            focus: cx.focus_handle(),
            notice,
            pending_close: None,
            smoke,
            first_frame: true,
        }
    }

    fn save_active(&mut self) {
        let Some(document) = self.model.active_document() else {
            return;
        };
        if self.demo.is_some() {
            self.notice = "Demo is memory-only; no disk save".into();
            return;
        }
        self.notice = match self.model.save(&mut self.native, document) {
            Ok(_) => "Saved".into(),
            Err(error) => format!("Save refused · edits retained · {error:?}"),
        };
    }

    fn close_active(&mut self) {
        let Some(document) = self.model.active_document() else {
            return;
        };
        match self.model.request_close(document) {
            Ok(CloseTab::Closed) => self.notice = "Tab closed".into(),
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
        let Some((document, revision)) = self.pending_close.take() else {
            return;
        };
        self.notice = match self.model.confirm_discard(document, revision) {
            Ok(()) => "Discarded reviewed revision · tab closed".into(),
            Err(error) => format!("Close refused · edits retained · {error:?}"),
        };
    }

    fn save_close(&mut self) {
        let Some((document, revision)) = self.pending_close else {
            return;
        };
        if self.demo.is_some() {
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
        match self.model.save(&mut self.native, document) {
            Ok(_) => {
                self.pending_close = None;
                match self.model.request_close(document) {
                    Ok(CloseTab::Closed) => self.notice = "Saved and closed".into(),
                    _ => self.notice = "Close refused · document retained".into(),
                }
            }
            Err(error) => self.notice = format!("Save refused · edits retained · {error:?}"),
        }
    }

    fn next_tab(&mut self) {
        let tabs = self.model.tabs();
        if tabs.is_empty() {
            return;
        }
        let at = tabs
            .iter()
            .position(|tab| Some(tab.document) == self.model.active_document())
            .unwrap_or(0);
        let _ = self.model.activate(tabs[(at + 1) % tabs.len()].document);
    }

    fn follow_caret(&mut self) {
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
        } else if line >= pane.first_line.saturating_add(ROWS) {
            let _ = self.model.scroll_to(view, line.saturating_sub(ROWS - 1));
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

    fn on_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        let m = k.modifiers;
        let control = m.control && !m.alt && !m.platform;
        let handled = if self.pending_close.is_some() {
            if k.key == "escape" {
                self.cancel_close();
                true
            } else if control && k.key == "s" {
                self.save_close();
                true
            } else if control && m.shift && k.key == "d" {
                self.discard_close();
                true
            } else {
                false
            }
        } else if control {
            match k.key.as_str() {
                "s" => {
                    self.save_active();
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
                    self.next_tab();
                    true
                }
                "w" => {
                    self.close_active();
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
            cx.notify();
        }
    }

    fn line_row(&self, view: ViewId, index: usize, line: &str) -> gpui::Div {
        let state = self.model.editor().view(view).ok();
        let doc = state.and_then(|v| self.model.editor().document(v.document).ok());
        let sel = state
            .map(|v| v.selections.primary())
            .unwrap_or(Selection::caret(0));
        let caret = doc.and_then(|d| {
            d.buffer()
                .byte_to_position(sel.head, PositionEncoding::Utf8)
                .ok()
        });
        let active_line =
            caret.is_some_and(|p| p.line == index) && self.model.active_view() == Some(view);
        let mut content = div()
            .flex()
            .items_center()
            .flex_1()
            .overflow_hidden()
            .font_family("monospace");
        let line_start = doc
            .and_then(|d| d.buffer().line_byte_range(index).ok())
            .map(|r| r.start)
            .unwrap_or(0);
        let range = sel.range();
        let selected_start = range.start.saturating_sub(line_start).min(line.len());
        let selected_end = range.end.saturating_sub(line_start).min(line.len());
        if !sel.is_empty()
            && selected_start < selected_end
            && line.is_char_boundary(selected_start)
            && line.is_char_boundary(selected_end)
        {
            content = content
                .child(visible(&line[..selected_start]))
                .child(
                    div()
                        .bg(rgb(SELECTED))
                        .child(visible(&line[selected_start..selected_end])),
                )
                .child(visible(&line[selected_end..]));
        } else if active_line {
            let col = caret.unwrap().column.min(line.len());
            if line.is_char_boundary(col) {
                content = content
                    .child(visible(&line[..col]))
                    .child(div().w(px(2.)).h(px(18.)).bg(rgb(ACCENT)))
                    .child(visible(&line[col..]));
            } else {
                content = content.child(visible(line));
            }
        } else {
            content = content.child(visible(line));
        }
        div()
            .flex()
            .h(px(23.))
            .items_center()
            .bg(rgb(if active_line { FOCUSED } else { BG }))
            .child(
                div()
                    .w(px(48.))
                    .text_color(rgb(MUTED))
                    .child(format!("{:>4}", index + 1)),
            )
            .child(content)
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

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.first_frame {
            self.first_frame = false;
            let focus = self.focus.clone();
            let smoke = self.smoke;
            let entity = cx.entity().downgrade();
            window.on_next_frame(move |window, app| {
                focus.focus(window, app);
                if smoke {
                    let entity = entity.clone();
                    window.on_next_frame(move |window, app| {
                        let entity = entity.upgrade().expect("desktop live entity");
                        let key = |key: &str, text: Option<&str>, control: bool| PlatformInput::KeyDown(KeyDownEvent {
                            keystroke: Keystroke { modifiers: Modifiers { control, ..Default::default() }, key: key.into(), key_char: text.map(str::to_owned) },
                            is_held: false, prefer_character_input: !control,
                        });
                        window.dispatch_event(key("x", Some("x"), false), app);
                        assert_eq!(entity.read(app).model.editor().document(entity.read(app).model.active_document().unwrap()).unwrap().text(), format!("{DEMO}x"));
                        window.dispatch_event(key("z", None, true), app);
                        assert_eq!(entity.read(app).model.editor().document(entity.read(app).model.active_document().unwrap()).unwrap().text(), DEMO);
                        window.dispatch_event(key("\\", None, true), app);
                        assert_eq!(entity.read(app).model.tabs().iter().find(|t| Some(t.document)==entity.read(app).model.active_document()).unwrap().panes.len(), 2);
                        window.on_next_frame(move |_, app| {
                            println!("PASS: GPUI native frame and focused synthetic keyboard edit/undo/split");
                            app.quit();
                        });
                    });
                }
            });
        }
        let tabs = self.model.tabs();
        let active = self.model.active_document();
        let focused = self.model.active_view();
        let mut tab_bar = div()
            .flex()
            .h(px(38.))
            .gap_1()
            .items_center()
            .px_2()
            .bg(rgb(PANEL));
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
                    .px_3()
                    .py_2()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(rgb(if Some(id) == active { FOCUSED } else { PANEL }))
                    .child(label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if this.pending_close.is_none() {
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
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .border_1()
                    .border_color(rgb(if Some(view) == focused {
                        ACCENT
                    } else {
                        BORDER
                    }))
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            if this.pending_close.is_none() {
                                let _ = this.model.focus_view(view);
                            }
                            this.focus.focus(window, cx);
                            cx.notify();
                        }),
                    );
                match self.model.snapshot(view, ROWS) {
                    Ok(snapshot) => {
                        for (i, line) in snapshot.lines.iter().enumerate() {
                            panel = panel.child(self.line_row(
                                view,
                                snapshot.line_range.start + i,
                                line,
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
            format!(
                "{}{} · {}",
                pos.map(|p| format!("Ln {}, Col {}", p.line + 1, p.column + 1))
                    .unwrap_or_default(),
                if tab.is_some_and(|t| t.readonly) {
                    " [RO]"
                } else {
                    ""
                },
                if self.demo.is_some() {
                    "RAM demo"
                } else {
                    "Native file"
                }
            )
        } else {
            "No document".into()
        };
        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(42.))
                    .px_4()
                    .bg(rgb(PANEL))
                    .child("Axon  ·  Native desktop preview"),
            )
            .child(tab_bar)
            .child(panes);
        if self.pending_close.is_some() {
            root = root.child(
                div()
                    .flex()
                    .gap_3()
                    .items_center()
                    .p_3()
                    .bg(rgb(FOCUSED))
                    .child("Unsaved edits")
                    .child(
                        div()
                            .id("keep")
                            .px_3()
                            .py_2()
                            .bg(rgb(BORDER))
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
                            .px_3()
                            .py_2()
                            .bg(rgb(BORDER))
                            .cursor_pointer()
                            .child("Save & close [Ctrl+S]")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.save_close();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("discard")
                            .px_3()
                            .py_2()
                            .bg(rgb(0x713a3a))
                            .cursor_pointer()
                            .child("Discard [Ctrl+Shift+D]")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.discard_close();
                                cx.notify();
                            })),
                    ),
            );
        }
        root.child(div().flex().flex_col().bg(rgb(PANEL)).px_3().py_2().text_color(rgb(MUTED))
            .child(format!("{status}   Ctrl+S save · Ctrl+Z undo · Ctrl+Tab tab · Ctrl+\\ split · Ctrl+W close"))
            .child(self.notice.clone()))
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let smoke = args.len() == 1 && args[0] == "--smoke";
    let paths = if smoke { Vec::new() } else { args };
    application().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1120.), px(760.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            move |window, cx| {
                let entity = cx.new(|cx| Desktop::new(&paths, smoke, cx));
                let close_entity = entity.clone();
                window.on_window_should_close(cx, move |_, app| {
                    close_entity.update(app, |view, cx| {
                        if !view.smoke && view.model.tabs().iter().any(|tab| tab.dirty) {
                            view.notice =
                                "Unsaved tabs · close each explicitly before exiting".into();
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
