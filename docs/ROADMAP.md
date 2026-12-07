# Roadmap do OpenRust

O OpenRust roda a interface original do OpenBot e substitui o processo principal do Electron e o backend em Node
por Rust. O contrato entre os dois é o `packages/contracts/src/ipc-endpoints.ts` do OpenBot, com cerca de 870 canais.
Portar o OpenBot é responder a esses canais em Rust, um grupo de cada vez.

Todos os canais que a interface chama ao abrir já têm resposta em Rust. Um canal ainda não portado usa o
backend de pré-visualização do próprio OpenBot, iniciado vazio e carregado só quando é preciso. Assim a tela abre,
mas o recurso não faz nada de verdade. A lista desses canais aparece em `~/OpenRust/.openrust/ipc.log`, com a marca `fallback`.

## Já em Rust

| Área | Canais | Onde |
|---|---|---|
| Agentes | `agent:list`, `create`, `update`, `delete` | `ob.rs` |
| Conversa | `agent:read-conversation`, `read-conversation-page`, `list-conversation-reads`, `mark-conversation-read`, `clear-context`, `delete-history` | `ob.rs` |
| Fila e turnos | `agent:send-message`, `list-queue`, `cancel-queued-message`, `interrupt`; eventos `turn-started`, `turn-progress`, `turn-completed`, `conversation`, `queue-changed`, `agents-changed` | `ob.rs`, `runtime.rs` |
| Provedores | `agent:get-status` (detecção real), `agent:list-models`; evento `status` | `status.rs`, `detect.rs` |
| App | `app:get-info`, `open-url`, `open-external`, `report-renderer-timing`, `get-sent-message-stats`, `update:get-status`, `update:check` | `app_channels.rs` |
| Preferências e estado de abertura | aparência, idioma, cor do logo, tamanho, comportamento, links externos, notificações, atualizações, Dynamic Island, padrões de agentes, layout da barra lateral e outros. Os padrões são os do OpenBot e as mudanças ficam no SQLite | `prefs.rs`, `ui/gen-defaults.ts` |
| Fila ativa | `agent:list-active-queues` | `ob.rs` |
| Navegadores | `app:list-external-link-browsers` (lidos do registro do Windows) | `app_channels.rs` |
| Nuvem do OpenBot (desligada) | `auth:*` (conta local), `credits:*`, `hosted-servers:list`, `servers:list`, `host:get-status`, `remote-desktop:list` | `app_channels.rs` |
| Execução dos agentes | Claude Code, Codex, ACP, endpoints OpenAI; MCP entre agentes | `providers/`, `mcp.rs` |

## Próximos passos

0. Os ajustes de administração (`host-admin:*`, `agent:admin:*`) e a reorganização da barra lateral
   (`agent:mutate-sidebar-layout`) ainda vão para o backend de pré-visualização. Por isso, essas mudanças não
   ficam salvas depois de reiniciar o app.

1. Arquivos do agente: `agent:list-workspace`, `read-file-preview`, anexos no chat.
2. Tarefas, rotinas e esperas (`agent:list-tasks`, `list-routines`, `list-waits`), com agendador em Rust.
3. Canais compartilhados entre agentes (`agent:list-channels` e relacionados).
4. Memórias e skills instaladas por agente.
5. Servidores MCP configuráveis (`servers:mcp:*`).
6. Codex via App Server (JSON-RPC persistente) e processo ACP persistente por agente.
7. Notificações nativas e ícone na bandeja.
8. Integrações de mensagens (Slack, Discord, Telegram, WhatsApp) e navegador embutido.
