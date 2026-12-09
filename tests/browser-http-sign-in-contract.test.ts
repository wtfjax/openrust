import { expect, test } from "bun:test";
import {
  decodeBrowserHttpSignInAnswer,
  decodeBrowserHttpSignInSnapshot,
} from "../upstream/packages/contracts/src/team-protocol/browser-http-sign-in-v1";
import { parseHttpSignInAnswer } from "../upstream/src/main/ipc/browser-inputs";

const origin = "https://site.fixture.invalid";
const credentials = { username: crypto.randomUUID(), password: crypto.randomUUID() };
const request = {
  tabId: "fixture-tab",
  profile: "fixture-profile",
  window: "main",
  view: "fixture-webview",
  uri: origin + "/protected",
  challenge: 'Basic realm="fixture"',
};

// The deferral is an opaque handle to the event. It settles that event but carries
// no frame or navigation identifier a host can compare with the currently visible page.
const navigation = {
  ...request,
  kind: "main-navigation",
  document: "fixture-document",
  navigation: 1,
  deferral: "one",
};

function observedScope(event: typeof navigation) {
  const { tabId, profile, window, view, uri, challenge } = event;
  return { tabId, profile, window, view, uri, challenge };
}

test("the native URI and challenge cannot identify the navigation that triggered authentication", () => {
  const subresource = { ...navigation, kind: "subresource", navigation: 0, deferral: "two" };
  const afterReload = { ...navigation, document: "next-document", navigation: 2, deferral: "three" };
  for (const event of [subresource, afterReload]) {
    expect(event.deferral).not.toBe(navigation.deferral);
    expect(observedScope(event)).toEqual(observedScope(navigation));
  }
  const root = { ...navigation, uri: origin + "/" };
  const proxy = { ...root, kind: "proxy", navigation: 0, deferral: "four" };
  expect(observedScope(proxy)).toEqual(observedScope(root));
});

function formFor(tabId: string) {
  const [form] = decodeBrowserHttpSignInSnapshot({ tabs: [{ tabId, origin, refused: false }] }).tabs;
  if (!form) throw new Error("Expected a sign-in prompt for the fixture tab.");
  return form;
}

function answerFor(form: ReturnType<typeof formFor>) {
  return parseHttpSignInAnswer({
    tabId: form.tabId,
    ...credentials,
  });
}

test("a response arriving after expiry is indistinguishable from one for the replacement prompt", () => {
  const before = { form: formFor(request.tabId), expiresAt: 20, request: "old" };
  const after = { form: formFor(request.tabId), expiresAt: 40, request: "replacement" };
  const now = 25;
  expect(before.expiresAt < now && now < after.expiresAt).toBe(true);
  expect(before.request).not.toBe(after.request);
  expect(JSON.stringify(answerFor(before.form)) === JSON.stringify(answerFor(after.form))).toBe(true);
  expect(Object.keys(answerFor(before.form)).sort()).toEqual(["password", "tabId", "username"]);
});

test("the contract distinguishes tabs but cannot bind a stale cancellation to a challenge or window", () => {
  const cancelled = parseHttpSignInAnswer({ tabId: request.tabId, cancel: true });
  const dismissed = decodeBrowserHttpSignInSnapshot({ tabs: [] });
  expect(dismissed.tabs).toEqual([]);
  expect(cancelled).not.toEqual(parseHttpSignInAnswer({ tabId: "other-fixture-tab", cancel: true }));

  const replacement = { ...navigation, window: "floating", deferral: "next", navigation: 2 };
  expect(replacement.window).not.toBe(navigation.window);
  expect(cancelled).toEqual(parseHttpSignInAnswer({ tabId: formFor(replacement.tabId).tabId, cancel: true }));
  const extended = { ...cancelled, requestId: replacement.deferral };
  expect(parseHttpSignInAnswer(extended)).toEqual(cancelled);
  expect(() => decodeBrowserHttpSignInAnswer(extended)).toThrow();
});
