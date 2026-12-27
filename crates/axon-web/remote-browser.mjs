// Test-only real Chrome via the private DevTools pipe (no debug TCP port).
// The ephemeral synthetic ticket arrives only on stdin, never argv/URL/log.
import { spawn } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { once } from "node:events";
import { createInterface } from "node:readline";
const origin = process.argv[2];
if (!/^http:\/\/127\.0\.0\.1:[0-9]+$/.test(origin)) throw Error("Loopback required");
const reconnect = process.argv[3] === "reconnect";
const owner = process.argv[3] === "owner";
if (!reconnect && !owner && process.argv[3] !== "normal") throw Error("Unknown fixture case");
const input = createInterface({input:process.stdin, terminal:false, crlfDelay:Infinity});
const lines = input[Symbol.asyncIterator]();
async function readTicket() {
  let timer;
  try {
    const next = await Promise.race([lines.next(), new Promise((_,reject) => {
      timer = setTimeout(() => reject(Error("Trusted ticket deadline")), 10000);
    })]);
    if (next.done || !/^[0-9a-f]{64}$/.test(next.value)) throw Error("Missing trusted ticket");
    return next.value;
  } finally { clearTimeout(timer); }
}
let ticket = await readTicket();
const profile = await mkdtemp(join(tmpdir(), "axon-remote-browser-"));
const browser = spawn(process.env.CHROME_BIN || "google-chrome", [
  "--headless", "--no-first-run", "--disable-background-networking",
  "--remote-debugging-pipe", "--user-data-dir=" + profile, "about:blank"
], { stdio: ["ignore", "ignore", "ignore", "pipe", "pipe"] });
let pending = new Map(), seq = 0, buffer = Buffer.alloc(0), disconnected = false;
function rejectAll() {
  disconnected = true;
  for (const {reject,timer} of pending.values()) { clearTimeout(timer); reject(Error("Browser unavailable")); }
  pending.clear();
}
browser.once("error", rejectAll);
browser.once("exit", rejectAll);
browser.stdio[3].on("error", rejectAll);
browser.stdio[4].on("error", rejectAll);
browser.stdio[4].on("data", chunk => {
  buffer = Buffer.concat([buffer, chunk]);
  if (buffer.length > 2 * (1 << 20)) { rejectAll(); return; }
  for (;;) {
    const end = buffer.indexOf(0);
    if (end < 0) return;
    let response;
    try { response = JSON.parse(buffer.subarray(0, end).toString("utf8")); } catch { rejectAll(); return; }
    buffer = buffer.subarray(end + 1);
    const waiter = pending.get(response.id);
    if (waiter) {
      pending.delete(response.id); clearTimeout(waiter.timer);
      if (response.error) waiter.reject(Error("Browser control failed"));
      else waiter.resolve(response.result);
    }
  }
});
function devtools(method, params = {}, sessionId) {
  if (disconnected) return Promise.reject(Error("Browser unavailable"));
  const id = ++seq;
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => { pending.delete(id); reject(Error("Browser control timeout")); }, 8000);
    pending.set(id, { resolve, reject, timer });
    browser.stdio[3].write(JSON.stringify({id, method, params, ...(sessionId ? {sessionId} : {})}) + "\0");
  });
}
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
let stage = "launch", keyboardDiagnostics;
try {
  const {targetId} = await devtools("Target.createTarget", {url:"about:blank"});
  const {sessionId} = await devtools("Target.attachToTarget", {targetId, flatten:true});
  const evaluate = async expression => {
    const result = await devtools("Runtime.evaluate", {expression, awaitPromise:true, returnByValue:true}, sessionId);
    if (result.exceptionDetails) throw Error("Browser evaluation failed");
    return result.result.value;
  };
  const until = async expression => {
    const deadline = Date.now() + 7000;
    while (Date.now() < deadline) {
      try { if (await evaluate(expression)) return; }
      catch { if (disconnected) throw Error("Browser unavailable"); }
      await sleep(40);
    }
    throw Error("Browser condition timed out");
  };
  stage = "page";
  await devtools("Page.navigate", {url:origin + "/"}, sessionId);
  await until('typeof window.axonConnect === "function"');
  const session = owner ? await evaluate('document.querySelector("main").dataset.session') : "11";
  if (!/^[0-9]+$/.test(session)) throw Error("Missing trusted binding");
  const hello = JSON.stringify({v:1,session,doc:"7",id:"1",body:{hello:{features:1,maxFrame:4096,maxPage:4}}});
  const denied = first => evaluate(`new Promise(resolve => {
    const ws = new WebSocket("ws://" + location.host + "/fixture", "axon.v1");
    let leaked = false;
    const timer = setTimeout(() => { ws.close(); resolve(false); }, 4000);
    ws.onopen = () => { ws.send(${JSON.stringify(first)}); ws.send(${JSON.stringify(hello)}); };
    ws.onmessage = () => { leaked = true; };
    ws.onclose = () => { clearTimeout(timer); resolve(!leaked); };
  })`);
  stage = "unauthenticated";
  if (!await denied("not-a-ticket")) throw Error("Unauthorized browser received data");
  stage = "authenticated snapshot";
  if (owner) {
    await devtools("Page.bringToFront", {}, sessionId);
    if (!await evaluate(`document.getElementById("ticket").value=${JSON.stringify(ticket)}; document.getElementById("authorize").focus(); document.activeElement === document.getElementById("authorize")`)) throw Error("Owner focus");
    await devtools("Input.dispatchKeyEvent", {type:"keyDown",key:"Enter",code:"Enter",text:"\r",unmodifiedText:"\r",windowsVirtualKeyCode:13,nativeVirtualKeyCode:13}, sessionId);
    await devtools("Input.dispatchKeyEvent", {type:"keyUp",key:"Enter",code:"Enter",windowsVirtualKeyCode:13,nativeVirtualKeyCode:13}, sessionId);
    await until('document.getElementById("ticket").value === ""');
  } else await evaluate(`window.axonConnect(${JSON.stringify(ticket)}, {session:"11",client:"3",doc:"7"})`);
  await until('document.getElementById("status").textContent === "Memory confirmed · revision 0"');
  if (!await evaluate('document.getElementById("confirmed").textContent === "fixture\\r\\n界🦀"')) throw Error("Wrong initial bytes");
  stage = "keyboard focus";
  await devtools("Page.bringToFront", {}, sessionId);
  const focused = await evaluate(`document.getElementById("start").value="9";
    document.getElementById("end").value="12";
    document.getElementById("replacement").value="中";
    const button = document.getElementById("apply");
    window.axonTestKeyboard = {keydown:0, click:0, submit:0};
    button.addEventListener("keydown", e => {
      if (e.isTrusted && e.key === "Enter") window.axonTestKeyboard.keydown++;
    });
    button.addEventListener("click", e => {
      if (e.isTrusted) window.axonTestKeyboard.click++;
    });
    document.getElementById("edit").addEventListener("submit", e => {
      if (e.isTrusted) window.axonTestKeyboard.submit++;
    }, true);
    button.focus();
    document.hasFocus() && document.activeElement === button && !button.disabled`);
  keyboardDiagnostics = () => evaluate(`(() => {
    const s = document.getElementById("status").textContent;
    const status = ["Memory confirmed · revision 0", "Memory confirmed · revision 1",
      "Awaiting acknowledgment · local draft retained", "Disconnected or refused · local draft retained",
      "Disconnected · local draft retained", "Edit unconfirmed · local draft retained",
      "Invalid range · nothing sent"].includes(s) ? s : "other";
    return {...window.axonTestKeyboard, status,
      focus:document.activeElement === document.getElementById("apply"),
      disabled:document.getElementById("apply").disabled};
  })()`);
  if (!focused) throw Error("Apply did not receive browser focus");
  stage = "keyboard activation";
  // CDP Enter: supply the actual key text, as a real physical Enter does.
  await devtools("Input.dispatchKeyEvent", {type:"keyDown",key:"Enter",code:"Enter",
    text:"\r",unmodifiedText:"\r",windowsVirtualKeyCode:13,nativeVirtualKeyCode:13}, sessionId);
  await devtools("Input.dispatchKeyEvent", {type:"keyUp",key:"Enter",code:"Enter",
    windowsVirtualKeyCode:13,nativeVirtualKeyCode:13}, sessionId);
  await until("window.axonTestKeyboard.keydown === 1 && window.axonTestKeyboard.submit === 1");
  if (reconnect) {
    stage = "lost acknowledgment";
    await until('document.getElementById("status").textContent.startsWith("Disconnected")');
    if (!await evaluate('document.getElementById("confirmed").textContent === "fixture\\r\\n界🦀" && document.getElementById("draft").textContent === "fixture\\r\\n中🦀" && document.getElementById("apply").disabled && document.getElementById("retry").disabled'))
      throw Error("Pending draft not retained on disconnect");
    console.log("AXON_NEEDS_FRESH_TICKET");
    stage = "fresh ticket handoff";
    let fresh = await readTicket();
    const offered = await evaluate(`window.axonOfferReconnect(${JSON.stringify(fresh)}, {session:"11",client:"3",doc:"7"})`);
    fresh = "";
    if (!offered || !await evaluate('document.getElementById("status").textContent.startsWith("Fresh ticket available") && document.getElementById("confirmed").textContent === "fixture\\r\\n界🦀"'))
      throw Error("Fresh ticket did not require deliberate reconnect");
    async function pressRecovery(id) {
      const focused = await evaluate(`(() => {
        const button = document.getElementById(${JSON.stringify(id)});
        window.axonRecoveryKeys = {keydown:0, click:0};
        button.addEventListener("keydown", e => {
          if (e.isTrusted && e.key === "Enter") window.axonRecoveryKeys.keydown++;
        }, {once:true});
        button.addEventListener("click", e => {
          if (e.isTrusted) window.axonRecoveryKeys.click++;
        }, {once:true});
        button.focus();
        return document.hasFocus() && document.activeElement === button && !button.disabled;
      })()`);
      if (!focused) throw Error("Recovery action unavailable");
      await devtools("Input.dispatchKeyEvent", {type:"keyDown",key:"Enter",code:"Enter",
        text:"\r",unmodifiedText:"\r",windowsVirtualKeyCode:13,nativeVirtualKeyCode:13}, sessionId);
      await devtools("Input.dispatchKeyEvent", {type:"keyUp",key:"Enter",code:"Enter",
        windowsVirtualKeyCode:13,nativeVirtualKeyCode:13}, sessionId);
      await until("window.axonRecoveryKeys.keydown === 1 && window.axonRecoveryKeys.click === 1");
    }
    stage = "deliberate reconnect";
    await pressRecovery("reconnect");
    await until('document.getElementById("status").textContent.startsWith("Retry available")');
    if (!await evaluate('document.getElementById("confirmed").textContent === "fixture\\r\\n中🦀" && document.getElementById("draft").textContent === "fixture\\r\\n中🦀" && !document.getElementById("retry").disabled && document.getElementById("apply").disabled'))
      throw Error("Snapshot and retained request not reconciled");
    // Wait briefly to prove the adapter did not auto-retry on reconnect.
    await sleep(200);
    if (!await evaluate('document.getElementById("status").textContent.startsWith("Retry available")'))
      throw Error("Unexpected automatic retransmit");
    stage = "explicit retry";
    await pressRecovery("retry");
  }
  stage = "keyboard acknowledgment";
  await until('document.getElementById("status").textContent === "Memory confirmed · revision 1"');
  stage = "keyboard document";
  if (!await evaluate('document.getElementById("confirmed").textContent === "fixture\\r\\n中🦀" && document.getElementById("draft").textContent === "fixture\\r\\n中🦀"')) throw Error("Exact edited bytes missing");
  stage = "replay denial";
  if (owner) {
    await evaluate('document.getElementById("disconnect").focus()');
    await devtools("Input.dispatchKeyEvent", {type:"keyDown",key:"Enter",code:"Enter",text:"\r",unmodifiedText:"\r",windowsVirtualKeyCode:13,nativeVirtualKeyCode:13}, sessionId);
    await devtools("Input.dispatchKeyEvent", {type:"keyUp",key:"Enter",code:"Enter",windowsVirtualKeyCode:13,nativeVirtualKeyCode:13}, sessionId);
  } else await evaluate("window.axonClose()");
  await until('document.getElementById("status").textContent.startsWith("Disconnected")');
  if (!await denied(ticket)) throw Error("Consumed ticket exposed data");
  ticket = "";
  console.log(reconnect
    ? "PASS: Chrome lost ACK, fresh ticket, retained draft and explicit keyboard retry"
    : owner ? "PASS: Chrome owner-auth form and keyboard edit on runtime preview" : "PASS: Chrome WebSocket auth/replay denial, WASM snapshot and keyboard edit");
} catch {
  console.error("Remote browser failed: " + stage);
  if (keyboardDiagnostics) {
    try { console.error("Keyboard diagnostic: " + JSON.stringify(await keyboardDiagnostics())); }
    catch { /* Only fixed status/counters; no raw peer data or ticket. */ }
  }
  process.exitCode = 1;
} finally {
  ticket = "";
  input.close();
  process.stdin.destroy();
  try { await devtools("Browser.close"); } catch { /* Browser may have already exited. */ }
  if (browser.exitCode === null && browser.signalCode === null) {
    await Promise.race([once(browser, "close"), sleep(2000)]);
    if (browser.exitCode === null && browser.signalCode === null) {
      browser.kill("SIGKILL"); await once(browser, "close");
    }
  }
  await rm(profile, {recursive:true, force:true, maxRetries:3});
}
