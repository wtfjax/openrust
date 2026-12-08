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

## Comparação com o OpenBot instalado (7 de dezembro de 2026)

Medido no mesmo notebook (8 GB de RAM, cerca de 1,2 GB livres durante a medição), com o OpenBot 0.85 do usuário
aberto em segundo plano e o OpenRust release aberto e ocioso. Os dois foram somados pela árvore de processos
(`mem2.ps1`: o processo principal e todos os filhos). O OpenBot não foi fechado nem reiniciado.

| | OpenRust | OpenBot (Electron) | Diferença |
|---|---:|---:|---:|
| Memória privada alocada, todos os processos | **228 MB** | 766 MB | 3,4x menos |
| Processo do backend (Rust / Electron principal + Node) | **6,5 MB** | 379 MB (340 + 39) | cerca de 58x menos |
| Processos | 8 | 10 | |

O conjunto de trabalho do OpenBot não entra na tabela: em segundo plano, o Windows já tinha liberado parte dele
(87 a 145 MB), e o do OpenRust foi medido com a janela aberta. A maior parte do que sobra no OpenRust é o
renderizador do WebView2 com a interface original do OpenBot (140 MB privados).

Depois disso, a rede e o áudio do WebView2 passaram a rodar dentro do processo do navegador
(`NetworkServiceInProcess`, `AudioServiceOutOfProcess` desligado), e a GPU também quando a opção "Usar GPU" está
desligada (`--in-process-gpu`). Medido de novo no build release, com a janela aberta e ociosa:

| | Antes | Depois |
|---|---:|---:|
| Processos | 8 | **5** |
| Memória privada alocada, todos os processos | 228 MB | **213 MB** |
| Memória no Gerenciador de Tarefas | | 132 MB |

Por processo, depois da mudança: openrust.exe 7,6 MB, navegador do WebView2 42,1 MB, crashpad 3,2 MB,
armazenamento 7,3 MB e renderizador 152,8 MB. Comparado ao OpenBot, são 3,6x menos memória privada.

Com pouca memória livre, a abertura variou mais do que na primeira medição: a janela aparece em 1,6 a 2,2 s, e a
área de trabalho fica pronta em 5,2 a 13 s (cinco execuções anteriores, logo depois de compilar, deram 15 a 28 s).
O pacote da interface é o mesmo da medição de 4,4 s; o tempo a mais está no WebView2 carregando e compilando
6,5 MB de JavaScript com o sistema usando a memória virtual.

## Reabrir com o app em segundo plano

O OpenBot tem a opção "Manter em execução em segundo plano" (Configurações → Comportamento do app). O
OpenRust implementa a mesma opção. Ela vem desligada, como no OpenBot. Com ela ligada, fechar a janela só a
esconde, deixa um ícone na bandeja e o WebView2 passa para o nível de memória baixo. Abrir o OpenRust de novo,
pelo atalho ou pela bandeja, mostra a janela que já está carregada.

| | Valor |
|---|---:|
| Do clique até a janela aparecer (segunda abertura, medido 4 vezes) | 0,11 a 0,38 s |
| Memória no Gerenciador de Tarefas, escondido na bandeja | cerca de 31 MB |
| Conjunto de trabalho, escondido na bandeja | cerca de 52 MB |
| Memória no Gerenciador de Tarefas, logo depois de reabrir | cerca de 70 MB |

Com "Iniciar ao entrar" também ligada, o OpenRust abre quando o usuário entra no Windows. A primeira abertura
de 4 s acontece no login, e as aberturas seguintes levam menos de meio segundo.

## Privacidade

A interface do OpenBot enviava eventos de uso para `analytics.openbot.run`. No OpenRust:

- O cliente de análise (OpenPanel) foi trocado por um que não faz nada.
- A política de segurança de conteúdo (CSP) só deixa a interface se conectar ao próprio backend local.

## Medição do lote de 8 de dezembro de 2026

As três execuções de `openrust --bench-startup` usaram o build de depuração no Windows e uma pasta de dados e um perfil WebView2 novos a cada abertura. O tempo do início do processo até a área de trabalho pronta foi de **8,33 s**, **8,22 s** e **5,64 s**, com mediana de **8,22 s**.

Durante a validação de IPC, dez segundos após a última chamada, a árvore de processos do OpenRust de teste tinha **360 MiB de memória privada comprometida**. A árvore do OpenBot instalado, que já executava esta sessão, tinha **1.437 MiB** no mesmo instante. O OpenBot permaneceu aberto durante toda a medição. As cargas e os builds são diferentes, então o resultado de memória é uma observação pontual. A comparação de abertura e a meta de 10× ainda precisam de uma medição controlada com a mesma carga.
