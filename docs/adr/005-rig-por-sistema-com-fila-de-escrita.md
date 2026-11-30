# 005, Rig por sistema, com fila de escrita por rig

O rig deixa de ser uma área (comando, dados, pessoal) e passa a ser o **sistema** em que o trabalho escreve: `dados`, `gcp`, `aws`, mais `comando` e `pessoal` (no mesmo estilo dos sistemas, isolado da Acme). Cada rig é autocontido, dev, pesquisador e revisor-QA próprios, com lições do seu sistema, sem cadeira compartilhada entre rigs, e a fila do dev é a fila do rig: um card escrevendo por vez; leitura não trava. Pedido que toca dois sistemas vira um card por sistema, em sequência, para nenhum card segurar dois rigs.

A alternativa era capacidade por cadeira (N sessões da mesma cadeira em paralelo), que dava paralelismo mas deixava o conflito real, dois agentes escrevendo no mesmo sistema, sem trava. Complementa o [ADR 004](004-uma-sessao-por-cadeira-com-fila.md) (uma sessão por cadeira continua). Decisão do Patrick em 11/11/2026.
