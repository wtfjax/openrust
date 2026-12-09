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
  const probes = ["/scope", "/storage", "/viewport"];
  response.setHeader("Cache-Control", probes.includes(pathname) ? "no-store" : "max-age=3600");
  if (pathname === "/slow") return;
  if (pathname === "/redirect") {
    response.writeHead(302, { Location: "/first" }).end();
    return;
  }
  if (pathname === "/first") response.setHeader("Set-Cookie", "session=shared; Path=/; Max-Age=3600");
  if (pathname === "/seed") response.setHeader("Set-Cookie", "session=isolated; Path=/; Max-Age=3600");
  const background = pathname === "/first" ? "#c00000" : "#0000c0";
  response.end(`<title>${pathname}</title><style>html { background: ${background}; }</style><script>
    fetch('/scope?bridge=' + typeof window.__TAURI_INTERNALS__ + '&openbot=' + typeof window.openbot);
    if (location.pathname === '/seed') localStorage.setItem('smoke', 'isolated');
    if (['/named', '/own-cleared', '/named-cleared'].includes(location.pathname)) {
      fetch('/storage?path=' + location.pathname + '&value=' + localStorage.getItem('smoke'));
    }
    if (location.pathname === '/first') {
      const documentId = crypto.randomUUID();
      const viewport = () => fetch('/viewport?width=' + innerWidth + '&height=' + innerHeight + '&document=' + documentId + '&cookie=' + encodeURIComponent(document.cookie), { cache: 'no-store' });
      addEventListener('resize', viewport);
      viewport();
      let pickerAttached = false;
      new MutationObserver(() => {
        const picker = document.querySelector('openbot-element-picker');
        if (Boolean(picker) === pickerAttached) return;
        pickerAttached = Boolean(picker);
        fetch('/picker?attached=' + pickerAttached + '&global=' + typeof globalThis.__openbotPicker + '&closed=' + (picker?.shadowRoot === null), { cache: 'no-store' });
      }).observe(document.documentElement, { childList: true });
    }
  </script>`);
});
server.listen(0, "127.0.0.1");
await once(server, "listening");
const origin = `http://127.0.0.1:${server.address().port}`;
const home = await mkdtemp(join(tmpdir(), "openrust-browser-smoke-"));
let child;
let errors = "";
let exited;
let debugPort;
let evaluate;
const sockets = new Set();

async function until(check, name, timeout = 12_000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const result = await check();
    if (result) return result;
    await delay(100);
  }
  throw new Error(`Timed out waiting for ${name}`);
}

function viewportHit(start, width, height) {
  return hits.slice(start).filter(({ pathname }) => pathname === "/viewport")
    .map(({ url }) => new URL(url, origin).searchParams)
    .find((params) => params.get("width") === String(width) && params.get("height") === String(height));
}

