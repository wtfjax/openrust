import { expect, test } from "bun:test";
import { resolve } from "node:path";
import fixture from "./fixtures/dynamic-island.json";
import actions from "./fixtures/dynamic-island-actions.json";
import overlayActions from "./fixtures/overlay-local-actions.json";

const upstream = process.env.OPENRUST_UPSTREAM ?? resolve(import.meta.dir, "../upstream");
const { isDynamicIslandAction, isDynamicIslandPresentation } = await import(resolve(upstream, "packages/contracts/src/ipc-dynamic-island.ts"));
const { decodeDynamicIslandGeometry } = await import(resolve(upstream, "src/preload/dynamic-island-decoding.ts"));

test("the pinned renderer accepts the seven presentation fixtures", () => {
  const presentations = structuredClone(fixture.presentations);
  for (const presentation of presentations) {
    if (presentation.working) Object.assign(presentation.working[0], { agent: fixture.agent });
    if (presentation.message) Object.assign(presentation.message, { agent: fixture.agent });
    if (presentation.item) Object.assign(presentation.item, { agent: fixture.agent });
    expect(isDynamicIslandPresentation(presentation)).toBe(true);
  }
  const message = presentations.find((presentation) => presentation.mode === "message");
  expect(isDynamicIslandPresentation({ ...message, unreadCount: 10_001 })).toBe(false);
});

test("the pinned preload accepts the Windows geometry and the local action fixtures", () => {
  expect(decodeDynamicIslandGeometry(null)).toBeNull();
  expect(() => decodeDynamicIslandGeometry({ width: 0, height: 12 })).toThrow();
  for (const action of actions) expect(isDynamicIslandAction(action)).toBe(true);
});

test("the pinned IPC contracts accept all newly routed local actions", async () => {
  const { isAgentDockAction } = await import(resolve(upstream, "packages/contracts/src/ipc-agent-dock.ts"));
  for (const action of overlayActions.slice(0, 12)) expect(isAgentDockAction(action)).toBe(true);
  for (const action of overlayActions.slice(12)) expect(isDynamicIslandAction(action)).toBe(true);
});
