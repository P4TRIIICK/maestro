# 006, Uma equipe por pedido em cada rig

Cada pedido ganha, em cada rig que toca, a sua equipe, dev, pesquisador e revisor-QA só dele, e o rig sobe até 3 equipes em paralelo (6 no total); sai o lote único (cada pedido é o próprio lote). Escrever em paralelo no mesmo sistema passa a ser aceito: o código fica isolado em worktree por equipe e o recurso compartilhado entre pedidos é serializado pela orquestradora com `depende_de`.

Revê o [ADR 005](005-rig-por-sistema-com-fila-de-escrita.md) (um card escrevendo por rig) e o lote único: a fila serial deixava as tasks lentas demais. O ADR 004 (uma sessão por cadeira) passa a valer por equipe. Decisão do Patrick em 12/11/2026.
