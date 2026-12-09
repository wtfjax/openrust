import { expect, test } from "bun:test";

const source = await Bun.file(new URL("../ui/browser-teach-observer.js", import.meta.url)).text();
const load = new Function(
  "window", "document", "location", "Element", "globalThis", "setTimeout", "clearTimeout",
  `return (${source})(1000);`,
);

class Element {
  constructor(private readonly kind: string) {}
  matches(selector: string) {
    return selector.split(", ").includes(this.kind);
  }
}

function fixture(inFrame = false) {
  type Click = { isTrusted: boolean; button: number; composedPath: () => Element[] };
  const globals: { __openrustTeach?: { next(): Promise<unknown>; stop(): void } } = {};
  const window = { top: {} };
  if (!inFrame) window.top = window;
  let listener: ((event: Click) => void) | undefined;
  let timer: (() => void) | undefined;
  const document = {
    hasFocus: () => true,
    addEventListener(_name: string, handler: (event: Click) => void, { signal }: { signal: AbortSignal }) {
      listener = handler;
      signal.addEventListener("abort", () => { listener = undefined; });
    },
  };
  const installed = load(window, document, { origin: "https://fixture.invalid", pathname: "/only" },
    Element, globals, (callback: () => void) => { timer = callback; }, () => {});
  const click = (isTrusted: boolean, button: number, ...nodes: string[]) => {
    listener?.({ isTrusted, button, composedPath: () => nodes.map((node) => new Element(node)) });
  };
  return { installed, observer: globals.__openrustTeach, click, expire: () => timer?.() };
}

test("the isolated observer records manual controls without values or labels", async () => {
  const { installed, observer, click } = fixture();
  expect(installed).toBe(true);
  const next = observer!.next();
  click(false, 0, "button");
  click(true, 2, "button");
  click(true, 0, "input", "button");
  click(true, 0, "span", "[data-private]", "button");
  click(true, 0, "span", "[role=tab]");
  expect(await next).toEqual({ path: "https://fixture.invalid/only", role: "tab" });
  observer!.stop();
  expect(await observer!.next()).toBeNull();
});

test("a frame installs no observer and expiry clears pending and buffered clicks", async () => {
  expect(fixture(true).observer).toBeUndefined();
  const waiting = fixture();
  const next = waiting.observer!.next();
  waiting.expire();
  expect(await next).toBeNull();

  const buffered = fixture();
  buffered.click(true, 0, "button");
  buffered.expire();
  expect(await buffered.observer!.next()).toBeNull();
});
