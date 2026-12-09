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

- Por padrão, o OpenRust usa o perfil local do computador. O login por e-mail no Windows pode ser
  habilitado com `OPENRUST_ACCOUNT_SIGN_IN=1` ao iniciar o aplicativo.
- Avisos que levam aos serviços do OpenBot ficam fechados: app mobile, extensão do Chrome, comunidade,
  "dê uma estrela" e "compartilhe".
- As preferências da interface são salvas no SQLite. Os valores padrão são os do próprio OpenBot,
  extraídos do código dele na hora do build (`ui/gen-defaults.ts`).

## O que funciona

- A interface completa do OpenBot, em todos os idiomas dele (os textos dizem "OpenRust").
- **Agentes persistentes**: criar, editar, apagar, conversar, histórico, marcar como lido, limpar contexto.
- **Respostas em tempo real** do provedor, com a fila de mensagens e o botão de interromper.
- **Provedores**: Claude Code, Codex e agentes ACP (Gemini CLI, OpenCode, Cursor, Cline, Kimi, Devin,
  GitHub Copilot, Mistral Vibe, Hermes e ACP personalizado).
- **Detecção real** dos CLIs instalados e das versões. O seletor de modelos mostra só os provedores instalados.
- **Tarefas (tópicos)**: conversas paralelas do agente em abas, até 4 rodando ao mesmo tempo ao lado do chat
  principal. O próprio agente pode abrir tarefas (`start_task`), mandar continuações (`message_task`) e
  fechá-las (`close_task`); a resposta final de cada tarefa volta ao chat principal como relatório.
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
- **Navegador local no Windows** com abas, histórico de navegação por aba e sessões separadas por perfil. [Detalhes e lacunas](docs/browser-runtime.md).
- **Cargos do Discord** com consulta e configuração da lista de acesso para um bot cadastrado localmente. O recebimento de mensagens ainda falta.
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
git clone https://github.com/wtfjax/openrust.git openrust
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
> **O port está em andamento e foi publicado para que qualquer pessoa possa acompanhar ou continuar.** O app abre,
> todas as telas do OpenBot aparecem e os recursos listados em "O que funciona" rodam de verdade, em Rust.
> Muitos outros recursos ainda não têm backend em Rust: a tela abre, mas a ação não faz nada (ou responde vazio).

### Resumo

| | |
|---|---|
| Canais IPC do OpenBot respondidos em Rust | [Contagem e lista por canal](docs/COVERAGE.md) |
| Fase atual | **Fase 2 de 4: portar o backend, canal por canal** |
| Interface | 100% a original do OpenBot (SolidJS), sem telas inventadas |
| Backend em Node/Electron restante | nenhum: o que não foi portado cai num backend de pré-visualização vazio, só para a tela abrir |
| Testes automáticos | 457 testes em Rust (`cargo test`), mais unidades conferidas com o rust-anything ([docs/PORTED.md](docs/PORTED.md)) |
| Plataforma testada | Windows 11 (WebView2). Linux e macOS compilam pelo Tauri, mas ainda não foram testados |

### As fases do projeto

1. **Fase 1: a base (concluída).**
   - Binário Rust com Tauri no lugar do Electron e do backend em Node.
   - A interface original do OpenBot compilada sem alterações (`ui/build.mjs`) e embutida no `.exe`.
   - O preload original do OpenBot ligado ao Rust por um shim (`ui/electron-shim.ts` → `invoke("openbot_ipc")`).
   - Banco SQLite (WAL), fila FIFO por agente, provedores (Claude Code, Codex, ACP, OpenAI) e o servidor MCP.
   - Telemetria e serviços de nuvem do OpenBot desligados.
2. **Fase 2: portar o backend, canal por canal (em andamento).**
   - Cada área de canais do contrato IPC do OpenBot é lida no código original e reescrita em Rust com as mesmas
     regras, limites, mensagens de erro, formato de dados e eventos.
   - Já portadas: agentes, conversa, fila, tarefas, rotinas, memórias, anexos, armazenamento, fluxos de trabalho,
     perguntas e aprovações, limites de uso, skills, Loja, preferências e outras (lista completa abaixo).
3. **Fase 3: integrações (em andamento).**
   - Mensageiros (Slack, Discord, Telegram, WhatsApp), e-mail, navegador embutido, Computer Use, voz, cofre de
     senhas e conectores (GitHub, 1Password, Bitwarden).
   - Já começaram o navegador local no Windows e as configurações de cargos do Discord.
4. **Fase 4: desempenho e acabamento (parcial).**
   - Meta: abrir em menos de 1 segundo e usar muito menos memória que o OpenBot.
   - Já feito: backend com cerca de 7,5 MB de RAM, `.exe` de 22 MB, reabrir da bandeja em 0,1 a 0,4 s.
   - Falta: decidir entre manter a interface original no WebView2 (que é a maior parte da memória e do tempo de
     abertura) ou reescrevê-la de forma nativa; testar Linux e macOS; instalador e atualização automática.

### Canais por área

