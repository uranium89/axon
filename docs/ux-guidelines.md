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
