function observeBrowserTeach(timeout) {
  if (window.top !== window) return false;
  const controller = new AbortController();
  const queue = [];
  let waiting;
  let timer;
  const stop = () => {
    controller.abort();
    clearTimeout(timer);
    queue.length = 0;
    waiting?.(null);
    waiting = undefined;
  };
  globalThis.__openrustTeach = {
    stop,
    next() {
      if (controller.signal.aborted) return Promise.resolve(null);
      if (queue.length) return Promise.resolve(queue.shift());
      return new Promise((resolve) => { waiting = resolve; });
    },
  };
  timer = setTimeout(stop, timeout);
  document.addEventListener("click", (event) => {
    if (!event.isTrusted || event.button !== 0 || !document.hasFocus()) return;
    const elements = event.composedPath().filter((node) => node instanceof Element);
    if (elements.some((node) => node.matches("input, textarea, select, [contenteditable], [data-private]"))) return;
    const target = elements.find((node) => node.matches("button, a[href], summary, [role=button], [role=link], [role=tab]"));
    if (!target) return;
    const role = target.matches("a, [role=link]") ? "link" : target.matches("[role=tab]") ? "tab" : "button";
    const result = { role, path: location.origin + location.pathname };
    if (waiting) {
      const resolve = waiting;
      waiting = undefined;
      resolve(result);
    } else if (queue.length < 20) {
      queue.push(result);
    }
  }, { capture: true, signal: controller.signal });
  return true;
}
