const visibility = `  const shown = () =>
    Boolean(runtime()) || row().restartOffered() || Boolean(lastError()) || row().diagnosticsOffered();`;

const runtimeSection = `      <SettingsSection title={t("provider.settings.runtime")}>
        <ItemGroup class="settings-modal-card">`;

export function patchInstalledCliSettings(source: string): string {
  const code = source.replaceAll("\r\n", "\n");
  if (!code.includes(visibility) || !code.includes(runtimeSection)) {
    throw new Error("OpenBot's provider runtime settings changed");
  }
  return code.replace(visibility, `  const localCliProvider = () => {
    const provider = props.option.id;
    if (!props.onChooseInstalledCli || !isManagedRuntimeProvider(provider)) return undefined;
    if (provider === "grok" || provider === "pi" || provider === "muse") return undefined;
    return provider;
  };
  const managedCodexAvailable = () =>
    props.option.id === "codex" && runtime()?.phase === "ready" &&
    (props.option.cliSource !== "system" || Boolean(props.option.otherCliVersion));
  const shown = () =>
    Boolean(localCliProvider()) || Boolean(runtime()) || row().restartOffered() || Boolean(lastError()) || row().diagnosticsOffered();`)
    .replace(runtimeSection, `${runtimeSection}
          <Show when={localCliProvider()}>
            {(provider) => (
              <Item class="settings-modal-row">
                <ItemContent>
                  <ItemTitle>CLI</ItemTitle>
                </ItemContent>
                <ItemActions>
                  <Show when={
                    provider() !== "codex" ||
                    (props.option.cliSource !== "managed" && !(managedCodexAvailable() && otherCli()))
                  }>
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      disabled={props.disabled || row().connecting()}
                      onClick={() => void props.onChooseInstalledCli?.(provider(), false)}
                    >
                      {managedCodexAvailable()
                        ? t("provider.settings.useDownloadedVersion")
                        : t("provider.settings.detectLocalCli")}
                    </Button>
                  </Show>
                  <Button
                    type="button"
                    variant="outline"
                    size="sm"
                    disabled={props.disabled || row().connecting()}
                    onClick={() => void props.onChooseInstalledCli?.(provider(), true)}
                  >
                    {t("provider.settings.chooseLocalCli")}
                  </Button>
                </ItemActions>
              </Item>
            )}
          </Show>`);
}

export function addInstalledCliLabels(code: string, portuguese: boolean): string {
  return code.replace(/^(  "provider\.settings\.useInstalledVersion":)/m, `  "provider.settings.detectLocalCli": "${
    portuguese ? "Detectar automaticamente" : "Detect automatically"
  }",
  "provider.settings.chooseLocalCli": "${portuguese ? "Escolher executável…" : "Choose executable…"}",
$1`);
}
