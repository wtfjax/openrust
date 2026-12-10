# Cobertura do port

Gerado por `bun ui/coverage.ts`. Conta os canais IPC do contrato do OpenBot
(`packages/contracts/src/ipc-endpoints.ts`) que o backend em Rust responde. A contagem é estática e exclui os canais marcados como parciais no código.

**487 de 1004 canais (49%).**

| Área | Em Rust | Faltam |
|---|---:|---:|
| `messaging` | 4 | 60 |
| `servers` | 12 | 43 |
| `provider-admin` | 2 | 42 |
| `agent` | 166 | 38 |
| `voice` | 7 | 27 |
| `app` | 49 | 25 |
| `email` | 2 | 25 |
| `auth` | 16 | 19 |
| `host-admin` | 38 | 16 |
| `near-wallet` | 1 | 15 |
| `host` | 6 | 15 |
| `github-connector` | 1 | 14 |
| `browser` | 27 | 12 |
| `onepassword-connector` | 1 | 11 |
| `password-managers` | 1 | 10 |
| `hosted-servers` | 1 | 9 |
| `vault` | 9 | 8 |
| `billing` | 0 | 8 |
| `update` | 4 | 8 |
| `crm` | 2 | 8 |
| `provider-runtimes` | 0 | 7 |
| `computer-use` | 0 | 7 |
| `instance-transfer` | 1 | 7 |
| `remote-desktop` | 1 | 7 |
| `acp-registry` | 0 | 6 |
| `bitwarden-connector` | 1 | 6 |
| `agent-import` | 3 | 6 |
| `link-account` | 0 | 5 |
| `hosted-sites` | 0 | 5 |
| `license` | 0 | 5 |
| `routine-results` | 1 | 4 |
| `dynamic-island` | 12 | 3 |
| `custom-providers` | 1 | 3 |
| `custom-agents` | 2 | 3 |
| `credits` | 3 | 3 |
| `local-servers` | 0 | 3 |
| `notifications` | 3 | 3 |
| `workflows` | 29 | 3 |
| `agent-dock` | 11 | 2 |
| `background-processes` | 0 | 2 |
| `skills` | 14 | 2 |
| `marketplace-agents` | 5 | 2 |
| `agent-templates` | 5 | 2 |
| `shared` | 0 | 2 |
| `maintenance` | 1 | 1 |
| `browser-dock` | 6 | 1 |
| `mac-automation` | 0 | 1 |
| `provider-detection` | 4 | 1 |
| `referral` | 0 | 1 |
| `storage` | 12 | 1 |
| `terminal` | 5 | 0 |
| `routine-feed` | 3 | 0 |
| `plugins` | 2 | 0 |
| `marketplace` | 2 | 0 |
| `events` | 11 | 0 |

## Canais que faltam

### messaging

- `messaging:get-slack-overview` · parcial: estado vazio, sem integração local.
- `messaging:connect-slack-workspace`
- `messaging:disconnect-slack-workspace`
- `messaging:reconnect-slack-workspace`
- `messaging:set-slack-enabled`
- `messaging:add-slack-orchestrator`
- `messaging:get-discord-overview` · parcial: conexão direta de bots locais, sem vínculo pelo relay do OpenBot.
- `messaging:connect-discord-guild`
- `messaging:disconnect-discord-guild` · parcial: remove a credencial local, sem desvincular pelo relay do OpenBot.
- `messaging:reconnect-discord-guild` · parcial: reinicia a sessão local sem renovar o vínculo pelo relay.
- `messaging:list-discord-roles` · parcial: consulta direta com bot configurado localmente, sem relay.
- `messaging:get-telegram-overview` · parcial: consulta apenas os chats registrados no banco local, sem estado do transporte.
- `messaging:connect-telegram-chat` · parcial: vínculo local pela credencial registrada ou pelo conector local; fila selada e transporte contínuo pendentes.
- `messaging:disconnect-telegram-chat` · parcial: desativa e oculta o chat local, sem desvincular pelo relay.
- `messaging:reconnect-telegram-chat` · parcial: reativa a configuração local, sem abrir o transporte ou renovar o vínculo.
- `messaging:set-telegram-enabled` · parcial: persiste a pausa ou a reativação local, sem controlar um transporte.
- `messaging:add-telegram-orchestrator` · parcial: cria um agente de texto para os chats locais, sem avatar, seção ou vínculo pelo relay.
- `messaging:get-whatsapp-overview` · parcial: estado vazio, sem integração local.
- `messaging:start-whatsapp-link`
- `messaging:get-whatsapp-link-state`
- `messaging:cancel-whatsapp-link`
- `messaging:disconnect-whatsapp-number`
- `messaging:reconnect-whatsapp-number`
- `messaging:set-whatsapp-enabled`
- `messaging:add-whatsapp-orchestrator`
- `messaging:list-whatsapp-groups`
- `messaging:add-whatsapp-sender`
- `messaging:remove-whatsapp-sender`
- `messaging:answer-whatsapp-request`
- `messaging:set-whatsapp-own-number`
- `messaging:set-whatsapp-working-message`
- `messaging:set-whatsapp-status-reactions`
- `messaging:set-whatsapp-sender-read-only`
- `messaging:set-whatsapp-group-every-message`
- `messaging:host-overview` · parcial: Discord direto e configurações do Telegram local.
- `messaging:host-connect` · parcial: vincula o Telegram no servidor local com a credencial de equipe; servidores remotos pendentes.
- `messaging:host-disconnect` · parcial: Discord e Telegram locais, sem desvincular pelo relay.
- `messaging:host-reconnect` · parcial: reinicia a sessão do Discord local e reativa a configuração do Telegram local.
- `messaging:host-set-enabled` · parcial: Discord local e configuração do Telegram local.
- `messaging:host-add-orchestrator` · parcial: cria um agente dedicado para Discord ou Telegram no host local.
- `messaging:host-get-discord-access` · parcial: somente servidor local.
- `messaging:host-list-discord-roles` · parcial: somente servidor local, sem relay.
- `messaging:host-set-discord-access` · parcial: somente servidor local.
- `messaging:host-get-whatsapp-overview`
- `messaging:host-start-whatsapp-link`
- `messaging:host-get-whatsapp-link-state`
- `messaging:host-cancel-whatsapp-link`
- `messaging:host-disconnect-whatsapp-number`
- `messaging:host-reconnect-whatsapp-number`
- `messaging:host-set-whatsapp-enabled`
- `messaging:host-add-whatsapp-orchestrator`
- `messaging:host-list-whatsapp-groups`
- `messaging:host-add-whatsapp-sender`
- `messaging:host-remove-whatsapp-sender`
- `messaging:host-answer-whatsapp-request`
- `messaging:host-set-whatsapp-own-number`
- `messaging:host-set-whatsapp-working-message`
- `messaging:host-set-whatsapp-status-reactions`
- `messaging:host-set-whatsapp-sender-read-only`
- `messaging:host-set-whatsapp-group-every-message`

