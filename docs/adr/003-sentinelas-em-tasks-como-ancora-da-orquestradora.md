# 003, Duas linhas sentinela em `tasks` ancoram a orquestradora

A orquestradora fica presa a duas linhas fixas na tabela `tasks`: `orquestradora`, para a Acme, e `orquestradora-pessoal`, para os trabalhadores de card pessoal. Cancelar e excluir não alcançam essas linhas. Elas são âncora técnica, não "tarefa" no vocabulário do Maestro: fora delas, `tasks` é só histórico (R2).

O motivo: sessões, mensagens, cards e Slack dependem todos de `task_id`. Tirar a orquestradora de `tasks` custaria cerca de 15 pontos de reescrita a mais e mais risco (proposta do painel). O preço é cumprir a R2 só no espírito e conviver com duas linhas que parecem tarefas mas não são. Decisão do Patrick em 11/11/2026.
