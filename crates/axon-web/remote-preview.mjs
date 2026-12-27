// Original DOM fallback preview. Replica is authoritative for local confirmed
// and draft state. Trusted local host hands off each one-use ticket; no URL,
// cookie, persistent storage, HTTP header, logging, automatic retry or reset.
const $ = id => document.getElementById(id);
const status = message => { $("status").textContent = message; };
const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", {fatal:true, ignoreBOM:true});
const maxFrame = 1 << 20, maxDoc = 20 * maxFrame, selectionLimit = 128 * 1024;
let ownerMode = false;
let wasm, socket = null, started = false, binding = null, offered = "";
let selectionRaw = null, selectionRevision = null;
let draftRaw = null, draftInputValid = true, composing = false;
let reviewOpen = false, reviewRevision = null, reviewedDraft = null;
function put(bytes) {
  if (bytes.byteLength > maxFrame) throw Error("Input exceeds frame bound");
  const ptr = wasm.axon_remote_input(bytes.byteLength);
  if (!ptr) throw Error("Input refused");
  new Uint8Array(wasm.memory.buffer, ptr, bytes.byteLength).set(bytes);
}
function call(op, a=0, b=0, bytes=null) {
  if (bytes !== null) put(bytes);
  if (!wasm.axon_remote_call(op,a,b)) throw Error("Replica refused operation");
  const len = wasm.axon_remote_output_len();
  if (len > maxDoc) throw Error("Output exceeds bound");
  return new Uint8Array(wasm.memory.buffer, wasm.axon_remote_output(), len).slice();
}
function updateActions() {
  const state = wasm?.axon_remote_state() ?? 0, dirty = !!wasm?.axon_remote_dirty();
  const open = socket?.readyState === WebSocket.OPEN;
  $("disconnect").disabled = socket === null;
  $("apply").disabled = state !== 3 || dirty || !open || !draftInputValid || composing;
  $("confirmed-selection").disabled = selectionRaw === null || $("apply").disabled;
  $("use-selection").disabled = $("confirmed-selection").disabled;
  $("draft-editor").disabled = draftRaw === null;
  $("reset-unsynced").hidden = draftInputValid;
  const canReview = draftRaw !== null && draftInputValid && !composing && state === 3 && dirty && open;
  $("review-draft").disabled = !canReview || reviewOpen;
  $("send-draft-review").disabled = !canReview || !reviewOpen;
  if (reviewOpen && (!canReview || reviewRevision !== wasm.axon_remote_revision() || reviewedDraft !== draftRaw)) {
    cancelDraftReview();
    $("review-draft").disabled = !canReview;
  }
  $("retry").disabled = state !== 5 || !open;
  $("keep").disabled = state !== 6 || !open;
  $("use-confirmed").disabled = !(open && (state === 6 || (state === 3 && dirty)));
  $("reconnect").disabled = !offered || socket !== null || state !== 0;
  if ($("use-confirmed").disabled) $("discard-review").hidden = true;
  return {state,dirty};
}
const normalizeTextarea = text => text.replace(/\r\n?/g, "\n");
function refreshSelection(raw, byteLength) {
  const box = $("confirmed-selection");
  if (raw === null || byteLength > selectionLimit) {
    selectionRaw = null; selectionRevision = null;
    if (box.value !== "") box.value = "";
    $("selection-help").textContent = raw === null ? "No verified baseline yet."
      : "Selection limited to 128 KiB; use the explicit byte-range form below.";
    return;
  }
  const revision = wasm.axon_remote_revision();
  if (selectionRaw !== raw || selectionRevision !== revision) {
    selectionRaw = raw; selectionRevision = revision;
    box.value = normalizeTextarea(raw);
    box.setSelectionRange(0,0);
  }
  $("selection-help").textContent = "Select with keyboard or pointer, then use the range. No edit is sent.";
}
function hideDraftReview() {
  reviewOpen = false; reviewRevision = null; reviewedDraft = null;
  $("draft-review").hidden = true;
  $("send-draft-review").disabled = true;
  $("review-removed").textContent = ""; $("review-inserted").textContent = "";
}
function cancelDraftReview() {
  if (wasm) { try { call(15); } catch { /* no frame sent */ } }
  hideDraftReview();
}
function refreshDraft(raw, byteLength, confirmedAvailable) {
  const box = $("draft-editor");
  draftRaw = confirmedAvailable && byteLength <= selectionLimit ? raw : null;
  if (!draftInputValid) {
    $("draft-help").textContent = "Unsynced text retained locally · adjust it or explicitly reset to last valid draft.";
    return;
  }
  if (draftRaw === null) {
    if (box.value !== "") box.value = "";
    $("draft-help").textContent = confirmedAvailable ? "Draft editor limited to 128 KiB." : "No verified baseline yet.";
    return;
  }
  const next = normalizeTextarea(raw);
  if (box.value !== next) {
    if (composing) {
      draftInputValid = false;
      $("draft-help").textContent = "Composition retained locally · finish or reset before sending.";
      return;
    }
    box.value = next;
  }
  $("draft-help").textContent = "Local typing only. Review raw removed/inserted text before explicit send.";
}
function view() {
  let confirmedAvailable = false;
  try {
    const bytes = call(4), raw = decoder.decode(bytes);
    $("confirmed").textContent = raw;
    refreshSelection(raw, bytes.byteLength);
    confirmedAvailable = true;
  } catch { refreshSelection(null,0); /* No verified baseline yet. */ }
  const draftBytes = call(5), rawDraft = decoder.decode(draftBytes);
  $("draft").textContent = rawDraft;
  refreshDraft(rawDraft, draftBytes.byteLength, confirmedAvailable);
  const {state,dirty} = updateActions();
  if (state === 3 && !dirty) status("Memory confirmed · revision " + wasm.axon_remote_revision());
  else if (state === 4) status("Awaiting acknowledgment · local draft retained");
  else if (state === 2) status("Verifying snapshot");
  else if (state === 5) status("Retry available · retained edit · nothing sent automatically");
  else if (state === 6) status("Conflict · compare confirmed and local draft");
  else if (dirty) status("Not confirmed · local draft retained");
  if (!draftInputValid) status("Unsynced local text retained · adjust or reset before sending");
  else if (composing) status("Composing locally · review disabled");
}
function transmit(bytes, current=socket) {
  if (bytes.byteLength > maxFrame || socket !== current || current?.readyState !== WebSocket.OPEN ||
      current.bufferedAmount !== 0) throw Error("Connection unavailable");
  current.send(bytes);
}
function disconnected(current, message) {
  // Queued callbacks from a superseded connection must not touch the replica.
  if (current !== socket) return;
  socket = null;
  offered = "";
  hideDraftReview();
  $("discard-review").hidden = true;
  if (wasm) { try { call(7); view(); } catch { /* No initialized replica. */ } }
  updateActions();
  status(message);
  current?.close();
}
function open(ticket) {
  if (!wasm || socket !== null || !/^[0-9a-f]{64}$/.test(ticket)) throw Error("Fresh ticket required");
  offered = "";
  const current = new WebSocket("ws://" + location.host + "/fixture", "axon.v1");
  socket = current;
  current.binaryType = "arraybuffer";
  updateActions();
  status("Connecting with fresh local ticket");
  current.onopen = () => {
    if (current !== socket) { ticket = ""; return; }
    try {
      current.send(ticket); ticket = "";
      // Hello is ordered after the ticket; the Replica is never reinitialized.
      current.send(ownerMode ? call(1,maxFrame,65536) : call(1,4096,4));
      status("Verifying authorization and snapshot");
    } catch { ticket = ""; disconnected(current, "Disconnected or refused · local draft retained"); }
  };
  current.onmessage = ({data}) => {
    if (current !== socket) return;
    try {
      if (!(data instanceof ArrayBuffer) || data.byteLength > maxFrame) throw Error("Frame refused");
      call(2,0,0,new Uint8Array(data));
      if (wasm.axon_remote_state() === 2) transmit(call(3),current);
      view();
    } catch { disconnected(current, "Disconnected or refused · local draft retained"); }
  };
  current.onerror = () => { ticket = ""; disconnected(current, "Disconnected or refused · local draft retained"); };
  current.onclose = () => { ticket = ""; disconnected(current, "Disconnected · local draft retained"); };
}
function canonicalBinding(value) {
  return [value.session,value.client,value.doc].map(x => BigInt(x).toString()).join(":");
}
window.axonConnect = async (ticket, identity) => {
  if (started || !/^[0-9a-f]{64}$/.test(ticket)) throw Error("Explicit one-use ticket required");
  started = true;
  try {
    const response = await fetch("/remote.wasm", {cache:"no-store"});
    if (!response.ok) throw Error("WASM unavailable");
    wasm = (await WebAssembly.instantiate(await response.arrayBuffer())).instance.exports;
    binding = canonicalBinding(identity);
    if (!wasm.axon_remote_init(BigInt(identity.session),BigInt(identity.client),BigInt(identity.doc)))
      throw Error("Binding refused");
    open(ticket); ticket = "";
  } catch { ticket = ""; disconnected(socket, "Disconnected or refused · local draft retained"); }
};
// Trusted host offers a fresh, scoped ticket after a real disconnect. It does
// not start a connection until the user activates the visible reconnect action.
window.axonOfferReconnect = (ticket, identity) => {
  let candidate;
  try { candidate = canonicalBinding(identity); } catch { return false; }
  if (!wasm || socket !== null || wasm.axon_remote_state() !== 0 ||
      candidate !== binding || !/^[0-9a-f]{64}$/.test(ticket)) return false;
  offered = ticket;
  updateActions();
  status("Fresh ticket available · reconnect explicitly");
  $("reconnect").focus();
  return true;
};
window.axonClose = () => socket?.close();
$("disconnect").addEventListener("click", () => socket?.close());
$("reconnect").addEventListener("click", () => {
  if ($("reconnect").disabled) return;
  const ticket = offered; offered = "";
  try { open(ticket); }
  catch { disconnected(socket,"Disconnected or refused · local draft retained"); }
});
$("retry").addEventListener("click", () => {
  if ($("retry").disabled) return;
  try {
    const bytes = call(8);
    view();
    transmit(bytes);
  } catch { disconnected(socket,"Retry unconfirmed · local draft retained"); }
});
$("keep").addEventListener("click", () => {
  if ($("keep").disabled) return;
  call(9,0);
  view();
  status("Local draft kept · no edit sent; review or deliberately discard");
  $("use-confirmed").focus();
});
$("use-confirmed").addEventListener("click", () => {
  if ($("use-confirmed").disabled) return;
  $("discard-review").hidden = false;
  // Default focus is Cancel to prevent held/repeated Enter from discarding.
  $("cancel-discard").focus();
});
$("cancel-discard").addEventListener("click", () => {
  $("discard-review").hidden = true;
  $("use-confirmed").focus();
});
$("confirm-discard").addEventListener("click", () => {
  if ($("discard-review").hidden || $("use-confirmed").disabled) return;
  const state = wasm.axon_remote_state();
  if (state === 6) call(9,1);
  else if (state === 3 && wasm.axon_remote_dirty()) call(10);
  else return;
  draftInputValid = true; composing = false; hideDraftReview();
  $("discard-review").hidden = true;
  view(); $("start").focus();
});
$("use-selection").addEventListener("click", () => {
  if ($("use-selection").disabled || selectionRaw === null) return;
  const box = $("confirmed-selection");
  try {
    if (wasm.axon_remote_revision() !== selectionRevision || box.value !== normalizeTextarea(selectionRaw))
      throw Error("Stale selection");
    const range = decoder.decode(call(11, box.selectionStart, box.selectionEnd));
    const match = /^(0|[1-9][0-9]*):(0|[1-9][0-9]*)$/.exec(range);
    if (!match) throw Error("Invalid range");
    $("start").value = match[1];
    $("end").value = match[2];
    status("Selected UTF-8 bytes " + range + " · review replacement · nothing sent");
    $("replacement").focus();
  } catch { status("Selection stale or not on a scalar boundary · nothing sent"); }
});
function syncLocalDraft() {
  if (draftRaw === null || !wasm) return;
  cancelDraftReview();
  const text = $("draft-editor").value;
  try {
    if (text.length > selectionLimit) throw Error("Draft too large");
    for (const ch of text) {
      const code = ch.charCodeAt(0);
      if (ch.length === 1 && code >= 0xd800 && code <= 0xdfff) throw Error("Malformed Unicode");
    }
    const bytes = encoder.encode(text);
    if (bytes.length > selectionLimit) throw Error("Draft too large");
    call(12,0,0,bytes);
    draftInputValid = true;
    view();
    if (composing) status("Composing locally · review disabled");
    else status("Local draft retained · nothing sent");
  } catch {
    draftInputValid = false;
    // Never replace unsynchronized user typing with the last valid draft.
    updateActions();
    $("draft-help").textContent = "Text cannot be mapped exactly within bounds. Adjust or explicitly reset unsynced text; byte-range edits remain available after reset.";
    status("Unsynced local text retained · nothing sent");
  }
}
$("draft-editor").addEventListener("compositionstart", () => { composing = true; cancelDraftReview(); updateActions(); });
$("draft-editor").addEventListener("input", event => { if (event.isComposing) composing = true; syncLocalDraft(); });
$("draft-editor").addEventListener("compositionend", () => { composing = false; syncLocalDraft(); });
$("reset-unsynced").addEventListener("click", () => {
  if (draftInputValid) return;
  draftInputValid = true; composing = false;
  cancelDraftReview(); view();
  status("Unsynced text reset to last valid local draft · nothing sent");
  $("draft-editor").focus();
});
// Start with JSON escaping (including literal backslashes and C0 controls).
// Make all Unicode default-ignorable, control/format and non-ASCII whitespace
// scalars explicit too: the review must not hide direction changes or content.
// Encode astral scalars as a JSON-compatible pair of UTF-16 escapes, so
// JSON.parse(display) always recovers the exact raw text. ASCII space and
// visible normal Unicode remain readable; nothing changes the WASM bytes.
const escapedReview = text => JSON.stringify(text).replace(/[\p{Default_Ignorable_Code_Point}\p{Cc}\p{Cf}\p{White_Space}]/gu,
  ch=>ch === " " ? ch : ch.split("").map(unit=>"\\u"+unit.charCodeAt(0).toString(16).padStart(4,"0")).join(""));
