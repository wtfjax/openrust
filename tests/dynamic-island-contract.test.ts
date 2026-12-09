import { expect, test } from "bun:test";
import { resolve } from "node:path";
import fixture from "./fixtures/dynamic-island.json";

const upstream = process.env.OPENRUST_UPSTREAM ?? resolve(import.meta.dir, "../upstream");
const { isDynamicIslandPresentation } = await import(resolve(upstream, "packages/contracts/src/ipc-dynamic-island.ts"));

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
