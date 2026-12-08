// Windows smoke test. Build the original UI first, then run in PowerShell:
// $env:TAURI_CONFIG = '{"identifier":"org.openrust.secondarywindows.smoke","app":{"windows":[{"label":"main","visible":false}],"security":{"capabilities":["default",{"identifier":"smoke-main","windows":["main"],"permissions":["core:window:allow-close","core:window:allow-show","core:window:allow-is-visible"]}]}}}'
// A browser smoke build with these main-window permissions also works.
// cargo build --locked
// node tests/secondary-windows-smoke.mjs target/debug/openrust.exe
// Remove-Item Env:TAURI_CONFIG
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { createReadStream } from "node:fs";
import { mkdtemp, realpath, rm } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { basename, dirname, join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const markers = ["org.openrust.secondarywindows.smoke", "org.openrust.browserruntime.smoke"];
const executable = process.argv[2] ?? "target/debug/openrust.exe";
assert.equal(process.platform, "win32");
assert(!process.env.WEBVIEW2_USER_DATA_FOLDER, "Unset the WebView2 data directory override");
assert(await containsMarker(), "Use the isolated OpenRust test build");

const probe = createServer();
await new Promise((resolve, reject) => {
  probe.once("error", reject);
  probe.listen(0, "127.0.0.1", resolve);
});
const port = probe.address().port;
await new Promise((resolve) => probe.close(resolve));

const root = await realpath(tmpdir());
const prefix = "openrust-secondary-smoke-";
const home = await mkdtemp(join(root, prefix));
const child = spawn(executable, [], {
  env: {
    ...process.env,
    OPENRUST_HOME: home,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port} --disable-background-networking --disable-component-update`,
  },
  windowsHide: true,
  stdio: "ignore",
});

async function containsMarker() {
  let tail = "";
  const overlap = Math.max(...markers.map((marker) => marker.length)) - 1;
  for await (const chunk of createReadStream(executable, { encoding: "latin1" })) {
    const text = tail + chunk;
    if (markers.some((marker) => text.includes(marker))) return true;
    tail = text.slice(-overlap);
  }
  return false;
}

async function pages() {
  try {
    const url = `http://127.0.0.1:${port}/json/list`;
    const response = await fetch(url, { signal: AbortSignal.timeout(1500) });
    return (await response.json()).filter(
      (entry) => entry.type === "page" && new URL(entry.url).hostname === "tauri.localhost",
    );
  } catch {
    return [];
  }
}

function nativePages(list, kind) {
  return list.filter((entry) => new URL(entry.url).searchParams.get("window") === kind);
}

async function until(check, name, seconds = 15) {
  const deadline = Date.now() + seconds * 1000;
  while (Date.now() < deadline) {
    const value = await check();
    if (value) return value;
    if (child.exitCode !== null) throw new Error("The isolated app closed early");
    await delay(100);
  }
  throw new Error(`Timed out waiting for ${name}`);
}

async function evaluate(page, expression) {
  const address = new URL(page.webSocketDebuggerUrl);
  assert.equal(address.hostname, "127.0.0.1");
  assert.equal(Number(address.port), port);
  const socket = new WebSocket(address);
  try {
    await once(socket, "open", { signal: AbortSignal.timeout(5000) });
    const pending = once(socket, "message", { signal: AbortSignal.timeout(15_000) });
    socket.send(JSON.stringify({
      id: 1,
      method: "Runtime.evaluate",
      params: { expression, awaitPromise: true, returnByValue: true },
    }));
    const [message] = await pending;
    const reply = JSON.parse(message.data);
    const exception = reply.result?.exceptionDetails;
    if (reply.error || exception) {
      throw new Error(reply.error?.message ?? exception.exception?.description
        ?? exception.exception?.value ?? reply.result.result.description ?? exception.text);
    }
    return reply.result.result.value;
  } finally {
    socket.close();
  }
}

try {
  await once(child, "spawn");
  const main = await until(async () => nativePages(await pages(), null)[0], "the main renderer", 45);
  await until(
    () => evaluate(main, "Boolean(window.openbot?.openDashboardWindow && window.openbot?.openEmailWindow)"),
    "the original preload",
  );
  await evaluate(main, `window.chatWindowEvents = [];
    window.openbot.onChatWindows((targets) => window.chatWindowEvents.push(targets));
    window.openbot.getChatWindows()`);
  // The email renderer closes its own window when the feature is disabled.
  await evaluate(main, `window.__TAURI_INTERNALS__.invoke("openbot_ipc", {
    channel: "email:set-settings", args: [{ serverId: "local", payload: { enabled: true } }],
  })`);
  await assert.rejects(
    evaluate(main, 'window.openbot.openDashboardWindow({ serverId: "remote" })'),
    /local server/,
  );
  await assert.rejects(
    evaluate(main, `window.__TAURI_INTERNALS__.invoke("openbot_ipc", {
      channel: "app:open-email-window", args: [{ serverId: "remote", payload: { serverId: "local" } }],
    })`),
    /local server/,
  );

  const open = (method) => evaluate(
    main,
    `window.openbot[${JSON.stringify(method)}]({ serverId: "local" })`,
  );
  for (const [kind, method] of [["dashboard", "openDashboardWindow"], ["email", "openEmailWindow"]]) {
    await Promise.all([open(method), open(method)]);
    const page = await until(async () => nativePages(await pages(), kind)[0], `the ${kind} window`);
    assert.deepEqual([...new URL(page.url).searchParams], [["window", kind], ["server", "local"]]);
    await open(method);
    assert.deepEqual(nativePages(await pages(), kind).map((entry) => entry.id), [page.id]);
    await until(() => evaluate(page, "Boolean(window.openbot?.getChatWindows)"), `the ${kind} preload`);
    await evaluate(page, "window.close()").catch(() => {});
    await until(async () => !nativePages(await pages(), kind).length, `the ${kind} window to close`);
    await open(method);
    const reopened = await until(async () => nativePages(await pages(), kind)[0], `the ${kind} window to reopen`);
    assert.notEqual(reopened.id, page.id);
  }
  assert.equal(nativePages(await pages(), "dashboard").length, 1);
  assert.equal(nativePages(await pages(), "email").length, 1);
  assert.deepEqual(await evaluate(main, "window.openbot.getChatWindows()"), []);
  assert.deepEqual(await evaluate(main, "window.chatWindowEvents"), []);

  const behavior = (keepRunningInBackground) => evaluate(main, `window.__TAURI_INTERNALS__.invoke("openbot_ipc", {
    channel: "app:set-behavior-preference", args: [{ keepRunningInBackground: ${keepRunningInBackground} }],
  })`);
  assert.equal((await behavior(true)).quitGuard, null);
  await evaluate(main, 'window.__TAURI_INTERNALS__.invoke("plugin:window|show")');
  const visible = () => evaluate(main, 'window.__TAURI_INTERNALS__.invoke("plugin:window|is_visible")');
  await until(visible, "the main window to be shown");
  await evaluate(main, 'window.__TAURI_INTERNALS__.invoke("plugin:window|close")');
  await until(async () => !(await visible()), "the main window to hide in the background");
  assert.equal(nativePages(await pages(), "dashboard").length, 1);
  assert.equal(nativePages(await pages(), "email").length, 1);
  await behavior(false);

  const exited = once(child, "exit", { signal: AbortSignal.timeout(15_000) });
  void evaluate(main, 'window.__TAURI_INTERNALS__.invoke("plugin:window|close")').catch(() => {});
  assert.deepEqual(await exited, [0, null]);
  console.log("Dashboard and email window routing, deduplication and closure passed");
} finally {
  if (child.pid && child.exitCode === null && child.signalCode === null) {
    const stopped = once(child, "exit");
    child.kill();
    await stopped;
  }
  assert.equal(dirname(home), root);
  assert(basename(home).startsWith(prefix));
  await rm(home, { recursive: true, force: true, maxRetries: 4, retryDelay: 150 });
}
