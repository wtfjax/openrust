// OpenRust boot: install OpenBot's preload bridge (backed by Tauri) before
// OpenBot's original SolidJS interface starts (see entry.ts).
//
// Channels the Rust backend implements are answered by Rust. Channels not
// ported yet fall back to OpenBot's own in-memory preview backend
// (src/renderer/src/preview/mock-openbot.ts), started empty, so every screen
// of the original interface still opens.

import { invoke } from "@tauri-apps/api/core";
// OpenBot's original preload: builds window.openbot over ipcRenderer (Tauri).
import "@openbot-preload";

// Forward renderer errors to the Rust log so they show up in the terminal.
const report = (level: string, args: unknown[]) => {
  const text = args
    .map((a) => (a instanceof Error ? `${a.message}\n${a.stack ?? ""}` : typeof a === "string" ? a : safeJson(a)))
    .join(" ");
  void invoke("openrust_log", { level, text }).catch(() => {});
};
function safeJson(value: unknown): string {
  try {
    return JSON.stringify(value);
  } catch {
    return String(value);
  }
}
for (const level of ["error", "warn"] as const) {
  const original = console[level].bind(console);
  console[level] = (...args: unknown[]) => {
    original(...args);
    report(level, args);
  };
}
window.addEventListener("error", (e) => report("error", [e.error ?? e.message]));
window.addEventListener("unhandledrejection", (e) => report("error", ["unhandled rejection", e.reason]));


// OpenBot serves file preview pages at openbot-visual:// and chat attachments at
// openbot-attachment://. WebView2 reaches a custom protocol at http://<scheme>.localhost/, so
// iframes, images, media and fetch calls that load such an address get that one.
const LOCAL_PROTOCOL = /^openbot-(visual|attachment):\/\//u;
const localAddress = (value: string) => value.replace(LOCAL_PROTOCOL, "http://openbot-$1.localhost/");
if (navigator.userAgent.includes("Windows")) {
  for (const element of [HTMLIFrameElement, HTMLImageElement, HTMLMediaElement, HTMLSourceElement]) {
    const src = Object.getOwnPropertyDescriptor(element.prototype, "src");
    if (!src?.set || !src.get) continue;
    const set = src.set;
    Object.defineProperty(element.prototype, "src", {
      ...src,
      set(this: HTMLElement, value: string) {
        set.call(this, localAddress(String(value)));
      },
    });
  }
  const setAttribute = Element.prototype.setAttribute;
  Element.prototype.setAttribute = function (this: Element, name: string, value: string) {
    setAttribute.call(this, name, name.toLowerCase() === "src" ? localAddress(String(value)) : value);
  };
  const fetch = window.fetch.bind(window);
  window.fetch = (input: RequestInfo | URL, init?: RequestInit) =>
    fetch(typeof input === "string" || input instanceof URL ? localAddress(String(input)) : input, init);
}

// OpenBot's promo cards and prompts (mobile app, Chrome extension, OpenBot's
// Discord/X community, "star us on GitHub", "share on social media") point to
// OpenBot's own services and pages: keep them closed in OpenRust.
const closedPromos: Record<string, string> = {
  "openbot:chrome-extension-card-dismissed": "true",
  "openbot:mobile-app-card-dismissed": "true",
  "openbot:community-card-dismissed": "true",
  "openbot:github-star-prompt": "shown",
  "openbot:social-follow-prompt": JSON.stringify({
    shows: 99,
    lastShownAt: 0,
    done: true,
    localFirstSentAt: null,
    localSent: 0,
  }),
};
for (const [key, value] of Object.entries(closedPromos)) localStorage.setItem(key, value);

