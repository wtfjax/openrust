export function patchRemovableRuntimes(source: string): string {
  let code = source.replaceAll("\r\n", "\n");
  const replace = (original: string | RegExp, replacement: string) => {
    if (typeof original === "string" ? !code.includes(original) : !original.test(code)) {
      throw new Error("OpenBot's server storage renderer changed");
    }
    code = code.replace(original, replacement);
  };

  replace(
    'import { hostedPlanDisk } from "@openbot/contracts/hosted-servers";',
    `import { agentProviderDescriptor } from "@openbot/contracts/agent-providers";
import { hostedPlanDisk } from "@openbot/contracts/hosted-servers";
import { useText } from "@openbot/ui/text";`,
  );
  replace("  const calls = () =>", "  const { t, format } = useText();\n  const calls = () =>");
  replace(
    /  const runtimes = \(\) => \{[\s\S]*?\n  \};/,
    `  const runtimes = () =>
    props.canManage && props.serverId === LOCAL_SERVER_ID
      ? calls().storage.getRemovableRuntimes
      : undefined;`,
  );
  replace("      port\n        .getRemovableRuntimes()", "      port()");
  replace(/  async function removeRuntimes\(\): Promise<void> \{[\s\S]*?\n  \}\n\n/, "");
  replace(
    /      runtimeBytes=\{[^\n]*\}\n      runtimeProviders=\{[^\n]*\}\n      onRemoveRuntimes=\{removeRuntimes\}\n/,
    "",
  );
  replace(
    "          <Show when={processes.state.processes}>",
    `          <Show when={runtimes() && removableRuntimes().bytes > 0}>
            <ul class="storage-rows">
              <li class="storage-cleanup-row">
                <span class="storage-row-copy">
                  <span class="storage-row-title">{t("files.category.runtimes")}</span>
                  <span class="storage-row-meta">
                    {removableRuntimes().providers.length > 0
                      ? format.list(removableRuntimes().providers.map((provider) => agentProviderDescriptor(provider).displayName))
                      : t("files.cleanup.description.runtimes")}
                  </span>
                </span>
                <span class="storage-row-size">{format.fileSize(removableRuntimes().bytes)}</span>
              </li>
            </ul>
          </Show>
          <Show when={processes.state.processes}>`,
  );
  return code;
}