| Área | Em Rust | Faltam | Situação |
|---|---:|---:|---|
| `agent` (agentes, conversa, fila, tarefas, rotinas, memórias, pastas, perguntas, anexos, notificações, perfis de navegador…) | 168 | 36 | conversa, esperas por rotinas, compactação, configuração de canais e limpeza de perfis no Windows; faltam execução em canais compartilhados, modelos de agente e voz |
| `app` | 48 | 26 | informações, navegador externo, configuração inicial, status, janelas locais e acesso aos ajustes de versão; faltam ajustes avançados |
| `workflows` | 29 | 3 | armazenamento, versões, pastas, execução, exportação portátil e retenção de mídia |
| `skills` | 11 | 5 | instalar, remover, ligar/desligar, catálogo |
| `events`, `routine-feed`, `routine-results` | 18 | 1 | eventos e feed completos; falta concluir destinos de entrega de resultados |
| `storage` | 11 | 2 | uso, disco, métricas da máquina, abrir a pasta do agente, biblioteca, painel de cartões local e limpeza |
| `servers` | 13 | 42 | servidor local e MCP configurável; faltam OAuth e outras integrações |
| `host-admin` | 38 | 16 | personalidade, fuso, memória, limites de turnos e de agentes, aprendizado, cache e compactação, variáveis dos provedores, modelos, créditos de mídia, alertas da máquina, acesso e auditoria; falta completar identidade remota, atualização, voz e sinal |
| `provider-admin` | 3 | 41 | detecção local, chave por provedor e listagem de provedores personalizados; faltam contas, pools e administração remota |
| `messaging` (Slack, Discord, Telegram, WhatsApp…) | 4 | 60 | cargos, pausa do bot, agente dedicado e respostas a menções autorizadas no Discord local; faltam vínculo pela interface e os demais mensageiros |
| `browser`, `browser-dock` (navegador embutido) | 12 | 34 | navegação, prévia e restauração de abas, perfis e limpeza no Windows; faltam proxies, automação e janelas separadas |
| `voice` | 0 | 34 | não começado (Fase 3) |
| `email` | 2 | 25 | não começado (Fase 3) |
| `vault`, `password-managers`, conectores | 4 | 58 | não começado (Fase 3) |
| demais áreas (`auth`, `host`, `update`, `agent-import`, `terminal`, `computer-use`…) | 37 | 223 | inclui login opcional por e-mail no Windows e áreas locais com cobertura parcial |

A lista canal por canal, com cada canal que falta, está em [docs/COVERAGE.md](docs/COVERAGE.md) (gerada por
`bun ui/coverage.ts`). O que cada área já em Rust faz, com as lacunas de cada uma, está em
[docs/ROADMAP.md](docs/ROADMAP.md).

### O que já foi convertido para Rust, em detalhe

