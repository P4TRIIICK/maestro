#!/bin/zsh
# Instala (ou reaponta) o LaunchAgent com.patrick.revisa-orquestradora para a pasta onde este script está.
# Uso: zsh instalar.sh            Desfazer: zsh instalar.sh --remover
set -e
DIR="${0:A:h}"
LABEL=com.patrick.revisa-orquestradora
PLIST="$HOME/Library/LaunchAgents/$LABEL.plist"
launchctl bootout "gui/$(id -u)/$LABEL" 2>/dev/null || true
if [[ "$1" == "--remover" ]]; then
  rm -f "$PLIST"; echo "removido $LABEL"; exit 0
fi
[[ "$DIR" == "$HOME" || "$DIR" == "/" ]] && { echo "pasta da rotina não pode ser ~ nem /"; exit 1; }
sed "s#__DIR__#$DIR#g; s#__HOME__#$HOME#g" "$DIR/$LABEL.plist" > "$PLIST"
plutil -lint "$PLIST"
launchctl bootstrap "gui/$(id -u)" "$PLIST"
launchctl list | grep "$LABEL"
