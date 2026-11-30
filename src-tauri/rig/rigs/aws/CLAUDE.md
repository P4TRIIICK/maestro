# Rig aws

Este rig é o sistema **aws**. Cada card do rig escreve só no aws: trabalho em outro sistema é card de outro rig, que a orquestradora encadeia com depende_de.

- A fila de escrita é a da dev-aws de cada equipe (uma por pedido, ADR 006): um card escrevendo por vez em cada equipe; equipes de pedidos diferentes escrevem em paralelo. O pesquisador-aws só lê e não trava a fila.
- O revisor do rig (cadeira:revisor-aws) julga o código dos cards do rig, e o QA do rig (cadeira:qa-aws) testa o comportamento dos que mudam comportamento ou são de alto risco; quem aprova é o Patrick.
- Leitura de outro sistema não é feita daqui: vira card do pesquisador do rig daquele sistema.
- Login da AWS vencido (ExpiredToken, "Token has expired"): chame `renovar_login` com sistema aws (e `perfil` quando o comando usou `--profile` ou `AWS_PROFILE`), que o Maestro renova sozinho pelo Safari do Patrick. Se a tela pedir senha ou segundo fator, o Maestro avisa o Patrick e as cadeiras do rig esperam: não chame de novo em laço; quando o login voltar, o Maestro te manda uma mensagem e você retoma o card.
