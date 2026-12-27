# Axon UX Guidelines

Axon adapts interaction principles from [TasteKit](https://github.com/uranium89/tastekit) (`tastekit-mode`) to a terminal-first editor (Ratatui), native GPU desktop (GPUI), and web frontend. Principles are adapted for editor surfaces rather than copied as web/ARIA boilerplate.

## Routed TasteKit skills

| Axon surface / flow | Upstream TasteKit skill | Core adaptation |
|---|---|---|
| Gate & PR proof-of-work | [`tastekit-mode`](https://github.com/uranium89/tastekit/tree/main/skills/tastekit-mode) ([routing](https://github.com/uranium89/tastekit/blob/main/skills/tastekit-mode/references/routing-table.md), [invariants](https://github.com/uranium89/tastekit/blob/main/skills/tastekit-mode/references/ux-invariants.md), [output contract](https://github.com/uranium89/tastekit/blob/main/skills/tastekit-mode/references/output-contract.md)) | Account for failure/cancel survival, keyboard focus, and at least one observable check on every UI change. |
| Resumable context & triage | [`linear-design`](https://github.com/uranium89/tastekit/tree/main/skills/linear-design) | Preserve cursor, scroll position, active query, and focus across view switches and resizes. |
| Keyboard contracts & focus | [`accessibility-focus`](https://github.com/uranium89/tastekit/blob/main/skills/accessibility-focus/references/keyboard-contracts.md) | Topmost active surface owns `Escape`; scope single-letter shortcuts away from text editing; never swallow OS/terminal shortcuts. |
| Long-running & error states | [`async-feedback`](https://github.com/uranium89/tastekit/tree/main/skills/async-feedback) | Distinguish empty, filtered-empty, loading, partial, error, and unknown outcomes; keep the document readable during background work. |
| Dirty buffer & save baseline | [`shopify-polaris`](https://github.com/uranium89/tastekit/tree/main/skills/shopify-polaris) | Track one baseline vs. working copy; keep rejected/failed edits intact and editable; offer explicit Save / Keep editing / Discard choices. |
| Reversible vs. destructive | [`material-design`](https://github.com/uranium89/tastekit/tree/main/skills/material-design) | Apply reversible edits immediately with Undo; gate irreversible loss (discarding unsaved work, overwriting external changes) behind explicit confirmation. |
| Bounded tasks & preferences | [`apple-hig`](https://github.com/uranium89/tastekit/tree/main/skills/apple-hig) | Cancel discards only the bounded overlay/task while unrelated preferences stay applied; never clip labels at small sizes. |
| Stale version conflicts | [`atlassian-design`](https://github.com/uranium89/tastekit/tree/main/skills/atlassian-design) | Never silently overwrite changed-on-disk content; present conflict state and require explicit choice. |

## Core invariants by milestone

### Viewport & read-only open (M2.1 / `#7`)
- **Minimal hierarchy:** Document viewport plus a single readable status/message bar; avoid ornamental borders and clutter.
- **Explicit state labels (never color alone):** Status bar shows filename, cursor/line, EOL/BOM, and text labels such as `*` (dirty) and `[RO]` (read-only), plus visible actual shortcuts (e.g., `Ctrl+Q quit`).
- **Resize & small terminals:** Preserve cursor, scroll, and focus across resizes; degrade gracefully on empty documents and short/narrow viewports (`0×0`, `1×1`, `80×1`, `80×2`) without underflow or split wide glyphs.
- **Safe open errors & terminal restoration:** Report open failures (missing file, permission denied, invalid UTF-8, binary) with actionable messages and restore raw mode, alternate screen, and cursor visibility on normal exit, errors, and panics.
- **Untrusted text safety:** Neutralize raw C0/DEL control bytes (except tab expansion) so file contents cannot inject terminal escape sequences.
- **Keyboard layering:** `Escape` applies only to the topmost active surface; single-letter shortcuts must never intercept typing in editable text buffers.
- **Semantic style roles:** Name visual styles by role (`surface.*`, `text.*`, `status.*`, `border.*`, `action.*`), not raw colors.

### Editing, save, quit & async search (M2.2 / `#8+`)
- **Distinct from `#7`:** Editing keymaps, save, quit-with-dirty-prompt, and conflict flows belong to `#8+`, not the `#7` read-only viewport scaffold.
- **Failed save survival:** Keep the dirty buffer intact and editable if save fails; update saved baseline only after confirmed persistence.
- **No silent overwrites:** Detect changed-on-disk/deleted-base conflicts and surface explicit Save-as / Reload / Keep editing / Discard options.
- **Keyboard restoration:** Closing any prompt, picker, or overlay restores focus to the editor surface and preserves cursor/scroll.
- **Cancellable background search:** Run scans off the event loop with cancellation and clear empty vs. no-matches vs. cancelled states without losing editor context.

## UI PR checklist (TasteKit output contract)
Every UI/UX PR description or review comment must include:
1. **Rules applied** — routed TasteKit skills/invariants for the change.
2. **Avoided / tradeoffs** — anti-patterns intentionally skipped.
3. **Observable check** — concrete keyboard, error, or edge-case test evidence.
4. **Untested limitations** — unverified terminals, renderers, platforms, or blocked dependencies.

### Local agent context preview (M5.2/M5.4, #78)

Select a single nonempty range with the editor's selection keys, open
the configured command palette (default F1), search **Preview agent
context**, then Enter. There is no new reserved shortcut, no implicit
whole-file selection, and no connected provider. The local-only panel
shows the lexical workspace-relative label, exact byte interval/length,
revision, SHA-256 and a wrapped, byte-offset escaped projection from
the authoritative in-memory document. Literal backslash, line endings,
tabs, terminal controls, bidi and zero-width characters are explicitly
escaped so the preview doesn't inject terminal controls or hide changes.
The workspace label is not a filesystem authorization; no disk is read.

Up/Down, Page Up/Down, Home/End and Left/Right scroll; Escape or Ctrl+C
closes only the preview and restores editor focus. Tiny terminals show
resize/close feedback without any send action. Context snapshot is
bounded to 64 KiB and uses the same Entry capture/range/path validation
as the eventual context review. Empty/multiple ranges, invalid/outside
labels or oversize selections receive explicit local feedback. If the
document revision or selection changes, close the stale preview.
No editing, saving, prompt, provider identity, approve/send/grant or
filesystem/terminal action is exposed by this panel; it does not claim
an agent is connected just because the offline handshake works.
Dirty buffer, selection direction, undo history and scroll are not
replaced by preview state.

**TasteKit output contract:** accessibility-focus topmost keyboard
surface, linear-design preserved editor state, async-feedback explicit
local/no-send and refusal status; no hidden whole-document sharing or
fake provider. Observable keyboard events and Ratatui TestBackend
render/focus/resize tests use actual Unicode/CRLF/controls and a dirty
buffer; small terminal and stale snapshot checked independently. Actual
provider authorization, permission/diff review interaction, GPU/web
renderers and macOS remain untested here. The workspace-local axon-agent
edge adds no registry dependency or version; audited target graphs and
notices remain unchanged.

Linux PTY smoke on pinned Rust 1.101.0: launched the built axon-cli on
a synthetic CRLF file, sent five Shift+Right events, F1, "preview agent",
Enter, Escape and Ctrl+Q. Observed the local-only panel and exact
`00000000: hello` row, unchanged file bytes, exit 0 and alternate-screen
restoration. No provider or real workspace was involved.

### Original DOM remote preview (#86)

A narrow fallback proof, not GPUI or a full web editor. The browser displays
the exact verified WASM Replica baseline and separately retained local draft
using textContent, never HTML. The form labels inclusive/exclusive UTF-8 byte
offsets and explicitly replaces that range with text. A real keyboard action
on the focused Apply button requests a single in-memory edit; no implicit
disk save, close, or whole-document replacement. The Rust bridge preserves
untouched Unicode and CRLF, refuses split scalar/CRLF ranges and excess input,
and keeps a failed/ambiguous draft instead of pretending it is confirmed.

**TasteKit output contract:** keyboard focus visible and form labels; persistent
confirmed/draft separation; connecting, verifying, awaiting, refused and
disconnected feedback; no hidden reconnect/replay, implicit save, or lost
draft. No editable textarea round-trip of the entire original file (browser
line-ending normalization would risk changing CRLF). Replacement textarea
accepts the explicitly entered browser text. Restricted, small-document proof;
not a full cursor/IME/clipboard, split-tab, recovery or GPU implementation.
The actual Chrome fixture drives focus/Enter through the browser, verifies
the exact DOM text and revision, then independently re-reads server authority.

### Browser reconnect and retained draft (#88)

When the socket drops, keep the confirmed text and local draft visible,
including an unresolved edit. The trusted local host offers a fresh one-use
ticket, but the user must activate the labelled Reconnect button; the same
WASM replica negotiates and verifies the new snapshot. Distinguish exact
Retry Available (explicit Retry button, same retained bytes and ID) from
Conflict (compare verified confirmed text and retained draft). Never
automatically re-send a pending edit, clear a draft or create a new edit ID
to bypass reconciliation. Keep Draft is a local-only resolution, not a
silent rebase. Use Confirmed / discard is a deliberate two-step choice,
with Cancel initially focused, not a repeated Enter confirmation. Editing
remains disabled while a retained draft is unresolved/dirty. Full manual
merge/rebase and general editor controls are separate follow-ups.

**TasteKit output contract:** accessible labels, visible keyboard focus,
deliberate reconnect and retry actions, separately displayed confirmed and
local draft, retained dirty state and explicit conflict/refusal feedback.
A Chrome fixture intentionally loses a real committed ACK, then requires
fresh owner ticket, actual keyboard reconnect, verified snapshot and
actual keyboard retry; independent native read must still report revision
1, exact Unicode/CRLF. No synthetic click, hidden resend, or claim that
this preview provides a production identity provider or full GPUI editor.

### Owner-launched synthetic web preview (#90)

Private terminal handoff only: the browser has a labeled password input and
explicit keyboard Connect action. Clear the input immediately and never send
it through a form submission or store it. Disconnect preserves in-page draft;
a fresh ticket enables deliberate Reconnect. Invalid offsets or size limits
leave input intact and report that nothing was sent. The page states the
128 KiB memory-only document bound, no disk save and ten-minute host expiry.
Actual Chrome gate interacts with the owner form and edit via keyboard, checks
the cleared input and independently reads the host's confirmed revision.

### Owner-selected file copy export (#92)

Only the owner terminal chooses the source/output names. Browser shows file
mode without exposing host paths; edits remain RAM-only, no implicit save.
The owner reviews exact confirmed revision/bytes/hash and separately types
`confirm`; Enter merely rotates a ticket and cancels any old review.
Explicit refusal on stale revision or existing destination leaves memory
unchanged. The terminal states that an unsent local browser draft is not
included and that only a new copy is created, never the original overwritten.

### Opt-in offline agent review in the TUI (#98)

Default Axon has no agent and performs no automatic sandbox launch. On Linux
only the owner may explicitly choose a strict local JSON profile with
`axon --offline-agent-config PROFILE PATH`. Example (substitute a trusted,
already-local exact content ID; do not pull or store credentials):

```json
{
  "name": "offline-preview",
  "docker": "/usr/bin/docker",
  "private_config": "/trusted/private/docker-config",
  "image": "sha256:<64 lowercase hexadecimal characters>",
  "entrypoint": "/opencode",
  "args": ["acp"]
}
```

Only an empty private mode-0700 Docker config is accepted; offline provider
network is denied. Select one nonempty workspace-relative range with keyboard,
press F8 to compose an explicit prompt (up to 4096 UTF-8 bytes), Enter to
start negotiation/review only. Review shows exact offline image, argv,
target/session/turn, prompt and escaped context with revision/byte
range/SHA-256. PgDn/Up scroll, all contiguous review pages must have been
visible; resize resets coverage. F9 is the single deliberate confirmation
key, not Enter; fresh current entries are captured again and must match.
While modal active, editor keypresses cannot edit or save; no automatic patch
application. Escape refuses review before sending, or hard-cancels running
worker and waits for verified cleanup. Partial escaped output remains visible.
After terminal outcome Escape returns to the editor; normal dirty-quit
behavior remains. Resize to at least 50 columns and 9 terminal rows for
approval. Closing on an I/O error requests cancellation and waits outside
terminal mode for verified worker cleanup. An unverified owned lease blocks
further turns and must be recovered explicitly. No real provider/model/auth
or remote filesystem access. Synthetic disposable CI only exercises the
actual keyboard flow; this is not a provider-enabled release.

### Independently review a proposed patch (#100)

A cleanly completed offline turn may return one exact JSON object, for example
(the byte coordinates are absolute, not relative to the selection):

```json
{"kind":"axon.patch.v1","path":"fixture.txt","revision":0,"edits":[{"startByte":15,"endByte":18,"replacement":"中"}]}
```

Only this strict envelope is recognized; plain text, Markdown, other fields,
wrong path/revision, out-of-selection ranges, split UTF-8/CRLF boundaries,
overlap and excessive sizes remain untrusted text. No generated commands
are interpreted. After verified cleanup, F10 stages a proposal against the
current document and original approved context. Review the escaped exact
hunks, selected before/after and independent patch digest; the same complete
contiguous page and resize gate applies. Only F11 confirms that exact patch
and applies one undoable transaction in RAM. Enter and F9 do not apply a
patch. Esc rejects it; Ctrl+Z undoes a committed change in the editor.
Read-only and stale documents are refused. Saving remains a separate normal
editor action. The offline fixture exercises both acceptance and refusal;
there is no provider credential or real model execution.

### Opt-in terminal recovery (#104)

Recovery is disabled by default. In the Linux single-document preview,
the status bar leads with recovery pending/writing/verified revision or an
explicit failure. A recovered record is reviewed before terminal mode,
including source, size, SHA-256 and the original/current disk identity.
Enter cancels; typing RESTORE independently opens unsaved text. Ctrl+S is
still a normal conflict-checked save. The existing dirty-quit prompt remains
the only discard action. File switching is explicitly disabled in this
preview. A checkpoint is not a save; edits after the last verified revision
can be lost in a crash. An externally deleted or renamed source is not silently opened at another
path; use the separately reviewed recovery-copy workflow. F5 then F4 keeps
a verified dirty checkpoint and quits without saving or clearing; Esc cancels. See [journal documentation](recovery-journal.md).

### Workspace entry and new document (#108)

Opening a directory immediately opens its bounded file picker. Escape
returns to a clean read-only placeholder, not an implicit file; the usual
picker shortcut reopens it, and quit does not ask to discard empty state.
Selecting a file respects the original requested read-only mode. An
explicit `--new PATH` opens a dirty empty named buffer; no physical file
exists before Save. The normal dirty-quit prompt handles discard, and a
concurrent file creation is refused rather than overwritten. No fallback
to overwrite if atomic new-file publication is unsupported.

### Regex search and replacement (E03)

Search and Replace start in literal mode for a new editor. F3 switches
between literal and regex in either field; the active mode is always named.
Regex is case-sensitive by default (use `(?i)` for Unicode case folding).
It runs on a bounded background snapshot with at most one outstanding search
or replace worker; edits or new query/mode cancel stale results.

Regex supports Rust regex syntax and capture templates `$0`, `$1`,
`$name`, `${name}`, and `$$`. Unknown/malformed references fail visibly;
unmatched optional groups expand to empty. Zero-width matches and matches
that split an existing CRLF pair are refused rather than invisibly edited.
Regex is capped at 8 MiB input, 4096-byte pattern/template, 1 MiB total result
or replacement bytes, and the existing 500 interactive replace-match cap.
For bigger files use streaming literal search or narrow the input. No silent
partial replacement.

Every regex replace opens a separate count and bounded exact sample preview
(first up to three matches, explicitly clipped if long). Y applies the
frozen plan only if the document, revision, query, mode and replacement
still match; Enter does not approve, Esc/N cancels. The operation remains
one undo group. No disk save is implicit.

### Private session clipboard (E02)

Ctrl+C copies the current nonempty selection, Ctrl+X cuts it and Ctrl+V
pastes the editor-local bytes. The palette lists all three; shortcuts may be
rebound through `AXON_KEY_COPY`, `AXON_KEY_CUT`, `AXON_KEY_PASTE`
(the protected default Ctrl+C is not assigned to other commands). Ctrl+Q
quits, while Ctrl+C in a modal cancels or returns to editing. Empty/ambiguous
multiple selections and selections above 1 MiB are refused; the preceding
clipboard is retained. Read-only files may be copied but never cut/pasted.
Cut and paste are one normal undo group each, with exact UTF-8/CRLF bytes.
Clipboard stays local to the running editor across safe file switches, is
not persisted or logged, and is not the system clipboard. External terminal
bracketed paste remains explicit and does not replace the editor clipboard.

### Bounded large-file terminal mode (E10)

Direct terminal open is capped at 128 MiB on disk, with any smaller explicit
load cap respected. The synchronous file picker refuses files above 8 MiB
and tells the user to open the path directly; it keeps the previous session.
Above 512 KiB the status identifies plain-text large-file mode (syntax
highlighting disabled). Lines exceeding 1 MiB at initial load are refused,
not truncated: viewport snapshots currently materialize full visible lines.
This initial-open bound does not guarantee bounded latency for subsequently
edited long lines. Large-file LSP and regex limits remain independent.
A Linux-only, affected-path release workflow exercises a generated exact
100 MiB UTF-8/CRLF file through the actual terminal, measures first frame,
edit and undo latency and RSS, verifies unchanged source after discard,
and checks terminal restoration and clear errors for input limits.
Measurements are a single synthetic run with uncontrolled filesystem cache;
not a disk-cold percentile or a GPU/rendering benchmark.

### Terminal lifecycle and failure recovery (E09)

The real Crossterm guard rolls back potentially partial mode transitions
(including the transition that reported a write or flush error). A failed
restoration step stays pending for one best-effort retry on Drop, while
other modes are restored without waiting for that step. The Linux PTY
gate uses synthetic failures in an example-only real Crossterm backend
and checks the inverse escape sequences and exact termios state on normal
return, I/O error, panic unwind, partial setup, and restoration retry.
Actual CLI checks missing, invalid, binary and non-root permission-denied
open errors before terminal setup and shrink/expand with
dirty UTF-8/CRLF edits, caret retention, quit cancellation and exact save.
No guarantee is possible after SIGKILL, panic-abort or a permanently
inaccessible terminal; Mac remains untested here.

### Optional modal navigation and truthful shortcuts (E06)

Ordinary editing remains the default. Set `AXON_MODAL_NAV=1` to start
in `[NAV]`: h/j/k/l move, 0/$ move to line boundaries, i enables
`[INSERT]`, Escape returns to navigation. Plain text, Enter/Delete and
terminal bracketed paste do not mutate in NAV (paste refusal explains i); explicitly bound editing
commands remain available, including private clipboard and undo. The
topmost overlay or quit prompt owns input first; Escape closes it before
changing editor mode. Read-only navigation cannot enter insertion.
Each file switch starts NAV again when opted in. The status names the
active mode even after transient messages. The CLI --help and palette
display actual configured bindings, not only defaults. Bare F2–F12 are
reserved for fixed features; modified chords can be configured where the
terminal supports them. No modal option changes the default editor.

### Workspace picker file eligibility (partial E05)

The background picker scans at most 32 MiB of candidate bytes in addition
to the existing visit/depth/count bounds. Files larger than 8 MiB or with
NUL/invalid UTF-8 anywhere in their fully inspected contents are excluded;
the title reports skipped oversized, non-text and unreadable counts and
whether scanning was capped. Cancellation is checked between read chunks.
A capped scan never lists unverified files; open a narrower workspace to
search more. Revalidate each selection on open (type, size, encoding).
Unix native probe/load walks canonical root and relative directory
descriptors without following symlinks and checks final identity/type
before reading; nonblocking open avoids a substituted FIFO hanging the
picker. Windows checks canonical paths before/after and rejects final
reparse points, but is not descriptor-relative or race-proof against a
concurrent parent reparse swap. No claim of atomic cross-process saves.
Full nested .gitignore rules remain separate E05 work (#121).
