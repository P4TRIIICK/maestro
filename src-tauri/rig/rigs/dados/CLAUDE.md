# Rig dados

Este rig é o sistema **dados**. Cada card do rig escreve só no dados: trabalho em outro sistema é card de outro rig, que a orquestradora encadeia com depende_de.

- A fila de escrita é a da dev-dados de cada equipe (uma por pedido, ADR 006): um card escrevendo por vez em cada equipe; equipes de pedidos diferentes escrevem em paralelo. O pesquisador-dados só lê e não trava a fila.
- O revisor do rig (cadeira:revisor-dados) julga o código dos cards do rig, e o QA do rig (cadeira:qa-dados) testa o comportamento dos que mudam comportamento ou são de alto risco; quem aprova é o Patrick.
- Leitura de outro sistema não é feita daqui: vira card do pesquisador do rig daquele sistema.
