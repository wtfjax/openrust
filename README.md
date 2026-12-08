# 🦀 OpenRust

**Port não oficial do [OpenBot](https://github.com/nightly-labs/openbot) para Rust.** É o mesmo app, com a
**mesma interface original** do OpenBot (SolidJS). O Electron e o backend em Node foram trocados por um binário
Rust com [Tauri](https://tauri.app), que usa o webview do sistema (WebView2 no Windows).

> OpenRust não tem vínculo com a Synthetify Labs / Nightly Labs, autora do OpenBot.
> **Uso não comercial**, sob a [PolyForm Noncommercial License 1.0.0](LICENSE). Veja o [NOTICE](NOTICE).

> [!WARNING]
> Assim como no OpenBot, por padrão os agentes rodam com **acesso total**: leem e alteram arquivos, executam
> comandos e usam a rede sem pedir confirmação. Nas configurações do agente dá para escolher "Perguntar antes"
> (Codex) ou "Somente o espaço de trabalho". Use só com tarefas em que você confia e mantenha backups.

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
├── providers/       Claude Code (stream-json), Codex (app-server), ACP (JSON-RPC), endpoints OpenAI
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
- **Perguntas e aprovações** no cartão "precisa de você" do OpenBot: as perguntas e a aprovação de plano do
  Claude, as aprovações de comando e de arquivo do Codex ("Perguntar antes") e as gravações fora da pasta no
  modo "Somente o espaço de trabalho".
- **Limite de uso e modelos reserva**:
  - quando o plano do provedor chega ao limite, a mensagem volta para a fila;
  - com a troca automática ligada, o agente passa para o primeiro modelo reserva pronto e continua;
  - sem troca automática, o agente espera, com o horário de reinício na barra lateral e o cartão do OpenBot
    para enviar a mensagem a outro modelo;
  - quando o limite termina, o agente volta ao próprio modelo, com a nota da troca no chat.
- **Arquivos do agente**: o painel "Arquivos" do OpenBot navega pela pasta do agente e mostra a
  pré-visualização de páginas HTML (com o tema do app e as imagens ao lado), PDF, markdown, imagens e texto.
  Também abre, mostra no Explorador ou baixa cada arquivo.
- **Anexos no chat**: colar, arrastar ou escolher arquivos (até 10 por mensagem), com miniaturas no campo de
  mensagem. Ao enviar, os arquivos vão para `Shared/Transfers/` como no OpenBot. O Codex e os agentes ACP
  recebem as imagens de verdade (o ACP também recebe áudio); os outros provedores recebem o caminho de cada
  arquivo. A mensagem mostra os anexos, que podem ser abertos, baixados ou baixados juntos em ZIP.
- **Armazenamento**: o painel "Arquivos" do chat lista os anexos da conversa, e Configurações > Armazenamento
  mede o espaço de cada agente, o histórico, os caches e os logs. Também mostra o espaço livre no disco e o
  aviso de disco quase cheio. Dá para apagar um arquivo e limpar caches e logs.
- **Mensagens entre agentes** com o servidor MCP `openrust mcp` (`list_agents` e `send_message`).
- **CLI sem interface**: `openrust ask`, `new`, `agents` e `send`.
- **Uma instância por vez**: abrir de novo só traz a janela aberta para a frente.
- **Segundo plano e inicialização**: as opções do OpenBot "Manter em execução em segundo plano" (ícone na
  bandeja) e "Iniciar ao entrar". Com a primeira ligada, fechar a janela só a esconde e os agentes continuam
  trabalhando. Abrir de novo leva menos de meio segundo.
- **Sem telemetria**: o cliente de análise do OpenBot foi trocado por um que não faz nada. A CSP bloqueia
  conexões da interface para fora do backend local.

## Desempenho

| | OpenRust | OpenBot 0.85.0 |
|---|---:|---:|
| Download para Windows | **22 MB** (um `.exe`) | 241 MB |
| Backend | **7,5 MB** de RAM, dentro do `.exe` | processo Node.js separado |
| Memória total no Gerenciador de Tarefas (app ocioso) | **cerca de 128 MB** | — |
| Abertura até a área de trabalho (notebook i5 de 2019) | cerca de 4,4 s | — |
| Reabrir com "Manter em execução em segundo plano" ligado | **0,11 a 0,38 s** | — |
| Memória escondido na bandeja | **cerca de 31 MB** | — |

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

## Progresso do port

> [!NOTE]
> **O port está em andamento e foi publicado para que qualquer pessoa possa continuar.** O app abre, todas as
> telas do OpenBot aparecem e os recursos listados acima funcionam de verdade. Muitos outros recursos ainda não
> têm backend em Rust: a tela abre, mas nada acontece.

### Onde estamos

O contrato entre a interface e o backend do OpenBot tem **1004 canais IPC**
(`packages/contracts/src/ipc-endpoints.ts`). Portar o OpenBot é responder a cada um deles em Rust.

**280 de 1004 canais (28%) já respondem em Rust.** O andamento canal por canal está em
[docs/COVERAGE.md](docs/COVERAGE.md), gerado por `bun ui/coverage.ts`.

| Área | Em Rust | Faltam |
|---|---:|---:|
| `agent` (agentes, conversa, fila, rotinas, memórias, pastas, perguntas, anexos…) | 114 | 90 |
| `app` | 37 | 37 |
| `servers` | 7 | 48 |
| `host-admin` | 7 | 47 |
| `messaging` (Slack, Discord, Telegram, WhatsApp…) | 4 | 60 |
| `provider-admin` | 1 | 43 |
| `browser` (navegador embutido) | 4 | 35 |
| `voice` | 0 | 34 |
| demais áreas (`auth`, `email`, `vault`, `github-connector`, `agent-import`…) | 106 | 330 |

O que cada parte já em Rust faz, com as lacunas de cada uma, está em [docs/ROADMAP.md](docs/ROADMAP.md).

### O que falta

Em ordem de prioridade:

1. **Restante dos canais `agent:*`**:
   - tarefas;
   - gravações de voz como anexo;
   - canais compartilhados entre agentes;
   - regras de notificação;
   - perfis de navegador e proxies;
   - modelos de agente;
   - compactar contexto, gerar perfil e escolher vozes.
2. **Falhas de provedor**: trocar de modelo também quando o provedor falha por outro motivo (login recusado,
   saldo gasto) e distribuir agentes entre várias contas do mesmo provedor.
3. **Administração**: `host-admin:*` e `provider-admin:*`. Alguns desses ajustes ainda não ficam salvos
   depois de reiniciar o app.
4. **Integrações**: mensageiros (Slack, Discord, Telegram, WhatsApp), e-mail, navegador embutido, Computer Use,
   voz, cofre de senhas e conectores (GitHub, 1Password).
5. **Metas de desempenho**: a meta é abrir em menos de 1 segundo e usar muito menos memória que o OpenBot.
   - O backend em Rust já usa cerca de 7,5 MB.
   - A maior parte da memória e do tempo de abertura vem do WebView2, que roda a interface original.
   - Chegar à meta exige decidir entre manter a interface original no WebView2 ou reescrever a interface de
     forma nativa. Essa decisão ainda está aberta.

Não serão portados, por decisão do projeto: **os serviços de nuvem do OpenBot**. O OpenRust não envia nada para
os servidores do OpenBot: nada de análise de uso, conta, créditos, recibos da loja, relay de webhooks, relay NEAR
ou créditos de mídia.

### Como o port é feito

O trabalho segue sempre o mesmo ciclo, uma área de canais por vez:

1. **Ler o original.** Ler o contrato do canal em `packages/contracts` e o código do OpenBot que o atende
   (`src/main/ipc/*`, `src/backend/*`).
2. **Portar fielmente.** Escrever o equivalente em Rust (um módulo por área em `src/`):
   - mesmas validações, mesmos limites e mesmas mensagens de erro;
   - mesmo formato de dados salvo;
   - mesmos eventos para a interface.

   Nenhuma tela é inventada: a interface é sempre a original.
3. **Ligar o canal** em `src/ipc.rs`, de modo que ele pare de usar o backend de pré-visualização.
4. **Conferir.**
   - Rodar os testes com `cargo test`.
   - Abrir o app e usar o recurso pela própria interface do OpenBot, conferindo o resultado com o Chrome
     DevTools Protocol. Para ligá-lo, defina
     `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9333` antes de abrir o app, e use
     `OPENRUST_HOME` apontando para uma pasta de teste.
   - Se a função é pura (regras, horários, validações), conferi-la com o
     [rust-anything](https://github.com/erkamyaman/rust-anything): ele grava o comportamento do código
     TypeScript original em centenas de casos e compara com o Rust. As unidades conferidas assim estão em
     [docs/PORTED.md](docs/PORTED.md) e [`ported/`](ported).
5. **Registrar.** Atualizar o [ROADMAP](docs/ROADMAP.md) com o que funciona e o que ainda falta, e regenerar a
   [cobertura](docs/COVERAGE.md) com `bun ui/coverage.ts`.

### Para quem quiser continuar

- Escolha uma área de [docs/COVERAGE.md](docs/COVERAGE.md) que ainda falta.
- Rode o app com `__OPENRUST_IPC_DEBUG__ = true` no console. Os canais não portados também aparecem em
  `~/OpenRust/.openrust/ipc.log`, com a marca `fallback`.
- Siga o ciclo acima. Cada módulo novo tem a forma `handle(ob, canal, payload) -> Option<Result<Value, String>>`
  e entra na lista de despacho de `src/ipc.rs`.
- Bytes (fotos, anexos) chegam como `{"__openrustBytes": base64}`; use `crate::js::bytes`.
- Preferências simples ficam em `prefs.rs`. Os valores padrão vêm do código do OpenBot em
  `ui/defaults.json`, gerado no build.

## Licença

[PolyForm Noncommercial License 1.0.0](LICENSE), a mesma do OpenBot. Uso permitido apenas para fins não comerciais.
O logotipo do OpenBot foi trocado pelo do OpenRust, porque a licença não cobre marcas.

Required Notice: Copyright 2026 Synthetify Labs spółka z ograniczoną odpowiedzialnością.

Required Notice: For a commercial license, contact licenses@openbot.run.