| Recurso | O que funciona | Módulos |
|---|---|---|
| Agentes | criar, editar, apagar, duplicar (com pasta, memórias e rotinas), foto, pastas da barra lateral, fixar, ocultar, níveis de notificação | `ob.rs`, `agent_duplicate.rs`, `sidebar*.rs` |
| Conversa | histórico paginado, lidas e não lidas, apagar mensagem, buscar, limpar contexto, reações, mensagens fixadas, responder citando | `ob.rs`, `conversation_reads.rs`, `message_marks.rs` |
| Fila e turnos | fila FIFO por agente à prova de falhas, editar, reordenar e cancelar mensagens, interromper, repetir turno com falha, estado dos turnos | `runtime.rs`, `queue_controls.rs`, `turn_state.rs` |
| **Tarefas (tópicos)** | conversas paralelas do agente: abrir, renomear, ramificar a partir de uma resposta, parar, arquivar, reabrir, apagar, lidas; até 4 ao mesmo tempo ao lado do chat principal. O agente também cria tarefas sozinho com `start_task`, `message_task` e `close_task`, e a resposta final volta ao chat principal como relatório da tarefa, com o mesmo texto do OpenBot | `tasks.rs`, `mcp.rs` |
| Provedores | Claude Code (stream-json e protocolo de controle), Codex (`app-server`), agentes ACP, endpoints OpenAI; detecção real dos CLIs e modelos | `providers/`, `status.rs`, `detect.rs` |
| Perguntas e aprovações | cartão "precisa de você": perguntas e plano do Claude, aprovações do Codex, gravações fora da pasta no modo restrito | `attention.rs` |
| Limite de uso | detecção do limite, volta para a fila, modelos reserva, espera até o reinício, anéis de uso de 5 h e semanal | `usage_limits.rs`, `usage.rs` |
| Memórias | memórias do agente com busca FTS5, limite de 8192 bytes, ferramentas MCP `remember`, `forget_memory` etc. | `memories.rs` |
| Rotinas | horários idênticos aos do OpenBot (600 casos comparados), execuções, execuções perdidas, feed .ics | `routines.rs`, `schedule.rs`, `routine_feed.rs` |
| Fluxos de trabalho | editor salvo com versões, pastas e o motor de execução (laços, condições, aprovações, gatilhos agendados) | `workflows.rs`, `workflow_*.rs` |
| Arquivos e anexos | painel de arquivos do agente com pré-visualização (HTML, PDF, markdown, imagem), anexos no chat, `Shared/Transfers/`, download em ZIP | `workspace_files.rs`, `attachments.rs` |
| Armazenamento | uso por máquina, agente e conversa, métricas de disco, memória e CPU, abrir a pasta do agente, organizar arquivos em pastas da biblioteca e limpar caches e logs | `storage.rs`, `library_folders.rs`, `machine_metrics.rs` |
| Skills e Loja | catálogo real do OpenBot (29 agentes, 41 skills, 259 apps), instalar agentes e skills | `marketplace.rs`, `skills.rs` |
| Notificações | regras do OpenBot: tipos de aviso padrão, exceções por servidor e por agente (nível, dispositivos, silenciar), ligadas aos níveis antigos da barra lateral nos dois sentidos | `notification_rules.rs`, `sidebar.rs` |
| Perfis do navegador | perfis com nome e cor, proxies (socks5, http, https, com senha guardada pelo cofre do Windows), proxy por perfil, e qual navegador cada agente usa (compartilhado, sessão própria ou um perfil) | `browser_profiles.rs` |
| Configurações do servidor | tópicos ao mesmo tempo no servidor inteiro (com a mesma fila justa do OpenBot: mensagem de pessoa primeiro, depois a mais antiga), tópicos por agente, quantos agentes o servidor pode ter, revisão de memórias, aprendizado de habilidades, aprender com a navegação, conteúdo remoto nos chats, cache de prompt de 1 hora, configuração própria do Claude Code, tamanho de compactação por provedor, variáveis de ambiente do Claude e do Codex (valores sensíveis cifrados pelo cofre do Windows; `OPENAI_BASE_URL` leva o Codex a outro endereço), créditos de mídia, alertas da máquina e quais modelos aparecem no seletor (a escolha padrão do OpenBot pelo catálogo models.dev do OpenCode, modelos ocultos, "novo", "antigo" e "mantido") | `host_settings.rs`, `server_admin.rs`, `model_visibility.rs` |
| Configurações | preferências do app e de cada agente, padrões, personalidade, fuso, pastas extras e excluídas | `prefs.rs`, `agent_admin.rs`, `agent_folders.rs` |
| App | bandeja, iniciar ao entrar, uma instância, GPU opcional, sem telemetria | `tray.rs`, `main.rs`, `app_channels.rs` |

### O que ainda falta, em detalhe

Em ordem de prioridade:

1. **Restante dos canais `agent:*`**:
   - conversas, histórico, tarefas, rotinas e permissões de pastas nos canais compartilhados;
   - modelos de agente (publicar e pré-visualizar);
   - compactação automática, compactação de canais, gerar perfil, pergunta lateral, escolher vozes;
   - aprovações de mídia e de créditos.
2. **Falhas de provedor**: trocar de modelo também quando o provedor falha por outro motivo (login recusado,
   saldo gasto) e distribuir agentes entre várias contas do mesmo provedor (`provider-admin:*`).
3. **Administração**: identidade do servidor, atualização, voz, login gerenciado, instalação de CLIs e
   provedores personalizados.
4. **Servidores MCP**: autenticação OAuth e configurações específicas de conectores. A execução de turnos ainda
   abre um novo `codex app-server` ou processo ACP a cada vez.
5. **Integrações (Fase 3)**: mensageiros, e-mail, navegador embutido, Computer Use, voz, cofre de senhas e
   conectores.
6. **Notificações nativas** e suporte a "Impedir suspensão" fora do Windows.
7. **Desempenho (Fase 4)**: medir e reduzir o tempo de abertura e a memória do WebView2. Testar também em Linux e macOS.

Lacunas conhecidas nas partes já portadas:

- Anexos: miniaturas e thumbhash não são calculadas; gravações de voz como rascunho não existem; cancelar uma
  mensagem na fila deixa os arquivos dela em `Transfers/`; os anexos das tarefas não entram no armazenamento por conversa.
- Tarefas: a compactação de contexto das tarefas e os pedidos de outros agentes que esperam pelo resultado de
  uma tarefa ainda não existem.
- Memórias: faltam as linhas "memória salva" na conversa, a revisão em segundo plano e ocultar segredos.
- Fluxos: faltam notificações do sistema, etapas de imagem e saídas por mensageiros.
- Perguntas: faltam perguntas de MCP (elicitations), cofre e assumir o navegador.

O modo local é o padrão. O login opcional por e-mail usa `api.openbot.run` para pedir o código,
confirmar a sessão e sair da conta. O Windows cifra a credencial no armazenamento local. O cadastro
do servidor de equipe e a conexão com o serviço do Telegram ainda estão pendentes. Análise de uso,
créditos, recibos da loja, relay de webhooks, relay NEAR e créditos de mídia ficam desligados.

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
