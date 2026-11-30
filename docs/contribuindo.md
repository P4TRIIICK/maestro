# Guia de contribuição

Este é um projeto pessoal e privado; o guia vale para quem trabalha no código, humano ou agente.

## Antes de mudar

- Leia o [glossário](glossario.md) e os [ADRs](adr/). Use os termos canônicos (orquestradora, pedido, lote, lição); não use "chefe" nem "tarefa".
- Mudança de domínio ou de arquitetura pede um ADR novo em `docs/adr/`, numerado em sequência.

## Fluxo

1. Crie uma branch a partir de `main` (`feat/...`, `fix/...`, `docs/...`). Não trabalhe direto na `main`.
2. Faça mudanças pequenas e com teste. A lógica de tela vive nos arquivos `src/*Regras.ts` (puros, testados com `node --test`); a do motor, nos módulos de `src-tauri/src` com testes na mesma pasta.
3. Rode o que a mudança toca: `npm test`, `cd src-tauri && cargo test` e os testes Python das rotinas e dos hooks.
4. Se mudou um texto de prompt de propósito, regrave o golden: `MAESTRO_GRAVAR_PROMPTS=1 cargo test prompts_golden`, e leia a diferença no `git diff` antes de commitar.
5. Se mudou os diagramas, edite `scripts/gerar_diagramas.py` e rode `python3 scripts/gerar_diagramas.py`.
6. Commits no formato `tipo(escopo): resumo` (por exemplo `fix(placar): ajusta o tempo limite`).

## Regras de texto

- Português do Brasil, direto, sem travessão (use vírgula, ponto ou dois pontos).
- Nenhum dado real no repositório: segredos, tokens, e-mails, nomes de terceiros, IDs de sistemas internos, bancos `.db`, `STATE.md` e `LESSONS.md` reais.

## Regras de segurança do código

- Segredos no Keychain, nunca em arquivo versionado.
- O agente que escreve não aprova o próprio trabalho; a gravação de lições é feita pelo código do Maestro.
- Excluir só arquiva: nada de `DELETE` em pedidos, cards ou lições.
