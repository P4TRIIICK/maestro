# Changelog

Marcos do projeto, resumidos a partir do histórico original (datas em 2026).

## 0.1.0 (exportação inicial, 30/11)

Primeira publicação deste repositório privado, com o código sanitizado (veja [`docs/seguranca-da-publicacao.md`](docs/seguranca-da-publicacao.md)).

## Marcos anteriores

- **16/11, revisor e QA separados (ADR 008).** Duas cadeiras: revisor (código) e QA (comportamento, só em dev ou sandbox); rig sem ambiente de teste vira alto risco; três "não passa" seguidos travam o card.
- **12/11, revisora aprova o risco normal (ADR 007).** Só o alto risco chega à mesa. Aba Daily e disparo às 18h. Placar de métricas no chat.
- **12/11, equipes por pedido (ADR 006) e worktree por equipe.** Cada pedido ganha uma equipe em cada rig; o mapa de salas mostra uma linha por equipe.
- **11/11, V2 "rig": cadeiras com fila (ADR 004 e 005).** Rig em arquivo (`rig.yaml`), card endereçado a uma cadeira, telas Chat, Rig, Mapa e Mesa de papéis.
- **11/11, V1 da orquestradora duradoura (ADR 001 a 003).** Estado em `STATE.md` e `LESSONS.md`, troca diária da sessão, chat com a orquestradora no Mac e no celular, excluir só arquiva.
- **29/10, primeira versão.** Núcleo em Rust (sessões Claude Code em PTY, troca de conta, servidor MCP, servidor local, métricas), cockpit com mapa e terminais, Slack em nome do dono com aviso de IA.
