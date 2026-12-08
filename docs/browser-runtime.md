# Navegador local no Windows

A interface original usa uma aba WebView2 por página no painel principal. Os canais deste lote são `browser:open`, `browser:activate`, `browser:list-tabs`, `browser:get-display-state`, `browser:navigate`, `browser:reload`, `browser:stop` e `browser:close`. O evento `browser:display-state-event` leva a URL, o título, o estado de carregamento e as opções de voltar ou avançar. `browser:set-visible` atende o painel principal. `agent:admin:list-browser-tab-profiles` associa as abas às sessões configuradas no agente.

As páginas usam diretórios WebView2 separados da interface em `OPENRUST_HOME/.openrust/browser-sessions`. Abas da mesma sessão compartilham cookies e armazenamento do site. As sessões individuais e os perfis nomeados ficam separados. Ao reiniciar, o SQLite restaura a ordem, a aba ativa, o endereço HTTP(S), a conversa, o agente e a sessão de cada aba. O WebView2 carrega a página quando ela é exibida ou recebe um comando de navegação. O histórico de voltar e avançar começa de novo.

`browser:capture-preview` captura o conteúdo da aba local e devolve a prévia JPEG de 960 × 600 usada pela interface. A captura preserva a aba ativa e é refeita uma vez se a página mudar durante a operação.

No Windows, `agent:admin:clear-browser-data` fecha as abas da sessão indicada e espera a limpeza de dados dessa sessão pelo WebView2. `agent:admin:delete-browser-profile` usa a mesma limpeza e depois remove o perfil, remove seu vínculo com o proxy e devolve seus agentes à sessão compartilhada. O WebView2 mantém seu diretório de infraestrutura. [API ClearBrowsingDataAll](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/clear-browsing-data).

Ficam para os próximos lotes o uso de proxies configurados, a suspensão por inatividade, janelas e pop-ups separados, imagem sobreposta, transmissão, automação e tomada de controle, permissões, autenticação, downloads e diagnósticos do navegador. Os detalhes de falhas de carregamento provêm do WebView2.

## Validar

Use o bundle original em `ui/dist` e os arquivos gerados `ui/defaults.json` e `ui/catalog.json`. Em um checkout sem esses arquivos, rode `bun ui/build.mjs build`. Para testar o app, gere no PowerShell um executável com identificador próprio e janela escondida.

```powershell
$env:TAURI_CONFIG = '{"identifier":"org.openrust.browserruntime.smoke","app":{"windows":[{"label":"main","title":"OpenRust Browser Runtime Test","visible":false,"width":1280,"height":820,"dragDropEnabled":false}]}}'
cargo build --locked
node tests/browser-runtime-smoke.mjs target/debug/openrust.exe
cargo test --locked
Remove-Item Env:TAURI_CONFIG
```

O teste usa Node.js com `WebSocket` nativo, um servidor HTTP local, uma home temporária e a interface com o depurador em uma porta local. Ele verifica os IPCs, a navegação, a separação dos perfis e as prévias de duas abas. Também reinicia o aplicativo, verifica as abas restauradas e testa a limpeza e a exclusão sem afetar a sessão compartilhada. Use um build sem `TAURI_CONFIG` para distribuir.

Após mudanças nos canais, atualize [a cobertura](COVERAGE.md) com `bun ui/coverage.ts` e registre as lacunas no [roadmap](ROADMAP.md).
