// OpenRust: drop-in replacement for the `electron` module used by OpenBot's
// preload (src/preload/index.ts). Every `ipcRenderer.invoke(channel, ...)`
// becomes a Tauri command handled by the Rust backend, and backend events are
// delivered to `ipcRenderer.on(channel, ...)` listeners.

import { invoke } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { isBrowserDockAction, isBrowserDockFrame, isBrowserDockPresentation } from "@openbot-browser-dock-contract";
import { isAgentDockPresentation } from "@openbot-agent-dock-contract";
import { installQuitShortcut } from "./quit-shortcut";

type Handler = (event: unknown, value: unknown) => void;
type BackendEvent = { channel: string; value: unknown };

const listeners = new Map<string, Set<Handler>>();
const fakeEvent = { sender: null };
// Bounds updates and hide requests come from the same renderer but the command
// workers can run out of order. Keep transitions in the order Solid sent them.
const ordered = new Map([
  "browser:set-visible",
  "browser:window-model-publish",
  "browser-dock:publish-presentation",
  "browser-dock:perform-action",
  "browser:picture-in-picture",
  "dynamic-island:publish-presentation",
  "dynamic-island:set-input-region",
  "agent-dock:publish-presentation",
  "agent-dock:set-input-region",
  "agent-dock:drag",
].map((channel) => [channel, Promise.resolve()] as const));

export function orderedIpcQueue(channel: string, islandHelper: boolean, agentDockHelper = false): string {
  if (channel === "browser:picture-in-picture-open" || channel === "browser:picture-in-picture-close") {
    return "browser:picture-in-picture";
  }
  if (channel === "dynamic-island:set-preference") return "dynamic-island:publish-presentation";
  if (islandHelper && (channel === "dynamic-island:set-interactive" || channel === "dynamic-island:perform-action")) {
    return "dynamic-island:set-input-region";
  }
  if (agentDockHelper && (channel === "agent-dock:set-interactive" || channel === "agent-dock:set-extent" || channel === "agent-dock:perform-action")) {
    return "agent-dock:set-input-region";
  }
  return channel;
}

function deliver({ payload }: { payload: BackendEvent }) {
  const set = listeners.get(payload.channel);
  if (!set) return;
  const value = decodeBytes(payload.value);
  for (const handler of [...set]) {
    try {
      handler(fakeEvent, value);
    } catch (error) {
      const kind = (value as { event?: { type?: unknown } } | null)?.event?.type ?? "";
      console.error(`[openrust] listener for ${payload.channel} ${String(kind)} failed`, error);
    }
  }
}

const webview = getCurrentWebview();
const browserHelper = /^(browser-window|browser-dock|browser-pip)-/.test(webview.label);
const islandHelper = webview.label.startsWith("dynamic-island-");
const agentDockHelper = webview.label.startsWith("agent-dock-");
if (/^(chat|email|dashboard)-/.test(webview.label)) {
  // WebView2 can close the child view without closing its native window.
  window.close = () => {
    void invoke("close_secondary_window").catch((error) => console.warn("[openrust] Could not close the window", error));
  };
}
if (browserHelper) {
  window.addEventListener("openrust-browser-renderer-event", (event) => deliver({ payload: (event as CustomEvent).detail }));
}
const islandSnapshots = new Map<string, BackendEvent>();
const islandSnapshotEvents = new Map([
  ["dynamic-island:get-presentation", "dynamic-island:presentation"],
  ["dynamic-island:get-preference", "dynamic-island:preference"],
]);
export function dynamicIslandEventAllowed(renderer: string, channel: string, source: "private" | "public"): boolean {
  const overlay = renderer.startsWith("dynamic-island-");
  if (channel === "dynamic-island:action") return source === "private" && renderer === "main";
  if (channel === "dynamic-island:geometry" || channel === "dynamic-island:presentation") {
    return source === "private" && overlay;
  }
  return source === "public" || (overlay && channel === "dynamic-island:preference");
}
if (islandHelper || webview.label === "main") {
  window.addEventListener("openrust-dynamic-island-event", (event) => {
    const payload: BackendEvent = (event as CustomEvent).detail;
    if (!dynamicIslandEventAllowed(webview.label, payload.channel, "private")) return;
    if (payload.channel === "dynamic-island:presentation" || payload.channel === "dynamic-island:preference") {
      islandSnapshots.set(payload.channel, payload);
    }
    deliver({ payload });
  });
}
let dockSnapshot: BackendEvent | undefined;
export function agentDockEventAllowed(renderer: string, channel: string, source: "private" | "public"): boolean {
  if (source === "public") return !channel.startsWith("agent-dock:");
  if (channel === "agent-dock:action" || channel === "agent-dock:moved") return renderer === "main";
  return renderer.startsWith("agent-dock-") && (channel === "agent-dock:presentation" || channel === "agent-dock:close-chat");
}
if (agentDockHelper || webview.label === "main") {
  window.addEventListener("openrust-agent-dock-event", (event) => {
    const payload: BackendEvent = (event as CustomEvent).detail;
    if (!agentDockEventAllowed(webview.label, payload.channel, "private")) return;
    if (payload.channel === "agent-dock:presentation") dockSnapshot = payload;
    deliver({ payload });
  });
}
const eventBridge = browserHelper || islandHelper || agentDockHelper ? Promise.resolve() : webview.listen<BackendEvent>("openbot-ipc", (event) => {
  const channel = event.payload.channel;
  if (dynamicIslandEventAllowed(webview.label, channel, "public") && agentDockEventAllowed(webview.label, channel, "public")) deliver(event);
});
const terminalEvents = webview.label === "main"
  ? webview.listen<BackendEvent>("openrust-terminal", deliver)
  : Promise.resolve();