### servers

- `servers:select` · parcial: apenas o servidor local, sem troca de conexão remota.
- `servers:reorder` · parcial: valida a ordem vazia de servidores remotos no modo local.
- `servers:set-hidden`
- `servers:join`
- `servers:preview-invite`
- `servers:login`
- `servers:retry-connection`
- `servers:remove`
- `servers:get-presence` · parcial: presença disponível apenas para o host local.
- `servers:get-presence-for` · parcial: leitura do host local, sem consulta de sessões remotas.
- `servers:refresh-identity`
- `servers:list-members`
- `servers:update-member`
- `servers:remove-member`
- `servers:list-invites`
- `servers:revoke-invite`
- `servers:create-invite`
- `servers:get-owner-transfer`
- `servers:start-owner-transfer`
- `servers:cancel-owner-transfer`
- `servers:set-typing`
- `servers:presence`
- `servers:list-direct-threads`
- `servers:read-direct-conversation`
- `servers:read-direct-conversation-page`
- `servers:send-direct-message`
- `servers:mark-direct-read`
- `servers:set-direct-typing`
- `servers:direct-message`
- `servers:direct-typing`
- `servers:invite`
- `servers:mcp:sign-in`
- `servers:mcp:sign-in-page`
- `servers:mcp:sign-in-relay`
- `servers:mcp:open-sign-in-relay`
- `servers:mcp:complete-sign-in-relay`
- `servers:mcp:cancel-sign-in`
- `servers:mcp:copy-sign-in-link`
- `servers:mcp:sign-out`
- `servers:mcp:list-sign-ins`
- `servers:mcp:sign-in-app`
- `servers:mcp:save-sign-in-app`
- `servers:mcp:remove-sign-in-app`

### provider-admin

- `provider-admin:start-code-login`
- `provider-admin:submit-code-login`
- `provider-admin:cancel-code-login`
- `provider-admin:start-host-sign-in`
- `provider-admin:host-sign-in-status`
- `provider-admin:cancel-host-sign-in`
- `provider-admin:accounts` · parcial: contas, vínculos e preferências de pools locais; faltam modelos por conta, Live Voice e administração remota.
- `provider-admin:account-usage` · parcial: retorna as leituras das contas padrão locais; faltam contas de assinatura adicionais e servidores remotos.
- `provider-admin:start-account-sign-in`
- `provider-admin:account-sign-in-status` · parcial: indica que não há tentativa local de login em andamento; o login gerenciado ainda falta.
- `provider-admin:cancel-account-sign-in`
- `provider-admin:connect-account-key` · parcial: cadastro local de chaves de Claude e Codex; seleção em turnos apenas no Codex.
- `provider-admin:start-account-code-login`
- `provider-admin:submit-account-code-login`
- `provider-admin:account-code-login-status` · parcial: indica que não há tentativa local de login em andamento; o login por código ainda falta.
- `provider-admin:cancel-account-code-login`
- `provider-admin:host-default-provider` · parcial: consulta do servidor local; falta a administração de servidores remotos.
- `provider-admin:set-host-default-provider` · parcial: preferência do servidor local; falta a administração de servidores remotos.
- `provider-admin:rename-account` · parcial: altera o nome de uma conta registrada no servidor local.
- `provider-admin:remove-account` · parcial: remove conta adicional local e sua chave; preserva contas em uso e não gerencia sessões externas.
- `provider-admin:set-account-pool` · parcial: grava estratégia e exclusões locais para Claude e Codex, sem roteamento automático.
- `provider-admin:set-live-voice-account`
- `provider-admin:usage-resets`
- `provider-admin:reset-usage`
- `provider-admin:sign-out`
- `provider-admin:start-relay-sign-in`
- `provider-admin:start-account-relay-sign-in`
- `provider-admin:relay-sign-in-status`
- `provider-admin:open-relay-sign-in`
- `provider-admin:paste-relay-sign-in`
- `provider-admin:cancel-relay-sign-in`
- `provider-admin:set-api-key` · parcial: credencial local para Claude, Codex e Antigravity; instalação de CLI e login gerenciado ainda faltam.
- `provider-admin:clear-api-key` · parcial: remove a credencial do OpenRust; a conta global da CLI permanece intacta.
- `provider-admin:get-runtimes` · parcial: consulta de runtimes apenas no servidor local.
- `provider-admin:download-runtime` · parcial: prepara a instalação isolada do Codex no servidor local Windows x64.
- `provider-admin:cancel-runtime` · parcial: cancela a operação local do Codex no Windows x64.
- `provider-admin:check-runtime-updates` · parcial: no servidor local, confere apenas os metadados do Codex.
- `provider-admin:save-custom-provider` · parcial: endpoint HTTP local; administração remota e configuração gerenciada de CLI ainda faltam.
- `provider-admin:update-custom-provider` · parcial: endpoint HTTP local; administração remota e migração automática de agentes ainda faltam.
- `provider-admin:delete-custom-provider` · parcial: remoção local de endpoint sem uso; administração remota e migração automática ainda faltam.
- `provider-admin:provider-use` · parcial: consulta quais provedores estão desligados no servidor local.
- `provider-admin:set-provider-use` · parcial: altera o uso de provedores nativos do servidor local.

### agent

