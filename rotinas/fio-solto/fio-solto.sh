#!/bin/zsh
# Rotina fio-solto: de hora em hora (plist, minuto 5) lê o maestro.db em modo só leitura e aponta o que a
# orquestradora deixou sem próximo passo; o script só age das 8h às 22h de Brasília e só manda item novo (o mesmo item
# volta depois de 24h). Entrega no Maestro; sem o Maestro no ar, fica no log. Teste: FORCAR=1 zsh fio-solto.sh
{
export PATH="/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin"
DIR="${0:A:h}"   # a pasta do próprio script (rotinas/fio-solto do checkout principal do Maestro, pela plist)
LOG="$HOME/Library/Logs/fio-solto.log"
cd "$DIR" || exit 1
OUT=$(python3 -I "$DIR/fio_solto.py" 2>&1)
print -r -- "=== $(date '+%F %T %Z') ${OUT:0:4000}" >> "$LOG"
exit 0
}
