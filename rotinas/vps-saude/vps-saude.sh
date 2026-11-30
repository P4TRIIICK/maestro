#!/bin/zsh
# Rotina vps-saude: a cada 5 min (plist) confere a VPS das cadeiras remotas (Tailscale, ssh, disco,
# memória, sessões do Maestro) e, se ela cair, religa pela Azure com limite de tentativas; avisa a orquestradora.
# Teste: zsh vps-saude.sh (rodada real) | python3 -I vps_saude.py --diagnostico (só mede)
# Queda simulada: VPS_HOST=host-que-nao-existe VPS_SAUDE_ESTADO=/tmp/x.json VPS_SAUDE_FALHAS_AGIR=1 zsh vps-saude.sh
{
export PATH="/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"
DIR="${0:A:h}"
LOG="$HOME/Library/Logs/vps-saude.log"
cd "$DIR" || exit 1
OUT=$(python3 -I "$DIR/vps_saude.py" 2>&1)
print -r -- "=== $(date '+%F %T %Z') ${OUT:0:4000}" >> "$LOG"
exit 0
}
