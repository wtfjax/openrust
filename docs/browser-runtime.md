# Navegador local no Windows

A interface original usa uma aba WebView2 por página no painel principal. Os canais deste lote são `browser:open`, `browser:activate`, `browser:list-tabs`, `browser:get-display-state`, `browser:navigate`, `browser:reload`, `browser:stop` e `browser:close`. O evento `browser:display-state-event` leva a URL, o título, o estado de carregamento e as opções de voltar ou avançar. `browser:set-visible` atende o painel principal. `agent:admin:list-browser-tab-profiles` associa as abas às sessões configuradas no agente.

As páginas usam diretórios WebView2 separados da interface em `OPENRUST_HOME/.openrust/browser-sessions`. Abas da mesma sessão compartilham cookies e armazenamento do site. As sessões individuais e os perfis nomeados ficam separados. Abrir uma aba em um perfil com proxy configurado retorna erro até o transporte por proxy ser portado. Limpar ou excluir um perfil com armazenamento WebView2 também retorna erro até a limpeza real ser implementada.

`browser:capture-preview` captura o conteúdo da aba local e devolve a prévia JPEG de 960 × 600 usada pela interface. A captura preserva a aba ativa e é refeita uma vez se a página mudar durante a operação.

Ficam para os próximos lotes a restauração das abas ao reiniciar e a suspensão por inatividade, janelas e pop-ups separados, imagem sobreposta, transmissão de servidor remoto, automação e tomada de controle, permissões, autenticação, downloads e diagnósticos do navegador. Os detalhes de falhas de carregamento provêm do WebView2. O lote é local ao Windows.

## Validar

Use o bundle original em `ui/dist` e os arquivos gerados `ui/defaults.json` e `ui/catalog.json`. Em um checkout sem esses arquivos, rode `bun ui/build.mjs build`. Para testar o app, gere no PowerShell um executável com identificador próprio e janela escondida.

```powershell
$env:TAURI_CONFIG = '{"identifier":"org.openrust.browserruntime.smoke","app":{"windows":[{"label":"main","title":"OpenRust Browser Runtime Test","visible":false,"width":1280,"height":820,"dragDropEnabled":false}]}}'
cargo build --locked
node tests/browser-runtime-smoke.mjs target/debug/openrust.exe
cargo test --locked
Remove-Item Env:TAURI_CONFIG
```

O teste usa Node.js com `WebSocket` nativo, um servidor HTTP local, uma home temporária e a interface original com o depurador em uma porta local. Ele verifica os IPCs reais, o evento no preload da interface, a navegação por fragmento, a recarga sem cache, a parada de uma resposta pendente, o compartilhamento de cookies entre abas da mesma sessão e o isolamento dos perfis e do IPC do app. Também confere os pixels e as dimensões das prévias de duas abas distintas. Use um build sem `TAURI_CONFIG` para distribuir.

Após mudanças nos canais, atualize [a cobertura](COVERAGE.md) com `bun ui/coverage.ts` e registre as lacunas no [roadmap](ROADMAP.md).
