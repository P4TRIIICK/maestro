# 008, Revisor e QA separados na equipe

A revisor-QA única vira duas cadeiras por equipe: o **revisor**, que dá o parecer de código lendo o diff (segurança, performance, estabilidade, código desnecessário, escopo além do card), e o **QA**, que testa o comportamento de ponta a ponta só em dev/sandbox (lê produção, nunca escreve, por credencial) antes de qualquer coisa ir para produção. O revisor roda primeiro em todo card; o QA só recebe card que muda comportamento ou de alto risco. Reprovação de qualquer um volta ao dev com a explicação, e a correção repassa pelo revisor antes do QA; 3 reprovações seguidas bloqueiam o card para a orquestradora decidir. Rig sem ambiente de teste não passa sem teste: o card vira alto risco e vai à mesa.

## Consequências

- Revê o [ADR 006](006-uma-equipe-por-pedido-em-cada-rig.md): a equipe passa de trio a quarteto, mesma capacidade do `rig.yaml`.
- Revê o [ADR 007](007-revisora-aprova-o-risco-normal.md): o risco normal sai em Feito com o "passa" do revisor e, quando houver QA, também o do QA; o alto risco vai à mesa depois dos dois.
- O revisor não duplica o revisor automático: roda antes do PR e também em entregas que não viram PR (notebook, query, scheduler).
- Custo: até uma sessão a mais por equipe, só quando há card para o QA.

Decisão do Patrick em 16/11/2026.
