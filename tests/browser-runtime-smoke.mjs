// Windows integration test. Build with the isolated TAURI_CONFIG in docs/browser-runtime.md.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import http from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const marker = "org.openrust.browserruntime.smoke";
const executable = process.argv[2] ?? "target/debug/openrust.exe";
assert((await readFile(executable)).includes(marker), "Use the isolated OpenRust test build");
assert(!process.env.WEBVIEW2_USER_DATA_FOLDER, "Unset the WebView2 data directory override");

const hits = [];
const server = http.createServer((request, response) => {
  const { pathname } = new URL(request.url, "http://127.0.0.1");
  hits.push({ pathname, headers: request.headers, url: request.url });
  response.setHeader("Content-Type", "text/html; charset=utf-8");
  response.setHeader("Cache-Control", "max-age=3600");
  if (pathname === "/slow") return;
  if (pathname === "/redirect") {
    response.writeHead(302, { Location: "/first" }).end();
    return;
  }
  if (pathname === "/first") response.setHeader("Set-Cookie", "session=shared; Path=/; Max-Age=3600");
  const background = pathname === "/first" ? "#c00000" : "#0000c0";
  response.end(`<title>${pathname}</title><style>html { background: ${background}; }</style><script>
    fetch('/scope?bridge=' + typeof window.__TAURI_INTERNALS__ + '&openbot=' + typeof window.openbot);
  </script>`);
});
server.listen(0, "127.0.0.1");
await once(server, "listening");
const origin = `http://127.0.0.1:${server.address().port}`;
const portProbe = http.createServer();
portProbe.listen(0, "127.0.0.1");
await once(portProbe, "listening");
const debugPort = portProbe.address().port;
await new Promise((resolve) => portProbe.close(resolve));