- `agent:get-analytics` · parcial: atividade do chat principal local; sem registros históricos de tokens, custos ou modelos.
- `agent:channels:list` · parcial: lista histórico, sessões e tarefas de rotinas locais; faltam outras tarefas e remoto
- `agent:channels:read` · parcial: pagina histórico, menções e tarefas de rotinas locais; faltam outras tarefas e remoto
- `agent:channels:command` · parcial: executa menções e controla tarefas de rotinas locais; faltam outras tarefas, anexos, roteamento automático e remoto
- `agent:channels:delete-message` · parcial: protege os registros de tarefas de rotinas locais; faltam outras tarefas e servidores remotos
- `agent:channels:clear-context` · parcial: marca o novo contexto e desvincula sessões de menções e rotinas locais; faltam outras tarefas e remoto
- `agent:channels:delete-history` · parcial: apaga o histórico, encerra tarefas de rotinas locais e desvincula sessões; faltam outras tarefas e remoto
- `agent:channels:compact-context` · parcial: compacta sessões locais de menções e rotinas, inclusive isoladas; faltam outras tarefas e remoto
- `agent:channels:compact-availability` · parcial: detecta membros locais compatíveis, inclusive em canais isolados; falta consultar servidores remotos
- `agent:generate-profile` · parcial: sessão local isolada, com protocolo ACP v1 validado e proteção da sessão principal. Pendem servidores remotos e contenção de ferramentas internas dos clientes ACP.
- `agent:ask-side-question` · parcial: chat e tarefas locais com sessões ACP protegidas por ID. Pendem servidores remotos e contenção de ferramentas internas dos clientes ACP.
- `agent:save-skill-suggestion` · parcial: salva sugestões registradas no chat local. Pendem geração automática das sugestões e servidores remotos.
- `agent:paste-message-link` · parcial: o encaminhamento de login do servidor de equipe fica desligado.
- `agent:cancel-message-link` · parcial: o encaminhamento de login do servidor de equipe fica desligado.
- `agent:withdraw-feedback`
- `agent:compact-context` · parcial: compacta o chat local; falta encaminhar ao servidor remoto.
- `agent:tasks:compact-context` · parcial: compacta a sessão da tarefa local; falta encaminhar ao servidor remoto.
- `agent:read-media-approval`
- `agent:respond-to-media-approval`
- `agent:respond-to-credits-hold`
- `agent:respond-to-browser-secret`
- `agent:respond-to-browser-takeover`
- `agent:sync-changed`
- `agent:automation-run-command`
- `agent:channel-folders:choose` · parcial: salva a seleção, sem conceder acesso aos membros
- `agent:channel-folders:add` · parcial: salva a pasta, sem conceder acesso aos membros
- `agent:channel-folders:remove` · parcial: remove a pasta das configurações; a concessão aos membros ainda falta
- `agent:channel-routines:create` · parcial: agenda rotinas locais com uma tarefa, inclusive em canais isolados; faltam múltiplos destinatários e remoto.
- `agent:channel-routines:update` · parcial: reagenda rotinas locais com uma tarefa, inclusive em canais isolados; faltam múltiplos destinatários e remoto.
- `agent:channel-routines:test` · parcial: vincula uma tarefa ao responsável ou único membro, inclusive em canais isolados; faltam múltiplos destinatários e remoto.
- `agent:attachment-download` · parcial: progresso no salvamento individual local; a interface original acompanha apenas transferências remotas
- `agent:attachment-import-progress` · parcial: progresso da gravação local na janela que iniciou a importação; transferência remota pendente
- `agent:admin:preview-template` · parcial: prévia local, sem publicação ou leitura remota.
- `agent:admin:publish-template`
- `agent:admin:unpublish-template`
- `agent:admin:set-browser-profile-proxy` · parcial: persiste a configuração; sai com erro se houver abas no perfil
- `agent:admin:read-github-skills`
- `agent:admin:add-template-agent` · parcial: instalação de modelos empacotados e públicos no servidor local.

### voice

- `voice:get-model-status`
- `voice:get-model-statuses`
- `voice:prepare-model` · parcial: prepara o ditado pela rota configurada; faltam os modelos locais.
- `voice:download-model`
- `voice:cancel-model-download`
- `voice:remove-model`
- `voice:transcribe` · parcial: usa servidor de voz configurado; faltam os modelos locais e os provedores nativos.
- `voice:set-api-key`
- `voice:start-stream`
- `voice:append-stream`
- `voice:finish-stream`
- `voice:cancel-stream`
- `voice:model-status`
- `voice:stream-transcript`
- `voice:set-speech-settings` · parcial: grava a preferência local; falta atualizar o estado dos modelos de fala.
- `voice:get-speech-model-status`
- `voice:set-speech-api-key`
- `voice:download-speech-model`
- `voice:cancel-speech-model-download`
- `voice:remove-speech-model`
- `voice:speak` · parcial: usa servidor de voz configurado; faltam os modelos locais e os provedores nativos.
- `voice:warm-speech`
- `voice:keep-recording`
- `voice:speech-model-status`
- `voice:start-live`
- `voice:stop-live`
- `voice:live-event`

### app

- `app:get-remote-network-route`
- `app:set-remote-network-route`
- `app:open-chat-window` · parcial: abre conversas do servidor local; faltam os servidores remotos.
- `app:open-email-window` · parcial: abre a interface local; faltam os servidores remotos e o backend de e-mail.
- `app:open-dashboard-window` · parcial: abre o painel do servidor local; faltam os servidores remotos.
- `app:set-provider-on` · parcial: preferência local para provedores nativos, sem inicialização de clientes gerenciados.
- `app:connect-provider`
- `app:connect-provider-mainland-china`
- `app:cancel-provider-sign-in`
- `app:restart-provider`
- `app:cancel-provider-restart`
- `app:choose-installed-cli` · parcial: escolhe CLIs locais e a cópia verificada do Codex no Windows x64.
- `app:update-provider-cli` · parcial: aguarda a instalação isolada do Codex fixado no Windows x64 e devolve AgentStatus.
- `app:set-provider-api-key` · parcial: usa o mesmo armazenamento local de chaves do servidor.
- `app:clear-provider-api-key` · parcial: remove a credencial do OpenRust; a conta global da CLI permanece intacta.
- `app:start-provider-code-login`
- `app:cancel-provider-code-login`
- `app:connect-provider-account`
- `app:connect-provider-account-key` · parcial: cadastro local de chaves oficiais de Claude e Codex; faltam outros provedores.
- `app:cancel-provider-account-sign-in`
- `app:rename-provider-account` · parcial: altera apenas metadados de contas registradas no OpenRust.
- `app:remove-provider-account` · parcial: remove conta adicional local e sua chave; preserva contas em uso e não gerencia sessões externas.
- `app:set-provider-account-pool` · parcial: grava preferências locais para Claude e Codex, sem roteamento automático.
- `app:set-live-voice-account`
- `app:sign-out-provider`

### email

- `email:overview`
- `email:detect`
- `email:add-account`
- `email:update-account`
- `email:remove-account`
- `email:list`
- `email:thread`
- `email:apply`
- `email:send`
- `email:save-attachment`
- `email:inline-picture`
- `email:save-draft`
- `email:delete-draft`
- `email:enhance`
- `email:templates`
- `email:save-template`
- `email:remove-template`
- `email:save-signature`
- `email:remove-signature`
- `email:set-default-signature`
- `email:signature-cards`
- `email:save-signature-card`
- `email:add-picture`
- `email:picture`
- `email:suggest`

### auth

