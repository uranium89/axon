const path = "target/wasm32-unknown-unknown/release/axon_web.wasm";
const bytes = typeof window === "undefined"
  ? await (await import("node:fs/promises")).readFile(path)
  : await (await fetch(path)).arrayBuffer();
const { instance } = await WebAssembly.instantiate(bytes);
if (instance.exports.axon_edit_smoke() !== 1) throw Error("Edit failed");
console.log("WASM edit passed");
