# 🦀 OpenRust

**Port não oficial do [OpenBot](https://github.com/nightly-labs/openbot) para Rust.** É um app de desktop
local para agentes de IA persistentes, feito para abrir instantaneamente e usar pouca memória.
É um binário nativo único, sem Electron e sem webview.

> OpenRust não tem vínculo com a Synthetify Labs / Nightly Labs, autora do OpenBot.
> **Uso não comercial**, sob a [PolyForm Noncommercial License 1.0.0](LICENSE). Veja o [NOTICE](NOTICE).

> [!WARNING]
> Assim como no OpenBot, os agentes rodam com **acesso total**: leem e alteram arquivos, executam
> comandos e usam a rede sem pedir confirmação. Use só com tarefas em que você confia e mantenha backups.

## O que funciona

- **Agentes persistentes**: cada um tem nome, provedor, modelo, instruções e uma pasta de trabalho própria
  (`~/OpenRust/Agents/<id>`). A sessão do provedor continua entre turnos e entre reinícios do app.
- **Provedores**:
  - **Claude Code** (`claude -p --output-format stream-json`, com streaming de texto)
  - **Codex** (`codex exec --json`, com retomada da thread)
  - **ACP** (Agent Client Protocol): Gemini CLI, OpenCode, Cursor CLI, Cline, Kimi, Devin, GitHub Copilot CLI,
    Mistral Vibe, Hermes e qualquer **agente ACP personalizado**
  - **Endpoints compatíveis com OpenAI**: Ollama, LM Studio ou qualquer URL e chave
- **Fila FIFO por agente** à prova de falhas (SQLite em modo WAL): é possível pausar, retomar, cancelar
  itens e parar o turno atual. Se o app fechar no meio de um turno, o item volta para a fila.
- **Mensagens entre agentes**: cada agente recebe um servidor MCP (`openrust mcp`) com as ferramentas
  `list_agents` e `send_message`. A mensagem entra na fila do outro agente, que responde na própria conversa.
- **Detecção automática** de CLIs instalados (com a versão) e de servidores locais (Ollama e LM Studio, com a lista de modelos).
- **Interface nativa** (egui): chat com Markdown, streaming ao vivo, ações das ferramentas, raciocínio
  recolhível, editor de agentes, tema claro/escuro e interface em **português e inglês**.
- **Instruções em arquivo**: o app gera `AGENTS.md` e `GEMINI.md` na pasta do agente; o Claude recebe
  as instruções via `--append-system-prompt`.
- **CLI sem interface**: `openrust ask`, `new`, `agents` e `send`.

## Desempenho

O OpenRust é um único executável nativo:

| | OpenRust |
|---|---|
| Executável | um único `.exe`, sem instalador nem runtime |
| Tempo até o primeiro quadro | ver `openrust --bench-startup` |
| RAM ociosa | ver [docs/benchmarks.md](docs/benchmarks.md) |

Os números medidos estão em [docs/benchmarks.md](docs/benchmarks.md).

## Instalar e compilar

É preciso ter o [Rust](https://rustup.rs) instalado (stable).

```sh
git clone <este repositório> openrust
cd openrust
cargo build --release
./target/release/openrust        # Windows: target\release\openrust.exe
```

Para usar um provedor, instale o CLI dele e faça login nele uma vez (por exemplo `claude`, `codex login`, `gemini`).
Os agentes usam a sua conta e o seu plano de cada provedor.

## Uso pelo terminal

```sh
openrust ask --provider claude --model haiku "explique este repositório"
openrust new Ana --provider claude --model sonnet --instructions "Você revisa código."
openrust new Beto --provider codex
openrust ask --agent Ana "peça ao Beto para escrever os testes"
openrust send Beto "rode os testes"      # coloca na fila; o app processa
openrust agents
```

## Arquitetura

```text
openrust (um binário)
├── app.rs        interface egui (sidebar, chat, editor, configurações)
├── runtime.rs    agendador: uma fila FIFO por agente, todos os agentes em paralelo
├── store.rs      SQLite (WAL): agentes, mensagens, fila, configurações
├── providers/
│   ├── claude.rs Claude Code stream-json
│   ├── codex.rs  Codex exec --json
│   ├── acp.rs    cliente JSON-RPC do Agent Client Protocol
│   └── openai.rs streaming SSE de /chat/completions
├── mcp.rs        `openrust mcp`: servidor MCP stdio para mensagens entre agentes
├── detect.rs     detecção de CLIs e servidores locais em segundo plano
└── cli.rs        comandos de terminal
```

Sem tokio e sem webview: threads do sistema e canais, `ureq` com TLS nativo do sistema operacional,
SQLite embutido e renderização por OpenGL.

## Ainda não portado

O OpenBot é um projeto grande (cerca de 2 milhões de linhas de TypeScript, com app mobile, API de contas,
integrações com Slack/Discord/Telegram/WhatsApp, navegador embutido, Computer Use, voz, rotinas e
marketplace). O OpenRust começa pelo núcleo do desktop. Itens planejados estão em [docs/ROADMAP.md](docs/ROADMAP.md).

## Licença

[PolyForm Noncommercial License 1.0.0](LICENSE), a mesma do OpenBot. Uso permitido apenas para fins não comerciais.

Required Notice: Copyright 2026 Synthetify Labs spółka z ograniczoną odpowiedzialnością.

Required Notice: For a commercial license, contact licenses@openbot.run.