$("review-draft").addEventListener("click", () => {
  if ($("review-draft").disabled) return;
  try {
    const bytes = call(13);
    const line = bytes.indexOf(10);
    if (line < 0 || line > 100) throw Error("Invalid review header");
    const header = decoder.decode(bytes.slice(0,line));
    const match = /^(0|[1-9][0-9]*):(0|[1-9][0-9]*):(0|[1-9][0-9]*):(0|[1-9][0-9]*)$/.exec(header);
    if (!match) throw Error("Invalid review range");
    const [start,end,removed,inserted] = match.slice(1).map(Number);
    if (![start,end,removed,inserted].every(Number.isSafeInteger) || start>end || removed!==end-start ||
        removed>selectionLimit || inserted>selectionLimit || bytes.length!==line+1+removed+inserted) throw Error("Invalid review size");
    $("review-range").textContent = "Confirmed revision "+wasm.axon_remote_revision()+" · bytes "+start+".."+end+" · nothing sent";
    $("review-removed").textContent = escapedReview(decoder.decode(bytes.slice(line+1,line+1+removed)));
    $("review-inserted").textContent = escapedReview(decoder.decode(bytes.slice(line+1+removed)));
    reviewRevision=wasm.axon_remote_revision(); reviewedDraft=draftRaw; reviewOpen=true;
    $("draft-review").hidden=false;
    updateActions();
    $("cancel-draft-review").focus();
  } catch {
    cancelDraftReview(); updateActions();
    status("Draft review unavailable · local draft retained");
  }
});
$("cancel-draft-review").addEventListener("click", () => {
  cancelDraftReview(); updateActions();
  status("Review cancelled · local draft retained · nothing sent");
  $("review-draft").focus();
});
$("send-draft-review").addEventListener("click", () => {
  if ($("send-draft-review").disabled) return;
  hideDraftReview(); // consume Rust review only through explicit opcode14
  try {
    const frame=call(14);
    view(); transmit(frame);
  } catch {
    if (wasm.axon_remote_state() === 4) disconnected(socket,"Edit unconfirmed · local draft retained");
    else { view(); status("Reviewed edit stale or too large · local draft retained"); }
  }
});
$("edit").addEventListener("submit", event => {
  event.preventDefault();
  if ($("apply").disabled) return;
  const valid = s => /^(0|[1-9][0-9]*)$/.test(s) && Number(s) <= maxDoc;
  if (!valid($("start").value) || !valid($("end").value)) {
    status("Invalid byte range · nothing sent"); return;
  }
  try {
    const rawStart = $("start").value, rawEnd = $("end").value;
    if (![rawStart,rawEnd].every(x => /^(0|[1-9][0-9]*)$/.test(x))) throw Error("Invalid byte range");
    const start = Number(rawStart), end = Number(rawEnd);
    const replacementText = $("replacement").value;
    if (replacementText.length > maxFrame) {
      status("Replacement exceeds frame limit · nothing sent"); return;
    }
    // TextEncoder would silently substitute U+FFFD for an unpaired UTF-16
    // surrogate. Reject malformed input instead of sending different bytes.
    for (const ch of replacementText) {
      const code = ch.charCodeAt(0);
      if (ch.length === 1 && code >= 0xd800 && code <= 0xdfff) {
        status("Invalid Unicode replacement · nothing sent"); return;
      }
    }
    const replacement = encoder.encode(replacementText);
    if (replacement.byteLength > maxFrame) {
      status("Replacement exceeds frame limit · nothing sent"); return;
    }
    const confirmedSize = call(4).byteLength;
    if (!Number.isSafeInteger(start) || !Number.isSafeInteger(end) || start > end || end > confirmedSize)
      throw Error("Invalid byte range");
    if (ownerMode && confirmedSize - (end-start) + replacement.byteLength > 128 * 1024) {
      status("Preview limit 128 KiB · nothing sent"); return;
    }
    const frame = call(6, start, end, replacement);
    view(); transmit(frame);
  } catch {
    if (wasm.axon_remote_state() === 4) {
      disconnected(socket,"Edit unconfirmed · local draft retained");
    } else {
      view();
      status(wasm.axon_remote_dirty() ? "Edit unconfirmed · local draft retained" : "Invalid range · nothing sent");
    }
  }
});

// Owner-launched synthetic preview uses the server-chosen page binding.
// No token is submitted to HTTP, stored, or copied to a URL.
$("authorization").addEventListener("submit", async event => {
  event.preventDefault();
  const ticket = $("ticket").value;
  $("ticket").value = "";
  const owner = {session:document.querySelector("main").dataset.session,client:"3",doc:"7"};
  if (!/^[0-9a-f]{64}$/.test(ticket)) { status("Enter a fresh local ticket"); return; }
  ownerMode = true;
  if (!started) await window.axonConnect(ticket, owner);
  else if (!window.axonOfferReconnect(ticket, owner)) status("Fresh ticket refused · disconnect first");
});
