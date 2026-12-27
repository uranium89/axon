# Axon desktop 0.2 · native desktop priority

M3 (#16) is the current high-priority product focus. The shared core
workspace model is the first adapter-independent desktop vertical slice;
the GPUI renderer and actual desktop acceptance are separate work.

The workspace owns one Editor, at most sixteen tabs, bounded document
input, and one or two views of each document. A split shares authoritative
text/revision/history, with independent selections, caret and first visible
line. Opening an identical path activates the existing tab. Stale events
from inactive views are refused. Focus, selection and scroll persist
across switches; closing a split leaves the dirty document intact.

New documents are explicitly named and remain unsaved; only explicit Save
uses the existing conflict/no-clobber FileSystem policy. Read-only views
allow navigation, not mutation. Closing a dirty tab returns a specific
document/revision confirmation; a later edit invalidates it. A clean or
explicitly discarded tab releases its views, document and history. Visible
snapshots bound the number of lines and copied text bytes; oversized rows
are refused rather than silently truncated before shaping. Exact lexical
path aliases are not merged; save conflict checks still apply.

TasteKit rules applied: keyboard-first focus and stale-event fencing,
preserved tab and split context, explicit dirty confirmation, no silent
overwrites, bounded rendering/error states. Tests exercise Unicode/CRLF,
shared undo, independent split scroll, dirty close and failed save,
read-only input and oversized viewport. No actual window, GPU, HiDPI,
IME, accessibility or graphical keyboard events are claimed by these
model tests. The next native adapter maps GPUI input/render events onto
these same commands and snapshots.