- `auth:request-email-code` · parcial: login por e-mail no Windows com opção explícita, sem SSO de empresa.
- `auth:verify-email-code` · parcial: valida o desafio por e-mail no Windows com opção explícita.
- `auth:create-mobile-connect`
- `auth:cancel-mobile-connect`
- `auth:get-mobile-connect-link`
- `auth:create-mobile-connect-link`
- `auth:revoke-mobile-connect-link`
- `auth:open-company-sign-in`
- `auth:company-sign-in:get`
- `auth:company-sign-in:test`
- `auth:company-sign-in:cancel-test`
- `auth:company-sign-in:set-enabled`
- `auth:company-sign-in:remove`
- `auth:company-sign-in:create-scim-token`
- `auth:company-sign-in:revoke-scim-token`
- `auth:accept-owner-transfer`
- `auth:decline-owner-transfer`
- `auth:owner-transfers-changed`
- `auth:extension-sign-in-requests-changed` · parcial: notifica o fim de uma pausa; faltam atualizações iniciadas pelo servidor.

### host-admin

- `host-admin:update-identity` · parcial: servidor local; atualização de servidores remotos depende da hospedagem.
- `host-admin:rotate-host-key`
- `host-admin:restart-host`
- `host-admin:get-release-status`
- `host-admin:check-release`
- `host-admin:get-update-status`
- `host-admin:check-for-update`
- `host-admin:start-update`
- `host-admin:cancel-update`
- `host-admin:set-update-settings`
- `host-admin:get-update-early-access`
- `host-admin:set-update-early-access`
- `host-admin:get-signal-home`
- `host-admin:set-signal-home`
- `host-admin:get-voice-model`
- `host-admin:change-voice-model`

### near-wallet

- `near-wallet:create`
- `near-wallet:set-budget`
- `near-wallet:set-agents`
- `near-wallet:renew-grant`
- `near-wallet:freeze`
- `near-wallet:unfreeze`
- `near-wallet:deposit`
- `near-wallet:save-rule`
- `near-wallet:remove-rule`
- `near-wallet:allow-payment`
- `near-wallet:open-signing`
- `near-wallet:cancel-signing`
- `near-wallet:check-backup`
- `near-wallet:disconnect`
- `near-wallet:changed`

### host

- `host:get-analytics` · parcial: atividade dos chats principais locais; faltam tokens, custos, modelos, fluxos, habilidades e servidores remotos.
- `host:configure` · parcial: registra a identidade e a credencial com login opcional no Windows; transporte e publicação da imagem pendentes.
- `host:update-identity` · parcial: atualiza nome e identidade locais; publicação de logotipo e aparência na conta pendentes.
- `host:rotate-identity-key`
- `host:get-presence` · parcial: proprietário registrado e desconectado; sessões e digitação dependem do transporte de equipe.
- `host:start`
- `host:stop`
- `host:recheck-screen-recording`
- `host:update-member` · parcial: altera o diretório e as sessões na conta; auditoria e permissões locais de membros dependem do host de equipe.
- `host:remove-member` · parcial: revoga membro e sessões na conta; limpeza das preferências e permissões locais depende do host de equipe.
- `host:list-sessions`
- `host:revoke-session`
- `host:get-remote-control-policy`
- `host:set-remote-control-policy`
- `host:stop-remote-control`

### github-connector

- `github-connector:connect`
- `github-connector:cancel`
- `github-connector:disconnect`
- `github-connector:repositories`
- `github-connector:open-verification`
- `github-connector:open-install`
- `github-connector:changed`
- `github-connector:host-status`
- `github-connector:host-connect`
- `github-connector:host-cancel`
- `github-connector:host-disconnect`
- `github-connector:host-repositories`
- `github-connector:host-open-verification`
- `github-connector:host-open-install`

### browser

- `browser:take-control`
- `browser:release-control`
- `browser:answer-permission` · parcial: geolocalização pontual na aba ativa da janela principal; permitir sempre, coordenadas remotas e bloqueios legados pendentes
- `browser:teach-start` · parcial: observação manual da página principal do WebView2; frames e controle por agente pendentes
- `browser:teach-stop` · parcial: exporta os passos locais de navegação e os papéis de controles clicados; nomes dos alvos e frames pendentes
- `browser:start-live-view`
- `browser:stop-live-view`
- `browser:live-view-event`
- `browser:picture-in-picture-open` · parcial: janela flutuante para a aba WebView2 local; transmissão remota pendente
- `browser:local-sign-in-open`
- `browser:local-sign-in-finish`
- `browser:http-sign-in-answer`

### onepassword-connector

- `onepassword-connector:check-setup`
- `onepassword-connector:install-cli`
- `onepassword-connector:open-app`
- `onepassword-connector:connect`
- `onepassword-connector:connect-with-token`
- `onepassword-connector:cancel`
- `onepassword-connector:disconnect`
- `onepassword-connector:changed`
- `onepassword-connector:host-status`
- `onepassword-connector:host-connect-with-token`
- `onepassword-connector:host-disconnect`

### password-managers

- `password-managers:connect`
- `password-managers:cancel`
- `password-managers:disconnect`
- `password-managers:open-sign-in`
- `password-managers:changed`
- `password-managers:host-list`
- `password-managers:host-connect`
- `password-managers:host-cancel`
- `password-managers:host-disconnect`
- `password-managers:host-open-sign-in`

### hosted-servers

- `hosted-servers:plans`
- `hosted-servers:create`
- `hosted-servers:open-checkout`
- `hosted-servers:open-custom-checkout`
- `hosted-servers:delete`
- `hosted-servers:lifecycle`
- `hosted-servers:wake`
- `hosted-servers:restart`
- `hosted-servers:create-server-claim`

### vault

- `vault:host-list` · parcial: cofre local no Windows; falta o transporte remoto.
- `vault:host-save` · parcial: cofre local no Windows; falta o transporte remoto.
- `vault:host-delete` · parcial: cofre local no Windows; falta o transporte remoto.
- `vault:host-reveal` · parcial: cofre local no Windows; falta o transporte remoto.
- `vault:host-copy` · parcial: cofre local no Windows; falta o transporte remoto.
- `vault:host-reset` · parcial: cofre local no Windows; falta o transporte remoto.
- `vault:host-codes` · parcial: cofre local no Windows; falta o transporte remoto.
- `vault:host-import-csv` · parcial: cofre local no Windows; falta o transporte remoto.

### billing

- `billing:get-state`
- `billing:open-portal`
- `billing:buy-storage`
- `billing:preview-plan-change`
- `billing:change-plan`
- `billing:request-plan-move`
- `billing:get-details`
- `billing:set-details`

### update