if (!browserHelper && navigator.platform.startsWith("Mac")) {
  installQuitShortcut(window, (action) => eventBridge.then(() => invoke<boolean>("quit_shortcut", { action })));
}

// Set __OPENRUST_IPC_DEBUG__ = true in the console to log failed channels
// (unported channels fail by design and fall back, so it is off by default).
const debug = () => (globalThis as { __OPENRUST_IPC_DEBUG__?: boolean }).__OPENRUST_IPC_DEBUG__ === true;

// Electron's structured clone carries Uint8Array (avatar pictures, attachments);
// Tauri's JSON does not, so bytes travel as { __openrustBytes: base64 }.
function base64(bytes: Uint8Array): string {
  let text = "";
  for (let i = 0; i < bytes.length; i += 0x8000) {
    text += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(text);
}

function encodeBytes(value: unknown): unknown {
  if (value instanceof Uint8Array) return { __openrustBytes: base64(value) };
  if (value instanceof ArrayBuffer) return { __openrustBytes: base64(new Uint8Array(value)) };
  if (Array.isArray(value)) return value.map(encodeBytes);
  if (value !== null && typeof value === "object" && Object.getPrototypeOf(value) === Object.prototype) {
    return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, encodeBytes(item)]));
  }
  return value;
}

function fromBase64(text: string): Uint8Array {
  const binary = atob(text);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

// The way back: { __openrustBytes } from Rust (file previews) becomes a Uint8Array again.
function decodeBytes(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(decodeBytes);
  if (value !== null && typeof value === "object" && Object.getPrototypeOf(value) === Object.prototype) {
    const record = value as Record<string, unknown>;
    const keys = Object.keys(record);
    if (keys.length === 1 && typeof record.__openrustBytes === "string") return fromBase64(record.__openrustBytes);
    for (const key of keys) record[key] = decodeBytes(record[key]);
  }
  return value;
}

// The asynchronous Tauri dispatcher can finish adjacent keystrokes and resizes in either order.
const terminalCalls = new Map<string, Promise<void>>();
function invokeBackend(channel: string, args: unknown[]): Promise<unknown> {
  const send = async () => {
    if (channel === "browser-dock:publish-presentation" && args[0] !== null && !isBrowserDockPresentation(args[0]))
      throw new Error("Invalid browser dock presentation.");
    if (channel === "browser-dock:perform-action" && !isBrowserDockAction(args[0]))
      throw new Error("Invalid browser dock action.");
    if (channel === "browser-dock:set-frame" && !isBrowserDockFrame(args[0]))
      throw new Error("Invalid browser dock frame.");
    if (channel === "agent-dock:publish-presentation" && args[0] !== null && !isAgentDockPresentation(args[0]))
      throw new Error("Invalid agent dock presentation.");
    return invoke("openbot_ipc", { channel, args: args.map(encodeBytes) });
  };
  const queue = orderedIpcQueue(channel, islandHelper, agentDockHelper);
  const previous = ordered.get(queue);
  if (previous) {
    const request = previous.then(send);
    ordered.set(queue, request.then(() => {}, () => {}));
    return request;
  }
  const agentId = (args[0] as { agentId?: unknown } | null | undefined)?.agentId;
  if (!channel.startsWith("terminal:") || typeof agentId !== "string") return send();

  const request = (terminalCalls.get(agentId) ?? terminalEvents).then(send);
  const tail = request.then(() => {}, () => {});
  terminalCalls.set(agentId, tail);
  void tail.then(() => {
    if (terminalCalls.get(agentId) === tail) terminalCalls.delete(agentId);
  });
  return request;
}

export const ipcRenderer = {
  invoke(channel: string, ...args: unknown[]): Promise<unknown> {
    const snapshotChannel = islandHelper ? islandSnapshotEvents.get(channel) : undefined;
    const dockRead = agentDockHelper && channel === "agent-dock:get-presentation";
    const snapshot = () => dockRead ? dockSnapshot : snapshotChannel ? islandSnapshots.get(snapshotChannel) : undefined;
    const before = snapshot();
    const call = () => invokeBackend(channel, args);
    const waitsForEvents = channel === "app:get-chat-windows" ||
      channel === "agent-templates:take-pending-link" ||
      channel === "marketplace:take-pending-listing" ||
      channel === "plugins:take-pending-listing";
    const request = waitsForEvents ? eventBridge.then(call) : call();
    return request.then((value) => {
      const after = snapshot();
      return after && after !== before ? after.value : decodeBytes(value);
    }, (error: unknown) => {
      if (debug()) console.warn(`[openrust] ${channel} failed:`, error);
      throw new Error(typeof error === "string" ? error : String(error));
    });
  },
  on(channel: string, handler: Handler) {
    let set = listeners.get(channel);
    if (!set) listeners.set(channel, (set = new Set()));
    set.add(handler);
    return ipcRenderer;
  },
  removeListener(channel: string, handler: Handler) {
    listeners.get(channel)?.delete(handler);
    return ipcRenderer;
  },
  send(channel: string, ...args: unknown[]) {
    void ipcRenderer.invoke(channel, ...args).catch(() => {});
  },
};

export const contextBridge = {
  exposeInMainWorld(name: string, api: unknown) {
    (window as unknown as Record<string, unknown>)[name] = api;
  },
};

// Paths of files dropped or picked in the page. Tauri delivers native drop
// paths through its own drag-drop event; see entry.ts.
const filePaths = new WeakMap<object, string>();
export const webUtils = {
  getPathForFile(file: object): string {
    return filePaths.get(file) ?? (file as { path?: string }).path ?? "";
  },
  rememberPath(file: object, path: string) {
    filePaths.set(file, path);
  },
};

export default { ipcRenderer, contextBridge, webUtils };