// OpenBot's preview backend (2 MB) is loaded only the first time a channel
// that is not ported to Rust yet is used (never at startup).
const NOT_PORTED = "OpenRust ainda não implementa";
type Fn = (...a: unknown[]) => unknown;
let fallbackPromise: Promise<Record<string, unknown>> | null = null;
let fallbackLoaded: Record<string, unknown> | null = null;
const fallbackApi = (): Promise<Record<string, unknown>> =>
  (fallbackPromise ??= loadFallback().then((api) => {
    fallbackLoaded = api;
    for (const attach of pendingSubscriptions) attach(api);
    pendingSubscriptions.clear();
    return api;
  }));
// Event subscriptions made before the preview backend loads, attached once it does.
const pendingSubscriptions = new Set<(api: Record<string, unknown>) => void>();
const loadFallback = (): Promise<Record<string, unknown>> => import("@openbot-mock").then(
  ({ createMockOpenBot }) =>
    createMockOpenBot({
      agents: [],
      snapshots: {},
      queues: {},
      tasks: {},
      taskConversations: {},
      pinnedMessages: {},
      taskUnread: {},
      memories: {},
      tables: [],
      routines: {},
      routineRuns: {},
      workflows: [],
      customProviders: [],
      conversationReads: {},
      channels: [],
      // No sample team, account or remote sessions.
      servers: [],
      directThreads: [],
      directSnapshots: {},
      teamMembers: [],
      invites: [],
      sessions: [],
      remoteDesktopSessions: [],
      ownerTransfers: {},
      incomingOwnerTransfers: [],
      authState: {
        status: "signed_in",
        user: { id: "local", email: "", name: null, avatarUrl: null, analyticsEnabled: false },
      },
      usage: { limits: [] },
      models: [],
      setupState: { completed: true, preferredProvider: "claude", preferredModel: null },
    }).api as unknown as Record<string, unknown>,
);

function mockAt(api: Record<string, unknown>, keys: string[]): Fn | undefined {
  let node: unknown = api;
  for (const key of keys) node = node && typeof node === "object" ? (node as Record<string, unknown>)[key] : undefined;
  return typeof node === "function" ? (node as Fn) : undefined;
}

const fallbackCalls = new Set<string>();
function combine(real: unknown, keys: string[]): unknown {
  const path = ["openbot", ...keys].join(".");
  if (typeof real === "function") {
    const viaMock = async (args: unknown[]) => {
      const mock = mockAt(await fallbackApi(), keys);
      if (!mock) throw new Error(`${NOT_PORTED} ${path}`);
      if (!fallbackCalls.has(path)) {
        fallbackCalls.add(path);
        void invoke("openrust_log", { level: "fallback", text: path }).catch(() => {});
      }
      return mock(...args);
    };
    return (...args: unknown[]) => {
      let result: unknown;
      try {
        result = (real as Fn)(...args);
      } catch (error) {
        return viaMock(args).catch(() => {
          throw error;
        });
      }
      if (result instanceof Promise) {
        return result.catch((error: unknown) => {
          if (String(error).includes(NOT_PORTED)) return viaMock(args);
          throw error;
        });
      }
      // Event subscriptions return an unsubscribe function: listen on both.
      if (typeof result === "function") {
        if (keys[0] === "providerRuntimes") return result;
        let other: unknown;
        const attach = (api: Record<string, unknown>) => {
          const mock = mockAt(api, keys);
          if (!mock) return;
          try {
            other = mock(...args);
          } catch {
            other = undefined;
          }
        };
        if (fallbackLoaded) attach(fallbackLoaded);
        else pendingSubscriptions.add(attach);
        return () => {
          pendingSubscriptions.delete(attach);
          (result as () => void)();
          if (typeof other === "function") (other as () => void)();
        };
      }
      return result;
    };
  }
  if (real && typeof real === "object" && !Array.isArray(real)) {
    const out: Record<string, unknown> = {};
    for (const key of Object.keys(real)) out[key] = combine((real as Record<string, unknown>)[key], [...keys, key]);
    return out;
  }
  return real;
}

const w = window as unknown as Record<string, unknown>;
w.openbot = combine(w.openbot, []);
