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
const edit = JSON.parse(command(6,9,12,"中"));
if (edit.body.edit.text !== "中" || edit.body.edit.start !== 9 || edit.body.edit.end !== 12) throw Error("Wrong edit");
command(2,0,0,reply(3,{ack:{revision:"1"}}));
if (w.axon_remote_revision() !== 1n || command(4) !== "fixture\r\n中🦀") throw Error("ACK failed");
console.log("WASM Replica bridge passed");
