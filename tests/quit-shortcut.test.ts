import { expect, test } from "bun:test";
import { installQuitShortcut } from "../ui/quit-shortcut";

function fixture(guarded: boolean) {
  const calls: string[] = [];
  const handlers = new Map<string, (event: KeyboardEvent) => void>();
  const target = {
    addEventListener(type: string, handler: (event: KeyboardEvent) => void) {
      handlers.set(type, handler);
    },
  };
  let clock = 5000;
  installQuitShortcut(target as unknown as Window, async (action) => {
    calls.push(action);
    return action === "show-hint" && guarded;
  }, () => clock);
  return {
    calls,
    advance(ms: number) { clock += ms; },
    input(type: string, override: Partial<KeyboardEvent> = {}) {
      let captured = false;
      handlers.get(type)?.({
        isTrusted: true,
        key: "q",
        code: "KeyQ",
        metaKey: true,
        preventDefault() { captured = true; },
        stopImmediatePropagation() {},
        ...override,
      } as KeyboardEvent);
      return captured;
    },
  };
}

test("a guarded quit exits only after a second press followed by release", async () => {
  const session = fixture(true);
  expect(session.input("keydown")).toBe(true);
  await Bun.sleep(0);
  session.input("keyup");
  expect(session.calls).toEqual(["show-hint"]);
  session.advance(400);
  session.input("keydown");
  expect(session.calls).toEqual(["show-hint", "hide-hint"]);
  session.input("keyup");
  expect(session.calls).toEqual(["show-hint", "hide-hint", "quit"]);
});

test("holding and releasing the guarded chord also exits", async () => {
  const session = fixture(true);
  session.input("keydown");
  await Bun.sleep(0);
  session.advance(1199);
  session.input("keydown", { repeat: true });
  expect(session.calls).toEqual(["show-hint"]);
  session.advance(40);
  session.input("keydown", { repeat: true });
  expect(session.calls).toEqual(["show-hint", "hide-hint"]);
  session.input("keyup");
  expect(session.calls.at(-1)).toBe("quit");
});

test("unguarded quick taps await the backend before quitting", async () => {
  const session = fixture(false);
  session.input("keydown");
  session.input("keyup");
  expect(session.calls).toEqual(["show-hint"]);
  await Bun.sleep(0);
  expect(session.calls).toEqual(["show-hint", "hide-hint", "quit"]);
});

test("a released or blurred guarded press clears its hint without quitting", async () => {
  const session = fixture(true);
  session.input("keydown");
  await Bun.sleep(0);
  session.input("blur");
  session.advance(1500);
  session.input("keydown", { repeat: true });
  await Bun.sleep(1250);
  expect(session.calls).toEqual(["show-hint", "hide-hint"]);
});

test("synthetic events and other modifier combinations cannot quit", () => {
  const session = fixture(true);
  expect(session.input("keydown", { isTrusted: false })).toBe(false);
  expect(session.input("keydown", { metaKey: false, ctrlKey: true })).toBe(false);
  expect(session.input("keydown", { key: "r" })).toBe(false);
  expect(session.calls).toEqual([]);
});
