# Medições do OpenRust

Medido em 7 de dezembro de 2026 num notebook com Intel Core i5-8365U (2019, 15 W), Windows 11 Pro, ligado na tomada.
Build release (`cargo build --release`). A interface é a original do OpenBot, no commit `a071978` (veja `ui/build.mjs`).

## Tamanho

| | OpenRust | OpenBot 0.85.0 (Electron) |
|---|---:|---:|
| Download para Windows x64 | **22 MB** (um `.exe`) | 241 MB (instalador) / 270 MB (zip) |

O tamanho do OpenBot vem da página de releases do GitHub.

## Memória (app ocioso, com a área de trabalho aberta)

A tabela compara a primeira versão Tauri (antes) com a atual.

| | Antes | Agora |
|---|---:|---:|
| Memória no Gerenciador de Tarefas (conjunto de trabalho privado, todos os processos) | não medido | **cerca de 128 MB** |
| Memória privada alocada (todos os processos) | 509 a 597 MB | **cerca de 220 MB** |
| Conjunto de trabalho (todos os processos) | 828 a 914 MB | **cerca de 355 MB** |
| `openrust.exe` (todo o backend) | 7,2 MB | 7,5 MB |

O que reduziu a memória:

- **GPU desligada por padrão**: o processo de GPU do WebView2 caiu de 110 MB para 16 MB. A opção "Usar GPU" do
  OpenBot (Comportamento do app) liga a GPU de novo no próximo início. Com a GPU desligada, a abertura não ficou mais lenta.
- **Sem o backend de pré-visualização na abertura**: todos os canais que a interface chama ao abrir agora têm
  resposta em Rust. O módulo de 2,2 MB do backend de pré-visualização só carrega quando alguém abre uma tela ainda não portada.
- **Limpeza depois da abertura**: quando a área de trabalho fica pronta, o OpenRust pede ao WebView2 que libere a
  memória usada só para carregar a interface (`Memory.simulatePressureNotification` e `MemoryUsageTargetLevel`).
  Com a janela minimizada, o WebView2 fica no nível de memória baixo.

## Abertura

`openrust --bench-startup` mede do início do processo até a interface do OpenBot avisar que a área de trabalho
está pronta (`app:report-renderer-timing` com `workspaceReady`). O app fecha logo depois.

| | Mediana | Faixa |
|---|---:|---:|
| GPU desligada (padrão) | 4,4 s | 3,7 a 5,2 s |
| GPU ligada | 4,6 s | 4,1 a 5,5 s |

Para onde vai o tempo, medido pelo DevTools do WebView2:

| Etapa | Tempo |
|---|---:|
| Rust: abrir o banco e a fila | 25 ms |
| WebView2: criar o processo do navegador | cerca de 1 a 1,5 s |
| Baixar o JavaScript da interface (6,4 MB em um arquivo, antes eram cerca de 300) | cerca de 0,35 s |
| Compilar e executar esse JavaScript até a interface começar | cerca de 1 s |
| Lógica de abertura da interface do OpenBot (dados por IPC, desenho) | 1 a 1,5 s |

Cada chamada IPC ao Rust leva menos de 1 ms. O restante vem do WebView2 e do código da interface do OpenBot.
Abrir em menos de um segundo exigiria trocar a interface do OpenBot por uma interface nativa. Um protótipo nativo
(egui) abria em 0,6 a 0,9 s, mas não era a interface do OpenBot.

## Privacidade

A interface do OpenBot enviava eventos de uso para `analytics.openbot.run`. No OpenRust:

- O cliente de análise (OpenPanel) foi trocado por um que não faz nada.
- A política de segurança de conteúdo (CSP) só deixa a interface se conectar ao próprio backend local.
