#!/bin/zsh
# Rotina retomar-limite-vps: a cada 10 min (plist) acha cadeira da VPS parada no limite (a consulta do
# vigia.py) e faz o roteiro manual sozinha: switcher switch na VPS, kill do claude velho e "continue" pelo Maestro.
# Teste: zsh retomar-limite-vps.sh (rodada real) | python3 -I retomar_limite_vps.py --listar (só lista, não age)
{
export PATH="/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"
DIR="${0:A:h}"
LOG="$HOME/Library/Logs/retomar-limite-vps.log"
cd "$DIR" || exit 1
OUT=$(python3 -I "$DIR/retomar_limite_vps.py" 2>&1)
print -r -- "=== $(date '+%F %T %Z') ${OUT:0:4000}" >> "$LOG"
exit 0
}
