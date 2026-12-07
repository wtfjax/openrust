# Roadmap do OpenRust

Status do port em relação ao OpenBot. O OpenBot tem cerca de 9.500 arquivos TypeScript (cerca de 2 milhões de linhas,
contando app mobile, API de contas, sites e testes). O OpenRust porta primeiro o núcleo do desktop.

## Portado (v0.1)

| Área do OpenBot | OpenRust |
|---|---|
| Agentes persistentes com pasta própria | ✅ `store.rs`, `paths.rs` |
| Claude Code (stream JSON) | ✅ `providers/claude.rs` |
| Codex | ✅ `providers/codex.rs` (via `codex exec --json`; o OpenBot usa o App Server) |
| Agentes ACP (Gemini, OpenCode, Cursor, Cline, Kimi, Devin, Copilot, Mistral, Hermes, personalizado) | ✅ `providers/acp.rs` |
| Endpoints compatíveis com OpenAI, Ollama, LM Studio | ✅ `providers/openai.rs` |
| Detecção de agentes instalados e servidores locais | ✅ `detect.rs` |
| Filas FIFO com pausar, retomar, cancelar e persistência à prova de falhas | ✅ `runtime.rs` |
| Mensagens entre agentes | ✅ `mcp.rs` (ferramentas MCP `list_agents` e `send_message`) |
| Instruções editáveis por agente | ✅ `AGENTS.md` / `GEMINI.md` e `--append-system-prompt` |
| Interface em vários idiomas | ✅ PT e EN (o OpenBot tem 16) |

## Próximos passos

1. Anexos no chat (imagens e arquivos) com cópia para a pasta do agente.
2. Codex via App Server (JSON-RPC persistente) para streaming de texto.
3. Processo ACP persistente por agente (hoje é um processo por turno, com `session/load`).
4. Monitoramento de contexto e compactação automática.
5. Canais compartilhados (vários agentes numa conversa, com um responsável pela tarefa).
6. Transferência de arquivos gerenciada (`~/OpenRust/Shared/Transfers` com manifesto e SHA-256).
7. Rotinas agendadas e webhooks.
8. Notificações nativas da área de trabalho e ícone na bandeja.
9. Mais idiomas.

## Fora de escopo por enquanto

App mobile, API de contas na nuvem (Cloudflare), marketplace, integrações com Slack/Discord/Telegram/WhatsApp,
navegador embutido controlado pelos agentes, Computer Use, voz, área de trabalho remota, cofre de senhas
e carteiras. São subsistemas grandes e independentes que podem vir depois, um de cada vez.

## Sobre o rust-anything

O [rust-anything](https://github.com/erkamyaman/rust-anything) foi instalado e registrado no Claude Code
(servidor MCP e skill). A análise dele sobre `src/backend` do OpenBot está em
[rust-anything-analysis.md](rust-anything-analysis.md): 539 arquivos e 214 unidades, a maioria num único ciclo
de imports. O fluxo do rust-anything (ponte napi, gravar, portar e comparar uma função por vez dentro do app
original) serve para migrar o OpenBot aos poucos. O OpenRust foi feito como reescrita nativa completa, sem
Electron nem Node, que é o que permite abrir em milissegundos e usar pouca RAM. A análise serve como mapa das
unidades restantes a portar.
