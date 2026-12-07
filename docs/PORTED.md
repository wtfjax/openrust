# Partes conferidas com o rust-anything

O [rust-anything](https://github.com/erkamyaman/rust-anything) grava o que o código TypeScript do próprio
OpenBot devolve para muitas entradas e confere se o porte em Rust devolve o mesmo resultado em todas elas. Um porte
só conta como pronto quando passa no `rust-anything gate`. O gate confere a formatação, o clippy sem avisos, os
testes, o limite de tamanho, que nenhum resultado gravado está escrito no código e que todos os casos gravados batem.

Cada porte aprovado fica em `src/ported/`, e o OpenRust usa esse código no backend. Os casos gravados ficam em
`ported/<unidade>/cases.jsonl`.

| Unidade do OpenBot | Arquivo no OpenRust | Usado em | Casos | Gate |
|---|---|---|---:|---|
| `packages/contracts/src/ipc-agent-notification-levels.ts` | `src/ported/notification_levels.rs` | `agent:notification-levels:set`, `servers:set-notification-level` | 75 de 75 | passou |
| `packages/contracts/src/ipc-hidden-agents.ts` | `src/ported/hidden_agents.rs` | `agent:hidden:set` | 690 de 690 | passou |
| `packages/contracts/src/ipc-workflow-folders.ts` | `src/ported/workflow_folders.rs` | `workflows:folders`, `workflows:folder-action` | 473 de 473, mais 102 entradas novas | passou |

Observações:

- **Níveis de notificação**: `agentNotificationLevelMap` continua só em TypeScript. Ela devolve um `Map` do JS, que a
  conexão binária gerada pelo rust-anything 5.1.1 não consegue devolver. Só a interface do OpenBot chama essa função.
- **Agentes ocultos**: `isHiddenAt` usa o `Date.parse` do JavaScript. O porte inclui a parte do analisador de datas do
  V8 que decide se um texto é uma data: o formato ISO primeiro e depois o analisador antigo, que aceita "1", "a 1" ou
  "Dec 7" e recusa "13". Além dos casos gerados, foram gravados 600 textos aleatórios parecidos com datas: 125 que o
  V8 aceita e 515 que ele recusa, e todos batem.
- **Pastas de fluxos**: `prunedWorkflowFolders` e `applyWorkflowFolderAction` recebem um `Set` do JS, que a conexão
  binária também não carrega. Elas ficam em TypeScript na conferência; o porte delas em Rust (`pruned`, `apply`) fica no
  mesmo arquivo e é usado pelo OpenRust. O erro `WorkflowFolderRefusal` é uma classe própria da unidade, que o
  rust-anything compara como um `Error` com a mesma mensagem.
- **Horários das rotinas** (`routine-schedule.ts`): o rust-anything não consegue criar a ligação para essa unidade,
  porque os tipos dela vêm de outro pacote (`RoutineSchedule`). Por isso, `src/schedule.rs` foi conferido com um
  script próprio: 600 casos gerados pelo código TypeScript do OpenBot, todos iguais (`OPENRUST_SCHEDULE_CASES`, teste
  `against_openbot`).
- **Respostas dos fluxos** (`workflow-answers.ts`, `ipc-workflow-answers.ts`, `ipc-workflow-trigger-fields.ts`): portadas
  à mão em `src/workflow_answers.rs` e testadas no app, mas ainda não conferidas com o rust-anything.

## Como conferir de novo

Precisa do Node.js e do `rust-anything` (`cargo install rust-anything`), com o código do OpenBot em `upstream/`.

```powershell
cd upstream
rust-anything bridge . packages/contracts/src/ipc-hidden-agents.ts --kind napi --end-state replace --name hidden-agents-rs
copy ..\src\ported\hidden_agents.rs rust\hidden-agents-rs\src\port.rs
rust-anything record rust/hidden-agents-rs --messages --inputs <entradas.jsonl>
rust-anything gate rust/hidden-agents-rs
```

Para os níveis de notificação, use a unidade `packages/contracts/src/ipc-agent-notification-levels.ts`, o nome
`notification-levels-rs` e
`--keep "agentNotificationLevelMap: returns a JS Map, which the generated binary wire cannot carry; only OpenBot's interface calls it"`.
