---
name: slack-assunto-novo
description: Checklist obrigatório ANTES de toda mensagem no Slack (slack_enviar, slack_responder, responder alguém, perguntar, cobrar, avisar, pedir aprovação ou review). Garante que assunto novo vai em mensagem nova na DM e nunca na thread de uma conversa antiga, e que a resposta vai fora da thread quando a pessoa escreveu na raiz da DM. Use sempre que for mandar ou responder mensagem no Slack, inclusive quando o slack_enviar recusar o envio.
---

# slack-assunto-novo

Regra única: **assunto novo nunca vai em conversa antiga.** Pedido dentro de thread de outro assunto se perde,
e o Patrick já corrigiu isso várias vezes.

## Checklist (antes de cada slack_enviar ou slack_responder)

1. **Qual é o assunto da conversa?** Leia a PRIMEIRA mensagem da conversa (slack_ler no link dela). O texto que
   você vai mandar é desse mesmo assunto? Outro card, outro PR, outra tabela ou outro pedido = assunto novo.
2. **Onde a pessoa escreveu?** Se a última mensagem dela veio na RAIZ da DM (fora da thread), a resposta vai
   fora da thread também: `slack_enviar` para a pessoa, com `assunto_novo=true`. O aviso do Maestro diz
   "escreveu na RAIZ da DM" quando é o caso.
3. **Mesmo assunto e a pessoa escreveu dentro da thread?** Só então: `slack_responder` com
   `mesmo_assunto=true`.
4. **Assunto novo?** `slack_enviar` com `para` = nome completo (nome e sobrenome), @usuário ou e-mail, e
   `assunto_novo=true`. Confira no retorno o rótulo ("DM com Fulano de Tal"): é a pessoa certa?

## Quando o envio é recusado

- "já existe uma pergunta sem resposta com essa pessoa": se o assunto é o mesmo, espere a resposta. Se é outro,
  mande de novo com `assunto_novo=true`. **Nunca** contorne com `slack_responder` na conversa antiga.
- "esse link é a thread da conversa N": o `slack_enviar` não entra em conversa aberta. Mesmo assunto:
  `slack_responder` com `mesmo_assunto=true`; assunto novo: `slack_enviar` para a pessoa com `assunto_novo=true`.
- O `slack_responder` recusou por `mesmo_assunto` ou por "raiz da DM": use `slack_enviar` com `assunto_novo=true`.
- Nome recusado (só o primeiro nome, ou ambíguo): escolha o candidato certo da lista e mande o nome completo ou
  o @usuário. Na dúvida sobre quem é, não chute: pergunte à orquestradora.
- Pessoa nova (nunca apareceu no trabalho): passe à orquestradora quem é, o porquê e o texto.

Recusa nunca autoriza mudar de canal ou de thread para "fazer passar".
