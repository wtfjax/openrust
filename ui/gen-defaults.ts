// Build step: asks OpenBot's own preview backend (started empty, like the
// app's fallback) for the values its startup channels return, so the Rust
// backend answers with exactly OpenBot's defaults. Output: ui/defaults.json
// (embedded into the Rust binary).
const store = new Map<string, string>();
Object.assign(globalThis, {
  window: globalThis,
  localStorage: { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => store.set(k, v), removeItem: (k: string) => store.delete(k) },
  matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
});
const { createMockOpenBot } = await import("../upstream/src/renderer/src/preview/mock-openbot.ts");
// Per-agent answers are templates: Rust puts the real agent id in place of AGENT.
const AGENT = "__AGENT__";
const api = createMockOpenBot({ agents: [], snapshots: {}, queues: {}, channels: [], servers: [], customProviders: [], tasks: {}, routines: {} }).api as Record<string, any>;
const out: Record<string, unknown> = {};
const calls: [string, () => Promise<unknown>][] = [
  ["app:get-setup-state", () => api.getSetupState()],
  ["app:get-agent-defaults", () => api.getAgentDefaults()],
  ["app:get-agent-memory-limit", () => api.getAgentMemoryLimitPreference()],
  ["app:get-analytics-preference", () => api.getAnalyticsPreference()],
  ["app:get-appearance-preference", () => api.getAppAppearancePreference()],
  ["app:get-approval-automation", () => api.getApprovalAutomation()],
  ["app:get-behavior-preference", () => api.getAppBehaviorPreference()],
  ["app:get-busy-message-mode", () => api.getBusyMessageModePreference()],
  ["app:get-chat-windows", () => api.getChatWindows()],
  ["app:get-external-link-preference", () => api.getExternalLinkPreference()],
  ["app:get-interface-size-preference", () => api.getAppInterfaceSizePreference()],
  ["app:get-language-preference", () => api.getAppLanguagePreference()],
  ["app:get-logo-color-preference", () => api.getAppLogoColorPreference()],
  ["app:get-remote-session-reuse", () => api.getRemoteSessionReusePreference()],
  ["dynamic-island:get-preference", () => api.dynamicIsland.getPreference()],
  ["dynamic-island:get-built-in-display-geometry", () => api.dynamicIsland.getBuiltInDisplayGeometry()],
  ["notifications:get-preference", () => api.notifications.getPreference()],
  ["update:get-preference", () => api.update.getPreference()],
  ["agent:get-sidebar-layout", () => api.agent.getSidebarLayout()],
  ["browser:get-control-state", () => api.browser.getControlState()],
  ["browser:get-display-state", () => api.browser.getDisplayState()],
  ["github-connector:status", () => api.githubConnector.status()],
  ["onepassword-connector:status", () => api.onePasswordConnector.status()],
  ["bitwarden-connector:status", () => api.bitwardenConnector.status()],
  ["password-managers:list", () => api.passwordManagers.list()],
  ["provider-runtimes:get-status", () => api.providerRuntimes.getStatus()],
  ["host-admin:get-remote-chat-content", () => api.hostAdmin.getRemoteChatContent()],
  ["custom-providers:list", () => api.customProviders.list()],
  ["agent:channels:list", () => api.agent.listChannels()],
  ["agent:list-active-queues", () => api.agent.listActiveQueues([AGENT])],
  ["agent:list-waits", () => api.agent.listWaits(AGENT)],
  ["agent:list-pinned-messages", () => api.agent.listPinnedMessages(AGENT)],
  ["agent:tasks:list", () => api.agent.listTasks(AGENT)],
  ["agent:tasks:reads", () => api.agent.listTaskReads(AGENT)],
  ["agent:list-routines", () => api.agent.listRoutines(AGENT)],
  ["servers:get-presence-for", () => api.servers.getPresenceFor("local")],
];
for (const [channel, call] of calls) {
  try {
    out[channel] = await call();
  } catch (error) {
    console.error(`skip ${channel}: ${String(error)}`);
  }
}
// OpenRust differences: no analytics, no sample browser tabs, GPU off by
// default (the "Use GPU" setting turns it back on).
out["app:get-analytics-preference"] = { enabled: false };
out["browser:get-control-state"] = { sessions: [] };
out["browser:get-display-state"] = { tabs: [], activeTabId: null };
const behavior = out["app:get-behavior-preference"] as Record<string, unknown> | undefined;
if (behavior) Object.assign(behavior, { useGpu: false, useGpuAtStart: false });
out["servers:get-presence-for"] = { serverId: "local", updatedAt: new Date(0).toISOString(), members: [] };
const setup = out["app:get-setup-state"] as Record<string, unknown> | undefined;
if (setup) setup.preferredProvider = "claude";

await Bun.write(new URL("./defaults.json", import.meta.url), JSON.stringify(out, null, 2));
console.log(`wrote ${Object.keys(out).length} defaults`);
process.exit(0);