- `update:get-status` · parcial: estado da consulta de versões, sem fluxo de instalação.
- `update:check` · parcial: consulta a versão estável publicada no GitHub, sem instalador integrado.
- `update:download` · parcial: devolve o estado atual enquanto falta uma fonte confiável para baixar a atualização.
- `update:install` · parcial: informa que não há atualização preparada enquanto falta uma fonte confiável.
- `update:cancel-scheduled-restart` · parcial: preserva o estado quando não há instalação agendada.
- `update:restart-when-idle` · parcial: reabre o OpenRust em repouso, sem instalar versões publicadas.
- `update:restart-now` · parcial: adianta apenas a reabertura do app já agendada.
- `update:event` · parcial: emite mudanças da consulta, sem eventos de instalação.

### crm

- `crm:overview`
- `crm:customers`
- `crm:payments`
- `crm:activity`
- `crm:apply`
- `crm:source-connect`
- `crm:source-disconnect`
- `crm:source-sync`

### provider-runtimes

- `provider-runtimes:get-status` · parcial: catálogo e estado da instalação isolada do Codex.
- `provider-runtimes:download` · parcial: instala o Codex verificado em um diretório isolado no Windows x64.
- `provider-runtimes:cancel` · parcial: cancela a transferência ou a preparação da instalação do Codex no Windows x64.
- `provider-runtimes:measure-download` · parcial: mede cópias com recibo verificável e o cache fixado do Codex.
- `provider-runtimes:remove-download` · parcial: remove cópias expiradas com recibo verificável e o cache fixado do Codex.
- `provider-runtimes:check-for-updates` · parcial: confere apenas os metadados do Codex.
- `provider-runtimes:event` · parcial: publica mudanças do catálogo e da instalação do Codex.

### computer-use

- `computer-use:get-state`
- `computer-use:open-permission-pane`
- `computer-use:close-permission-help`
- `computer-use:get-permission-app`
- `computer-use:start-permission-app-drag`
- `computer-use:reveal-permission-app`
- `computer-use:highlight-placement`

### instance-transfer

- `instance-transfer:summary` · parcial: resumo local; faltam servidores remotos
- `instance-transfer:export` · parcial: ZIP local inclui histórico de texto e pastas da barra lateral; faltam anexos, tarefas, canais, preferências e servidores remotos
- `instance-transfer:choose` · parcial: prévia de ZIP local; falta upload para servidores remotos
- `instance-transfer:apply` · parcial: restaura agentes, histórico de texto e pastas da barra lateral; faltam anexos, tarefas, canais, instalação de habilidades, preferências e servidores remotos
- `instance-transfer:discard` · parcial: encerra a prévia local; falta descarte em servidor remoto
- `instance-transfer:copy`
- `instance-transfer:upload-progress`

### remote-desktop

- `remote-desktop:check-setup`
- `remote-desktop:open-setup`
- `remote-desktop:test`
- `remote-desktop:connect`
- `remote-desktop:select-display`
- `remote-desktop:disconnect`
- `remote-desktop:event`

### acp-registry

- `acp-registry:search` · parcial: catálogo local com atualização oficial e fallback embutido; falta o servidor remoto.
- `acp-registry:installed` · parcial: instalações do servidor local vinculadas ao perfil ACP.
- `acp-registry:status` · parcial: operações e falhas do servidor local.
- `acp-registry:install` · parcial: binários Windows com SHA-256 em origens permitidas; faltam npx, uvx, verificação ACP em execução e servidores remotos.
- `acp-registry:cancel` · parcial: cancelamento local antes da publicação do perfil.
- `acp-registry:remove` · parcial: remove arquivos verificados de gerações locais; mantém arquivos legados sem manifesto e falta o servidor remoto.

### bitwarden-connector

- `bitwarden-connector:connect`
- `bitwarden-connector:disconnect`
- `bitwarden-connector:changed`
- `bitwarden-connector:host-status`
- `bitwarden-connector:host-connect`
- `bitwarden-connector:host-disconnect`

### agent-import

- `agent-import:choose` · parcial: prévia e validação de ZIP local, sem upload remoto.
- `agent-import:apply` · parcial: ZIP local; habilidades ficam em arquivo, rotinas ficam pausadas e servidores remotos seguem pendentes.
- `agent-import:discard` · parcial: encerra a prévia local, sem sessão de upload remoto.
- `agent-import:read-hermes` · parcial: prévia local, sem leitura por servidor remoto.
- `agent-import:apply-hermes` · parcial: aplicação local com rotinas pausadas e arquivos de habilidades para agentes novos. MCP e modo remoto pendentes.
- `agent-import:discard-hermes` · parcial: encerra o token da prévia local.

### link-account

- `link-account:status`
- `link-account:connect`
- `link-account:cancel`
- `link-account:disconnect`
- `link-account:changed`

### hosted-sites

- `hosted-sites:list`
- `hosted-sites:choose-directory`
- `hosted-sites:publish`
- `hosted-sites:replace`
- `hosted-sites:delete`

### license

- `license:get-state`
- `license:open-checkout`
- `license:set-users`
- `license:change-plan`
- `license:set-renewal`

### routine-results

- `routine-results:options` · parcial: lista canais de texto do Discord e chats verificados do Telegram no host local.
- `routine-results:destination` · parcial: lê escolhas locais de Discord e Telegram, sem relay.
- `routine-results:set-destination` · parcial: grava canais Discord e chats Telegram locais verificados, com entrega nesses destinos.
- `routine-results:resend` · parcial: repete falhas confirmadas no Discord e no Telegram local, preservando as partes já aceitas.

### dynamic-island

- `dynamic-island:perform-action` · parcial: navega e executa ações críticas locais; faltam servidores remotos.
- `dynamic-island:action` · parcial: emite navegação e resolução de pedidos locais; faltam servidores remotos.
- `dynamic-island:open-browser-takeover` · parcial: abre abas locais vinculadas ao agente; faltam abas remotas.

### custom-providers

- `custom-providers:save` · parcial: endpoint HTTP local; configuração gerenciada dos CLIs OpenCode e Pi ainda falta.
- `custom-providers:delete` · parcial: remoção local de endpoint sem modelos em uso; migração automática de agentes ainda falta.
- `custom-providers:update` · parcial: endpoint HTTP local; migração automática de agentes e reinício de CLI ainda faltam.

### custom-agents

- `custom-agents:list` · parcial: lista persistente local. Pendente consulta a servidores remotos.
- `custom-agents:save` · parcial: perfis ACP locais em SQLite. Pendente administração remota.
- `custom-agents:delete` · parcial: perfis locais sem referências. Pendem administração remota e migração automática de modelos.

### credits

- `credits:open-checkout`
- `credits:transfer`
- `credits:redeem`

### local-servers

- `local-servers:create`
- `local-servers:restart`
- `local-servers:delete`

### notifications

