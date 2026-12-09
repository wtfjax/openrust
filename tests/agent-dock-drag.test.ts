import { expect, mock, test } from "bun:test";
import { resolve } from "node:path";

const upstream = process.env.OPENRUST_UPSTREAM ?? resolve(import.meta.dir, "../upstream");
const { isAgentDockDragPhase, isAgentDockOffset } = await import(resolve(upstream, "packages/contracts/src/ipc-agent-dock.ts"));
const moved = {
  displayId: 41,
  offset: 0.75,
  bounds: { x: -2560, y: -1440, width: 2560, height: 1440 },
};

test("the pinned Agent Dock contract accepts Windows drag phases and saved monitor geometry", () => {
  for (const phase of ["start", "move", "end"]) expect(isAgentDockDragPhase(phase)).toBe(true);
  expect(isAgentDockDragPhase("cancel")).toBe(false);
  expect(isAgentDockOffset(moved)).toBe(true);
  expect(isAgentDockOffset({ displayId: moved.displayId, offset: moved.offset })).toBe(true);
  expect(isAgentDockOffset({ ...moved, offset: 1.1 })).toBe(false);
});

test("the original preference writer saves and reloads only the moved monitor's offset", async () => {
  const key = "openbot:agent-dock-preference";
  const other = { displayId: 42, offset: 0.25 };
  const initial = { offsets: [{ displayId: moved.displayId, offset: 0.5 }, other] };
  const storage = new Map([[key, JSON.stringify(initial)]]);
  const window = Object.assign(new EventTarget(), {
    localStorage: {
      getItem: (name: string) => storage.get(name) ?? null,
      setItem: (name: string, value: string) => storage.set(name, value),
    },
  });
  const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "window", { value: window, configurable: true });
  mock.module("@openbot/ui/features/agent-dock/AgentDock", () => ({ agentDockSeatKey: () => "" }));
  try {
    const { saveAgentDockOffset, useAgentDockPreference } = await import(
      resolve(upstream, "src/renderer/src/features/agent-dock/agent-dock-preference.ts")
    );
    expect(useAgentDockPreference()().offsets).toEqual(initial.offsets);
    saveAgentDockOffset(moved);
    const saved = storage.get(key)!;
    expect(JSON.parse(saved).offsets).toEqual([other, moved]);

    storage.set(key, JSON.stringify(initial));
    window.dispatchEvent(Object.assign(new Event("storage"), { key }));
    expect(useAgentDockPreference()().offsets).toEqual(initial.offsets);
    storage.set(key, saved);
    window.dispatchEvent(Object.assign(new Event("storage"), { key }));
    expect(useAgentDockPreference()().offsets).toEqual([other, moved]);
  } finally {
    if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow);
    else Reflect.deleteProperty(globalThis, "window");
    mock.restore();
  }
});
