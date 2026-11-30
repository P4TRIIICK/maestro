# Skills do Maestro

Skills versionadas aqui e copiadas para `~/.claude/skills/<nome>/` (onde o Claude Code as carrega).

- `slack-assunto-novo`: checklist antes de todo envio no Slack; assunto novo nunca vai em conversa antiga.
- `vigia-cadeiras`: `scripts/vigia.py` lê o maestro.db só para leitura e lista só o que pede ação na vigia da orquestradora.
- `retomar-limite-vps`: cadeira da VPS parada no limite; o log e o roteiro manual da rotina `rotinas/retomar-limite-vps/` (switcher switch na VPS, kill do claude velho, "continue" pelo Maestro).

Instalar: `cp -R skills/<nome> ~/.claude/skills/` (ex.: `cp -R skills/vigia-cadeiras ~/.claude/skills/`).
Desfazer: `rm -rf ~/.claude/skills/<nome>`.
