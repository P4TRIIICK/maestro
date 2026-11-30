---
name: vigia-cadeiras
description: Vigia de cadeiras da orquestradora do Maestro. Roda um script que lê o maestro.db só para leitura e lista só o que pede ação (sessão em limite ou erro, card em Fazendo sem sessão, card em Revisão sem revisora, sessão trabalhando parada). Use na vigia de 30 em 30 min, ao receber "continue" depois de uma troca de conta e sempre que perguntarem se as cadeiras estão rodando, em vez de listar_sessoes (estoura o limite) ou grep/sqlite na mão.
---

# vigia-cadeiras

Uma linha de comando substitui a checagem na mão:

```
python3 ~/.claude/skills/vigia-cadeiras/scripts/vigia.py          # texto, só o que pede ação
python3 ~/.claude/skills/vigia-cadeiras/scripts/vigia.py --json   # tudo, com "acao": true/false por item
```

Saída `ok` = nada a fazer: encerre a vigia aí, sem listar_sessoes. O script abre o banco em modo só leitura
(`mode=ro` e `query_only`), roda em menos de 2 s e nunca escreve no maestro.db. Outro banco: `--db CAMINHO` ou
`MAESTRO_DB`.

## Como ler cada linha e o que fazer

| Marca | Significa | O que fazer |
|---|---|---|
| `[limite]` | A sessão teve limite nas últimas 24h e: (1) ainda está com status `limite` (alerta sempre, mesmo com a `retomada` do switcher, que sai antes de o prompt pegar); ou (2) já saiu do status, mas não agiu depois: nenhum card movido, envio no Slack ou pergunta feita por ela, nenhuma mensagem enviada por ela, nenhuma `retomada` e nenhuma escrita no transcript além de 1 min depois do limite. O que o Maestro grava sobre ela (vigia, troca, memória, resposta do Slack repassada) não conta. Depois do seu "continue", quando ela age, o alerta some. | **Sessão da VPS**: a rotina `retomar-limite-vps` já troca a conta de lá, mata o claude velho e manda o "continue" a cada 10 min; veja o log e o que fazer na skill **retomar-limite-vps** antes de agir. **Sessão do Mac**, ou a rotina desistiu: `enviar_mensagem` para a cadeira (`cadeira:<nome>#<pedido>`) com "continue". Falhou de novo? Mande de novo. Nunca espere o reset nem agende cron para ele: cada tentativa usa a conta nova do switcher (memória limite-insistir-continue). |
| `[erro]` | Mesma regra do `[limite]` para o erro: status `erro` agora alerta sempre; fora dele, só sem ação da sessão depois do erro. O texto do evento vem na linha. | Leia a saída (`ler_saida`) e o texto. Erro de ssh/VPS ou de reabrir: mande "continue" uma vez; se repetir, comente no card (`comentar_card` tipo bloqueio) e reabra a cadeira ou replaneje. |
| `[orfao]` | Card de lote em Fazendo sem nenhuma sessão viva e sem predecessor aberto. | `ver_card` e reabra a cadeira dele (mensagem para `cadeira:<nome>#<pedido>` ou `criar_sessao` com o card). Se o card já foi entregue por outro caminho, mova-o. |
| `[hibernada]` | Card em Fazendo cuja sessão está hibernada (encerrada por ociosidade com o card em mãos), inclusive a que hibernou depois de um limite: ela sai só aqui, nunca também como `[limite]`. | Acorde-a com `enviar_mensagem` para a cadeira: "continue o card #N". A mensagem reabre a sessão com o histórico. |
| `[espera]` | Card em Fazendo esperando o predecessor `#N` (ainda não passou na revisão). | **Nada.** Não é problema: o card anda sozinho quando o predecessor passa. Só sai no texto junto de outro alerta; sozinho, a saída é `ok`. |
| `[revisao_sem_revisor]` | Card em Revisão há mais de 1h desde a última entrega, sem parecer depois dela, e agora sem sessão viva da revisora do rig do card (`revisor-<rig>`) no pedido. A revisora de outro rig do mesmo pedido não conta. | Chame a revisora: `enviar_mensagem` para `cadeira:revisor-<rig>#<pedido>` pedindo o parecer do card. |
| `[revisao_sem_qa]` | O revisor deu "passa" há mais de 1h, o card precisa de QA e agora não há sessão viva de `qa-<rig>` no pedido. | Mesma coisa para `cadeira:qa-<rig>#<pedido>`. |
| `[parada]` | Sessão `trabalhando` sem evento, mensagem nem escrita no transcript há mais de 2h. `[vps]` ou `[mac]` diz onde roda. Quase nunca dispara: o próprio Maestro passa a sessão `trabalhando` sem saída há 3 min para `ociosa` (core.rs:1642-1651, `STALL_MS`). Se aparecer, é sinal de que o Maestro não está rodando essa vigia (app fechado ou travado) ou perdeu a sessão. | `ler_saida`. Ainda trabalhando (comando longo): deixe. Parada: mande "continue". |

### Sessão VPS sem processo

O banco não sabe se o processo da VPS está vivo, e o `[parada]` quase nunca dispara (ver acima). O que aparece:
`[erro]` com ssh ou "preparo da sessão na VPS falhou" no texto, ou `[limite]` de uma sessão VPS que não voltou.
O `[limite]` da VPS é da skill **retomar-limite-vps** (rotina, log e roteiro manual).
Nos dois, faça `ler_saida` na sessão. Sem saída nova, mande "continue" para a cadeira: o Maestro reabre a sessão
de lá com `--resume`. Se a VPS não responde (o erro de ssh se repete), a cadeira não volta por mensagem: comente o
bloqueio no card (`comentar_card` tipo bloqueio) e avise o Patrick no resumo.

## O que não entra (de propósito)

- Card fora de lote ou arquivado (os antigos #204, #314 e #988 ficam de fora).
- Sessão encerrada depois do limite: o card dela aparece em `[orfao]` se ainda estiver em Fazendo.
- Sessão hibernada depois do limite: o card dela aparece em `[hibernada]` (Fazendo) ou `[revisao_sem_revisor]`.
- Sessão em limite ou erro cujo card voltou à fila (a_fazer) ou já está em Feito: nada a continuar.
- Limite ou erro com mais de 24h, mesmo que o status da sessão ainda diga `limite` ou `erro`.
- Card em Revisão de alto risco com "passa": está na mesa do Patrick, não com a revisora.
- Sessão `ociosa` com card em Fazendo conta como viva (pode estar esperando pesquisa ou resposta).

## Testes

```
python3 ~/.claude/skills/vigia-cadeiras/scripts/test_vigia.py
```

Banco fixture com o esquema real (26/11/2026): cobre limite, erro, volta depois do "continue" (mensagem, evento
de card, Slack, transcript), status limite/erro que alerta mesmo com retomada do switcher ou Slack repassado, os
dois lados da corrida retomada/limite, rig com hífen, órfão, espera do predecessor, hibernada (uma linha só), revisão
sem revisora e sem QA (inclusive a de outro rig no mesmo pedido), sessão parada, o caso `ok` e que o banco não muda.
