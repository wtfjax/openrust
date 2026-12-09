import { expect, mock, test } from "bun:test";
import { resolve } from "node:path";
import { agentDockSeatLimits } from "../ui/agent-dock-seats";

const upstream = process.env.OPENRUST_UPSTREAM ?? resolve(import.meta.dir, "../upstream");
const { AGENT_DOCK_LIMITS, isAgentDockAction, isAgentDockDragPhase, isAgentDockOffset } = await import(
  resolve(upstream, "packages/contracts/src/ipc-agent-dock.ts")
);
const hostPath = resolve(upstream, "src/renderer/src/features/agent-dock/AgentDockHost.tsx");
const host = agentDockSeatLimits().transform(await Bun.file(hostPath).text(), hostPath)!.code;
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

test("the seat guard applies only to the pinned native renderer actions", () => {
  const transform = agentDockSeatLimits().transform;
  expect(transform("", "other/feature.tsx")).toBeNull();
  expect(() => transform("", hostPath)).toThrow();
  expect(host).toContain('if (action.serverId !== props.serverId) return;');
  expect(host).toContain("if (dock.canPinSeat(action.seat)) dock.add(action.seat);");
  expect(host).toContain("if (dock.canPinSeat(action.seat)) dock.move(action.seat, action.before);");
  expect(host).toContain("dock.remove(action.seat);");
  expect(new Bun.Transpiler({ loader: "tsx" }).transformSync(host)).toContain("canPinSeat");
});

type Seat = { kind: "agent" | "channel"; id: string };
type SeatAction = { type: "add" | "remove" | "move"; serverId: string; seat: Seat; before?: Seat | null };

function fixtureSeatEditor(
  read: (serverId: string) => Seat[],
  write: (serverId: string, seats: Seat[]) => void,
  temporary: readonly Seat[],
) {
  const methods = host.slice(host.indexOf("    canPinSeat("), host.indexOf("    async respondToApproval("));
  const handlers = host.slice(host.indexOf('        case "add":'), host.indexOf('        case "open-agent":'));
  const source = `
    function editor(read, write, temporaryRefs, AGENT_DOCK_LIMITS) {
      const serverId = "local";
      const props = { serverId };
      const seatRefs = () => read(serverId);
      const saveSeats = (seats) => write(serverId, seats);
      const seated = (seat) => seatRefs().some((item) => item.kind === seat.kind && item.id === seat.id);
      const dock = { ${methods} };
      return (action) => {
        if (action.serverId !== props.serverId) return;
        switch (action.type) { ${handlers} }
      };
    }
  `;
  const compiled = new Bun.Transpiler({ loader: "ts" }).transformSync(source);
  const create = new Function(`${compiled}\nreturn editor;`)();
  return create(read, write, () => temporary, AGENT_DOCK_LIMITS) as (action: SeatAction) => void;
}

test("the original preference writer preserves monitor and server scope and legacy seats", async () => {
  const key = "openbot:agent-dock-preference";
  const localSeats = "openbot:agent-dock:local";
  const remoteSeats = "openbot:agent-dock:remote";
  const other = { displayId: 42, offset: 0.25 };
  const initial = { offsets: [{ displayId: moved.displayId, offset: 0.5 }, other] };
  const storage = new Map([
    [key, JSON.stringify(initial)],
    [localSeats, JSON.stringify(["shared", { channel: "shared" }, "hidden-legacy", "old"])],
    [remoteSeats, JSON.stringify(["remote-only", { channel: "shared" }])],
  ]);
  const window = Object.assign(new EventTarget(), {
    localStorage: {
      getItem: (name: string) => storage.get(name) ?? null,
      setItem: (name: string, value: string) => storage.set(name, value),
    },
  });
  const previousWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "window", { value: window, configurable: true });
  mock.module("@openbot/ui/features/agent-dock/AgentDock", () => ({
    agentDockSeatKey: (seat: Seat) => `${seat.kind}:${seat.id}`,
  }));
  try {
    const { saveAgentDockOffset, useAgentDockPreference, agentDockSeats, setAgentDockSeats } = await import(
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

    const agent = (id: string): Seat => ({ kind: "agent", id });
    const channel = (id: string): Seat => ({ kind: "channel", id });
    const read = (serverId: string) => agentDockSeats(serverId, () => [], new Set()) as Seat[];
    const edit = fixtureSeatEditor(read, setAgentDockSeats, [agent("temporary")]);
    const act = (type: SeatAction["type"], seat: Seat, before?: Seat | null, serverId = "local") => {
      const action = { type, seat, serverId, ...(before !== undefined && { before }) };
      expect(isAgentDockAction(action)).toBe(true);
      edit(action);
    };
    const savedRemote = storage.get(remoteSeats);
    act("remove", channel("shared"));
    act("add", channel("new"));
    act("add", channel("new"));
    act("move", agent("temporary"), agent("old"));
    act("move", agent("shared"), null);
    act("remove", agent("remote-only"), undefined, "remote");
    expect(JSON.parse(storage.get(localSeats)!)).toEqual([
      "hidden-legacy", "temporary", "old", { channel: "new" }, "shared",
    ]);
    expect(storage.get(remoteSeats)).toBe(savedRemote);

    const legacyAtCapacity = Array.from({ length: AGENT_DOCK_LIMITS.seats + 1 }, (_, i) => `legacy-${i}`);
    storage.set(localSeats, JSON.stringify(legacyAtCapacity));
    act("add", channel("new"));
    act("move", agent("temporary"), null);
    expect(read("local")).toEqual(legacyAtCapacity.map(agent));
    act("move", agent("legacy-0"), null);
    act("remove", agent("legacy-1"));
    expect(read("local")).toEqual([...legacyAtCapacity.slice(2), "legacy-0"].map(agent));
    act("remove", agent("legacy-2"));
    act("add", channel("new"));
    act("add", agent("after-capacity"));
    expect(read("local")).toHaveLength(AGENT_DOCK_LIMITS.seats);
    expect(read("local").at(-1)).toEqual(channel("new"));
    expect(storage.get(remoteSeats)).toBe(savedRemote);
  } finally {
    if (previousWindow) Object.defineProperty(globalThis, "window", previousWindow);
    else Reflect.deleteProperty(globalThis, "window");
    mock.restore();
  }
});
