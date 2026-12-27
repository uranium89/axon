// Original DOM fallback preview; the authoritative replica lives in WASM.
// No actual credential delivery endpoint. Trusted local host supplies ticket
// out of band once. No URL, cookie, storage, headers, logging or auto reconnect.
const $ = id => document.getElementById(id);
const status = message => { $("status").textContent = message; };
const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });
const maxFrame = 1 << 20;
const maxDoc = 20 * maxFrame;
let wasm, socket, started = false;
function put(bytes) {
  if (bytes.byteLength > maxFrame) throw Error("Input exceeds frame bound");
  const ptr = wasm.axon_remote_input(bytes.byteLength);
  if (!ptr) throw Error("Input refused");
  new Uint8Array(wasm.memory.buffer, ptr, bytes.byteLength).set(bytes);
}
function call(op, a = 0, b = 0, bytes = null) {
  if (bytes !== null) put(bytes);
  if (!wasm.axon_remote_call(op, a, b)) throw Error("Replica refused operation");
  const len = wasm.axon_remote_output_len();
  if (len > maxDoc) throw Error("Output exceeds bound");
  return new Uint8Array(wasm.memory.buffer, wasm.axon_remote_output(), len).slice();
}
function view() {
  try { $("confirmed").textContent = decoder.decode(call(4)); } catch { /* No verified baseline yet. */ }
  $("draft").textContent = decoder.decode(call(5));
  const state = wasm.axon_remote_state();
  const dirty = !!wasm.axon_remote_dirty();
  $("apply").disabled = state !== 3 || dirty || socket?.readyState !== WebSocket.OPEN;
  if (state === 3 && !dirty) status("Memory confirmed · revision " + wasm.axon_remote_revision());
  else if (state === 4) status("Awaiting acknowledgment · local draft retained");
  else if (state === 2) status("Verifying snapshot");
  else if (state === 5 || dirty) status("Not confirmed · local draft retained");
}
function transmit(bytes) {
  if (bytes.byteLength > maxFrame || socket?.readyState !== WebSocket.OPEN ||
      socket.bufferedAmount !== 0) throw Error("Connection unavailable");
  socket.send(bytes);
}
function fail() {
  if (wasm) { try { call(7); view(); } catch { /* No initialized replica. */ } }
  status("Disconnected or refused · local draft retained");
  $("apply").disabled = true;
  socket?.close();
}
window.axonConnect = async (ticket, binding) => {
  if (started || !/^[0-9a-f]{64}$/.test(ticket)) throw Error("Explicit one-use ticket required");
  started = true;
  try {
    const response = await fetch("/remote.wasm", { cache: "no-store" });
    if (!response.ok) throw Error("WASM unavailable");
    wasm = (await WebAssembly.instantiate(await response.arrayBuffer())).instance.exports;
    if (!wasm.axon_remote_init(BigInt(binding.session), BigInt(binding.client), BigInt(binding.doc)))
      throw Error("Binding refused");
    socket = new WebSocket("ws://" + location.host + "/fixture", "axon.v1");
    socket.binaryType = "arraybuffer";
    socket.onopen = () => {
      try {
        socket.send(ticket); ticket = "";
        // One ordered hello may follow the ticket on the same connection.
        socket.send(call(1, 4096, 4));
        status("Verifying authorization and snapshot");
      } catch { ticket = ""; fail(); }
    };
    socket.onmessage = ({data}) => {
      try {
        if (!(data instanceof ArrayBuffer) || data.byteLength > maxFrame) throw Error("Frame refused");
        call(2, 0, 0, new Uint8Array(data));
        if (wasm.axon_remote_state() === 2) transmit(call(3));
        view();
      } catch { fail(); }
    };
    socket.onerror = () => { ticket = ""; fail(); };
    socket.onclose = () => { ticket = ""; call(7); view(); status("Disconnected · local draft retained"); };
  } catch { ticket = ""; fail(); }
};
window.axonClose = () => socket?.close();
$("edit").addEventListener("submit", event => {
  event.preventDefault();
  if ($("apply").disabled) return;
  const valid = s => /^(0|[1-9][0-9]*)$/.test(s) && Number(s) <= maxDoc;
  if (!valid($("start").value) || !valid($("end").value)) {
    status("Invalid byte range · nothing sent"); return;
  }
  try {
    const frame = call(6, Number($("start").value), Number($("end").value),
                       encoder.encode($("replacement").value));
    view();
    transmit(frame);
  } catch {
    view();
    status(wasm.axon_remote_dirty() ? "Edit unconfirmed · local draft retained" : "Invalid range · nothing sent");
  }
});
