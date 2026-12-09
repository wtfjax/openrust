# Cobertura do port

Gerado por `bun ui/coverage.ts`. Conta os canais IPC do contrato do OpenBot
(`packages/contracts/src/ipc-endpoints.ts`) que o backend em Rust responde. A contagem é estática e exclui os canais marcados como parciais no código.

**469 de 1004 canais (47%).**

| Área | Em Rust | Faltam |
|---|---:|---:|
| `messaging` | 4 | 60 |
| `servers` | 12 | 43 |
| `provider-admin` | 2 | 42 |
| `agent` | 168 | 36 |
| `voice` | 7 | 27 |
| `app` | 49 | 25 |
| `email` | 2 | 25 |
| `auth` | 16 | 19 |
| `host` | 2 | 19 |
| `vault` | 0 | 17 |
| `host-admin` | 38 | 16 |
| `near-wallet` | 1 | 15 |
| `github-connector` | 1 | 14 |
| `browser` | 27 | 12 |
| `onepassword-connector` | 1 | 11 |
| `password-managers` | 1 | 10 |
| `hosted-servers` | 1 | 9 |
| `billing` | 0 | 8 |
| `update` | 4 | 8 |
| `crm` | 2 | 8 |
| `provider-runtimes` | 0 | 7 |
| `computer-use` | 0 | 7 |
| `agent-import` | 2 | 7 |
| `instance-transfer` | 1 | 7 |
| `remote-desktop` | 1 | 7 |
| `acp-registry` | 0 | 6 |
| `bitwarden-connector` | 1 | 6 |
| `link-account` | 0 | 5 |
| `hosted-sites` | 0 | 5 |
| `license` | 0 | 5 |
| `agent-dock` | 9 | 4 |
| `agent-templates` | 3 | 4 |
| `routine-results` | 1 | 4 |
| `dynamic-island` | 12 | 3 |
| `custom-providers` | 1 | 3 |
| `custom-agents` | 2 | 3 |
| `credits` | 3 | 3 |
| `local-servers` | 0 | 3 |
| `notifications` | 3 | 3 |
| `workflows` | 29 | 3 |
| `background-processes` | 0 | 2 |
| `skills` | 14 | 2 |
| `marketplace-agents` | 5 | 2 |
| `shared` | 0 | 2 |
| `maintenance` | 1 | 1 |
| `browser-dock` | 6 | 1 |
| `mac-automation` | 0 | 1 |
| `provider-detection` | 4 | 1 |
| `referral` | 0 | 1 |
| `storage` | 12 | 1 |
| `plugins` | 1 | 1 |
| `marketplace` | 1 | 1 |
| `terminal` | 5 | 0 |
| `routine-feed` | 3 | 0 |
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
- `agent:channels:compact-context` · parcial: compacta sessões locais de menções; faltam sessões isoladas, de tarefas e remotas
- `agent:channels:compact-availability` · parcial: detecta membros locais compatíveis; falta consultar servidores remotos
- `agent:generate-profile` · parcial: sessão local isolada, com protocolo ACP v1 validado e proteção da sessão principal. Pendem servidores remotos e contenção de ferramentas internas dos clientes ACP.
- `agent:ask-side-question` · parcial: chat e tarefas locais com sessões ACP protegidas por ID. Pendem servidores remotos e contenção de ferramentas internas dos clientes ACP.
- `agent:save-skill-suggestion` · parcial: salva sugestões registradas no chat local. Pendem geração automática das sugestões e servidores remotos.
- `agent:paste-message-link` · parcial: o encaminhamento de login do servidor de equipe fica desligado.
- `agent:cancel-message-link` · parcial: o encaminhamento de login do servidor de equipe fica desligado.
- `agent:withdraw-feedback`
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
- `agent:channel-routines:create` · parcial: agenda rotinas locais com uma tarefa; faltam múltiplos membros, canais isolados e remoto.
- `agent:channel-routines:update` · parcial: reagenda rotinas locais com uma tarefa; faltam múltiplos membros, canais isolados e remoto.
- `agent:channel-routines:test` · parcial: vincula uma tarefa ao responsável ou único membro; faltam múltiplos membros, canais isolados e remoto.
- `agent:attachment-download` · parcial: progresso no salvamento individual local; a interface original acompanha apenas transferências remotas
- `agent:attachment-import-progress` · parcial: progresso da gravação local na janela que iniciou a importação; transferência remota pendente
- `agent:admin:preview-template` · parcial: prévia local, sem publicação ou leitura remota.
- `agent:admin:publish-template`
- `agent:admin:unpublish-template`
- `agent:admin:set-browser-profile-proxy` · parcial: persiste a configuração; sai com erro se houver abas no perfil
- `agent:admin:read-github-skills`
- `agent:admin:add-template-agent` · parcial: instalação no servidor local pelo catálogo empacotado.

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

### host

