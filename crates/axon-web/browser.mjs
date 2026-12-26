// Run from the workspace root after building axon-web for wasm32.
import { spawn } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { once } from "node:events";

const chrome = process.env.CHROME_BIN || "google-chrome";
const wasm = "target/wasm32-unknown-unknown/release/axon_web.wasm";
const routes = new Map([
  ["/", ["text/html", `<!doctype html><meta charset="utf-8">
    <title>Axon WASM smoke test</title>
    <output id="result">Waiting</output>
    <script type="module">
      const result = await import("./smoke.mjs").then(() => "passed", () => "failed");
      document.querySelector("#result").textContent = result;
      await fetch("/" + result, { method: "POST" });
    </script>`]],
  ["/smoke.mjs", ["text/javascript", await readFile(new URL("./smoke.mjs", import.meta.url))]],
  ["/" + wasm, ["application/wasm", await readFile(wasm)]],
]);

const server = createServer((req, res) => {
  if (req.method === "POST" && ["/passed", "/failed"].includes(req.url)) {
    res.writeHead(204).end();
    server.emit("result", req.url);
    return;
  }
  const route = routes.get(req.url);
  if (!route) return res.writeHead(404).end();
  res.writeHead(200, { "Content-Type": route[0] }).end(route[1]);
});

const profile = await mkdtemp(join(tmpdir(), "axon-smoke-"));
let browser;
try {
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  const result = once(server, "result", { signal: AbortSignal.timeout(30000) });
  browser = spawn(chrome, [
    "--headless", "--disable-background-networking", "--no-first-run",
    "--user-data-dir=" + profile, `http://127.0.0.1:${server.address().port}/`,
  ], { stdio: "inherit" });
  const [status] = await Promise.race([result, once(browser, "exit")]);
  if (status !== "/passed") throw Error(`Browser edit failed (${status})`);
  console.log("Browser WASM edit passed");
} finally {
  if (browser?.kill()) await once(browser, "close");
  server.close();
  server.closeAllConnections();
  await rm(profile, { recursive: true, force: true, maxRetries: 3 });
}