- `notifications:test` · parcial: adaptador nativo Windows ligado. Exibição real ainda não verificada.
- `notifications:opened-event` · parcial: callback Windows ligado. Clique real com o app aberto ainda não verificado.
- `notifications:workflow-opened-event` · parcial: callback Windows ligado. Clique real com o app aberto ainda não verificado.

### workflows

- `workflows:rotate-webhook-secret` · parcial: receptor local em loopback no Windows; faltam relay e assinaturas Standard Webhooks
- `workflows:github-options` · parcial: consulta local com credencial do Windows; faltam conector GitHub App, catálogo e servidores remotos
- `workflows:github-run-last-event` · parcial: recupera o mesmo pedido gravado localmente; novos eventos exigem o conector GitHub.

### agent-dock

- `agent-dock:perform-action` · parcial: envia mensagens e opera assentos, threads e pedidos locais; faltam servidores remotos e resolução de takeover.
- `agent-dock:action` · parcial: emite ações locais e abertura de threads para a janela principal; faltam servidores remotos e resolução de takeover.

### background-processes

- `background-processes:list` · parcial: processos deixados pelo Claude e ACP neste OpenRust; faltam retomada após reinício, outros runtimes e servidores remotos.
- `background-processes:stop` · parcial: encerra um grupo local identificado de Claude ou ACP; faltam outros runtimes e servidores remotos.

### skills

- `skills:choose-package` · parcial: prévia local de pasta e ZIP; publicação no catálogo pendente
- `skills:submit` · parcial: validação local do pacote e dos dados da revisão; envio autenticado pendente

### marketplace-agents

- `marketplace-agents:preview`
- `marketplace-agents:submit`

### agent-templates

- `agent-templates:publish`
- `agent-templates:unpublish`

### shared

- `shared:list-tables` · parcial: lista tabelas, responsáveis e contagens locais no banco do OpenBot; falta consultar servidores remotos com a capacidade de tabelas compartilhadas.
- `shared:delete-table` · parcial: remove uma tabela local e seu registro de propriedade na mesma transação; falta a operação nos servidores remotos.

### maintenance

- `maintenance:export-diagnostics` · parcial: inclui estado e histórico do atualizador Rust; faltam histórico do Electron e sessões de controle

### browser-dock

- `browser-dock:set-frame` · parcial: dimensões, âncora e recolhimento temporizado; vidro nativo pendente

### mac-automation

- `mac-automation:request`

### provider-detection

- `provider-detection:discover-models` · parcial: o catálogo depende do cache local do OpenCode. Credenciais por HTTP ficam restritas a loopback.

### referral

- `referral:get-state`

### storage

- `storage:remove-removable-runtimes` · parcial: instalações locais identificadas por manifesto e cache verificado do Codex no Windows x64.

## Canais completos

<details>
<summary>Mostrar os canais completos por área</summary>

**`messaging`**

- `messaging:set-discord-enabled`
- `messaging:add-discord-orchestrator`
- `messaging:get-discord-access`
- `messaging:set-discord-access`

**`servers`**

- `servers:list`
- `servers:set-muted`
- `servers:set-notification-level`
- `servers:take-pending-invite`
- `servers:event`
- `servers:mcp:list`
- `servers:mcp:save`
- `servers:mcp:remove`
- `servers:mcp:set-enabled`
- `servers:mcp:test`
- `servers:mcp:get-access`
- `servers:mcp:set-access`

**`provider-admin`**

- `provider-admin:get-api-key-state`
- `provider-admin:list-custom-providers`

**`agent`**

- `agent:get-status`
- `agent:get-runtime-snapshot`
- `agent:get-usage`
- `agent:list-models`
- `agent:list`
- `agent:session-settings:read`
- `agent:session-settings:set`
- `agent:session-settings:reset`
- `agent:list-installed-skills`
- `agent:channels:delete`
- `agent:channels:set-image`
- `agent:get-sidebar-layout`
- `agent:mutate-sidebar-layout`
- `agent:sidebar-pins:get`
- `agent:sidebar-pins:set`
- `agent:sidebar-pins:seed`
- `agent:hidden:list`
- `agent:hidden:set`
- `agent:notification-levels:list`
- `agent:notification-levels:set`
- `agent:notification-rules:get`
- `agent:notification-rules:set-defaults`
- `agent:notification-rules:set-exception`
- `agent:notification-rules:remove-exception`
- `agent:save-profile`
- `agent:create`
- `agent:duplicate`
- `agent:update`
- `agent:set-avatar`
- `agent:set-voices`
- `agent:delete`
- `agent:read-conversation`
- `agent:read-conversation-page`
- `agent:search-conversation-messages`
- `agent:open-message-link`
- `agent:search-conversation-files`
- `agent:list-conversation-reads`
- `agent:mark-conversation-read`
- `agent:mark-conversation-unread`
- `agent:send-message`
- `agent:set-message-reaction`
- `agent:delete-conversation-message`
- `agent:list-queue`
- `agent:list-active-queues`
- `agent:list-waits`
- `agent:cancel-wait`
- `agent:list-pinned-messages`
- `agent:set-message-pinned`
- `agent:tasks:list`
- `agent:tasks:list-archived`
- `agent:tasks:read`
- `agent:tasks:read-page`
- `agent:tasks:read-around`
- `agent:tasks:start`
- `agent:tasks:run-queued-message`
- `agent:tasks:branch`
- `agent:tasks:stop`
- `agent:tasks:close`
- `agent:tasks:reopen`
- `agent:tasks:rename`
- `agent:tasks:delete`
- `agent:tasks:reads`
- `agent:tasks:mark-read`
- `agent:acknowledge-failed-turn`
- `agent:cancel-queued-message`
- `agent:steer-queued-message`
- `agent:edit-queued-message`
- `agent:update-queued-message`
- `agent:reorder-queue`
- `agent:interrupt`
- `agent:retry-turn`
- `agent:clear-context`
- `agent:delete-history`
- `agent:respond-to-prompt`
- `agent:respond-to-approval`
- `agent:read-pending-approval`
- `agent:set-credits-ask-muted`
- `agent:read-credits-ask-muted`
- `agent:list-pending-prompts`
- `agent:event`
- `agent:get-memory-selection`
- `agent:set-memory-inclusion`
- `agent:list-memories`
- `agent:create-memory`
- `agent:update-memory`
- `agent:delete-memory`
- `agent:clear-memories`
- `agent:list-routines`
- `agent:create-routine`
- `agent:update-routine`
- `agent:delete-routine`
- `agent:test-routine`
- `agent:list-routine-runs`
- `agent:routine-calendar`
- `agent:channel-memories:list`
- `agent:channel-memories:create`
- `agent:channel-memories:update`
- `agent:channel-memories:delete`
- `agent:channel-memories:clear`
- `agent:channel-folders:list`
- `agent:channel-folders:browse`
- `agent:channel-routines:list`
- `agent:channel-routines:delete`
- `agent:channel-routines:runs`
- `agent:import-attachment-data`
- `agent:choose-attachments`
- `agent:discard-draft-attachment`
- `agent:download-attachments`
- `agent:open-attachment`
- `agent:stop-attachment-download`
- `agent:open-shared-file`
- `agent:open-workspace-file`
- `agent:preview-shared-file`
- `agent:preview-workspace-file`
- `agent:release-file-preview`
- `agent:add-preview-page`
- `agent:list-workspace-directory`
- `agent:folders:list`
- `agent:folders:choose`
- `agent:folders:add`
- `agent:folders:remove`
- `agent:folders:exclusions:choose`
- `agent:folders:exclusions:add`
- `agent:folders:exclusions:remove`
- `agent:folders:browse`
- `agent:instructions:read`
- `agent:instructions:save`
- `agent:instructions:reveal`
- `agent:import-attachments`
- `agent:admin:get-host-settings`
- `agent:admin:update-host-settings`
- `agent:admin:get-backup-models`
- `agent:admin:update-backup-models`
- `agent:admin:get-new-chat`
- `agent:admin:update-new-chat`
- `agent:admin:get-plan-card`
- `agent:admin:update-plan-card`
- `agent:admin:get-builtin-memory`
- `agent:admin:update-builtin-memory`
- `agent:admin:get-fast-mode`
- `agent:admin:update-fast-mode`
- `agent:admin:list-browser-profiles`
- `agent:admin:create-browser-profile`
- `agent:admin:edit-browser-profile`
- `agent:admin:clear-browser-data`
- `agent:admin:delete-browser-profile`
- `agent:admin:get-browser-profile`
- `agent:admin:update-browser-profile`
- `agent:admin:get-agent-defaults`
- `agent:admin:update-agent-defaults`
- `agent:admin:set-agent-default-choice`
- `agent:admin:list-browser-proxies`
- `agent:admin:save-browser-proxy`
- `agent:admin:delete-browser-proxy`
- `agent:admin:get-browser-computer-sharing`
- `agent:admin:set-browser-computer-sharing`
- `agent:admin:list-browser-tab-profiles`
- `agent:admin:get-settings`
- `agent:admin:update-settings`
- `agent:admin:list-skills`
- `agent:admin:install-skill`
- `agent:admin:uninstall-skill`
- `agent:admin:set-skill-enabled`
- `agent:admin:list-library-skills`
- `agent:admin:delete-library-skills`
- `agent:admin:add-marketplace-agent`