- `host:get-analytics` · parcial: atividade dos chats principais locais; faltam tokens, custos, modelos, fluxos, habilidades e servidores remotos.
- `host:configure` · parcial: registra a identidade e a credencial com login opcional no Windows; transporte e publicação da imagem pendentes.
- `host:update-identity` · parcial: atualiza nome e identidade locais; publicação de logotipo e aparência na conta pendentes.
- `host:rotate-identity-key`
- `host:get-presence` · parcial: proprietário registrado e desconectado; sessões e digitação dependem do transporte de equipe.
- `host:start`
- `host:stop`
- `host:recheck-screen-recording`
- `host:list-members`
- `host:create-invite`
- `host:list-invites`
- `host:revoke-invite`
- `host:update-member`
- `host:remove-member`
- `host:list-sessions`
- `host:revoke-session`
- `host:get-remote-control-policy`
- `host:set-remote-control-policy`
- `host:stop-remote-control`

### vault

- `vault:list`
- `vault:save`
- `vault:delete`
- `vault:reveal`
- `vault:copy`
- `vault:import-csv`
- `vault:reset`
- `vault:codes`
- `vault:changed`
- `vault:host-list`
- `vault:host-save`
- `vault:host-delete`
- `vault:host-reveal`
- `vault:host-copy`
- `vault:host-reset`
- `vault:host-codes`
- `vault:host-import-csv`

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
- `update:install`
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

### agent-import

- `agent-import:choose` · parcial: prévia e validação de ZIP local, sem upload remoto.
- `agent-import:apply` · parcial: ZIP local; habilidades ficam em arquivo, rotinas ficam pausadas e servidores remotos seguem pendentes.
- `agent-import:discard` · parcial: encerra a prévia local, sem sessão de upload remoto.
- `agent-import:save-skill` · parcial: exporta o guia Markdown e preserva arquivos existentes; sem a opção de sobrescrever do upstream.
- `agent-import:read-hermes` · parcial: prévia local, sem leitura por servidor remoto.
- `agent-import:apply-hermes` · parcial: aplicação local com rotinas pausadas e arquivos de habilidades para agentes novos. MCP e modo remoto pendentes.
- `agent-import:discard-hermes` · parcial: encerra o token da prévia local.

### instance-transfer

- `instance-transfer:summary` · parcial: resumo local; faltam servidores remotos
- `instance-transfer:export` · parcial: ZIP local de agentes, arquivos, rotinas, memórias e habilidades; faltam histórico, canais, configurações e servidores remotos
- `instance-transfer:choose` · parcial: prévia de ZIP local; falta upload para servidores remotos
- `instance-transfer:apply` · parcial: aplica ZIP local de agentes; faltam histórico, canais, instalação de habilidades, configurações e servidores remotos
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

- `acp-registry:search` · parcial: catálogo fixado local, sem atualização de rede ou servidores remotos.
- `acp-registry:installed` · parcial: registros de instalações locais que ainda correspondem aos perfis.
- `acp-registry:status` · parcial: host somente leitura, sem operações de instalação ativas.
- `acp-registry:install`
- `acp-registry:cancel`
- `acp-registry:remove`

### bitwarden-connector

- `bitwarden-connector:connect`
- `bitwarden-connector:disconnect`
- `bitwarden-connector:changed`
- `bitwarden-connector:host-status`
- `bitwarden-connector:host-connect`
- `bitwarden-connector:host-disconnect`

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

### agent-dock

- `agent-dock:perform-action` · parcial: navegação local; faltam edição de assentos, mensagens e ações críticas.
- `agent-dock:action` · parcial: emite navegação local para a janela principal.
- `agent-dock:drag`
- `agent-dock:moved`

### agent-templates

- `agent-templates:publish`
- `agent-templates:unpublish`
- `agent-templates:install` · parcial: instalação pelo catálogo empacotado, sem modelos públicos externos.
- `agent-templates:open-link` · parcial: entrega links recebidos pelo app; falta associação do protocolo no instalador.

### routine-results

- `routine-results:options` · parcial: lista canais de texto do Discord e chats verificados do Telegram no host local.
- `routine-results:destination` · parcial: lê escolhas locais de Discord e Telegram, sem relay.
- `routine-results:set-destination` · parcial: grava canais Discord e chats Telegram verificados; somente Discord entrega resultados.
- `routine-results:resend` · parcial: repete apenas envios do Discord com falha confirmada, preservando as partes já aceitas.

### dynamic-island

- `dynamic-island:perform-action` · parcial: navegação local e aba do navegador; faltam ações críticas.
- `dynamic-island:action` · parcial: navegação local e aba do navegador; faltam eventos de ações críticas.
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

### background-processes

- `background-processes:list`
- `background-processes:stop`

### skills

- `skills:choose-package` · parcial: prévia local de pasta e ZIP; publicação no catálogo pendente
- `skills:submit` · parcial: validação local do pacote e dos dados da revisão; envio autenticado pendente

### marketplace-agents

- `marketplace-agents:preview`
- `marketplace-agents:submit`

### shared

- `shared:list-tables`
- `shared:delete-table`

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

### plugins

- `plugins:open-listing`

### marketplace

- `marketplace:open-listing`
