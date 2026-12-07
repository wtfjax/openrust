# 🦀 OpenRust

**Port não oficial do [OpenBot](https://github.com/nightly-labs/openbot) para Rust.** É o mesmo app, com a
**mesma interface original** do OpenBot (SolidJS). O Electron e o backend em Node foram trocados por um binário
Rust com [Tauri](https://tauri.app), que usa o webview do sistema (WebView2 no Windows).

> OpenRust não tem vínculo com a Synthetify Labs / Nightly Labs, autora do OpenBot.
> **Uso não comercial**, sob a [PolyForm Noncommercial License 1.0.0](LICENSE). Veja o [NOTICE](NOTICE).

> [!WARNING]
> Assim como no OpenBot, os agentes rodam com **acesso total**: leem e alteram arquivos, executam
> comandos e usam a rede sem pedir confirmação. Use só com tarefas em que você confia e mantenha backups.

## Como funciona

```text
Interface original do OpenBot (SolidJS, sem alterações no código)
        │  window.openbot  ←  preload original do OpenBot
        │  ipcRenderer.invoke(canal, ...)  →  ui/electron-shim.ts  →  invoke("openbot_ipc")
        ▼
openrust.exe (Rust + Tauri)
├── ipc.rs           recebe os canais do contrato IPC do OpenBot (packages/contracts)
├── ob.rs            canais de agentes: listar, criar, editar, conversa, fila, enviar, interromper
├── app_channels.rs  canais do app: info, links, status dos provedores, modelos, preferências
├── status.rs        detecção real dos CLIs instalados (Claude Code, Codex, Gemini…) e lista de modelos
├── runtime.rs       uma fila FIFO por agente, todos os agentes em paralelo
├── store.rs         SQLite (WAL): agentes, mensagens, fila, configurações
├── providers/       Claude Code (stream-json), Codex (exec --json), ACP (JSON-RPC), endpoints OpenAI
├── mcp.rs           `openrust mcp`: servidor MCP para mensagens entre agentes
└── cli.rs           comandos de terminal
```

O pré-carregamento (`preload`) e a interface do OpenBot rodam sem alterações. O OpenRust responde aos mesmos
canais IPC que o processo principal do Electron respondia.

Os canais que ainda não foram portados para Rust usam o backend de pré-visualização do próprio OpenBot
(`src/renderer/src/preview/mock-openbot.ts`), iniciado **vazio**, para que todas as telas abram. O OpenRust
não mostra dados de exemplo:

- Os recursos de nuvem do OpenBot ficam desligados: conta, créditos, servidores de equipe, servidores
  hospedados, acesso remoto e análise de uso.
- Avisos que levam aos serviços do OpenBot ficam fechados: app mobile, extensão do Chrome, comunidade,
  "dê uma estrela" e "compartilhe".
- A "conta" é o usuário local do computador.
- As preferências da interface são salvas no SQLite. Os valores padrão são os do próprio OpenBot,
  extraídos do código dele na hora do build (`ui/gen-defaults.ts`).

## O que funciona

- A interface completa do OpenBot, em todos os idiomas dele (os textos dizem "OpenRust").
- **Agentes persistentes**: criar, editar, apagar, conversar, histórico, marcar como lido, limpar contexto.
- **Respostas em tempo real** do provedor, com a fila de mensagens e o botão de interromper.
- **Provedores**: Claude Code, Codex e agentes ACP (Gemini CLI, OpenCode, Cursor, Cline, Kimi, Devin,
  GitHub Copilot, Mistral Vibe, Hermes e ACP personalizado).
- **Detecção real** dos CLIs instalados e das versões. O seletor de modelos mostra só os provedores instalados.
- **Fila FIFO por agente**, à prova de falhas: se o app fechar no meio de um turno, o item volta para a fila.
- **Mensagens entre agentes** com o servidor MCP `openrust mcp` (`list_agents` e `send_message`).
- **CLI sem interface**: `openrust ask`, `new`, `agents` e `send`.
- **Uma instância por vez**: abrir de novo só traz a janela aberta para a frente.
- **Sem telemetria**: o cliente de análise do OpenBot foi trocado por um que não faz nada. A CSP bloqueia
  conexões da interface para fora do backend local.

## Desempenho

| | OpenRust | OpenBot 0.85.0 |
|---|---:|---:|
| Download para Windows | **22 MB** (um `.exe`) | 241 MB |
| Backend | **7,5 MB** de RAM, dentro do `.exe` | processo Node.js separado |
| Memória total no Gerenciador de Tarefas (app ocioso) | **cerca de 128 MB** | — |
| Abertura até a área de trabalho (notebook i5 de 2019) | cerca de 4,4 s | — |

A interface é a mesma do OpenBot e roda no WebView2. O OpenRust:

- desliga a GPU por padrão (a opção "Usar GPU" do OpenBot liga de volta);
- carrega a interface num único arquivo;
- não carrega código de pré-visualização na abertura;
- libera a memória de carregamento depois que a interface abre.

Os detalhes estão em [docs/benchmarks.md](docs/benchmarks.md).

## Compilar

Requisitos: [Rust](https://rustup.rs) (stable), [Bun](https://bun.sh), Git e o WebView2 (já vem no Windows 11).

```sh
git clone <este repositório> openrust
cd openrust
bun ui/build.mjs build     # baixa o OpenBot (commit fixo) e compila a interface original em ui/dist
cargo build --release      # embute ui/dist no executável
./target/release/openrust  # Windows: target\release\openrust.exe
```

A pasta `upstream/` contém o código do OpenBot, baixado pelo script de build. Ela não é versionada.
Para medir a abertura do app, rode `openrust --bench-startup`. O comando mostra o tempo até a interface carregar e fecha o app.

Para usar um provedor, instale o CLI dele e faça login uma vez (por exemplo `claude`, `codex login`, `gemini`).
Os agentes usam a sua conta e o seu plano de cada provedor. Os dados ficam em `~/OpenRust`
(a variável `OPENRUST_HOME` muda essa pasta).

## Uso pelo terminal

```sh
openrust ask --provider claude --model haiku "explique este repositório"
openrust new Ana --provider claude --model sonnet
openrust send Ana "rode os testes"      # coloca na fila; o app processa
openrust agents
```

## Ainda não portado

O OpenBot é grande: cerca de 870 canais IPC, além de integrações com Slack, Discord, Telegram e WhatsApp,
navegador embutido, Computer Use, voz, rotinas, tarefas, canais compartilhados e marketplace.
Esses recursos têm tela, mas ainda não têm backend em Rust. A lista está em [docs/ROADMAP.md](docs/ROADMAP.md).

## Licença

[PolyForm Noncommercial License 1.0.0](LICENSE), a mesma do OpenBot. Uso permitido apenas para fins não comerciais.
O logotipo do OpenBot foi trocado pelo do OpenRust, porque a licença não cobre marcas.

Required Notice: Copyright 2026 Synthetify Labs spółka z ograniczoną odpowiedzialnością.

Required Notice: For a commercial license, contact licenses@openbot.run.
