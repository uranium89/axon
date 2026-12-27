# Axon native desktop preview

This is a standalone Cargo workspace, deliberately isolated from CLI and
WASM dependency resolution. The GPUI app uses the shared Axon workspace
controller, with no duplicate editor text storage. First native target
Linux; macOS CI remains disabled by owner choice.

- Exact official gpui and gpui_platform 0.3.0, crates.io SHA-256
  92c8921628e3982138048a3f759d156040a440ca299c99977a8472e4c311035c and
  7efcdfacb024cdf0e542353fb81900d74208ccf616cae844d9e7442a106d42d1.
  Upstream stable tag v0.3.0 commit
  531fd5df2f7fb9c6f8406f885c5254dfa5755ba9. Current Axon Rust 1.101.0.
- Separate lock and selected Linux native dependency inventory.
  The registry lock includes inactive target/optional records. The actual
  normal/build Linux tree is 448 packages (local Axon and registry);
  screen-capture libraries are not selected by the actual tree. No
  screen-capture API, provider, remote service or arbitrary exec in app.
- Not a public release license signoff: self_cell uses Apache-2.0
  alternative, unmodified option-ext has MPL-2.0 file-level obligations.
  Audit exact notices, assets, platform/runtime libraries and distribution
  obligations before any public distribution.

The native Linux job is required by the aggregate CI when desktop files,
shared editor/core buffer, syntax or platform code, or full configuration change.
CLI-only changes skip the desktop job. Native system libraries and Xvfb /
Mesa software Vulkan are installed on the dedicated disposable runner
under the approved scope, not the user's Mac.

Run with no arguments for a memory-only demo, or explicit UTF-8 paths:

    cargo run --manifest-path desktop/Cargo.toml --locked -- /path/to/file

Keyboard: Ctrl+O opens a path prompt, arrows/home/end, Shift selection, Ctrl+A, Ctrl+Z/Y, Ctrl+S,
Ctrl+Tab, Ctrl+backslash split, Ctrl+Shift+backslash closes only the focused
pane, Ctrl+W closes a tab. Each pane scrolls independently via mouse wheel
or trackpad; visible rows adapt to window height, and manual scroll is
preserved when resizing (unless the formerly visible caret would be clipped). Dirty close is explicit, Esc keeps
editing; Ctrl+Shift+D in that prompt confirms discarding that reviewed
revision. Demo tabs never write disk; real files selected by path or the
optional platform Browse chooser use a bounded background load. The path
prompt is available if the native chooser/portal is unavailable. Esc cancels
the result without discarding any open tabs; the bounded I/O may finish but
a stale result cannot replace the workspace. The actual smoke uses synthetic
focused GPUI key events after the first native window frame, verifies
edit/undo/split, per-pane scroll and close-pane without discarding a dirty
document, an actual smaller native viewport with retained manually scrolled
position, open/cancel, asynchronous exact CRLF/Unicode fixture loading
and prior dirty tab retention. Save serializes a shared immutable rope snapshot
on a background worker, updates the on-disk baseline only to the completed
revision, and leaves later edits dirty. Close/discard of a saving tab and
window close while a save is active are refused. The same smoke checks typing
while saving, a second save, and an external on-disk conflict without
overwriting the external file, then exits the disposable window.
No OS IME, graphical accessibility, actual native portal chooser test, syntax rendering,
hardware GPU, HiDPI or cross-platform acceptance is claimed yet.

Clipboard: Ctrl+C / Ctrl+X copy or cut one bounded nonempty selection as exact UTF-8.
Ctrl+V requests system plain text only on the explicit gesture; later keyboard
or pane/tab focus input cancels the request and a completion must match the
original document, view, selection and revision. Ctrl+Shift+V pastes the
latest copied/cut in-memory recovery copy even if platform clipboard writes
were unavailable. No image or path import and no background clipboard polling.
The native Xvfb smoke exercises Unicode/CRLF copy, cut, paste, undo and fallback.

Mouse selection uses the actual single shaped line and paint bounds, with a
reversible map of escaped/tab-expanded display text onto raw UTF-8 offsets.
Hits snap to valid grapheme boundaries and cannot edit a stale revision;
click positions the caret, drag extends selection across visible rows, and
Shift-click extends the existing anchor. The native smoke verifies CJK/emoji
and CRLF selection without changing raw text. Drag auto-scroll, mixed-direction
selection geometry, horizontal navigation, IME and hardware/HiDPI validation
remain follow-up work.

Rust (.rs) highlighting reuses the already-approved `axon-syntax` worker and
exact Tree-sitter Rust pins from the root lock. The desktop audit changes by
only axon-syntax and the four existing reviewed registry records; no other
versions/checksums change. Highlights are background, revision-bound, bounded
to 512 KiB, rendered in the same shaped line as selection; other file types,
large files or unavailable results remain plain. No TS/JSON/YAML grammars
or other dependencies were added.

