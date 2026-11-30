# Maestro: decisões de arquitetura (v1)

> Nota: este documento descreve o design da primeira versão (29/10/2026). Partes dele foram substituídas ou não foram implementadas (por exemplo, o pareamento do celular por QR); a descrição atual está no README.

Registro enxuto. O Patrick pediu em 2026-10-29 para montar o ecossistema inteiro já e
corrigir em uso, pulando o restante do PDA. As decisões abaixo foram tomadas pelo agente
com base no spec e nas pesquisas 01 e 03 e podem ser revistas.

## Stack

- App desktop **Tauri 2** (Rust) + **React 18 + TypeScript + Vite** + **xterm.js**, a mesma
  base do Alethe, para aproveitar ideias e trechos dele (AGPL-3.0, uso pessoal).
- Estado e eventos em **SQLite** (`~/Library/Application Support/maestro/maestro.db`).
- Um servidor HTTP local (axum) no próprio app atende: hooks do Claude Code, ferramentas
  MCP do agente chefe, e o acesso pelo celular.

## Sessões

- Cada sessão é um `claude` interativo num PTY controlado pelo Maestro, com
  `--session-id <uuid>` (o Maestro sabe qual sessão é qual), `--settings <arquivo>` com os
  hooks do Maestro (não toca o `~/.claude/settings.json` global), `--mcp-config` com o
  servidor MCP do Maestro e permissões amplas via `--settings` (`acceptEdits` + Bash/Edit/Write/Web/MCP do Maestro
  liberados; spec: quase tudo liberado).
- Hooks por sessão postam no servidor local: `UserPromptSubmit` (trabalhando), `Stop`
  (ociosa), `StopFailure` (erro; `rate_limit` dispara o motor de troca), `Notification`.

## Motor de troca de conta

- `StopFailure` com `rate_limit` marca a sessão como "parada por limite" (a saída do PTY não
  é mais usada: gerava falsos positivos). Troca preventiva a partir de 90% de carga.
- Uma única troca por vez (o switcher tem uma conta por máquina): `switcher switch`;
  com exit 0, escreve `continue` + Enter em **todas** as sessões paradas por limite.
- Registra instante do limite, da troca e da retomada (métricas 1 e 2 do spec).

## Ecossistema

- Cada tarefa ganha uma sessão **chefe** com instruções próprias
  (`--append-system-prompt`) e as ferramentas MCP do Maestro:
  `criar_sessao`, `enviar_mensagem`, `listar_sessoes`, `ler_saida`, `perguntar_ao_patrick`,
  `concluir_tarefa`. Os agentes criados também recebem essas ferramentas, então qualquer
  sessão manda recado para qualquer outra.
- Mensagem para uma sessão ocupada fica na fila e é entregue (escrita no PTY) quando ela
  fica ociosa (hook `Stop`).
- `perguntar_ao_patrick` só para decisão de negócio não registrada ou compra; vai para a
  fila "Você". A resposta volta como mensagem para a sessão que perguntou.
- Até 6 sessões vivas (pesquisa 03: 4 a 6 no M4 16 GB) e teto de RAM (total - 1 GB).
  Tarefas novas esperam na fila; `criar_sessao` acima do teto devolve erro ao chefe.

## Painel

- Desktop: grafo/semáforo por tarefa e sessão, fila "Você", conversa entre sessões,
  terminal da sessão selecionada, painel lateral de RAM/CPU (sysinfo), tokens por sessão
  (lidos do transcript `.jsonl` de cada sessão) e cota/trocas (`switcher current`).

## Celular (design da primeira versão, não implementado no código atual)

- Previsto no design inicial: o mesmo front servido pelo servidor local, com pareamento por QR code e token por aparelho. No código atual não há geração de QR nem rota de pareamento: o token da UI é entregue só à janela do app.
- Endereço: IP do Tailscale (instalado no Mac e no iPhone); rede local só se não houver Tailscale.

## Agenda

- Tabela `schedules` (prompt, pasta, card do TaskDex, dias da semana em bitmask com bit 0 = domingo,
  horário HH:MM local). `next_at` é calculado com `localtime_r`/`mktime`, então respeita fuso e horário de verão.
- Laço de 20 s dispara a agenda quando `next_at` vence: cria um pedido (`tipo='pedido'`, `origem='agenda'`,
  `agenda_id`) por `INSERT OR IGNORE`, título "⏰ title · dd/mm", com a pasta e o card do TaskDex da agenda, e
  avisa a orquestradora para quebrá-lo em cards.
- Mac dormindo no horário: roda ao voltar se o atraso for de até 12 h; além disso pula para a próxima.
- Um pedido aberto da agenda barra o próximo: o índice único `pedido_agenda_aberto` (`cards(agenda_id)` dos
  pedidos abertos e não arquivados) faz o `INSERT OR IGNORE` não inserir. O disparo vira o evento
  "agenda pulada" e um aviso à orquestradora para concluir o pedido anterior (`concluir_pedido`).
- Pausar e retomar recalcula a partir de agora; "Rodar agora" não mexe na próxima execução.

## Endurecimento após a auditoria (2026-10-29)

Auditoria feita pelo próprio Maestro (`~/maestro-tarefas/058b1299ae/RELATORIO-FINAL.md`).

- Limite detectado só pelo hook `StopFailure` (a raspagem do terminal gerava trocas falsas).
- Chave própria por sessão nos hooks e no MCP; `settings.json`/`mcp.json` 0600; pasta do Maestro 0700.
- Quadro: `delivered_by`; quem entregou ou é responsável não aprova; só responsável, chefe ou
  revisor (a partir da Revisão) movem; card com dono vivo não é reatribuído; notas com tipos fechados.
- Celular: sem digitar cru no terminal, sem redimensionar, sem configurar MCP; servidor escuta só em
  127.0.0.1 e no IP do Tailscale (rede local só sem Tailscale).
- Slack: interruptor vale para ler/buscar; texto externo sanitizado e marcado como não confiável;
  uma pergunta aberta por pessoa; sem @here/@channel; vigia segue até 24 h sem novidade.
- Segredos passam ao `curl` pela entrada padrão (`-K -`), fora da lista de processos.
- Chefe avisado quando agente encerra sozinho ou esgota as retentativas; compactação só depois de o
  aviso de contexto ser entregue; `switcher` com timeout de 60 s; troca feita pelo switcher retoma
  sessões paradas por limite.

Limite conhecido: os agentes rodam como o usuário do Patrick com Bash liberado, então conseguem ler
os mesmos arquivos e itens do Keychain que ele. As chaves do Maestro barram uso acidental e
regras de fluxo, não um agente mal-intencionado; isolamento real exigiria sandbox ou outro usuário.
O token da janela do Mac (o que aprova e reprova card como o Patrick) fica só na memória e chega ao
front pelo IPC do Tauri; o boot apaga o antigo `<pasta>/token`. Ainda assim um agente consegue gravar
direto no `maestro.db` (ou ler dele o token de um aparelho pareado), então "nenhum agente tira card da
Revisão" vale contra engano, não contra um agente decidido a burlar.
