# Maestro

![Tauri 2](https://img.shields.io/badge/Tauri-2-24c8db) ![Rust](https://img.shields.io/badge/Rust-2021-b7410e) ![React](https://img.shields.io/badge/React-18-61dafb) ![SQLite](https://img.shields.io/badge/ledger-SQLite-003b57) ![macOS](https://img.shields.io/badge/plataforma-macOS-lightgrey) ![Licença](https://img.shields.io/badge/licen%C3%A7a-pendente-red) ![Repositório](https://img.shields.io/badge/repo-privado-blue)

O Maestro é um app de desktop (Tauri 2, Rust e React) que coordena um time de agentes do Claude Code. Você conversa com uma **orquestradora** duradoura; ela transforma cada pedido em **cards**, entrega os cards para **cadeiras** (dev, pesquisador, revisor, QA), acompanha a revisão e só leva para você o que precisa da sua decisão.

> **Licença pendente.** Este repositório não tem arquivo `LICENSE`: a escolha da licença ainda não foi feita. Enquanto isso, todos os direitos ficam reservados ao autor e o código não deve ser reutilizado. O campo `license` do `package.json` está como `UNLICENSED` de propósito.

> **Este repositório é uma exportação sanitizada.** O código vem de uso interno. Nomes de empresa, pessoas, IDs de cards reais, lições reais, dumps e o histórico do git foram removidos ou trocados por exemplos (a empresa fictícia se chama `Acme`). Veja [`docs/seguranca-da-publicacao.md`](docs/seguranca-da-publicacao.md).

## Sumário

1. [O problema que resolve](#o-problema-que-resolve)
2. [Conceitos](#conceitos)
3. [Fluxo de um pedido, do início ao fim](#fluxo-de-um-pedido-do-início-ao-fim)
4. [Arquitetura](#arquitetura)
5. [Estrutura de pastas](#estrutura-de-pastas)
6. [Como instalar e rodar](#como-instalar-e-rodar)
7. [Configuração](#configuração)
8. [Testes](#testes)
9. [Decisões (ADRs)](#decisões-adrs)
10. [Segurança e limites](#segurança-e-limites)
11. [Documentação adicional](#documentação-adicional)

## O problema que resolve

Usar várias sessões do Claude Code ao mesmo tempo em trabalho real gera atritos que o Maestro trata de forma explícita:

- **Contexto se perde.** Sessões compactam, caem ou batem o limite da conta. O Maestro guarda o estado num ledger SQLite e em arquivos (`STATE.md`, `LESSONS.md`), reabre sessões com `--resume` e troca a sessão da orquestradora uma vez por dia com passagem de bastão.
- **Limite da conta.** O app troca de conta pelo comando `switcher` quando o uso passa de 90% (5 h ou semana) ou quando o limite estoura, e manda "continue" às sessões paradas.
- **Dois agentes escrevendo no mesmo lugar.** Cada pedido ganha uma equipe por rig, com worktree git próprio, e apenas uma cadeira escreve por rig.
- **Ninguém confere o trabalho.** Toda entrega passa por um revisor (código) e, quando muda comportamento ou é de alto risco, por um QA (comportamento, só em dev ou sandbox). Só o alto risco chega à mesa do humano.
- **Aprendizado não se acumula.** Reprovações e pareceres "não passa" viram lições, gravadas pelo código (nunca por um agente) e reinjetadas nas cadeiras.

## Conceitos

Os termos canônicos estão em [`docs/glossario.md`](docs/glossario.md).

| Termo | O que é |
|---|---|
| **Orquestradora** | Sessão única e duradoura, o canal único com o dono do sistema. Recebe pedidos, quebra em cards, abre lotes, acumula lições. É admin do quadro: move qualquer card para qualquer coluna. Nenhuma ação sobre um pedido a encerra. |
| **Pedido** | Tudo que chega para o Maestro fazer (mensagem, agenda, Slack, card de um quadro externo). No ledger é um card-pai. |
| **Card** | Unidade de trabalho, filho de um pedido. Colunas: A fazer, Fazendo, Revisão, Feito. Bloqueado é um card devolvido a A fazer com nota, fora da fila. |
| **Cadeira** | Cargo de um agente, com `CLAUDE.md`, MCPs e `lessons.md` próprios. O card vai para a cadeira; a sessão que a ocupa é só quem está sentado agora. |
| **Rig** | Sistema em que o trabalho escreve (por exemplo `dados`, `gcp`, `aws`), mais `comando` (orquestradora) e `pessoal`. Um rig tem pods, que agrupam cadeiras. |
| **Equipe por pedido** | Cada pedido ganha, em cada rig que toca, um quarteto próprio: dev, pesquisador, revisor e QA. Há tetos por rig e total (`equipes_por_rig`, `equipes_total`); o excedente espera e sobe sozinho. |
| **Revisor** | Dá o parecer de código (segurança, desempenho, estabilidade, escopo) lendo o diff. Roda primeiro em todo card. |
| **QA** | Dá o parecer de comportamento, testando de ponta a ponta só em dev ou sandbox. Só recebe card que muda comportamento ou é de alto risco. Rig sem ambiente de teste faz o card virar alto risco. |
| **Lote** | De 1 a 6 cards disparados juntos. Cada pedido é o seu próprio lote; ele fecha quando todos os cards chegam a Feito. |
| **Risco** | `normal` ou `alto`. Alto: produção difícil de desfazer, coisa de outro time ou mensagem que decide pelo dono. O risco só sobe, ninguém baixa. |
| **Mesa do Patrick** | Tela onde caem os cards de alto risco já com parecer "passa". O OK do dono ali é o OK de produção. Ele aprova, ou reprova com motivo (insistir, tirar do lote, replanejar). |
| **Lição** | Registro de uma reprovação (peso alto) ou de um "não passa" do revisor (peso normal), também de "passa" de primeira (exemplos de estilo). Vai para o `lessons.md` da cadeira. |
| **Daily** | Texto que a orquestradora escreve às 18h BRT, de segunda a sexta, com o que andou no dia. |

Regra de domínio: excluir só arquiva; pedido, card e lição nunca são apagados.

## Fluxo de um pedido, do início ao fim

![Fluxo de um pedido e de um card](docs/img/fluxo-card.svg)

1. **Entrada.** O pedido chega pelo chat, por uma agenda recorrente, pelo Slack ou por um card externo.
2. **Planejamento.** A orquestradora cria os cards (`criar_card`), define cadeira, risco e `depende_de`, e abre o lote (`abrir_lote`, de 1 a 6 cards).
3. **Equipe e worktree.** Para cada rig tocado, sobe a equipe do pedido. Se a pasta do pedido é um repo git, a equipe trabalha em `<pai>/wt/<repo>-pedido-<id>-<rig>`, na branch `maestro/pedido-<id>-<rig>`.
4. **Execução.** A dev (a única que escreve no rig) puxa o card, executa e pode pedir pesquisa ao pesquisador. Pergunta ao humano só quando está travada de verdade (credencial ou compra).
5. **Entrega.** A dev move o card para Revisão com um papel curto: resumo (até 400 caracteres), suposições (até 500) e prova (até 600). O detalhe vai em notas do card.
6. **Pareceres.** O revisor escreve `parecer_passa` ou `parecer_nao_passa`, começando por uma linha `Veredito:`. Se o card muda comportamento ou é de alto risco, o QA dá o seu parecer depois.
7. **Decisão.** Risco normal com os pareceres "passa" vai a Feito sem mesa. Alto risco fica em Revisão na mesa do dono, que aprova ou reprova. "Não passa" volta o card à frente da fila da dev; três "não passa" seguidos travam o card para o dono.
8. **Produção.** Mudança de alto risco vira dois cards: "preparar" (alto) e "aplicar" (`depende_de`), que só anda depois do OK na mesa.
9. **Fechamento.** Todos os cards em Feito fecham o lote, a equipe e o worktree são desmontados, e a orquestradora recebe um resumo.

## Arquitetura

![Arquitetura do Maestro](docs/img/arquitetura.svg)

Os diagramas são gerados por [`scripts/gerar_diagramas.py`](scripts/gerar_diagramas.py) (só biblioteca padrão do Python) e versionados em `docs/img/`.

### Componentes

- **App Tauri 2** (`src-tauri/`, `src/`). Uma janela com o front React que fala com o motor Rust por HTTP e WebSocket. Só poucos comandos passam pelo `invoke` do Tauri (`connection`, `open_url`, `pick_path`, `pick_anexos`).
- **Servidor axum** (`src-tauri/src/server.rs`). Porta fixa 47821 (porta livre no modo isolado). Escuta em `127.0.0.1` e, se existir, no IP do Tailscale ou da LAN. Rotas: `/mcp`, `/hook/:ev`, `/api/*`, `/ws` e os arquivos do front.
- **Ledger SQLite** (`db.rs`, `board.rs`). `maestro.db` em `~/Library/Application Support/maestro` (ou em `MAESTRO_DIR`). Tabelas principais: `cards` (pedido e card na mesma tabela), `card_notes`, `licoes`, `lotes`, `equipes`, `assentos`, `sessions`, `messages`, `questions`, `events`, `switches`, `schedules`, `mcps`, `settings`, `slack_threads`, `slack_msgs`. Migrações são aditivas e há backup por `VACUUM INTO`.
- **Servidor MCP "maestro"** (`mcp.rs`). Cada sessão recebe um `mcp.json` apontando para `/mcp?sid=...&key=...&role=...`; o papel limita as ferramentas: `criar_card`, `listar_cards`, `ver_card`, `comentar_card`, `mover_card`, `abrir_lote`, `criar_sessao`, `enviar_mensagem`, `trocar_sessao`, `perguntar_ao_patrick`, `aprovar_pelo_chat`, `escrever_daily`, `concluir_pedido`, as `slack_*`, entre outras.
- **Sessões Claude Code locais** (`core.rs`). Cada cadeira roda o `claude` num PTY (`portable-pty`), com hooks (`SessionStart`, `UserPromptSubmit`, `Stop`, `StopFailure`, `Notification`) que chamam o Maestro por `curl`. Teto de 30 sessões vivas e checagem de memória. Sessão ociosa hiberna e volta com `--resume`.
- **Sessões na VPS** (`remoto.rs`, `worktree_vps.rs`). Cadeira com `host: vps` abre o `claude` por `ssh -tt` no mesmo PTY e conversa com o Maestro pelo Tailscale. O código volta ao Mac por `git fetch` e `merge --ff-only` na entrega.
- **Contas** (`switcher.rs`). Chama o binário externo `switcher` para trocar de conta preventivamente (90%) ou no limite, e retoma as sessões.
- **Rotinas launchd** (`rotinas/`). Scripts zsh e Python que avisam a orquestradora por rotas protegidas por um token próprio no Keychain. Veja a tabela abaixo.
- **Integrações opcionais.** Slack (em nome do dono, sempre com aviso de IA), um quadro externo chamado TaskDex (comentário diário), login AWS SSO automático, MCPs fixos e conectores da conta.

### Rotinas (`rotinas/`)

| Rotina | O que faz |
|---|---|
| `fio-solto` | De hora em hora, entre 8h e 22h BRT, lê o ledger em modo leitura e avisa o que ficou sem próximo passo. |
| `revisa-orquestradora` | Às 10h, 15h e 20h BRT chama o `claude -p` para listar o que a orquestradora prometeu e não virou card. |
| `vps-saude` | A cada 5 minutos confere a VPS (Tailscale, ssh, disco, memória, sessões) e tenta religar com limite de tentativas. |
| `retomar-limite-vps` | A cada 10 minutos acha cadeira da VPS parada no limite, troca a conta lá e pede "continue". |

Cada uma tem `instalar.sh` (troca `__DIR__` no plist e faz `launchctl bootstrap`; `--remover` desfaz). Os `instalar.sh` recusam rodar a partir de `/` ou `~`.

### Orquestradora duradoura

O estado fica em `STATE.md` e `LESSONS.md` (reinjetados por hook). Depois das 07:00 UTC, sem lote antigo aberto, o Maestro pede a passagem de bastão, encerra a sessão e abre outra a partir desses arquivos e de um resumo do ledger (teto de 16 KB). Veja [ADR 002](docs/adr/002-estado-da-orquestradora-em-arquivo-com-rotacao-diaria.md).

## Estrutura de pastas

```
.
├── src/                 front React + TypeScript (telas e arquivos *Regras.ts com a lógica pura)
├── src-tauri/
│   ├── src/             motor Rust (core, board, db, rig, mcp, server, switcher, troca, remoto...)
│   ├── prompts/         textos dos prompts das cadeiras e da orquestradora (include_str!)
│   ├── rig/             rig.yaml embutido e CLAUDE.md de cada rig
│   ├── hooks/           trava_clone.py: bloqueia commit no clone principal
│   └── testdata/        golden dos prompts
├── tests/               testes do front (node --test) e fixtures do contrato
├── rotinas/             rotinas launchd (shell, Python, plist)
├── skills/              skills do Claude Code usadas pelo Maestro
├── agentes/             agente auxiliar (resumo leigo do parecer)
├── scripts/             gerador dos diagramas
└── docs/                glossário, arquitetura, ADRs, guia de contribuição, imagens
```

## Como instalar e rodar

Requisitos (macOS):

- Rust estável (a edição 2021; foi desenvolvido com rustc 1.99) e Node 24 com npm.
- O Claude Code (`claude`) e o `switcher` no `PATH` do shell de login.
- Opcional: Tailscale (cadeiras na VPS), Python 3 para as rotinas e os testes dos hooks.

```bash
npm install
npm run app            # modo desenvolvimento (tauri dev, front em localhost:1430)
npm run build          # só o front (tsc + vite), gera dist/
npx tauri build        # gera src-tauri/target/release/bundle/macos/Maestro.app
```

Para atualizar um app instalado: gere de novo, feche o Maestro e copie o `.app` por cima. O `tauri.conf.json` usa assinatura ad hoc (`"-"`); troque pela sua identidade se for distribuir.

Para testar sem tocar o banco real, aponte `MAESTRO_DIR` para uma pasta vazia. No modo isolado o app usa uma porta livre, não retoma sessões, não liga agendas, Slack, switcher nem o Keychain.

Instalar uma rotina (exemplo): `bash rotinas/vps-saude/instalar.sh`. Instalar uma skill: `cp -R skills/vigia-cadeiras ~/.claude/skills/`.

## Configuração

O catálogo de cadeiras é o `rig.yaml`: rigs, pods e cadeiras. O embutido está em [`src-tauri/rig/rig.yaml`](src-tauri/rig/rig.yaml); o app lê `<pasta de dados>/rig/rig.yaml`, recarrega a cada 5 s quando o arquivo muda e, se ele ficar inválido, mantém o último válido e avisa a orquestradora. Um exemplo mínimo e válido está em [`docs/rig-exemplo.yaml`](docs/rig-exemplo.yaml):

```yaml
versao: 2
ociosidade_min: 15       # minutos até hibernar sessão ociosa
equipes_por_rig: 3       # equipes simultâneas por rig
equipes_total: 6
rigs:
  - nome: comando
    modo: acme
    pods: [{ nome: principal, cadeiras: [{ nome: orquestradora, papel: orquestradora }] }]
  - nome: backend
    modo: acme
    pods:
      - nome: principal
        cadeiras:
          - { nome: dev-backend, papel: trabalhador, escreve: true, padrao: true }
          - { nome: pesquisador-backend, papel: trabalhador }
          - { nome: revisor-backend, papel: revisor }
          - { nome: qa-backend, papel: qa, teste: "ambiente de staging", env: { APP_ENV: staging } }
```

Regras validadas no código (`src-tauri/src/rig.rs`, campos desconhecidos são erro):

- exatamente uma orquestradora; todo rig com trabalhador tem exatamente um revisor e um QA;
- no máximo uma cadeira com `escreve: true` por rig (a fila de escrita);
- cada modo (`acme`, `pessoal`) precisa de uma trabalhadora `padrao: true` com `escreve: true`;
- orquestradora e QA não podem ter `host: vps`; `teste` vazio ou `nenhum` leva o card do QA à mesa como alto risco;
- nomes: letras, números e `-`, de 1 a 32 caracteres.

Outras configurações: segredos (token do Slack, chaves de MCP, token das rotinas) ficam no Keychain do macOS e nunca no disco ou no repositório; os modos `acme` e `pessoal` isolam lições, MCPs e sistemas (nada do modo `acme` chega a um assento pessoal).

## Testes

```bash
npm test                                   # testes do front e do contrato (node --test)
cd src-tauri && cargo test                 # motor Rust
python3 -I -m pytest rotinas/<rotina>      # testes de cada rotina
python3 src-tauri/hooks/test_trava_clone.py
```

Estado medido na exportação: `cargo test` com 641 testes passando e 2 ignorados; `npm test` com 125 testes passando. O teste `prompts_golden` trava o texto de todos os prompts; para regravar de propósito use `MAESTRO_GRAVAR_PROMPTS=1 cargo test prompts_golden`. O teste do contrato gera `tests/fixtures/snapshot-real.json` quando o arquivo não existe (ou com `MAESTRO_ATUALIZAR_FIXTURES=1`). O build do Rust precisa que `dist/` exista (`npm run build`).

## Decisões (ADRs)

| ADR | Decisão |
|---|---|
| [001](docs/adr/001-orquestradora-unica-substitui-chefe-por-tarefa.md) | Uma orquestradora duradoura substitui o agente chefe por tarefa. |
| [002](docs/adr/002-estado-da-orquestradora-em-arquivo-com-rotacao-diaria.md) | Estado em arquivo, com troca diária da sessão. |
| [003](docs/adr/003-sentinelas-em-tasks-como-ancora-da-orquestradora.md) | Linhas sentinela na tabela `tasks` ancoram a orquestradora. |
| [004](docs/adr/004-uma-sessao-por-cadeira-com-fila.md) | Uma sessão por cadeira, consumindo uma fila. |
| [005](docs/adr/005-rig-por-sistema-com-fila-de-escrita.md) | Rig por sistema, com fila de escrita única. |
| [006](docs/adr/006-uma-equipe-por-pedido-em-cada-rig.md) | Uma equipe por pedido em cada rig, com worktree por equipe. |
| [007](docs/adr/007-revisora-aprova-o-risco-normal.md) | A revisora aprova o risco normal; só o alto risco vai à mesa. |
| [008](docs/adr/008-revisor-e-qa-separados.md) | Revisor (código) e QA (comportamento) são cadeiras separadas. |

## Segurança e limites

- **Rede.** O servidor escuta em `127.0.0.1` e, quando existe, no IP do Tailscale (faixa 100.64.0.0/10) ou da LAN, com CORS permissivo. Quem alcança a porta precisa de token: a UI usa um `ui_token` gerado a cada boot e mantido só em memória; esse token só é entregue à janela do app (`connection`, via Tauri), e no navegador o front mostra "Abra pelo app do Maestro" em vez de entrar; cada sessão tem uma chave própria. O CSP do webview está nulo (`csp: null`); trate o app como ferramenta pessoal, não como serviço exposto.
- **Privilégios.** As sessões do Claude Code rodam com `--dangerously-skip-permissions`. O isolamento vem de outras camadas: hook `PreToolUse` que recusa `commit`, `checkout`, `merge`, `reset` e afins no clone principal (`trava_clone.py`), worktree por equipe, MCPs por cadeira e terminal de cadeira em somente leitura.
- **Quem aprova.** Ninguém aprova o próprio trabalho: dev entrega, revisor (e QA) dão parecer, e só o dono aprova alto risco. A lição de uma reprovação é gravada pelo código, nunca por um agente.
- **Segredos.** Token do Slack, chaves de MCP e token das rotinas ficam no Keychain. Só a janela do Mac (`is_desktop`) salva token ou altera MCPs. O app só abre URLs `https://`.
- **Login automático.** O login AWS SSO só confirma páginas do host SSO configurado e se detecta senha ou 2FA apenas avisa o dono.
- **Slack.** Toda mensagem sai identificada como feita por IA.
- **Limites conhecidos.** Só macOS. Muitas integrações (Slack, TaskDex, AWS, VPS) são opcionais e dependem de contas do dono. Alguns nomes e textos de prompt ainda carregam o vocabulário do uso original (por exemplo "Patrick" como dono). As rotinas assumem horário de Brasília. O Maestro não tem autenticação multiusuário.

## Documentação adicional

- [`docs/arquitetura/maestro.md`](docs/arquitetura/maestro.md): decisões técnicas da primeira versão (parte do conteúdo descreve o modelo anterior, com agente chefe por tarefa).
- [`docs/glossario.md`](docs/glossario.md), [`docs/contribuindo.md`](docs/contribuindo.md), [`CHANGELOG.md`](CHANGELOG.md).
- [`docs/seguranca-da-publicacao.md`](docs/seguranca-da-publicacao.md): o que foi removido ao publicar.
