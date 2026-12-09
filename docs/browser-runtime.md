# Navegador local no Windows

A interface original usa uma aba WebView2 por página. `browser:open`, `browser:activate`, `browser:list-tabs`, `browser:get-display-state`, `browser:navigate`, `browser:reload`, `browser:stop` e `browser:close` controlam as abas locais. O evento `browser:display-state-event` leva a URL, o título, o estado de carregamento e as opções de voltar ou avançar. `browser:set-visible` atende o painel principal, a janela destacada e a janela flutuante. `agent:admin:list-browser-tab-profiles` associa as abas às sessões configuradas no agente.

O painel lateral, a visualização expandida, a janela destacada e a janela flutuante usam o mesmo WebView2 da aba ativa. Ao mover a página entre janelas, o app preserva o documento, a sessão e as permissões do WebView2. O editor fica embutido abaixo da página enquanto a sobreposição carrega ou está indisponível. Quando o painel é recolhido, o app devolve o foco ao renderer se a página o detinha.

A janela destacada usa o renderer `browser-window.html` do OpenBot. O renderer principal abre, foca e fecha a janela, publica o modelo de abas e recebe ações e mudanças de posição. Só o renderer da janela registrada pode ler o modelo, enviar ações e devolver a página ao painel.

A janela flutuante usa `browser-pip.html` e os controles originais numa faixa fixa acima da página. A faixa fica sempre visível e permite arrastar a janela. O renderer principal abre e fecha a janela. O renderer flutuante registrado mede a página, recebe o estado das abas e pode recolher a janela ou devolver a aba ao painel expandido. Abrir a janela flutuante fecha a destacada e vice-versa. A posição e o tamanho são salvos pela interface através de `browser:picture-in-picture-event`. O modo com transmissão remota continua pendente.

Na visualização expandida, o compositor original de `helper.html?surface=browser-dock` abre numa janela transparente vinculada à principal. A janela acompanha a posição da página no painel e se oculta quando a apresentação recebe `null`, a aba sai do painel ou a janela principal é ocultada. `browser-dock:*` permite ao renderer principal publicar a apresentação e receber ações e visibilidade. Só a sobreposição registrada pode ler a apresentação, enviar ações do compositor e publicar dimensões. `browser-dock:set-frame` aplica a âncora e os aumentos de altura imediatamente. As reduções de altura aguardam 500 ms, conforme o upstream. `browser-dock:shown` avisa o renderer principal quando muda a visibilidade da sobreposição. O vidro nativo continua pendente.

O dock descarta a apresentação e as medidas quando muda a aba ativa ou a página passa à janela flutuante ou destacada. Ações e medidas carregam um identificador da apresentação vigente. A troca de aba ou janela também fecha o seletor sem consumir as notas da aba.

As páginas usam diretórios WebView2 separados da interface em `OPENRUST_HOME/.openrust/browser-sessions`. Abas da mesma sessão compartilham cookies e armazenamento do site. As sessões individuais e os perfis nomeados ficam separados. Ao reiniciar, o SQLite restaura a ordem, a aba ativa, o endereço HTTP(S), a conversa, o agente e a sessão de cada aba. O WebView2 carrega a página quando ela é exibida ou recebe um comando de navegação. O histórico de voltar e avançar começa de novo.

`browser:capture-preview` captura o conteúdo da aba local e devolve a prévia JPEG de 960 × 600 usada pela interface. A captura preserva a aba ativa e é refeita uma vez se a página mudar durante a operação.

No painel expandido, o seletor permite associar notas aos elementos da página. `browser:element-notes-change` inicia ou encerra o seletor e abre ou remove uma nota. `browser:element-notes-take` devolve as notas na ordem em que foram criadas, encerra o seletor e esvazia a fila numa única operação. Cada fila fica em memória na aba com seu agente, conversa e sessão WebView2. O seletor roda num contexto isolado da página e as notas completas ficam no renderer principal. A integração remota dessas notas continua pendente.

O modo de ensino local grava navegações e cliques manuais em botões, links e abas da página principal. `browser:teach-start` abre uma gravação na aba ativa do agente, e `browser:teach-stop` devolve a lista ou descarta a gravação de acordo com a escolha da pessoa. A gravação fica em memória, tem limite de dez minutos ou 200 passos e é descartada ao fechar o painel expandido, trocar de aba ou mover a página para outra janela. Os passos de clique guardam o papel do controle, e os endereços omitem credenciais, parâmetros e fragmentos. Os nomes dos controles, cliques em frames e a tomada de controle por agentes continuam pendentes.

O WebView2 pode solicitar geolocalização na aba ativa da janela principal. Quando o painel está expandido, o app volta ao painel lateral para mostrar a escolha na conversa. `browser:answer-permission` permite ou bloqueia o pedido uma vez, na mesma instância da janela principal, da aba e do WebView2. A janela precisa estar em foco na solicitação e na resposta, e o documento, a origem e a sessão precisam corresponder. Fechar a aba, selecionar outra, mover a página para uma janela auxiliar, recarregar ou navegar descarta o pedido. O tempo limite é de dez minutos. A opção de permitir sempre, coordenadas remotas e a recuperação de bloqueios gravados em perfis por versões anteriores continuam pendentes. [API WebView2](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2permissionrequestedeventargs3?view=webview2-1.0.3650.58).