**`voice`**

- `voice:get-settings`
- `voice:set-settings`
- `voice:get-speech-settings`
- `voice:get-server`
- `voice:probe-server`
- `voice:set-server`
- `voice:server-settings`

**`app`**

- `app:get-info`
- `app:get-setup-state`
- `app:save-setup`
- `app:setup-state`
- `app:get-analytics-preference`
- `app:get-analytics-default`
- `app:analytics-preference`
- `app:set-analytics-preference`
- `app:report-renderer-timing`
- `app:get-approval-automation`
- `app:approval-automation`
- `app:get-busy-message-mode`
- `app:get-agent-defaults`
- `app:get-agent-memory-limit`
- `app:agent-memory-limit`
- `app:get-remote-session-reuse`
- `app:set-remote-session-reuse`
- `app:get-behavior-preference`
- `app:set-behavior-preference`
- `app:get-language-preference`
- `app:set-language-preference`
- `app:language-preference`
- `app:get-logo-color-preference`
- `app:set-logo-color-preference`
- `app:logo-color-preference`
- `app:get-appearance-preference`
- `app:set-appearance-preference`
- `app:appearance-preference`
- `app:list-installed-fonts`
- `app:get-interface-size-preference`
- `app:set-interface-size-preference`
- `app:interface-size-preference`
- `app:open-settings`
- `app:open-update-settings`
- `app:open-external`
- `app:get-sent-message-stats`
- `app:open-url`
- `app:get-external-link-preference`
- `app:set-external-link-preference`
- `app:list-external-link-browsers`
- `app:choose-external-link-app`
- `app:external-link-fallback`
- `app:get-chat-windows`
- `app:chat-windows`
- `app:quit-shortcut-hint`
- `app:refresh-agent-providers`
- `app:get-provider-api-key-state`
- `app:provider-usage-resets`
- `app:reset-provider-usage`

**`email`**

- `email:settings`
- `email:set-settings`

**`auth`**

- `auth:get-state`
- `auth:retry`
- `auth:update-name`
- `auth:update-avatar`
- `auth:update-chat-color`
- `auth:list-mobile-connected-devices`
- `auth:list-account-sessions`
- `auth:revoke-account-session`
- `auth:revoke-mobile-connected-device`
- `auth:logout`
- `auth:list-owner-transfers`
- `auth:list-extension-sign-in-requests`
- `auth:answer-extension-sign-in-request`
- `auth:deny-extension-sign-in-request`
- `auth:unsnooze-extension-sign-in`
- `auth:event`

**`host-admin`**

- `host-admin:get-timezone`
- `host-admin:set-timezone`
- `host-admin:get-turn-limits`
- `host-admin:set-turn-limits`
- `host-admin:get-agent-limit`
- `host-admin:set-agent-limit`
- `host-admin:get-personality`
- `host-admin:set-personality`
- `host-admin:get-agent-memory-limit`
- `host-admin:set-agent-memory-limit`
- `host-admin:get-memory-review`
- `host-admin:set-memory-review`
- `host-admin:get-skill-learning`
- `host-admin:set-skill-learning`
- `host-admin:get-browsing-memory`
- `host-admin:set-browsing-memory`
- `host-admin:get-remote-chat-content`
- `host-admin:set-remote-chat-content`
- `host-admin:remote-chat-content`
- `host-admin:get-machine-alerts`
- `host-admin:set-machine-alerts`
- `host-admin:get-prompt-cache-ttl`
- `host-admin:set-prompt-cache-ttl`
- `host-admin:get-cache-expiry-compaction`
- `host-admin:set-cache-expiry-compaction`
- `host-admin:get-media-approval-credits`
- `host-admin:set-media-approval-credits`
- `host-admin:get-claude-user-setup`
- `host-admin:set-claude-user-setup`
- `host-admin:get-context-compaction-sizes`
- `host-admin:set-context-compaction-size`
- `host-admin:get-provider-environment`
- `host-admin:set-provider-environment`
- `host-admin:get-model-visibility`
- `host-admin:set-model-visibility`
- `host-admin:get-agent-access`
- `host-admin:set-agent-access`
- `host-admin:get-audit-log`