async function startApp() {
  const portProbe = http.createServer();
  portProbe.listen(0, "127.0.0.1");
  await once(portProbe, "listening");
  debugPort = portProbe.address().port;
  await new Promise((resolve) => portProbe.close(resolve));
  child = spawn(executable, [], {
    env: {
      ...process.env,
      OPENRUST_HOME: home,
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${debugPort} --disable-background-networking --disable-component-update --disable-gpu`,
    },
    windowsHide: true,
    stdio: ["ignore", "ignore", "pipe"],
  });
  child.stderr.on("data", (data) => { errors = (errors + data).slice(-4000); });
  exited = once(child, "exit");
  evaluate = await connectTarget((url) => /tauri\.localhost\/?(?:index\.html)?$/.test(url), "the isolated app webview");
  await until(() => evaluate("Boolean(window.openbot?.browser?.onDisplayState)"), "the original preload", 30_000);
  await evaluate("window.browserRuntimeEvents = []; window.openbot.browser.onDisplayState(state => window.browserRuntimeEvents.push(state)); true");
}

async function listTargets() {
  const response = await fetch(`http://127.0.0.1:${debugPort}/json/list`);
  return (await response.json()).filter(({ type }) => type === "page");
}

async function connectTarget(matches, name) {
  const target = await until(async () => {
    if (child.exitCode !== null) throw new Error("The isolated OpenRust process exited");
    try {
      return (await listTargets()).find(({ url }) => matches(url));
    } catch { return undefined; }
  }, name, 45_000);
  const socket = new WebSocket(target.webSocketDebuggerUrl);
  sockets.add(socket);
  socket.addEventListener("close", () => sockets.delete(socket));
  await once(socket, "open");
  let next = 0;
  const callbacks = new Map();
  socket.addEventListener("message", ({ data }) => {
    const reply = JSON.parse(data);
    callbacks.get(reply.id)?.(reply);
  });
  return async (expression) => {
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
  };
}

async function stopApp() {
  for (const socket of sockets) socket.close();
  sockets.clear();
  if (child?.exitCode === null) child.kill();
  await exited;
  child = undefined;
}

async function invokeIn(renderer, channel, ...args) {
  const response = await renderer(
    `window.__TAURI_INTERNALS__.invoke('openbot_ipc', ${JSON.stringify({ channel, args })})`
      + ".then(value => ({ value }), error => ({ error: String(error) }))",
  );
  if ("error" in response) throw new Error(response.error);
  return response.value;
}

const ipc = (channel, ...args) => invokeIn(evaluate, channel, ...args);
const browser = (channel, ...args) => ipc(`browser:${channel}`, ...args);
const admin = (channel, payload) => ipc(`agent:admin:${channel}`, { serverId: "local", payload });

try {
  await startApp();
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
  await browser("set-visible", { visible: true, target: "main", bounds: { x: 2, y: 70, width: 900, height: 600 } });
  await assert.rejects(browser("teach-start", first.id), /active browser panel/);
  await browser("teach-start", isolated.id);
  assert.equal((await browser("list-tabs")).find(({ id }) => id === isolated.id).userControl, true);
  await browser("navigate", { tabId: isolated.id, url: `${origin}/teach-next?fixture=hidden#step` });
  await browser("teach-start", isolated.id);
  assert.deepEqual(await browser("teach-stop", { tabId: isolated.id, save: true }), [
    { kind: "page", host: "127.0.0.1", path: "/isolated" },
    { kind: "page", host: "127.0.0.1", path: "/teach-next" },
  ]);
  assert.deepEqual(await browser("teach-stop", { tabId: isolated.id, save: true }), []);
  await browser("teach-start", isolated.id);
  assert.deepEqual(await browser("teach-stop", { tabId: isolated.id, save: false }), []);
  await browser("teach-start", isolated.id);
  await browser("set-visible", { visible: false, target: "main" });
  assert.deepEqual(await browser("teach-stop", { tabId: isolated.id, save: true }), []);
  await browser("set-visible", { visible: true, target: "main", bounds: { x: 2, y: 70, width: 900, height: 600 } });
  await browser("teach-start", isolated.id);
  await browser("activate", first.id);
  assert.deepEqual(await browser("teach-stop", { tabId: isolated.id, save: true }), []);
  const noteLabels = { placeholder: "Fixture note", add: "Add", save: "Save", remove: "Remove", close: "Close", parent: "Parent", openNote: "Open note" };
  await assert.rejects(browser("element-notes-change", { tabId: first.id, kind: "start", labels: {} }), /Invalid browser element notes/);
  await assert.rejects(ipc("browser:element-notes-change", { serverId: "remote-fixture", payload: { tabId: first.id, kind: "stop" } }), /local server/);
  await browser("activate", first.id);
  await browser("set-visible", { visible: true, target: "main", bounds: { x: 2, y: 70, width: 900, height: 600 } });
  await browser("element-notes-change", { tabId: first.id, kind: "start", labels: noteLabels });
  await until(() => hits.find(({ url }) => url === "/picker?attached=true&global=undefined&closed=true"), "the isolated picker on the local fixture");
  const pickingTab = (await browser("list-tabs")).find(({ id }) => id === first.id);
  assert.deepEqual(pickingTab.elementNotes, { picking: true, notes: [] });
  assert.equal(pickingTab.ownerAgentId, "agent");
  assert.equal(pickingTab.ownerThreadId, "thread");
  assert.deepEqual(await browser("element-notes-take", isolated.id), []);
  assert.equal((await browser("list-tabs")).find(({ id }) => id === first.id).elementNotes.picking, true);
  assert.deepEqual(await browser("element-notes-take", first.id), []);
  await until(() => hits.find(({ url }) => url === "/picker?attached=false&global=undefined&closed=false"), "the picker removed by take");
  assert.deepEqual(await browser("element-notes-take", first.id), []);
  await browser("element-notes-change", { tabId: first.id, kind: "stop" });
  await browser("element-notes-change", { tabId: first.id, kind: "remove", noteId: "unknown" });
  await browser("element-notes-change", { tabId: first.id, kind: "open", noteId: "unknown" });
  await browser("element-notes-change", { tabId: first.id, kind: "start", labels: noteLabels });
  await browser("activate", second.id);
  assert.deepEqual((await browser("list-tabs")).find(({ id }) => id === first.id).elementNotes, { picking: false, notes: [] });
  await assert.rejects(browser("element-notes-change", { tabId: first.id, kind: "start", labels: noteLabels }), /active browser panel/);
  await browser("activate", first.id);
  await browser("close", isolated.id);
  await assert.rejects(browser("element-notes-take", isolated.id), /Browser tab not found/);
  await browser("activate", first.id);
  const getFirst = async () => (await browser("list-tabs")).find(({ id }) => id === first.id);
  assert.equal((await browser("get-display-state")).activeTabId, first.id);
  const sidebar = { x: 510, y: 70, width: 640, height: 480 };
  const expanded = { x: 2, y: 70, width: 904, height: 625 };
  await browser("set-visible", { visible: true, target: "main", bounds: sidebar });
  assert.equal((await getFirst()).environment.viewport.width, 640);
  const inlinePage = await until(() => viewportHit(0, 640, 480), "the native sidebar size");
  await browser("set-visible", { visible: true, target: "main", bounds: expanded });
  await until(() => viewportHit(0, 904, 625), "the resized native page area");
  await browser("set-visible", { visible: false, target: "picture-in-picture" });
  await assert.rejects(browser("set-visible", { visible: true, target: "picture-in-picture" }), /unavailable/);
  await assert.rejects(browser("set-visible", { visible: true, bounds: { ...sidebar, height: "480" } }), /Invalid browser bound: height/);
  const parked = await getFirst();
  await browser("set-visible", { visible: true, bounds: { ...expanded, height: 0 } });
  assert.equal((await getFirst()).environment.viewport.height, parked.environment.viewport.height);
  await browser("activate", second.id);
  await browser("set-visible", { visible: false, target: "main" });
  await browser("activate", first.id);
  await browser("set-visible", { visible: true, target: "main", bounds: sidebar });
  assert.equal((await getFirst()).id, first.id);
  assert.equal((await getFirst()).url, `${origin}/first`);
  assert.equal((await getFirst()).environment.viewport.height, sidebar.height);
  assert.equal(hits.filter(({ pathname }) => pathname === "/first").length, 1);

  const stalePermission = { tabId: first.id, requestId: "stale-fixture", allow: false };
  await assert.rejects(browser("answer-permission", stalePermission), /no longer active/);

  const isBrowserDock = (url) => /tauri\.localhost\/helper\.html\?surface=browser-dock$/.test(url);
  const publishDock = (data) => evaluate(`window.openbot.browserDock.publishPresentation(${JSON.stringify(data)}).then(() => true)`);
  const waitForDock = (shown) => until(() => evaluate(`window.dockStates.at(-1) === ${shown}`), `browser dock shown=${shown}`);
  await evaluate(`window.dockStates = []; window.dockActions = [];
    window.openbot.browserDock.onShown(state => window.dockStates.push(state));
    window.openbot.browserDock.onAction(action => window.dockActions.push(action)); true`);
  await assert.rejects(ipc("browser-dock:get-presentation"), /unavailable/);
  await assert.rejects(ipc("browser-dock:set-frame", { seq: 1, height: 80, glass: [] }), /unavailable/);
  await assert.rejects(ipc("browser-dock:perform-action", { type: "stop" }), /unavailable/);
  const dockAgent = { id: agent.id, name: "Browser smoke", title: "", description: "", avatarSeed: agent.id, avatarHue: null, avatarUrl: null };
  const dockPresentation = {
    openrustTabId: first.id,
    agent: dockAgent, agents: [dockAgent], skills: [], mcpServers: [], draft: { text: "Fixture draft", revision: 1 },
    focusRequest: 0, sendShortcut: "enter", working: false, deliveries: [], hold: null, editingDeliveryId: null,
    canSteer: false, steerSupported: false, canRunAsTask: false, island: null, handoffPending: false, canHandoff: false, notes: [],
  };
  await publishDock(dockPresentation);
  const overlay = await connectTarget(isBrowserDock, "the upstream browser dock helper");
  await until(() => overlay("Boolean(window.openbot?.browserDock?.getPresentation)"), "the browser dock preload");
  await waitForDock(true);
  assert.equal(await overlay("window.openbot.browserDock.getPresentation().then(model => model.draft.text)"), "Fixture draft");
  await assert.rejects(invokeIn(overlay, "browser:answer-permission", stalePermission), /unavailable/);
  await assert.rejects(invokeIn(overlay, "browser-dock:publish-presentation", null), /unavailable/);
  await assert.rejects(invokeIn(overlay, "browser:window-open"), /unavailable/);
  await assert.rejects(invokeIn(overlay, "app:set-language-preference", { language: "en" }), /unavailable/);
  const getDockScope = () => overlay("window.openbot.browserDock.getPresentation().then(model => model?.openrustDockScope ?? null)");
  let dockScope = await getDockScope();
  assert.equal(typeof dockScope, "string");
  await assert.rejects(invokeIn(overlay, "browser-dock:set-frame", { seq: 400, height: -1, glass: [] }), /Invalid browser dock frame/);
  const setDockFrame = (seq, width, height, openrustDockScope = dockScope) =>
    invokeIn(overlay, "browser-dock:set-frame", { seq, height, glass: [], anchor: { width }, openrustDockScope });
  const sendDockAction = (text, openrustDockScope = dockScope) =>
    invokeIn(overlay, "browser-dock:perform-action", { type: "value-change", text, openrustDockScope });
  const dockHasSize = (width, height) =>
    overlay(`Math.abs(innerWidth - ${width}) <= 2 && Math.abs(innerHeight - ${height}) <= 2`);
  const shownBeforeResize = await evaluate("window.dockStates.slice()");
  await setDockFrame(400, 416, 191);
  await until(() => dockHasSize(416, 192), "the grown and anchored dock frame");
  await setDockFrame(401, 400, 95);
  await until(() => dockHasSize(400, 192), "the new anchor before the delayed height change");
  await until(() => dockHasSize(400, 96), "the delayed dock shrink");
  await setDockFrame(400, 500, 250);
  assert(await dockHasSize(400, 96));
  assert.deepEqual(await evaluate("window.dockStates.slice()"), shownBeforeResize);
  await sendDockAction("Edited fixture draft");
  await until(() => evaluate(`window.dockActions.some(action => action.type === 'value-change' &&
    action.text === 'Edited fixture draft' && action.openrustTabId === ${JSON.stringify(first.id)})`), "the tab-scoped main-window draft action");
  await overlay("window.dockPresentations = []; window.openbot.browserDock.onPresentation(model => window.dockPresentations.push(model)); true");
  await setDockFrame(402, 416, 192);
  await until(() => dockHasSize(416, 192), "the first tab's open dock");
  await setDockFrame(403, 400, 56);
  const firstDockScope = dockScope;
  await browser("activate", second.id);
  await waitForDock(false);
  assert.equal(await getDockScope(), null);
  await assert.rejects(publishDock(dockPresentation), /obsolete/);
  await publishDock({ ...dockPresentation, openrustTabId: second.id, draft: { text: "Second tab", revision: 1 } });
  await waitForDock(true);
  dockScope = await getDockScope();
  assert.notEqual(dockScope, firstDockScope);
  await setDockFrame(501, 392, 176);
  await assert.rejects(setDockFrame(999, 550, 250, firstDockScope), /obsolete/);
  await assert.rejects(sendDockAction("Old tab's edit", firstDockScope), /obsolete/);
  await delay(550);
  assert(await dockHasSize(392, 176));
  await browser("activate", first.id);
  await waitForDock(false);
  assert.equal(await getDockScope(), null);
  await publishDock(dockPresentation);
  await waitForDock(true);
  dockScope = await getDockScope();
  assert.notEqual(dockScope, firstDockScope);

  const beforeDetach = hits.length;
  await evaluate("window.browserWindowEvents = []; window.openbot.browser.onWindowEvent(event => window.browserWindowEvents.push(event)); true");
  await assert.rejects(browser("window-action", { type: "activate", tabId: first.id }), /unavailable/);
  const windowBounds = await browser("window-open", { x: 40, y: 50, width: 780, height: 580 });
  await waitForDock(false);
  assert(windowBounds.width >= 480 && windowBounds.height >= 360);
  assert.deepEqual(await browser("window-open"), windowBounds);
  await browser("window-focus");
  const isDetached = (url) => /tauri\.localhost\/browser-window\.html$/.test(url);
  const detached = await connectTarget(isDetached, "the upstream browser window renderer");
  await until(() => detached("Boolean(window.openbot?.browser?.getWindowModel)"), "the detached browser preload");
  await detached("window.windowModels = []; window.openbot.browser.onWindowModel(model => window.windowModels.push(model)); true");
  await assert.rejects(invokeIn(detached, "browser:window-close"), /unavailable/);
  await assert.rejects(invokeIn(detached, "browser-dock:get-presentation"), /unavailable/);
  await assert.rejects(invokeIn(detached, "browser:answer-permission", stalePermission), /unavailable/);
  await assert.rejects(invokeIn(detached, "browser-dock:set-frame", { seq: 402, height: 80, glass: [] }), /unavailable/);
  await assert.rejects(invokeIn(detached, "browser:element-notes-take", first.id), /unavailable/);
  await assert.rejects(invokeIn(detached, "browser:teach-start", first.id), /unavailable/);
  await assert.rejects(invokeIn(detached, "browser:set-visible", { visible: true, target: "main", bounds: sidebar }), /unavailable/);
  await assert.rejects(invokeIn(detached, "agent:list", { serverId: "local", payload: null }), /unavailable/);
  const model = {
    tabs: (await browser("list-tabs")).map(tab => tab.id === first.id ? {
      ...tab, permissionRequest: { id: "fixture", origin, permission: "geolocation" },
    } : tab),
    activeTabId: first.id, details: [], history: [],
    canReopen: false, canCloseTabs: true, liveViewTabId: null, liveViewClipboard: false, shortcuts: "pc",
  };
  await browser("window-model-publish", model);
  await until(() => detached(`window.windowModels.some(model => model.activeTabId === ${JSON.stringify(first.id)})`), "the window-scoped model event");
  assert.equal(await detached("window.openbot.browser.getWindowModel().then(model => model.activeTabId)"), first.id);
  assert(await detached("window.openbot.browser.getWindowModel().then(model => model.tabs.every(tab => tab.elementNotes === undefined))"));
  assert(await detached("window.openbot.browser.getWindowModel().then(model => model.tabs.every(tab => tab.permissionRequest === undefined))"));
  const detachedPage = await until(async () => {
    const { width, height } = (await getFirst()).environment.viewport;
    return width !== sidebar.width && viewportHit(beforeDetach, width, height);
  }, "the detached renderer's native page bounds");
  assert.equal(detachedPage.get("document"), inlinePage.get("document"));
  await invokeIn(detached, "browser:window-action", { type: "activate", tabId: first.id });
  await until(() => evaluate("window.browserWindowEvents.some(event => event.type === 'action' && event.action.type === 'activate')"), "the main-window action event");
  const beforeDock = hits.length;
  await detached("setTimeout(() => void window.openbot.browser.dockWindow(), 50); true");
  await until(() => evaluate("window.browserWindowEvents.some(event => event.type === 'dock')"), "the dock event");
  await until(async () => !(await listTargets()).some(({ url }) => isDetached(url)), "the docked window to close");
  await browser("set-visible", { visible: true, target: "main", bounds: sidebar });
  await publishDock(dockPresentation);
  await waitForDock(true);
  assert.equal((await getFirst()).environment.viewport.width, sidebar.width);
  const dockedPage = await until(() => viewportHit(beforeDock, sidebar.width, sidebar.height), "the docked native page bounds");
  assert.equal(dockedPage.get("document"), inlinePage.get("document"));
  await publishDock(null);
  await waitForDock(false);
  await until(() => overlay("window.dockPresentations.includes(null)"), "the cleared presentation event");
  assert.equal(await overlay("window.openbot.browserDock.getPresentation()"), null);
  await assert.rejects(invokeIn(overlay, "browser-dock:perform-action", { type: "value-change", text: "Hidden fixture" }), /hidden/);
  await browser("window-open", windowBounds);
  await connectTarget(isDetached, "the reopened detached renderer");
  await browser("window-close");
  await until(async () => !(await listTargets()).some(({ url }) => isDetached(url)), "the detached window to close on request");

  const isPip = (url) => /tauri\.localhost\/browser-pip\.html$/.test(url);
  await evaluate(`window.pipEvents = [];
    window.openbot.browser.onPictureInPictureEvent(event => window.pipEvents.push(event)); true`);
  await assert.rejects(browser("picture-in-picture-dock"), /unavailable/);
  await assert.rejects(browser("picture-in-picture-open", { x: 20, y: 20, width: "420", height: 300 }), /Invalid browser bound: width/);
  await browser("set-visible", { visible: true, target: "main", bounds: sidebar });
  await publishDock(dockPresentation);
  await waitForDock(true);
  dockScope = await getDockScope();
  const shownBeforePip = await evaluate("window.dockStates.length");
  await setDockFrame(402, 416, 192);
  await until(() => dockHasSize(416, 192), "the restored dock frame before floating");
  await setDockFrame(403, 400, 96);
  const beforePip = hits.length;
  const pipBounds = await browser("picture-in-picture-open", { x: 40, y: 50, width: 420, height: 300 });
  await waitForDock(false);
  assert.equal(await getDockScope(), null);
  await assert.rejects(setDockFrame(404, 400, 56), /obsolete/);
  await assert.rejects(browser("element-notes-change", { tabId: first.id, kind: "start", labels: noteLabels }), /active browser panel/);
  assert(pipBounds.width >= 300 && pipBounds.height >= 220);
  assert.deepEqual(await browser("picture-in-picture-open"), pipBounds);
  const pip = await connectTarget(isPip, "the floating browser renderer");
  await until(() => pip("Boolean(window.openbot?.browser?.getDisplayState) && document.querySelectorAll('.browser-pip-hover-controls button').length === 2"), "the floating browser controls");
  assert.equal(await pip("window.openbot.browser.getDisplayState().then(state => state.activeTabId)"), first.id);
  assert(await pip("window.openbot.browser.getDisplayState().then(state => state.tabs.every(tab => tab.elementNotes === undefined))"));
  await assert.rejects(invokeIn(pip, "browser:set-visible", { visible: true, target: "main", bounds: sidebar }), /unavailable/);
  await assert.rejects(invokeIn(pip, "browser:window-model-get"), /unavailable/);
  await assert.rejects(invokeIn(pip, "browser-dock:get-presentation"), /unavailable/);
  await assert.rejects(invokeIn(pip, "browser:answer-permission", stalePermission), /unavailable/);
  await assert.rejects(invokeIn(pip, "browser-dock:set-frame", { seq: 402, height: 80, glass: [] }), /unavailable/);
  await assert.rejects(invokeIn(pip, "agent:list", { serverId: "local", payload: null }), /unavailable/);
  const floatingPage = await until(async () => {
    const { width, height } = (await getFirst()).environment.viewport;
    return width < sidebar.width && height < sidebar.height && viewportHit(beforePip, width, height);
  }, "the floating window's native page bounds");
  assert.equal(floatingPage.get("document"), inlinePage.get("document"));
  assert.equal(floatingPage.get("cookie"), "session=shared");
  assert(await pip("document.querySelector('.browser-pip-surface').getBoundingClientRect().top >= 30"));
  await delay(550);
  assert.deepEqual(await evaluate(`window.dockStates.slice(${shownBeforePip})`), [false]);
  await publishDock(null);

  await pip("window.pipTabs = []; window.openbot.browser.onDisplayState(state => window.pipTabs.push(state.activeTabId)); true");
  await browser("activate", second.id);
  await until(() => pip(`window.pipTabs.includes(${JSON.stringify(second.id)})`), "the floating renderer's display-state event");
  await browser("activate", first.id);
  const beforePipDock = hits.length;
  await pip("setTimeout(() => void window.openbot.browser.dockPictureInPicture(), 50); true");
  await until(() => evaluate("window.pipEvents.some(event => event.type === 'dock')"), "the floating renderer's dock event");
  await until(async () => !(await listTargets()).some(({ url }) => isPip(url)), "the floating renderer to close after docking");
  const returnedPage = await until(() => viewportHit(beforePipDock, sidebar.width, sidebar.height), "the restored main browser viewport");
  assert.equal(returnedPage.get("document"), inlinePage.get("document"));
  assert.equal(hits.filter(({ pathname }) => pathname === "/first").length, 1);

  await browser("picture-in-picture-open", pipBounds);
  const reopenedPip = await connectTarget(isPip, "the reopened floating browser renderer");
  await until(() => reopenedPip("Boolean(window.openbot?.browser?.hidePictureInPicture)"), "the floating close control");
  await reopenedPip("setTimeout(() => void window.openbot.browser.hidePictureInPicture(), 50); true");
  await until(() => evaluate("window.pipEvents.some(event => event.type === 'hide')"), "the floating renderer's hide event");
  await until(async () => !(await listTargets()).some(({ url }) => isPip(url)), "the hidden floating renderer to close");

  await browser("window-open", windowBounds);
  await connectTarget(isDetached, "the detached renderer before switching to PiP");
  await browser("picture-in-picture-open", pipBounds);
  await until(async () => !(await listTargets()).some(({ url }) => isDetached(url)), "the detached renderer to close when entering PiP");
  await connectTarget(isPip, "the floating renderer before closing from the main window");
  await browser("picture-in-picture-close");
  await until(async () => !(await listTargets()).some(({ url }) => isPip(url)), "the floating renderer to close on request");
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

  const shared = await browser("open", { url: `${origin}/first` });
  const named = await browser("open", { url: `${origin}/seed`, ownerThreadId: "named-thread", ownerAgentId: agent.id });
  await browser("navigate", { tabId: named.id, url: `${origin}/named#restored` });
  assert.equal(hits.find(({ pathname }) => pathname === "/named").headers.cookie, "session=isolated");
  await admin("update-browser-profile", { agentId: agent.id, profile: { kind: "agent" } });
  const own = await browser("open", { url: `${origin}/seed`, ownerAgentId: agent.id });
  await browser("activate", named.id);
  await stopApp();
  const count = hits.length;
  await startApp();
  const restored = await browser("get-display-state");
  assert.deepEqual(restored.tabs.map(({ id }) => id), [shared.id, named.id, own.id]);
  assert.equal(restored.activeTabId, named.id);
  assert.equal(restored.tabs[1].url, `${origin}/named#restored`);
  assert.equal(restored.tabs[1].ownerThreadId, "named-thread");
  assert.equal(restored.tabs[1].ownerAgentId, agent.id);
  assert.deepEqual(await admin("list-browser-tab-profiles", null), [
    { tabId: named.id, name: profile.name, hue: profile.hue },
    { tabId: own.id, name: null, hue: null },
  ]);
  assert(!hits.slice(count).some(({ pathname }) => ["/first", "/seed"].includes(pathname)), "Background restored tabs load on demand");
  await browser("set-visible", { visible: true, target: "main", bounds: { x: 510, y: 70, width: 640, height: 480 } });
  const restoredRequest = await until(() => hits.slice(count).find(({ pathname }) => pathname === "/named"), "the selected restored tab");
  assert.equal(restoredRequest.headers.cookie, "session=isolated");
  await until(() => hits.slice(count).find(({ url }) => url === "/storage?path=/named&value=isolated"), "restored local storage");
  await browser("set-visible", { visible: false });

  await admin("clear-browser-data", { agentId: agent.id });
  assert.deepEqual((await browser("list-tabs")).map(({ id }) => id), [shared.id, named.id]);
  const ownFresh = await browser("open", { url: `${origin}/own-cleared`, ownerAgentId: agent.id });
  assert.equal(hits.find(({ pathname }) => pathname === "/own-cleared").headers.cookie, undefined);
  await until(() => hits.find(({ url }) => url === "/storage?path=/own-cleared&value=null"), "cleared agent local storage");
  await browser("close", ownFresh.id);

  await admin("clear-browser-data", { profileId: profile.id });
  assert.deepEqual((await browser("list-tabs")).map(({ id }) => id), [shared.id]);
  await admin("update-browser-profile", { agentId: agent.id, profile: { kind: "profile", profileId: profile.id } });
  const fresh = await browser("open", { url: `${origin}/named-cleared`, ownerAgentId: agent.id });
  assert.equal(hits.find(({ pathname }) => pathname === "/named-cleared").headers.cookie, undefined);
  await until(() => hits.find(({ url }) => url === "/storage?path=/named-cleared&value=null"), "cleared profile local storage");
  await browser("navigate", { tabId: fresh.id, url: `${origin}/seed` });
  await admin("delete-browser-profile", profile.id);
  assert.deepEqual((await browser("list-tabs")).map(({ id }) => id), [shared.id]);
  assert.deepEqual(await admin("get-browser-profile", agent.id), { kind: "shared" });
  await assert.rejects(admin("clear-browser-data", { profileId: profile.id }), /no longer exists/);
  await browser("navigate", { tabId: shared.id, url: `${origin}/shared-kept` });
  assert.equal(hits.find(({ pathname }) => pathname === "/shared-kept").headers.cookie, "session=shared");
  console.log(`Browser IPC smoke passed with ${events.length} display events, including tab restoration and isolated data clearing.`);
} catch (error) {
  console.error(errors);
  throw error;
} finally {
  await stopApp();
  server.closeAllConnections();
  await new Promise((resolve) => server.close(resolve));
  await rm(home, { recursive: true, force: true, maxRetries: 8, retryDelay: 250 });
}
