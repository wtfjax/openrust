// Reserve page space while the original inline dock acts as a fallback.
function replace(source: string, before: string, after: string) {
  const start = source.indexOf(before);
  if (start === -1 || source.indexOf(before, start + before.length) !== -1) {
    throw new Error(`OpenRust browser panel: expected one match for ${before}`);
  }
  return source.slice(0, start) + after + source.slice(start + before.length);
}

export function browserPanelLayout() {
  return {
    name: "openrust-browser-panel",
    enforce: "pre" as const,
    transform(input: string, id: string) {
      const path = id.replaceAll("\\", "/");
      if (path.endsWith("/packages/ui/src/features/browser/BrowserFullView.tsx")) {
        const source = input.replaceAll("\r\n", "\n");
        let code = replace(source, "props: BrowserFullViewProps", "props: BrowserFullViewProps & { inlineNativeDock?: boolean }");
        code = replace(
          code,
          "  let surfaceElement: HTMLDivElement | undefined;",
          "  let surfaceElement: HTMLDivElement | undefined;\n  let nativePage: HTMLDivElement | undefined;",
        );
        code = replace(
          code,
          "() => viewOpen() && settled() && covers().size === 0 && !overlapped(),\n    (shown) => props.onSurface(shown ? surfaceElement : undefined),",
          "() => ({ shown: viewOpen() && settled() && covers().size === 0 && !overlapped(), inline: props.inlineNativeDock }),\n" +
          "    ({ shown, inline }) => props.onSurface(shown ? (inline ? nativePage : surfaceElement) : undefined),",
        );
        code = replace(
          code,
          'class="browser-surface browser-full-surface"',
          'class="browser-surface browser-full-surface"\n            data-openrust-inline-dock={props.inlineNativeDock ? "" : undefined}',
        );
        code = replace(
          code,
          '            <Show when={props.open && props.tabs.length > 0 && !props.teach}>{props.dock}</Show>',
          '            <div class="openrust-native-browser-page" hidden={!props.inlineNativeDock} ref={(node) => (nativePage = node)} />\n' +
          '            <Show when={props.open && props.tabs.length > 0 && !props.teach}>{props.dock}</Show>',
        );
        return { code, map: null };
      }
      if (path.endsWith("/src/renderer/src/features/conversation/BrowserFullViewAdapter.tsx")) {
        const source = input.replaceAll("\r\n", "\n");
        let code = replace(
          source,
          "      onSurface={full() ? setBrowserSurfaceElement : setPaneSurface}",
          '      onSurface={full() ? setBrowserSurfaceElement : setPaneSurface}\n' +
          '      inlineNativeDock={full() && !props.runtime && props.server?.kind === "local"}',
        );
        code = replace(code, 'canEnterPip={browserCanDetach()}', 'canEnterPip={props.server?.kind === "local" && navigator.userAgent.includes("Windows") && browserCanDetach()}');
        code = replace(
          code,
          'full() && !teach() && serverSupportsCapability(props.server, "browser-element-notes") ? pickElements : undefined;',
          'full() && !teach() && (serverSupportsCapability(props.server, "browser-element-notes") ||\n' +
          '      (!props.runtime && props.server?.kind === "local" && navigator.userAgent.includes("Windows")))\n' +
          '      ? pickElements : undefined;',
        );
        code = replace(
          code,
          '  if (full()) {\n    createEffect(',
          '  if (full()) {\n' +
          '    createEffect(\n' +
          '      () => !props.runtime && props.server?.kind === "local" && navigator.userAgent.includes("Windows") &&\n' +
          '        browserExpandedOpen() && activeBrowserTab()?.permissionRequest !== undefined,\n' +
          '      (requesting) => { if (requesting) setActiveRightPanel("browser"); },\n' +
          '    );\n' +
          '    createEffect(',
        );
        return { code, map: null };
      }
      if (path.endsWith("/src/renderer/src/features/conversation/ConversationBrowserLocation.tsx")) {
        const source = input.replaceAll("\r\n", "\n");
        let code = replace(
          source,
          "  const { browserTabs, answerBrowserPermission, permissionAnswerPending } = useConversationViewScope();",
          "  const { props, browserTabs, answerBrowserPermission, permissionAnswerPending } = useConversationViewScope();",
        );
        code = replace(
          code,
          "          request={entry().request}",
          '          request={entry().request}\n' +
          '          allowAlways={Boolean(props.runtime) || props.server?.kind !== "local" || !navigator.userAgent.includes("Windows")}',
        );
        return { code, map: null };
      }
      if (path.endsWith("/packages/ui/src/features/conversation/ConversationPrompts.tsx")) {
        const source = input.replaceAll("\r\n", "\n");
        let code = replace(
          source,
          "  request: BrowserPermissionRequest;\n",
          "  request: BrowserPermissionRequest;\n  allowAlways?: boolean;\n",
        );
        const button = [
          '          <Button',
          '            variant="secondary"',
          '            size="sm"',
          '            type="button"',
          '            disabled={props.pending}',
          '            onClick={() => props.onAnswer(true, true)}',
          '          >',
          '            {t("browser.location.allowAlways")}',
          "          </Button>",
        ].join("\n");
        code = replace(
          code,
          button,
          '          <Show when={props.allowAlways !== false}>\n' +
          button.split("\n").map((line) => "  " + line).join("\n") +
          "\n          </Show>",
        );
        return { code, map: null };
      }
      if (path.endsWith("/src/renderer/src/features/conversation/BrowserDockAdapter.tsx")) {
        const source = input.replaceAll("\r\n", "\n");
        let code = replace(
          source,
          "    if (!adapterProps.overlay || !adapterProps.tab || !agent) return null;",
          "    if (!adapterProps.overlay || !adapterProps.tab || !agent ||\n" +
          "      adapterProps.tab.id !== props.activeBrowserTabId) return null;",
        );
        code = replace(
          code,
          "    return snapshot({\n      agent: dockAgent(agent),",
          "    return snapshot({\n      openrustTabId: adapterProps.tab.id,\n      agent: dockAgent(agent),",
        );
        code = replace(
          code,
          "  function act(action: BrowserDockAction) {",
          "  function act(action: BrowserDockAction & { openrustTabId?: string; openrustAgentId?: string }) {\n" +
          "    if (!adapterProps.tab || action.openrustTabId !== adapterProps.tab.id ||\n" +
          "      action.openrustAgentId !== props.agent?.id) return;",
        );
        return { code, map: null };
      }
      if (path.endsWith("/src/renderer/src/features/conversation/stores/browser-store.ts")) {
        const source = input.replaceAll("\r\n", "\n");
        let code = replace(
          source,
          "  const [teach, setTeach] = createSignal<BrowserTeachState | null>(null);",
          "  const localWindowsTeach = () =>\n" +
          '    !deps.props.runtime && deps.props.server?.kind === "local" && navigator.userAgent.includes("Windows");\n' +
          "  const [teach, setTeach] = createSignal<BrowserTeachState | null>(null);",
        );
        code = replace(
          code,
          "      if (moved) {\n        takenBrowserTabIds.delete(current.tabId);",
          "      if (moved || (localWindowsTeach() && !open && !current.pending)) {\n" +
          "        takenBrowserTabIds.delete(current.tabId);",
        );
        code = replace(
          code,
          '    serverSupportsCapability(deps.props.server, BROWSER_TEACH_CAPABILITY) &&\n' +
          '    serverSupportsCapability(deps.props.server, BROWSER_USER_CONTROL_CAPABILITY);',
          '    (localWindowsTeach() ||\n' +
          '      (serverSupportsCapability(deps.props.server, BROWSER_TEACH_CAPABILITY) &&\n' +
          '        serverSupportsCapability(deps.props.server, BROWSER_USER_CONTROL_CAPABILITY)));',
        );
        code = replace(
          code,
          "      takenBrowserTabIds.add(tab.id);",
          "      if (!localWindowsTeach()) takenBrowserTabIds.add(tab.id);",
        );
        return { code, map: null };
      }
      if (path.endsWith("/src/renderer/src/features/browser/BrowserDockSurface.tsx")) {
        const source = input.replaceAll("\r\n", "\n");
        let code = replace(source, "  let revision = -1;", "  let revision = -1;\n  let scope: string | undefined;");
        code = replace(
          code,
          "    if (next && next.draft.revision !== revision) {",
          "    const nextScope = (next as (BrowserDockPresentation & { openrustDockScope?: string }) | null)?.openrustDockScope;\n" +
          "    const scopeChanged = scope !== nextScope;\n" +
          "    scope = nextScope;\n" +
          "    if (scopeChanged) schedule();\n" +
          "    if (next && (scopeChanged || next.draft.revision !== revision)) {",
        );
        code = replace(
          code,
          "  function send(action: BrowserDockAction): Promise<boolean> {\n    return browserDockPort()\n      .browserDock.performAction(action)",
          "  function send(action: BrowserDockAction): Promise<boolean> {\n" +
          "    if (!scope) return Promise.resolve(false);\n" +
          "    const scopedAction = { ...action, openrustDockScope: scope };\n" +
          "    return browserDockPort()\n      .browserDock.performAction(scopedAction)",
        );
        code = replace(
          code,
          "    const frame = measure();",
          "    if (!scope) return;\n    const frame = { ...measure(), openrustDockScope: scope };",
        );
        return { code, map: null };
      }
      if (path.endsWith("/src/renderer/src/features/browser/browser-pip.tsx")) {
        const source = input.replaceAll("\r\n", "\n");
        const code = replace(
          source,
          '    <aside class="browser-pip-window" aria-label={t("browser.pip.window")}>',
          '    <aside class="browser-pip-window openrust-browser-pip" aria-label={t("browser.pip.window")}>\n' +
          '      <BrowserPictureInPictureControls />',
        );
        return {
          code: 'import "@openbot-preload";\n' +
            'import "@openrust-browser-pip-style";\n' +
            'import { BrowserPictureInPictureControls } from "./browser-pip-controls";\n' + code,
          map: null,
        };
      }
      if (path.endsWith("/src/renderer/src/features/browser/browser-pip-controls.tsx")) {
        const source = input.replaceAll("\r\n", "\n");
        const entry = source.indexOf('const root = document.getElementById("root");');
        if (entry === -1) throw new Error("OpenRust browser panel: missing PiP controls entry");
        let code = source.slice(0, entry);
        code = replace(code, 'import { render } from "@solidjs/web";', 'import { invoke } from "@tauri-apps/api/core";');
        code = replace(code, 'import { I18nProvider } from "../../i18n-context";\n', "");
        code = replace(code, 'import { syncAppearance } from "../../appearance-choice";\n', "");
        code = replace(code, "function BrowserPictureInPictureControls()", "export function BrowserPictureInPictureControls()");
        code = replace(
          code,
          '<div class="browser-pip-hover-controls" role="toolbar" aria-label={t("browser.pip.controls")}>',
          '<div class="browser-pip-hover-controls" role="toolbar" aria-label={t("browser.pip.controls")}\n' +
          '  onMouseDown={(event) => {\n' +
          '    if (event.button === 0 && event.target === event.currentTarget) {\n' +
          '      void invoke("openbot_ipc", { channel: "openrust:browser-pip-drag", args: [] }).catch(() => undefined);\n' +
          '    }\n' +
          '  }}>',
        );
        return { code, map: null };
      }
      if (path.endsWith("/src/renderer/src/features/conversation/conversation-scope.ts")) {
        const source = input.replaceAll("\r\n", "\n");
        let code = replace(
          source,
          '({ open, browserEnabled }) => {\n      if (!browserEnabled) return;',
          '({ agentId, open, browserEnabled }) => {\n      if (!browserEnabled) return;',
        );
        code = replace(
          code,
          '.then(saveBrowserPipBounds);',
          '.then(saveBrowserPipBounds)\n' +
          '        .catch((error: unknown) => {\n' +
          '          if (agentId !== props.agent?.id || !browserPipOpen()) return;\n' +
          '          setActiveRightPanel("browser-expanded");\n' +
          '          setScopedComposerError(currentText().t("browser.window.openFailed"), undefined, error);\n' +
          '        });',
        );
        return { code, map: null };
      }
      if (path.endsWith("/src/renderer/src/features/browser/browser-window.tsx") || path.endsWith("/src/renderer/src/helper.tsx")) {
        return { code: 'import "@openbot-preload";\n' + input, map: null };
      }
      return null;
    },
  };
}