const home = await mkdtemp(join(tmpdir(), "openrust-browser-smoke-"));
const child = spawn(executable, [], {
  env: {
    ...process.env,
    OPENRUST_HOME: home,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${debugPort} --disable-background-networking --disable-component-update --disable-gpu`,
  },
  windowsHide: true,
  stdio: ["ignore", "ignore", "pipe"],
});
let errors = "";
child.stderr.on("data", (data) => { errors = (errors + data).slice(-4000); });
const exited = once(child, "exit");
let socket;

async function until(check, name, timeout = 12_000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const result = await check();
    if (result) return result;
    await delay(100);
  }
  throw new Error(`Timed out waiting for ${name}`);
}

try {
  const target = await until(async () => {
    if (child.exitCode !== null) throw new Error("The isolated OpenRust process exited");
    try {
      const response = await fetch(`http://127.0.0.1:${debugPort}/json/list`);
      return (await response.json()).find(({ url, type }) => type === "page" && /tauri\.localhost/.test(url));
    } catch { return undefined; }
  }, "the isolated app webview", 45_000);
  socket = new WebSocket(target.webSocketDebuggerUrl);
  await once(socket, "open");
  let next = 0;
  const callbacks = new Map();
  socket.addEventListener("message", ({ data }) => {
    const reply = JSON.parse(data);
    callbacks.get(reply.id)?.(reply);
  });
  async function evaluate(expression) {
    const id = ++next;
    const reply = await new Promise((resolve, reject) => {
      const timeout = setTimeout(() => {
        callbacks.delete(id);
        reject(new Error(`DevTools evaluation timed out: ${expression.slice(0, 130)}`));
      }, 30_000);
      callbacks.set(id, (response) => {
        callbacks.delete(id);
        clearTimeout(timeout);
        resolve(response);
      });
      socket.send(JSON.stringify({ id, method: "Runtime.evaluate", params: { expression, awaitPromise: true, returnByValue: true } }));
    });
    if (reply.error || reply.result.exceptionDetails) {
      throw new Error(reply.error?.message ?? reply.result.result.description ?? reply.result.exceptionDetails.text);
    }
    return reply.result.result.value;
  }
  async function ipc(channel, ...args) {
    const response = await evaluate(
      `window.__TAURI_INTERNALS__.invoke('openbot_ipc', ${JSON.stringify({ channel, args })})`
        + ".then(value => ({ value }), error => ({ error: String(error) }))",
    );
    if ("error" in response) throw new Error(response.error);
    return response.value;
  }
  const browser = (channel, ...args) => ipc(`browser:${channel}`, ...args);
  await until(() => evaluate("Boolean(window.openbot?.browser?.onDisplayState)"), "the original preload", 30_000);
  await evaluate("window.browserRuntimeEvents = []; window.openbot.browser.onDisplayState(state => window.browserRuntimeEvents.push(state)); true");
  assert.deepEqual(await browser("list-tabs"), []);
  assert.deepEqual(await browser("get-display-state"), { tabs: [], activeTabId: null });
  await assert.rejects(browser("open", { url: "file:///C:/" }), /Only HTTP\(S\)/);

  const first = await browser("open", { url: `${origin}/redirect`, ownerThreadId: "thread", ownerAgentId: "agent" });
  assert.equal(first.title, "/first");
  assert.equal(first.url, `${origin}/first`);
  assert.equal(first.loading, false);
  assert.equal(first.ownerThreadId, "thread");
  assert.equal(first.ownerAgentId, "agent");
  assert.equal(hits.find(({ pathname }) => pathname === "/redirect").headers["cache-control"], "no-cache");
  assert.equal(hits.find(({ pathname }) => pathname === "/redirect").headers.pragma, "no-cache");
  await until(() => hits.find(({ url }) => url === "/scope?bridge=undefined&openbot=undefined"), "the page without an app bridge");

  const second = await browser("open", { url: `${origin}/second`, focus: true });
  assert.equal(hits.find(({ pathname }) => pathname === "/second").headers.cookie, "session=shared");
  assert.equal((await browser("get-display-state")).activeTabId, second.id);
  assert.equal(await evaluate("window.openbot.browser.getDisplayState().then(state => state.activeTabId)"), second.id);

  async function captureColor(tabId) {
    // Decode through the original preload and check pixels from the actual page.
    return await evaluate(`(async () => {
      const preview = await window.openbot.browser.capturePreview(${JSON.stringify(tabId)});
      const image = new Image();
      image.src = preview.dataUrl;
      await image.decode();
      const canvas = document.createElement('canvas');
      canvas.width = image.naturalWidth;
      canvas.height = image.naturalHeight;
      const ctx = canvas.getContext('2d');
      ctx.drawImage(image, 0, 0);
      return { width: preview.width, height: preview.height, imgWidth: image.naturalWidth,
        imgHeight: image.naturalHeight, pixel: Array.from(ctx.getImageData(30, 30, 1, 1).data) };
    })()`);
  }
  const inactivePreview = await captureColor(first.id);
  const activePreview = await captureColor(second.id);
  for (const preview of [inactivePreview, activePreview]) {
    assert.equal(preview.width, 960);
    assert.equal(preview.height, 600);
    assert.equal(preview.imgWidth, preview.width);
    assert.equal(preview.imgHeight, preview.height);
  }
  assert(inactivePreview.pixel[0] > 170 && inactivePreview.pixel[2] < 25, `Inactive red tab: ${inactivePreview.pixel}`);
  assert(activePreview.pixel[2] > 170 && activePreview.pixel[0] < 25, `Active blue tab: ${activePreview.pixel}`);
  assert.equal((await browser("get-display-state")).activeTabId, second.id);
  await assert.rejects(browser("capture-preview", { serverId: "remote", payload: first.id }), /local server/);

  const agent = await ipc("agent:create", { serverId: "local", payload: { name: "Browser smoke" } });
  const profile = await ipc("agent:admin:create-browser-profile", { serverId: "local", payload: "Isolated smoke profile" });
  await ipc("agent:admin:update-browser-profile", { serverId: "local", payload: { agentId: agent.id, profile: { kind: "profile", profileId: profile.id } } });
  const isolated = await browser("open", { url: `${origin}/isolated`, ownerAgentId: agent.id });
  assert.equal(hits.find(({ pathname }) => pathname === "/isolated").headers.cookie, undefined);
  assert.deepEqual(await ipc("agent:admin:list-browser-tab-profiles", { serverId: "local", payload: null }), [{ tabId: isolated.id, name: profile.name, hue: profile.hue }]);
  await browser("close", isolated.id);
  await browser("activate", first.id);
  const getFirst = async () => (await browser("list-tabs")).find(({ id }) => id === first.id);
  assert.equal((await browser("get-display-state")).activeTabId, first.id);
  await browser("set-visible", { visible: true, target: "main", bounds: { x: 510, y: 70, width: 640, height: 480 } });
  assert.equal((await getFirst()).environment.viewport.width, 640);
  await browser("set-visible", { visible: false });

  const navigate = (target) => browser("navigate", { tabId: first.id, ...target });
  await navigate({ url: `${origin}/other` });
  assert.equal((await getFirst()).canGoBack, true);
  await navigate({ url: `${origin}/other#fragment` });
  assert.equal((await getFirst()).url, `${origin}/other#fragment`);
  await navigate({ direction: "back" });
  assert.equal((await getFirst()).url, `${origin}/other`);
  await navigate({ direction: "back" });
  assert.equal((await getFirst()).url, `${origin}/first`);
  assert.equal((await getFirst()).canGoForward, true);
  await navigate({ direction: "forward" });
  assert.equal((await getFirst()).title, "/other");
  const loads = hits.filter(({ pathname }) => pathname === "/other").length;
  await browser("reload", first.id);
  assert.equal(hits.filter(({ pathname }) => pathname === "/other").length, loads + 1);

  const navigating = navigate({ url: `${origin}/slow` });
  await until(async () => (await getFirst()).loading && hits.some(({ pathname }) => pathname === "/slow"), "active slow request");
  await browser("stop", first.id);
  await navigating;
  assert.equal((await getFirst()).loading, false);
  assert.equal((await getFirst()).url, `${origin}/other`);

  await browser("close", first.id);
  await browser("close", first.id);
  await assert.rejects(browser("capture-preview", first.id), /Unknown browser tab/);
  assert.equal((await browser("get-display-state")).activeTabId, second.id);
  await assert.rejects(browser("activate", first.id), /Browser tab not found/);
  await browser("close", second.id);
  assert.deepEqual(await browser("get-display-state"), { tabs: [], activeTabId: null });
  const events = await until(async () => {
    const recorded = await evaluate("window.browserRuntimeEvents");
    return recorded.at(-1)?.tabs.length === 0 && recorded;
  }, "the final display event");
  assert(events.some(({ tabs }) => tabs.some(({ loading }) => loading)));
  assert.deepEqual(events.at(-1), { tabs: [], activeTabId: null });
  console.log(`Browser IPC smoke passed with ${events.length} display events.`);
} catch (error) {
  console.error(errors);
  throw error;
} finally {
  socket?.close();
  if (child.exitCode === null) child.kill();
  await exited;
  server.closeAllConnections();
  await new Promise((resolve) => server.close(resolve));
  await rm(home, { recursive: true, force: true, maxRetries: 8, retryDelay: 250 });
}
