// Keep the original inline dock in the app renderer. Native child WebViews
// render above HTML, so only the page area may be handed to WebView2.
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
          '            <div class="openrust-native-browser-page" ref={(node) => (nativePage = node)} />\n' +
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
        code = replace(code, 'overlay={!props.runtime && props.server?.kind === "local"}', "overlay={false}");
        return { code, map: null };
      }
      if (path.endsWith("/src/renderer/src/features/conversation/conversation-scope.ts")) {
        // The local panel has no detached window host. Keep the renderer's
        // existing unavailable-state handling for any previous request.
        return {
          code: replace(
            input,
            '!props.runtime && (props.server?.kind !== "remote" || serverSupportsCapability(props.server, "browser-view"));',
            '!props.runtime && props.server?.kind === "remote" && serverSupportsCapability(props.server, "browser-view");',
          ),
          map: null,
        };
      }
      return null;
    },
  };
}