**`near-wallet`**

- `near-wallet:status`

**`host`**

- `host:get-status`
- `host:list-members`
- `host:create-invite`
- `host:list-invites`
- `host:revoke-invite`
- `host:event`

**`github-connector`**

- `github-connector:status`

**`browser`**

- `browser:open`
- `browser:activate`
- `browser:navigate`
- `browser:reload`
- `browser:stop`
- `browser:close`
- `browser:list-tabs`
- `browser:get-display-state`
- `browser:get-control-state`
- `browser:capture-preview`
- `browser:set-visible`
- `browser:display-state-event`
- `browser:picture-in-picture-close`
- `browser:picture-in-picture-dock`
- `browser:picture-in-picture-hide`
- `browser:picture-in-picture-event`
- `browser:window-open`
- `browser:window-close`
- `browser:window-focus`
- `browser:window-dock`
- `browser:window-model-publish`
- `browser:window-model-get`
- `browser:window-action`
- `browser:window-model-event`
- `browser:window-event`
- `browser:element-notes-change`
- `browser:element-notes-take`

**`onepassword-connector`**

- `onepassword-connector:status`

**`password-managers`**

- `password-managers:list`

**`hosted-servers`**

- `hosted-servers:list`

**`vault`**

- `vault:list`
- `vault:save`
- `vault:delete`
- `vault:reveal`
- `vault:copy`
- `vault:import-csv`
- `vault:reset`
- `vault:codes`
- `vault:changed`

**`update`**

- `update:get-preference`
- `update:set-preference`
- `update:cancel-idle-restart`
- `update:preference-event`

**`crm`**

- `crm:settings`
- `crm:set-settings`

**`instance-transfer`**

- `instance-transfer:show-export`

**`remote-desktop`**

- `remote-desktop:list`

**`bitwarden-connector`**

- `bitwarden-connector:status`

**`agent-import`**

- `agent-import:read-skill`
- `agent-import:save-skill`
- `agent-import:choose-hermes`

**`routine-results`**

- `routine-results:deliveries`

**`dynamic-island`**

- `dynamic-island:get-preference`
- `dynamic-island:set-preference`
- `dynamic-island:publish-presentation`
- `dynamic-island:get-presentation`
- `dynamic-island:presentation`
- `dynamic-island:preference`
- `dynamic-island:geometry`
- `dynamic-island:get-built-in-display-geometry`
- `dynamic-island:perform-haptic`
- `dynamic-island:set-interactive`
- `dynamic-island:set-input-region`
- `dynamic-island:set-xwayland`

**`custom-providers`**

- `custom-providers:list`

**`custom-agents`**

- `custom-agents:check`
- `custom-agents:usage`

**`credits`**

- `credits:get-state`
- `credits:get-activity`
- `credits:get-catalog`

**`notifications`**

- `notifications:get-preference`
- `notifications:set-preference`
- `notifications:open-settings`

**`workflows`**

- `workflows:list`
- `workflows:get`
- `workflows:create`
- `workflows:rename`
- `workflows:export-file`
- `workflows:delete`
- `workflows:save-graph`
- `workflows:versions`
- `workflows:version-graph`
- `workflows:restore-version`
- `workflows:start-run`
- `workflows:run-step`
- `workflows:stop-step`
- `workflows:stop-run`
- `workflows:retry-step`
- `workflows:decide`
- `workflows:runs`
- `workflows:run`
- `workflows:step-settings`
- `workflows:github-catalog`
- `workflows:github-history`
- `workflows:keep-picture`
- `workflows:media-providers`
- `workflows:media-credits`
- `workflows:media-catalog`
- `workflows:media-price`
- `workflows:folders`
- `workflows:folder-action`
- `workflows:set-spot`

**`agent-dock`**

- `agent-dock:publish-presentation`
- `agent-dock:get-presentation`
- `agent-dock:presentation`
- `agent-dock:set-interactive`
- `agent-dock:set-input-region`
- `agent-dock:set-extent`
- `agent-dock:set-xwayland`
- `agent-dock:close-chat`
- `agent-dock:list-displays`
- `agent-dock:drag`
- `agent-dock:moved`

**`skills`**

- `skills:local-list`
- `skills:local-get`
- `skills:local-create`
- `skills:local-revise`
- `skills:local-install`
- `skills:list`
- `skills:get`
- `skills:get-by-slug`
- `skills:plugin-catalog`
- `skills:list-mine`
- `skills:list-installed`
- `skills:install`
- `skills:uninstall`
- `skills:set-enabled`

**`marketplace-agents`**

- `marketplace-agents:list`
- `marketplace-agents:get`
- `marketplace-agents:get-listing`
- `marketplace-agents:list-mine`
- `marketplace-agents:install`

**`agent-templates`**

- `agent-templates:preview`
- `agent-templates:get`
- `agent-templates:install`
- `agent-templates:take-pending-link`
- `agent-templates:open-link`

**`maintenance`**

- `maintenance:export-data`

**`browser-dock`**

- `browser-dock:publish-presentation`
- `browser-dock:get-presentation`
- `browser-dock:presentation`
- `browser-dock:perform-action`
- `browser-dock:action`
- `browser-dock:shown`

**`provider-detection`**

- `provider-detection:scan-model-servers`
- `provider-detection:get-settings`
- `provider-detection:set-settings`
- `provider-detection:scan-agents`

**`storage`**

- `storage:get-usage`
- `storage:get-disk`
- `storage:get-machine-metrics`
- `storage:delete-file`
- `storage:clear`
- `storage:open-file`
- `storage:open-location`
- `storage:get-library-folders`
- `storage:change-library-folders`
- `storage:get-dashboard`
- `storage:change-dashboard`
- `storage:get-removable-runtimes`

**`terminal`**

- `terminal:open`
- `terminal:write`
- `terminal:resize`
- `terminal:output`
- `terminal:exit`

**`routine-feed`**

- `routine-feed:get`
- `routine-feed:create`
- `routine-feed:remove`

**`plugins`**

- `plugins:take-pending-listing`
- `plugins:open-listing`

**`marketplace`**

- `marketplace:take-pending-listing`
- `marketplace:open-listing`

**`events`**

- `events:get-status`
- `events:list-routines`
- `events:save-routine`
- `events:delete-routine`
- `events:test-routine`
- `events:rotate-secret`
- `events:set-secret`
- `events:give-secret-to-agent`
- `events:send-test-event`
- `events:list-activity`
- `events:list-routine-runs`

</details>
