#!/bin/zsh
# Rotina revisa-orquestradora : às 10h, 15h e 20h de Brasília (o plist roda de hora em hora no minuto 15 e
# o script só age nessas horas) monta a entrada do maestro.db e do STATE.md, só leitura, e pergunta ao agente
# (agente.py, claude -p --output-format json, prompt.md) o que a orquestradora prometeu e não virou card.
# Entrega no Maestro só quando há item novo; JSON inválido fica no log. Teste: FORCAR=1 zsh revisa-orquestradora.sh
{
export PATH="$(ls -d $HOME/.nvm/versions/node/*/bin 2>/dev/null | tail -1):/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"
DIR="${0:A:h}"   # a pasta do próprio script (rotinas/revisa-orquestradora do checkout do Maestro)
LOG="$HOME/Library/Logs/revisa-orquestradora.log"
cd "$DIR" || exit 1
OUT=$(python3 -I "$DIR/revisa_orquestradora.py" 2>&1)
print -r -- "=== $(date '+%F %T %Z') ${OUT:0:8000}" >> "$LOG"
exit 0
}
