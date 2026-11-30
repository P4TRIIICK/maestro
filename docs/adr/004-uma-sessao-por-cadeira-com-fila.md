# 004, Uma sessão por cadeira, com fila de cards em série

Cada cadeira do `rig.yaml` tem um único agente sentado (tabela `assentos`) e consome a sua fila de cards um de cada vez; cadeiras diferentes trabalham em paralelo. É o modelo da live do Open Rig: o card vai para a cadeira, não para uma sessão criada para ele.

A alternativa era um assento por card (várias sessões da mesma cadeira em paralelo), que mantinha o motor de lote da V1 quase intacto. O preço da escolha: reescrever o ciclo do lote (`entregar_a_cadeira`, fila por consulta, invariantes I7/I8 da proposta V2), revisão em série e card travado segurando a fila da cadeira. Decisão do Patrick em 11/11/2026 ("vamos por cadeira").
