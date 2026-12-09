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