Native input now registers a target-bound GPUI input handler. Exact UTF-16
queries/replacements reject surrogate/CRLF-split and stale targets; surrounding
input context is bounded. Single-line preedit is a projected rope and underlined
shaped row, candidate geometry from actual painted bounds. It remains outside
the document, save and history until one revision-checked commit; Esc cancels.
Synthetic native-window handler callbacks exercise Vietnamese preedit/update,
commit, undo and cancel with a stale callback. This is **not** proof of a real
OS IME service, candidate-window interoperability, mixed-direction geometry,
multiline preedit, accessibility or device support.

Editor font sizes 11–24 logical px (Ctrl+=, Ctrl+−, Ctrl+0 and toolbar),
semantic light/dark palettes (Alt+T and toolbar). Row height, visible rows,
gutter, glyph layout, hit-test and wheel distance share the current font size.
Changing preferences preserves the current document and selection; manually
scrolled panes retain their position unless a previously visible caret would
be clipped. Palette text/selected/syntax colors are contrast-tested numerically;
physical HiDPI, OS accessibility and preference persistence are not claimed.

Keyboard focus: F6 cycles editor, toolbar, file tabs and back (Shift+F6
reverses); in chrome, Left/Right or Tab/Shift+Tab traverse items,
Enter/Space activates, Esc returns to the editor. Ctrl+Tab/Ctrl+Shift+Tab
cycle open files; ordinary Tab in editor still inserts indentation. Toolbar
and tab controls use actual GPUI focus handles, focus-visible outlines and
AccessKit roles, labels, shortcut annotations, selected tab state. The
active editor exposes labeled visible rows only when OS accessibility is
active; native screen-reader and full text navigation acceptance still
requires an actual assistive-technology session.

Performance baseline: explicit `--benchmark` creates its own ~256 KiB UTF-8
CRLF synthetic Rust fixture; measures app initialization→first focused editable
frame, asynchronous path open→first actual visible paint, and 40 alternating
ASCII/CJK synthetic key-down→matching revision paint samples; verifies exact
in-memory edits and unchanged on-disk fixture. The dedicated release benchmark
workflow only runs on its own workflow/script changes or manual dispatch, not
every CLI/desktop PR. It runs 20 sequential fresh processes on the same Xvfb
software Vulkan host and reports p50/p95/max plus process launch→ready. OS
cache not flushed; not physical GPU, real disk-cold or Swift/Windows comparison.
No user inputs, artifacts or uploads. Read-only package preflight can inform
separate real OS IME and AT-SPI validation; it does not install these packages.

Find in the active file: Ctrl+F, optionally prefilled with the current bounded
selection. Literal case-sensitive Unicode query up to 256 UTF-8 bytes, one
cancellable background rope scan; at most 4096 grapheme-aligned ranges, cap
explicitly indicated. Enter/Shift+Enter navigates results, Ctrl+Enter retains
the hit, Esc restores the pre-find selection and scroll. Ctrl+A, arrows,
Home/End, Backspace/Delete and explicit paste edit only the query. A stale
search result cannot alter the document/selection in a different revision or
view. No replace-all, regex or full modal IME claim yet. Native synthetic
keyboard smoke verifies rapid query changes/cancellation, Unicode exact match,
Esc restoration and confirmed navigation with unchanged dirty text/disk.

Real OS validation has a separate gated workflow and uses owner-approved
Ubuntu IBus/Unikey Telex, Mousepad direct GTK3 IBus reference, XTEST keys through xdotool, and
AT-SPI external DBus client on a disposable X11/Xvfb session. No user input
files/home, no screenshot/artifact distribution, no additional runtime
Rust dependencies. It compares exact synthetic Vietnamese UTF-8 (including
the trailing separator), undo/redo and preedit cancellation with a reference
editor; queries actual accessible app/control/visible text labels and invokes
the Open action externally. Distinguish IBus Unikey from Bamboo (not available
from the approved repository) and X11 from Wayland/macOS/Windows. No screen
reader audio or physical GPU/HiDPI acceptance is implied.

Protocol references: [Unikey package schema](https://sources.debian.org/src/ibus-unikey/0.7.0~beta1-3/src/config/org.freedesktop.ibus.engine.unikey.gschema.xml),
[AT-SPI bus](https://github.com/GNOME/at-spi2-core/blob/main/bus/README.md),
[Accessible](https://ubuntu.com/desktop/docs/en/latest/reference/accessibility/dbus/org.a11y.atspi.Accessible/)
and [Action](https://ubuntu.com/desktop/docs/en/latest/reference/accessibility/dbus/org.a11y.atspi.Action/).

The disposable IME gate uses the pinned, explicitly approved Ubuntu GTK3 IBus
module for Mousepad as an independent reference; Axon uses its native X11 XIM
transport. Reference failure cannot prevent an independent Axon diagnostic,
and either failure blocks comparative acceptance.
