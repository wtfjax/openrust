# Navegador local no Windows

A interface original usa uma aba WebView2 por página no painel principal. Os canais deste lote são `browser:open`, `browser:activate`, `browser:list-tabs`, `browser:get-display-state`, `browser:navigate`, `browser:reload`, `browser:stop` e `browser:close`. O evento `browser:display-state-event` leva a URL, o título, o estado de carregamento e as opções de voltar ou avançar. `browser:set-visible` atende o painel principal. `agent:admin:list-browser-tab-profiles` associa as abas às sessões configuradas no agente.

O painel lateral, a visualização expandida e a janela destacada usam o mesmo WebView2 da aba ativa. Ao mover a página entre janelas, o app preserva o documento, a sessão e as permissões do WebView2. Na visualização expandida, o editor integrado fica abaixo da área reservada ao WebView2. Quando o painel é recolhido, o app devolve o foco ao renderer se a página o detinha.

A janela destacada usa o renderer `browser-window.html` do OpenBot. O renderer principal abre, foca e fecha a janela, publica o modelo de abas e recebe ações e mudanças de posição. Só o renderer da janela registrada pode ler o modelo, enviar ações e devolver a página ao painel. A janela flutuante e os sete canais `browser-dock:*` da sobreposição do compositor seguem pendentes. `browser:set-visible` cobre o painel principal e a janela destacada.

As páginas usam diretórios WebView2 separados da interface em `OPENRUST_HOME/.openrust/browser-sessions`. Abas da mesma sessão compartilham cookies e armazenamento do site. As sessões individuais e os perfis nomeados ficam separados. Ao reiniciar, o SQLite restaura a ordem, a aba ativa, o endereço HTTP(S), a conversa, o agente e a sessão de cada aba. O WebView2 carrega a página quando ela é exibida ou recebe um comando de navegação. O histórico de voltar e avançar começa de novo.

`browser:capture-preview` captura o conteúdo da aba local e devolve a prévia JPEG de 960 × 600 usada pela interface. A captura preserva a aba ativa e é refeita uma vez se a página mudar durante a operação.

No Windows, `agent:admin:clear-browser-data` fecha as abas da sessão indicada e espera a limpeza de dados dessa sessão pelo WebView2. `agent:admin:delete-browser-profile` usa a mesma limpeza e depois remove o perfil, remove seu vínculo com o proxy e devolve seus agentes à sessão compartilhada. O WebView2 mantém seu diretório de infraestrutura. [API ClearBrowsingDataAll](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/clear-browsing-data).

Ficam para os próximos lotes o uso de proxies configurados, a suspensão por inatividade, pop-ups de sites, imagem sobreposta, transmissão, automação e tomada de controle, permissões, autenticação, downloads e diagnósticos do navegador. Os detalhes de falhas de carregamento provêm do WebView2.

## Validar

Antes do teste, rode `bun ui/build.mjs build` para gerar o bundle da interface com o layout do painel. Depois, gere no PowerShell um executável com identificador próprio e janela escondida.

```powershell
bun tests/browser-panel-layout.mjs
$env:TAURI_CONFIG = '{"identifier":"org.openrust.browserruntime.smoke","app":{"windows":[{"label":"main","title":"OpenRust Browser Runtime Test","visible":false,"width":1280,"height":820,"dragDropEnabled":false}]}}'
cargo build --locked
node tests/browser-runtime-smoke.mjs target/debug/openrust.exe
cargo test --locked
Remove-Item Env:TAURI_CONFIG
```

O teste em Bun confere a adaptação do renderer fixado no repositório. O teste de integração usa Node.js com `WebSocket` nativo, um servidor HTTP local, uma home temporária e o depurador do WebView2 em uma porta local. Verifica a adaptação entre painel lateral, expandido e janela destacada, o escopo dos IPCs por janela, a continuidade do documento WebView2, a navegação por fragmento, a recarga sem cache, as prévias JPEG e o isolamento de perfis. Também reinicia o aplicativo, verifica as abas restauradas e testa a limpeza e a exclusão sem afetar a sessão compartilhada. Use um build sem `TAURI_CONFIG` para distribuir.

Após mudanças nos canais, atualize [a cobertura](COVERAGE.md) com `bun ui/coverage.ts` e registre as lacunas no [roadmap](ROADMAP.md).
