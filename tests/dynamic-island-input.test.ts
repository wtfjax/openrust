import { expect, test } from "bun:test";
import { resolve } from "node:path";
import { dynamicIslandShape } from "../ui/dynamic-island-shape";
import fixtures from "./fixtures/dynamic-island-input.json";

const upstream = process.env.OPENRUST_UPSTREAM ?? resolve(import.meta.dir, "../upstream");
const { isDynamicIslandInteractive } = await import(resolve(upstream, "packages/contracts/src/ipc-dynamic-island.ts"));
const { isAgentDockInputRegion } = await import(resolve(upstream, "packages/contracts/src/ipc-agent-dock.ts"));

test("Windows fixtures agree with the pinned input contract", () => {
  for (const item of fixtures.interactive) expect(isDynamicIslandInteractive(item.input)).toBe(item.valid);
  for (const item of fixtures.regions) expect(isAgentDockInputRegion(item.input)).toBe(item.valid);
  const rect = { x: 0, y: 0, width: 1, height: 1 };
  expect(isAgentDockInputRegion(Array(8).fill(rect))).toBe(true);
  expect(isAgentDockInputRegion(Array(9).fill(rect))).toBe(false);
});

test("the renderer shape transform applies only to the pinned Dynamic Island surface", async () => {
  const file = resolve(upstream, "src/renderer/src/features/dynamic-island/DynamicIslandSurface.tsx");
  const source = await Bun.file(file).text();
  const transform = dynamicIslandShape().transform;
  const result = transform(source, file);
  expect(result?.code).toContain('const SHAPED_WINDOW = currentDevicePlatform() !== "darwin";');
  expect(result?.code).toContain(".dynamicIsland.setInputRegion(shape)");
  expect(transform(source, "src/renderer/src/helper.tsx")).toBeNull();
  expect(() => transform("", file)).toThrow();
});
