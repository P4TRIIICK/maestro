---
name: retomar-limite-vps
description: Cadeira do Maestro que roda na VPS parada no limite de uso ([limite] com equipe na VPS no vigia-cadeiras). Diz o que a rotina retomar-limite-vps já faz sozinha a cada 10 min (switcher switch na VPS, kill do claude velho, "continue" pelo Maestro), como ler o log dela e o roteiro manual para quando ela desistiu ou não está instalada. Use quando o vigia-cadeiras mostrar [limite] de uma sessão da VPS, quando a rotina avisar "desisti" ou quando perguntarem por que uma cadeira da VPS não voltou do limite.
---

# retomar-limite-vps

Cadeira da VPS (`equipes.host='vps'`) que bateu o limite de uso fica parada até alguém trocar a conta **de lá** e
reabrir a sessão. A rotina `rotinas/retomar-limite-vps/` do repo do Maestro faz isso sozinha no Mac, a cada 10 min.
Sessão do Mac não é com ela (a troca do Mac é do switcher do Mac, e a rotina nunca a toca).

## Primeiro: a rotina já está cuidando?

```
tail -n 20 ~/Library/Logs/retomar-limite-vps.log
launchctl list | grep retomar-limite-vps          # instalada? (PID "-" entre rodadas é normal)
```

Cada rodada é uma linha `=== <data> <json>`:

| No JSON | Significa | O que fazer |
|---|---|---|
| `"ok": "nenhuma cadeira da VPS no limite"` | nada a fazer nessa rodada | nada |
| `"switch": {"feito": true}` e `"continue": "enviado (mensagem N)"` | trocou a conta da VPS, matou o claude velho e mandou "continue"; a sessão reabre com `--resume` | nada; confira na próxima vigia que ela saiu do `[limite]` |
| `"continue": "não precisou: status trabalhando..."` (409) | o próprio Maestro já reabriu a sessão depois do kill | nada |
| `"switch": {"feito": false, "saida": ...}` e `"switch recusado"` | o switcher da VPS não achou conta livre; não matou nada | espere a próxima rodada; se repetir, veja o pool (abaixo) |
| `"switch": {"feito": false, "motivo": "Maestro fora do ar..."}` | o app do Maestro não está no ar no Mac; a rotina não mata sessão que ninguém reabre | abra o Maestro |
| `"continue": "rota ausente (404)..."` | o Maestro rodando é anterior ao card #1200 (sem `/api/rotina/continue`); a rotina pediu o continue à orquestradora | mande o "continue" (abaixo) e atualize o app |
| `"avisos": [{"desisti": true, "entregue": true}]` | 3 tentativas em 1 h sem a sessão sair do limite; a orquestradora recebeu "desisti" | roteiro manual abaixo; a rotina volta a tentar quando a hora vencer |
| `"erro": "leitura do maestro.db..."` | banco ausente ou travado | confira o caminho (`MAESTRO_DB`) |

Só listar o que a rotina vê, sem agir: `python3 -I rotinas/retomar-limite-vps/retomar_limite_vps.py --listar`.
Estado (tentativas por sessão e o carimbo do "desisti"): `~/.claude/rotinas/retomar-limite-vps.json`.

## Roteiro manual (rotina desistiu, não instalada ou fora do ar)

1. `python3 ~/.claude/skills/vigia-cadeiras/scripts/vigia.py --json`: pegue o `sid`, a `cadeira` e o `pedido` do item
   `limite` da sessão da VPS.
2. Troque a conta **da VPS** (nunca a do Mac): `ssh vps-exemplo '~/.local/bin/switcher switch'`. Sem conta livre:
   `ssh vps-exemplo '~/.local/bin/switcher list'` mostra o pool; aí não adianta seguir, espere o reset.
3. Mate o claude velho de lá: `ssh vps-exemplo "pkill -f '^claude (--resume|--session-id) <sid>( |$)'"`.
4. `enviar_mensagem` para `cadeira:<cadeira>#<pedido>` com "continue". A mensagem reabre a sessão com `--resume`.
   Falhou de novo? Mande de novo; não espere o reset (memória limite-insistir-continue).

## Instalar e desfazer

```
zsh rotinas/retomar-limite-vps/instalar.sh            # LaunchAgent com WorkingDirectory na pasta da rotina
zsh rotinas/retomar-limite-vps/instalar.sh --remover  # desfazer
cp -R skills/retomar-limite-vps ~/.claude/skills/      # esta skill; desfazer: rm -rf ~/.claude/skills/retomar-limite-vps
```

Testes: `python3 rotinas/retomar-limite-vps/test_retomar_limite_vps.py` (banco fixture com o esquema real).
