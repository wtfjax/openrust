type Action = "show-hint" | "hide-hint" | "quit";
type Command = (action: Action) => Promise<boolean>;

const HOLD_MS = 1200;
const DOUBLE_PRESS_MS = 500;
const HINT_MS = 1200;
const RELEASE_QUIET_MS = 600;
const FIRST_REPEAT_QUIET_MS = 2000;

interface Press {
  startedAt: number;
  lastKeyAt: number;
  repeatGap: number;
  state: "asking" | "guarded" | "ready";
  released: boolean;
}

function isQuitChord(event: KeyboardEvent): boolean {
  if (!event.metaKey || event.ctrlKey || event.altKey || event.shiftKey || event.isComposing) return false;
  const key = event.key.toLowerCase();
  return key === "q" || (event.code === "KeyQ" && !/^[a-z]$/.test(key));
}

export function installQuitShortcut(target: Window, command: Command, now = Date.now): void {
  let lastPress = -Infinity;
  let press: Press | null = null;
  let hintTimer: ReturnType<typeof setTimeout> | undefined;
  let releaseTimer: ReturnType<typeof setTimeout> | undefined;

  const dispatch: Command = (action) => command(action).catch((error: unknown) => {
    console.warn("[openrust] Quit shortcut failed", error);
    // A failed guard lookup cannot authorize quitting.
    return action === "show-hint";
  });

  function hideHint() {
    clearTimeout(hintTimer);
    hintTimer = undefined;
    void dispatch("hide-hint");
  }

  function keepHint() {
    clearTimeout(hintTimer);
    hintTimer = setTimeout(hideHint, HINT_MS);
  }

  function finish() {
    if (press?.state !== "ready") return;
    clearTimeout(releaseTimer);
    press = null;
    void dispatch("quit");
  }

  function waitForRelease(active: Press) {
    clearTimeout(releaseTimer);
    const quiet = active.repeatGap > 0 ? Math.max(RELEASE_QUIET_MS, active.repeatGap * 2) : FIRST_REPEAT_QUIET_MS;
    releaseTimer = setTimeout(finish, quiet);
  }

  function complete(active: Press) {
    active.state = "ready";
    hideHint();
    if (active.released) finish();
    else waitForRelease(active);
  }

  function release() {
    if (press?.state === "ready") finish();
    else if (press?.state === "asking") press.released = true;
    else press = null;
  }

  target.addEventListener("keydown", (event) => {
    if (!event.isTrusted) return;
    if (!isQuitChord(event)) {
      if (press?.state !== "ready" && event.key !== "Meta") release();
      return;
    }
    event.preventDefault();
    event.stopImmediatePropagation();
    const at = now();
    if (event.repeat || press?.state === "ready") {
      if (!press) return;
      press.repeatGap = at - press.lastKeyAt;
      press.lastKeyAt = at;
      if (press.state === "ready") waitForRelease(press);
      else if (press.state === "guarded") {
        if (at - press.startedAt >= HOLD_MS) complete(press);
        else keepHint();
      }
      return;
    }
    const active: Press = { startedAt: at, lastKeyAt: at, repeatGap: 0, state: "asking", released: false };
    press = active;
    const doublePress = at - lastPress <= DOUBLE_PRESS_MS;
    lastPress = at;
    if (doublePress) {
      complete(active);
      return;
    }
    void dispatch("show-hint").then((guarded) => {
      if (press !== active) return;
      if (!guarded || (!active.released && active.lastKeyAt - active.startedAt >= HOLD_MS)) {
        complete(active);
      } else {
        keepHint();
        if (active.released) press = null;
        else active.state = "guarded";
      }
    });
  }, true);
  target.addEventListener("keyup", (event) => { if (event.isTrusted) release(); }, true);
  target.addEventListener("blur", release);
}
