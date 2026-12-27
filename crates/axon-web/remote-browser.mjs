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
const draftReconnect = process.argv[3] === "draft-reconnect";
const reconnect = process.argv[3] === "reconnect" || draftReconnect;
const owner = process.argv[3] === "owner";
const referenceProfile = process.argv[3] === "performance-reference";
const performanceMode = process.argv[3] === "performance" || referenceProfile;
const networkProfile = referenceProfile
  ? {latency:40,downloadThroughput:6250000,uploadThroughput:6250000}
  : {latency:60,downloadThroughput:1250000,uploadThroughput:625000};
const draftMode = process.argv[3] === "draft" || draftReconnect;
const selectionCase = !reconnect && !owner && !performanceMode && !draftMode;
if (!reconnect && !owner && !performanceMode && !draftMode && process.argv[3] !== "normal") throw Error("Unknown fixture case");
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
let profileRuleId = null;
const profileRequests = new Map(), profileApplied = new Set();
const profilePaths = new Set(["/", "/remote-preview.mjs", "/remote.wasm"]);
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
    // Keep only bounded request IDs and recognized same-origin asset paths.
    // No headers, URLs, WebSocket frames or ticket strings are logged.
    if (performanceMode && profileRuleId) {
      if (response.method === "Network.requestWillBeSent" && profileRequests.size < 32) {
        try {
          const u = new URL(response.params.request.url);
          if (u.origin === origin && profilePaths.has(u.pathname) && u.search === "")
            profileRequests.set(response.params.requestId, u.pathname);
        } catch { /* Not a required asset. */ }
      }
      if (response.method === "Network.requestWillBeSentExtraInfo" &&
          response.params.appliedNetworkConditionsId === profileRuleId && profileApplied.size < 32) {
        profileApplied.add(response.params.requestId);
      }
    }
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
let stage = "launch", keyboardDiagnostics, metrics;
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
  if (performanceMode) {
    stage = "configure network profile";
    // Synthetic loopback-only profile, no network proxy or external assets.
    // https://chromedevtools.github.io/devtools-protocol/tot/Network/
    await devtools("Network.enable", {}, sessionId);
    await devtools("Network.setCacheDisabled", {cacheDisabled:true}, sessionId);
    const result = await devtools("Network.emulateNetworkConditionsByRule", {
      offline:false,
      matchedNetworkConditions:[{urlPattern:"",...networkProfile}]
    }, sessionId);
    if (!Array.isArray(result.ruleIds) || result.ruleIds.length !== 1 || typeof result.ruleIds[0] !== "string") throw Error("Network rule unavailable");
    profileRuleId = result.ruleIds[0];
  }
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
  // Independent performance case measures an ordinary authorized entry,
  // without adding the normal case's deliberately denied connection time.
  if (!performanceMode && !await denied("not-a-ticket")) throw Error("Unauthorized browser received data");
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
  if (performanceMode) {
    stage = "initial route measurement";
    metrics = await evaluate(`(() => {
      const nav = performance.getEntriesByType("navigation");
      const expected = ["/remote-preview.mjs", "/remote.wasm"];
      const entries = performance.getEntriesByType("resource");
      const selected = [];
      if (nav.length !== 1 || new URL(nav[0].name).origin !== location.origin || new URL(nav[0].name).pathname !== "/") throw Error("Missing navigation timing");
      selected.push(nav[0]);
      for (const path of expected) {
        const matches = entries.filter(entry => {
          const url = new URL(entry.name);
          return url.origin === location.origin && url.pathname === path && url.search === "";
        });
        if (matches.length !== 1) throw Error("Missing required resource timing");
        selected.push(matches[0]);
      }
      const totals = {encoded_bytes:0,decoded_bytes:0,transfer_bytes:0};
      for (const e of selected) {
        if (![e.encodedBodySize,e.decodedBodySize,e.transferSize].every(x=>Number.isSafeInteger(x)&&x>0)) throw Error("Incomplete uncached resource timing");
        totals.encoded_bytes += e.encodedBodySize;
        totals.decoded_bytes += e.decodedBodySize;
        totals.transfer_bytes += e.transferSize;
      }
      return {latency_ms:${networkProfile.latency},download_bytes_per_sec:${networkProfile.downloadThroughput},upload_bytes_per_sec:${networkProfile.uploadThroughput},
        resource_count:selected.length,ready_ms:performance.now(),...totals};
    })()`);
    // DevTools may deliver extra-info events before or after the base
    // request event. Match by request ID, requiring all three assets.
    if (!metrics || !Number.isFinite(metrics.ready_ms) || metrics.ready_ms <= 0) throw Error("Initial route timing");
    const appliedPaths = () => new Set([...profileRequests].filter(([id]) => profileApplied.has(id)).map(([,path])=>path));
    const metadataDeadline = Date.now() + 2000;
    while (appliedPaths().size !== profilePaths.size && Date.now() < metadataDeadline) await sleep(20);
    metrics.rule_applied_resources = appliedPaths().size;
    if (metrics.rule_applied_resources !== profilePaths.size || metrics.encoded_bytes > 10 * (1 << 20)) throw Error("Initial route measurement/profile/budget");
  }
  if (draftMode) {
    stage = "local draft keyboard";
    await devtools("Page.bringToFront", {}, sessionId);
    const original = "fixture\r\n界🦀";
    const local = original + " local";
    const revised = local + " more";
    const literal = value => JSON.stringify(value);
    async function appendText(text) {
      if (!await evaluate(`(() => {
        const box=document.getElementById("draft-editor");
        box.focus(); box.setSelectionRange(box.value.length,box.value.length);
        return !box.disabled && document.activeElement === box;
      })()`)) throw Error("Draft editor focus");
      await devtools("Input.insertText", {text}, sessionId);
    }
    async function press(id) {
      if (!await evaluate(`(() => {
        const button=document.getElementById(${literal(id)});
        button.focus();
        return !button.disabled && document.activeElement === button;
      })()`)) throw Error("Draft action focus");
      await devtools("Input.dispatchKeyEvent", {type:"keyDown",key:"Enter",code:"Enter",text:"\r",unmodifiedText:"\r",windowsVirtualKeyCode:13,nativeVirtualKeyCode:13}, sessionId);
      await devtools("Input.dispatchKeyEvent", {type:"keyUp",key:"Enter",code:"Enter",windowsVirtualKeyCode:13,nativeVirtualKeyCode:13}, sessionId);
    }
    await appendText(" local");
    await until(`document.getElementById("confirmed").textContent === ${literal(original)} &&
      document.getElementById("draft").textContent === ${literal(local)} &&
      document.getElementById("status").textContent.includes("nothing sent")`);
    stage = "local draft review and cancel";
    await press("review-draft");
    await until(`!document.getElementById("draft-review").hidden &&
      document.getElementById("review-removed").textContent === ${literal(JSON.stringify(""))} &&
      document.getElementById("review-inserted").textContent === ${literal(JSON.stringify(" local"))} &&
      document.getElementById("review-range").textContent.includes("16..16") &&
      document.activeElement === document.getElementById("cancel-draft-review")`);
    await press("cancel-draft-review");
    await until(`document.getElementById("draft-review").hidden &&
      document.getElementById("confirmed").textContent === ${literal(original)} &&
      document.getElementById("draft").textContent === ${literal(local)} &&
      document.getElementById("status").textContent.includes("nothing sent")`);
    await appendText(" more");
    await until(`document.getElementById("draft").textContent === ${literal(revised)}`);
    stage = "explicit reviewed draft send";
    await press("review-draft");
    await until(`!document.getElementById("draft-review").hidden &&
      document.getElementById("review-inserted").textContent === ${literal(JSON.stringify(" local more"))} &&
      document.getElementById("confirmed").textContent === ${literal(original)}`);
    await press("send-draft-review");
    if (draftReconnect) {
      stage = "draft lost acknowledgment";
      await until('document.getElementById("status").textContent.startsWith("Disconnected")');
      if (!await evaluate(`document.getElementById("confirmed").textContent === ${literal(original)} &&
        document.getElementById("draft").textContent === ${literal(revised)} &&
        document.getElementById("review-draft").disabled && document.getElementById("retry").disabled`))
        throw Error("Reviewed edit not retained on disconnect");
      const later = revised + " later";
      await appendText(" later");
      await until(`document.getElementById("draft").textContent === ${literal(later)} &&
        document.getElementById("confirmed").textContent === ${literal(original)} &&
        document.getElementById("status").textContent.includes("nothing sent") &&
        document.getElementById("review-draft").disabled`);
      console.log("AXON_NEEDS_FRESH_TICKET");
      stage = "draft fresh ticket";
      let fresh = await readTicket();
      const offered = await evaluate(`window.axonOfferReconnect(${literal(fresh)}, {session:"11",client:"3",doc:"7"})`);
      fresh = "";
      if (!offered || !await evaluate(`document.getElementById("status").textContent.startsWith("Fresh ticket available") &&
        document.getElementById("draft").textContent === ${literal(later)} &&
        document.getElementById("confirmed").textContent === ${literal(original)}`))
        throw Error("Fresh ticket changed draft before deliberate reconnect");
      stage = "draft deliberate reconnect";
      await press("reconnect");
      await until(`document.getElementById("status").textContent.startsWith("Retry available") &&
        document.getElementById("confirmed").textContent === ${literal(revised)} &&
        document.getElementById("draft").textContent === ${literal(later)} &&
        document.getElementById("review-draft").disabled && !document.getElementById("retry").disabled`);
      await sleep(200);
      if (!await evaluate('document.getElementById("status").textContent.startsWith("Retry available")'))
        throw Error("Unexpected automatic retry");
      stage = "draft explicit original retry";
      await press("retry");
      await until(`document.getElementById("status").textContent === "Not confirmed · local draft retained" &&
        document.getElementById("confirmed").textContent === ${literal(revised)} &&
        document.getElementById("draft").textContent === ${literal(later)} &&
        !document.getElementById("review-draft").disabled`);
      stage = "later draft separate review";
      await press("review-draft");
      await until(`!document.getElementById("draft-review").hidden &&
        document.getElementById("review-removed").textContent === ${literal(JSON.stringify(""))} &&
        document.getElementById("review-inserted").textContent === ${literal(JSON.stringify(" later"))} &&
        document.getElementById("review-range").textContent.includes("27..27") &&
        document.getElementById("confirmed").textContent === ${literal(revised)}`);
      await press("send-draft-review");
      await until('document.getElementById("status").textContent === "Memory confirmed · revision 2"');
      if (!await evaluate(`document.getElementById("confirmed").textContent === ${literal(later)} &&
        document.getElementById("draft").textContent === ${literal(later)}`))
        throw Error("Separate later draft missing");
    } else {
      await until('document.getElementById("status").textContent === "Memory confirmed · revision 1"');
      if (!await evaluate(`document.getElementById("confirmed").textContent === ${literal(revised)} &&
        document.getElementById("draft").textContent === ${literal(revised)}`)) throw Error("Exact reviewed draft missing");

      stage = "hidden text insertion review";
      // Synthetic invisible/control scalars and normal glyphs. Roundtrip
      // the displayed JSON, and require each invisible scalar to be escaped.
      const hidden = " 界🦀\u061c\u00ad\u0085\u202e\u{e0100}\u00a0\\\"";
      const codes = ["\\u061c","\\u00ad","\\u0085","\\u202e","\\udb40\\udd00","\\u00a0"];
      const withHidden = revised + hidden;
      await appendText(hidden);
      await until('document.getElementById("draft").textContent === '+literal(withHidden));
      await press("review-draft");
      async function checkEscaped(id) {
        const shown = await evaluate('document.getElementById('+literal(id)+').textContent');
        return JSON.parse(shown) === hidden && codes.every(code=>shown.includes(code)) &&
          shown.includes("界🦀") &&
          !/[\p{Default_Ignorable_Code_Point}\p{Cc}\p{Cf}\p{White_Space}]/u.test(shown.replaceAll(" ",""));
      }
      if (!await checkEscaped("review-inserted"))
        throw Error("Hidden inserted text not displayed reversibly");
      await press("send-draft-review");
      await until('document.getElementById("status").textContent === "Memory confirmed · revision 2"');
      if (!await evaluate('document.getElementById("confirmed").textContent === '+literal(withHidden)))
        throw Error("Escaped review changed inserted raw bytes");
      stage = "hidden text removal review";
      const safe = revised + ";safe";
      const selection = '(() => {const box=document.getElementById("draft-editor");'+
        'box.focus(); box.setSelectionRange('+revised.replaceAll("\r\n","\n").length+',box.value.length);'+
        'return document.activeElement === box && !box.disabled;})()';
      if (!await evaluate(selection)) throw Error("Hidden suffix selection unavailable");
      await devtools("Input.insertText", {text:";safe"}, sessionId);
      await until('document.getElementById("draft").textContent === '+literal(safe));
      await press("review-draft");
      if (!await checkEscaped("review-removed") ||
          !await evaluate('document.getElementById("review-inserted").textContent === '+literal(JSON.stringify(";safe"))))
        throw Error("Hidden removed text not displayed reversibly");
      await press("send-draft-review");
      await until('document.getElementById("status").textContent === "Memory confirmed · revision 3"');
      if (!await evaluate('document.getElementById("confirmed").textContent === '+literal(safe)+
        ' && document.getElementById("draft").textContent === '+literal(safe)))
        throw Error("Exact hidden replacement missing");
    }
  } else {
  stage = "keyboard focus";
  await devtools("Page.bringToFront", {}, sessionId);
  if (selectionCase) {
    stage = "keyboard selection";
    const selectedFocus = await evaluate(`(() => {
      const box=document.getElementById("confirmed-selection");
      box.focus(); box.setSelectionRange(0,0);
      return document.activeElement === box && !box.disabled && box.value === "fixture\\n界🦀";
    })()`);
    if (!selectedFocus) throw Error("Confirmed selection control unavailable");
    for (let i=0;i<8;i++) {
      await devtools("Input.dispatchKeyEvent", {type:"keyDown",key:"ArrowRight",code:"ArrowRight",windowsVirtualKeyCode:39,nativeVirtualKeyCode:39}, sessionId);
      await devtools("Input.dispatchKeyEvent", {type:"keyUp",key:"ArrowRight",code:"ArrowRight",windowsVirtualKeyCode:39,nativeVirtualKeyCode:39}, sessionId);
    }
    await devtools("Input.dispatchKeyEvent", {type:"keyDown",key:"ArrowRight",code:"ArrowRight",modifiers:8,windowsVirtualKeyCode:39,nativeVirtualKeyCode:39}, sessionId);
    await devtools("Input.dispatchKeyEvent", {type:"keyUp",key:"ArrowRight",code:"ArrowRight",modifiers:8,windowsVirtualKeyCode:39,nativeVirtualKeyCode:39}, sessionId);
    await until('document.getElementById("confirmed-selection").selectionStart === 8 && document.getElementById("confirmed-selection").selectionEnd === 9');
    if (!await evaluate('document.getElementById("use-selection").focus(); document.activeElement === document.getElementById("use-selection") && !document.getElementById("use-selection").disabled')) throw Error("Range action focus");
    await devtools("Input.dispatchKeyEvent", {type:"keyDown",key:"Enter",code:"Enter",text:"\r",unmodifiedText:"\r",windowsVirtualKeyCode:13,nativeVirtualKeyCode:13}, sessionId);
    await devtools("Input.dispatchKeyEvent", {type:"keyUp",key:"Enter",code:"Enter",windowsVirtualKeyCode:13,nativeVirtualKeyCode:13}, sessionId);
    await until('document.getElementById("start").value === "9" && document.getElementById("end").value === "12" && document.activeElement === document.getElementById("replacement")');
    await devtools("Input.insertText", {text:"中"}, sessionId);
    await until('document.getElementById("replacement").value === "中" && document.getElementById("status").textContent.includes("nothing sent")');
  }
  const setup = selectionCase ? "" : 'document.getElementById("start").value="9"; document.getElementById("end").value="12"; document.getElementById("replacement").value="中";';
  const focused = await evaluate(`${setup}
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
  const editStarted = performanceMode ? performance.now() : 0;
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
  if (performanceMode) metrics.edit_ack_ms = performance.now() - editStarted;
  stage = "keyboard document";
  if (!await evaluate('document.getElementById("confirmed").textContent === "fixture\\r\\n中🦀" && document.getElementById("draft").textContent === "fixture\\r\\n中🦀"')) throw Error("Exact edited bytes missing");
  }
  stage = "replay denial";
  if (owner) {
    await evaluate('document.getElementById("disconnect").focus()');
    await devtools("Input.dispatchKeyEvent", {type:"keyDown",key:"Enter",code:"Enter",text:"\r",unmodifiedText:"\r",windowsVirtualKeyCode:13,nativeVirtualKeyCode:13}, sessionId);
    await devtools("Input.dispatchKeyEvent", {type:"keyUp",key:"Enter",code:"Enter",windowsVirtualKeyCode:13,nativeVirtualKeyCode:13}, sessionId);
  } else await evaluate("window.axonClose()");
  await until('document.getElementById("status").textContent.startsWith("Disconnected")');
  if (!await denied(ticket)) throw Error("Consumed ticket exposed data");
  ticket = "";
  console.log(draftReconnect
    ? "PASS: Chrome draft lost ACK, later typing, exact retry and separate reviewed send"
    : reconnect ? "PASS: Chrome lost ACK, fresh ticket, retained draft and explicit keyboard retry"
    : draftMode ? "PASS: Chrome local draft, cancel review, explicit send and exact CRLF"
    : owner ? "PASS: Chrome owner-auth form and keyboard edit on runtime preview" : performanceMode ? "PASS: Chrome throttled authenticated snapshot and keyboard edit" : "PASS: Chrome WebSocket auth/replay denial, WASM snapshot and keyboard edit");
  if (draftMode && !draftReconnect) console.log("PASS: hidden inserted and removed Unicode review is reversible; exact raw edits confirmed");
  if (selectionCase) console.log("PASS: actual keyboard UTF-16 selection mapped to exact UTF-8/CRLF range and text entry");
  // Only numeric, validated measurements; no URLs, tickets or content.
  if (performanceMode) {
    const keys = ["latency_ms","download_bytes_per_sec","upload_bytes_per_sec","resource_count",
                  "rule_applied_resources","encoded_bytes","decoded_bytes","transfer_bytes","ready_ms","edit_ack_ms"];
    const values = keys.map(key=>metrics[key]);
    if (!values.every(v=>Number.isFinite(v)&&v>0)) throw Error("Non-numeric performance result");
    console.log("AXON_PERF " + values.join(" "));
  }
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
