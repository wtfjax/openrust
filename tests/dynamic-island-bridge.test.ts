import { expect, mock, test } from "bun:test";

test("the private overlay receives its event and keeps it over an older initial reply", async () => {
  const stale = Promise.withResolvers<unknown>();
  const invoke = mock((_command: string, _request: { channel: string; args: unknown[] }) => stale.promise);
  const listen = mock(() => Promise.resolve(() => {}));
  mock.module("@tauri-apps/api/core", () => ({ invoke }));
  mock.module("@tauri-apps/api/webview", () => ({
    getCurrentWebview: () => ({ label: "dynamic-island-fixture", listen }),
  }));
  mock.module("@openbot-browser-dock-contract", () => ({
    isBrowserDockAction: () => false,
    isBrowserDockFrame: () => false,
    isBrowserDockPresentation: () => false,
  }));
  mock.module("@openbot-agent-dock-contract", () => ({ isAgentDockPresentation: () => false }));

  const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  const window = new EventTarget();
  Object.defineProperty(globalThis, "window", { value: window, configurable: true });
  try {
    const { agentDockEventAllowed, dynamicIslandEventAllowed, ipcRenderer, orderedIpcQueue } = await import("../ui/electron-shim");
    const initial = ipcRenderer.invoke("dynamic-island:get-presentation");
    const notices = mock(() => {});
    ipcRenderer.on("dynamic-island:presentation", notices);
    const latest = { serverId: "local", mode: "working", working: [] };
    window.dispatchEvent(new CustomEvent("openrust-dynamic-island-event", {
      detail: { channel: "dynamic-island:presentation", value: latest },
    }));
    const geometry = mock(() => {});
    const actions = mock(() => {});
    ipcRenderer.on("dynamic-island:geometry", geometry);
    ipcRenderer.on("dynamic-island:action", actions);
    window.dispatchEvent(new CustomEvent("openrust-dynamic-island-event", {
      detail: { channel: "dynamic-island:geometry", value: null },
    }));
    window.dispatchEvent(new CustomEvent("openrust-dynamic-island-event", {
      detail: { channel: "dynamic-island:action", value: { type: "open-app" } },
    }));
    stale.resolve({ serverId: "local", mode: "idle" });
    expect(await initial).toEqual(latest);
    expect(notices).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("openbot_ipc", { channel: "dynamic-island:get-presentation", args: [] });
    expect(listen).not.toHaveBeenCalled();
    expect(geometry).toHaveBeenCalledWith({ sender: null }, null);
    expect(actions).not.toHaveBeenCalled();
    expect(dynamicIslandEventAllowed("main", "dynamic-island:action", "private")).toBe(true);
    expect(dynamicIslandEventAllowed("main", "dynamic-island:action", "public")).toBe(false);
    expect(dynamicIslandEventAllowed("chat-fixture", "dynamic-island:action", "private")).toBe(false);
    expect(dynamicIslandEventAllowed("main", "dynamic-island:geometry", "private")).toBe(false);
    expect(dynamicIslandEventAllowed("main", "dynamic-island:geometry", "public")).toBe(false);
    expect(orderedIpcQueue("browser:picture-in-picture-open", false)).toBe("browser:picture-in-picture");
    expect(orderedIpcQueue("browser:picture-in-picture-close", false)).toBe("browser:picture-in-picture");
    expect(orderedIpcQueue("browser-dock:perform-action", false)).toBe("browser-dock:perform-action");
    expect(orderedIpcQueue("dynamic-island:set-interactive", false)).toBe("dynamic-island:set-interactive");
    expect(orderedIpcQueue("dynamic-island:set-interactive", true)).toBe("dynamic-island:set-input-region");
    expect(orderedIpcQueue("dynamic-island:set-preference", false)).toBe("dynamic-island:publish-presentation");
    expect(orderedIpcQueue("agent-dock:set-interactive", false, true)).toBe("agent-dock:set-input-region");
    expect(agentDockEventAllowed("agent-dock-fixture", "agent-dock:presentation", "private")).toBe(true);
    expect(agentDockEventAllowed("agent-dock-fixture", "agent-dock:presentation", "public")).toBe(false);
    expect(agentDockEventAllowed("dynamic-island-fixture", "agent-dock:presentation", "private")).toBe(false);
    expect(agentDockEventAllowed("agent-dock-fixture", "agent-dock:close-chat", "private")).toBe(true);
    expect(agentDockEventAllowed("agent-dock-fixture", "agent-dock:action", "private")).toBe(false);
    expect(agentDockEventAllowed("main", "agent-dock:action", "private")).toBe(true);
    expect(agentDockEventAllowed("main", "agent-dock:action", "public")).toBe(false);
    expect(agentDockEventAllowed("main", "agent-dock:moved", "private")).toBe(true);
    expect(agentDockEventAllowed("main", "agent-dock:moved", "public")).toBe(false);
    expect(agentDockEventAllowed("agent-dock-fixture", "agent-dock:moved", "private")).toBe(false);
    expect(agentDockEventAllowed("chat-fixture", "agent-dock:moved", "private")).toBe(false);

    const started = Promise.withResolvers<void>();
    const release = Promise.withResolvers<void>();
    invoke.mockImplementation((_command, request) => {
      if (request.channel === "dynamic-island:set-input-region") {
        started.resolve();
        return release.promise;
      }
      return Promise.resolve(null);
    });
    const region = ipcRenderer.invoke("dynamic-island:set-input-region", [{ x: 0, y: 0, width: 12, height: 10 }]);
    const focus = ipcRenderer.invoke("dynamic-island:set-interactive", { interactive: true, keyboard: true });
    const action = ipcRenderer.invoke("dynamic-island:perform-action", { type: "open-app" });
    await started.promise;
    expect(invoke.mock.calls.map(([, request]) => request.channel)).toEqual([
      "dynamic-island:get-presentation", "dynamic-island:set-input-region",
    ]);
    release.resolve();
    await Promise.all([region, focus, action]);
    expect(invoke.mock.calls.map(([, request]) => request.channel)).toEqual([
      "dynamic-island:get-presentation", "dynamic-island:set-input-region",
      "dynamic-island:set-interactive", "dynamic-island:perform-action",
    ]);

    const beganDrag = Promise.withResolvers<void>();
    const finishStart = Promise.withResolvers<void>();
    const phases: unknown[] = [];
    invoke.mockImplementation((_command, { args }) => {
      phases.push(args[0]);
      if (args[0] === "start") {
        beganDrag.resolve();
        return finishStart.promise;
      }
      return Promise.resolve(null);
    });
    const drag = ["start", "move", "end"].map((phase) => ipcRenderer.invoke("agent-dock:drag", phase));
    await beganDrag.promise;
    expect(phases).toEqual(["start"]);
    finishStart.resolve();
    await Promise.all(drag);
    expect(phases).toEqual(["start", "move", "end"]);
  } finally {
    if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow);
    else Reflect.deleteProperty(globalThis, "window");
    mock.restore();
  }
});