No Windows, `agent:admin:clear-browser-data` fecha as abas da sessão indicada e espera a limpeza de dados dessa sessão pelo WebView2. `agent:admin:delete-browser-profile` usa a mesma limpeza e depois remove o perfil, remove seu vínculo com o proxy e devolve seus agentes à sessão compartilhada. O WebView2 mantém seu diretório de infraestrutura. [API ClearBrowsingDataAll](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/clear-browsing-data).

Ficam para os próximos lotes o uso de proxies configurados, a suspensão por inatividade, pop-ups de sites, imagem sobreposta, transmissão, automação e tomada de controle, outras permissões, autenticação, downloads e diagnósticos do navegador. Os detalhes de falhas de carregamento provêm do WebView2.

## Autenticação HTTP

`browser:http-sign-in-answer` continua indisponível no navegador local. O OpenRust cancela os desafios nativos. O contrato fixado em `a071978` envia o ID da aba e a escolha de cancelar ou fornecer credenciais. O backend original só abre o formulário para desafios de servidor Basic ou Digest na navegação principal por HTTPS. O formulário e a resposta seguem a aba. O contrato não inclui um identificador do desafio que permita rejeitar uma resposta atrasada quando surge outro pedido na mesma aba. [Contrato fixado](https://github.com/nightly-labs/openbot/blob/a071978b72729da4a15416314dd9b7665d141b92/packages/contracts/src/ipc-browser.ts#L53-L57) · [Filtros do backend original](https://github.com/nightly-labs/openbot/blob/a071978b72729da4a15416314dd9b7665d141b92/src/backend/browser-host.ts#L4127-L4198).

O evento `BasicAuthenticationRequested` identifica o WebView2 emissor e permite adiar a decisão daquele desafio. Seus argumentos trazem a URI, o texto do desafio e o objeto de resposta. O mesmo evento cobre autenticação de servidor e de proxy, e para um proxy a URI identifica o próprio proxy. Os argumentos não fornecem a origem do desafio como servidor ou proxy, o identificador do frame ou o `NavigationId` que ligaria o desafio à navegação principal. Uma requisição da página e uma navegação com a mesma URL podem ter a mesma URI e o mesmo texto de desafio. A identidade do WebView2, da aba, do perfil e da janela não desfaz essa ambiguidade. A resposta também não oferece um controle de retenção de credenciais. [Evento de autenticação](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2_10?view=webview2-1.0.3800.47) · [Argumentos do evento](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2basicauthenticationrequestedeventargs?view=webview2-1.0.4078.44) · [Argumentos da navegação](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2navigationstartingeventargs?view=webview2-1.0.4078.44) · [Resposta nativa](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2basicauthenticationresponse?view=webview2-1.0.4078.44).

O evento `Fetch.authRequired` do protocolo DevTools fornece identificadores da requisição e do frame e distingue servidor de proxy. A API Win32 não expõe um identificador comum entre esse evento e o desafio nativo adiado. [Protocolo DevTools](https://chromedevtools.github.io/devtools-protocol/tot/Fetch/#event-authRequired).

As fixtures de contrato usam dados fictícios em memória. Reproduzem desafios indistinguíveis para o host e respostas de formulários antigos após expiração, descarte ou troca de janela. Rode `bun test tests/browser-http-sign-in-contract.test.ts`.

## Validar

Antes do teste, rode `bun ui/build.mjs build` para gerar o bundle da interface com o layout do painel. Depois, gere no PowerShell um executável com identificador próprio. A janela do teste precisa aparecer para verificar a visibilidade da sobreposição.

```powershell
bun tests/browser-panel-layout.mjs
bun test tests/browser-teach-observer.test.ts
bun ui/gen-browser-element-picker.ts --check
$env:TAURI_CONFIG = '{"identifier":"org.openrust.browserruntime.smoke","app":{"windows":[{"label":"main","title":"OpenRust Browser Runtime Test","visible":true,"width":1280,"height":820,"dragDropEnabled":false}]}}'
cargo build --locked
node tests/browser-runtime-smoke.mjs target/debug/openrust.exe
cargo test --locked
Remove-Item Env:TAURI_CONFIG
```

O teste em Bun confere a adaptação do renderer fixado no repositório. O teste de integração usa Node.js com `WebSocket` nativo, um servidor HTTP local, uma home temporária e o depurador do WebView2 em uma porta local. Verifica painel lateral, expandido, janela destacada, sobreposição e janela flutuante, inclusive o escopo dos IPCs por janela e a continuidade do documento e dos cookies nas transições de janela. Também verifica o isolamento do seletor, a navegação por fragmento, as prévias JPEG, a restauração de abas e a limpeza e exclusão de perfis isolados. Use um build sem `TAURI_CONFIG` para distribuir.

Após mudanças nos canais, atualize [a cobertura](COVERAGE.md) com `bun ui/coverage.ts` e registre as lacunas no [roadmap](ROADMAP.md).
