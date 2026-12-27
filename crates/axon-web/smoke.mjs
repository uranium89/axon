const path = "target/wasm32-unknown-unknown/release/axon_web.wasm";
const bytes = typeof window === "undefined"
  ? await (await import("node:fs/promises")).readFile(path)
  : await (await fetch(path)).arrayBuffer();
const { instance } = await WebAssembly.instantiate(bytes);
if (instance.exports.axon_edit_smoke() !== 1) throw Error("Edit failed");
console.log("WASM edit passed");

// Exercise the real exported WASM memory bridge in both Node and browser.
// This is a deterministic protocol fixture, not the network E2E.
const w = instance.exports;
const enc = new TextEncoder(), dec = new TextDecoder("utf-8", {fatal:true});
function command(op, a=0, b=0, input=null) {
  if (input !== null) {
    const bytes = enc.encode(input);
    const ptr = w.axon_remote_input(bytes.length);
    if (!ptr) throw Error("Bridge input refused");
    new Uint8Array(w.memory.buffer, ptr, bytes.length).set(bytes);
  }
  if (w.axon_remote_call(op,a,b) !== 1) throw Error("Bridge operation failed");
  return dec.decode(new Uint8Array(w.memory.buffer,w.axon_remote_output(),w.axon_remote_output_len()));
}
const reply = (id,body) => JSON.stringify({v:1,session:"11",doc:"7",id:String(id),body});
if (w.axon_remote_init(11n,3n,7n) !== 1) throw Error("Bridge init failed");
if (JSON.parse(command(1,4096,64)).body.hello.maxPage !== 64) throw Error("Hello failed");
command(2,0,0,reply(1,{welcome:{features:1,maxFrame:4096,maxPage:64,revision:"0",lastEditId:"0"}}));
const text = "fixture\r\n界🦀";
const digest = [...new Uint8Array(await crypto.subtle.digest("SHA-256",enc.encode(text)))].map(b=>b.toString(16).padStart(2,"0")).join("");
command(3);
command(2,0,0,reply(2,{page:{revision:"0",hash:digest,offset:0,total:enc.encode(text).length,text}}));
if (w.axon_remote_state() !== 3 || command(4) !== text) throw Error("Verified snapshot failed");
if (command(11,8,9) !== "9:12" || command(11,9,11) !== "12:16" ||
    w.axon_remote_call(11,9,10) !== 0 || w.axon_remote_output_len() !== 0 ||
    w.axon_remote_dirty() || command(4) !== text) throw Error("Normalized selection mapping or scalar rejection failed");
const edit = JSON.parse(command(6,9,12,"中"));
if (edit.body.edit.text !== "中" || edit.body.edit.start !== 9 || edit.body.edit.end !== 12) throw Error("Wrong edit");
if (w.axon_remote_call(11,8,9) !== 0 || w.axon_remote_output_len() !== 0 || !w.axon_remote_dirty())
  throw Error("Selection accepted during unresolved edit");
command(2,0,0,reply(3,{ack:{revision:"1"}}));
if (w.axon_remote_revision() !== 1n || command(4) !== "fixture\r\n中🦀") throw Error("ACK failed");
console.log("WASM Replica bridge passed");

// Actual WASM bridge reconnect with deterministic fixture replies: the retained
// frame is byte-for-byte identical and must not be regenerated or auto-sent.
async function reconcile(revision,lastEditId,text) {
  command(7);
  const hello = JSON.parse(command(1,4096,64));
  command(2,0,0,reply(hello.id,{welcome:{features:1,maxFrame:4096,maxPage:64,revision,lastEditId}}));
  const page = JSON.parse(command(3));
  const hash = [...new Uint8Array(await crypto.subtle.digest("SHA-256",enc.encode(text)))].map(b=>b.toString(16).padStart(2,"0")).join("");
  command(2,0,0,reply(page.id,{page:{revision,hash,offset:0,total:enc.encode(text).length,text}}));
}
const retained = command(6,9,12,"界");
const retainedId = JSON.parse(retained).id;
await reconcile("2",retainedId,"fixture\r\n界🦀");
if (w.axon_remote_state() !== 5 || !w.axon_remote_dirty() || command(8) !== retained) throw Error("Exact retry unavailable");
command(2,0,0,reply(retainedId,{ack:{revision:"2"}}));
if (w.axon_remote_revision() !== 2n || w.axon_remote_dirty()) throw Error("Retry ACK mismatch");
const conflictEdit = JSON.parse(command(6,9,12,"草"));
await reconcile("3",String(BigInt(conflictEdit.id)+1n),"fixture\r\n外🦀");
if (w.axon_remote_state() !== 6 || command(5) !== "fixture\r\n草🦀" || w.axon_remote_call(8,0,0) !== 0)
  throw Error("Conflict did not preserve draft");
command(9,0);
if (w.axon_remote_state() !== 3 || !w.axon_remote_dirty() || command(5) !== "fixture\r\n草🦀")
  throw Error("Keep draft failed");
command(10);
if (w.axon_remote_dirty() || command(5) !== "fixture\r\n外🦀") throw Error("Explicit local discard failed");
const conflictAgain = JSON.parse(command(6,9,12,"海"));
await reconcile("4",String(BigInt(conflictAgain.id)+1n),"fixture\r\n山🦀");
if (w.axon_remote_state() !== 6 || command(5) !== "fixture\r\n海🦀") throw Error("Second conflict failed");
command(9,1);
if (w.axon_remote_dirty() || command(5) !== "fixture\r\n山🦀") throw Error("Use confirmed failed");
console.log("WASM Replica exact retry and conflict choices passed");


// Edit the normalized local textarea without sending; use exact raw
// revision-bound review and explicit send. Later local typing survives ACK.
const baseline = command(4);
command(12,0,0,"fixture\n山🦀 local");
if (command(4)!==baseline || command(5)!=="fixture\r\n山🦀 local" || !w.axon_remote_dirty()) throw Error("Local draft mutated confirmed");
const firstReview=command(13);
if (firstReview!=="16:16:0:6\n local") throw Error("Wrong raw review");
command(15);
if (w.axon_remote_call(14,0,0)!==0 || command(5)!=="fixture\r\n山🦀 local") throw Error("Cancelled review leaked");
command(13);
command(12,0,0,"fixture\n山🦀 local more");
if (w.axon_remote_call(14,0,0)!==0) throw Error("Stale review sent");
if (command(13)!=="16:16:0:11\n local more") throw Error("Incorrect re-review");
const reviewed=JSON.parse(command(14));
if (reviewed.body.edit.baseRev!=="4" || reviewed.body.edit.start!==16 || reviewed.body.edit.end!==16 ||
    reviewed.body.edit.text!==" local more") throw Error("Incorrect reviewed edit");
command(12,0,0,"fixture\n山🦀 local more later");
command(2,0,0,reply(reviewed.id,{ack:{revision:"5"}}));
if (command(4)!=="fixture\r\n山🦀 local more" || command(5)!=="fixture\r\n山🦀 local more later" ||
    !w.axon_remote_dirty()) throw Error("ACK overwrote later local input");
command(13);
const remaining=JSON.parse(command(14));
command(2,0,0,reply(remaining.id,{ack:{revision:"6"}}));
if (command(4)!=="fixture\r\n山🦀 local more later" || w.axon_remote_dirty()) throw Error("Second reviewed edit mismatch");
console.log("WASM local draft, exact review, cancelled/stale refusal and later typing passed");
