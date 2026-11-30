# Segurança da publicação

Este repositório nasceu de uma exportação limpa (`git archive` da branch principal do projeto original) com um único commit inicial. O histórico original (408 commits) não foi copiado.

## Varredura

- `gitleaks` no histórico original e na árvore exportada: 5 achados, todos falsos positivos (um nome de chave de configuração num script SQL de migração, já removido).
- Busca por padrões de chave (`AKIA`, `AIza`, `sk-`, `ghp_`, `xox*-`, chaves privadas, JWT): nenhum resultado.
- Busca por e-mails, hosts internos e nomes de pessoas: tratados como abaixo.

## O que foi removido

- Pastas de documentos internos: `docs/revisoes` (revisões de PR e evidências), `docs/pesquisas`, `docs/backlog-archive`, `docs/refinamentos`, `docs/planos`, `docs/design`, `docs/produto`, `docs/versoes`, `docs/como-vai-ficar`.
- `BACKLOG.md`, `CLAUDE.md` do projeto, `scripts/` (migração de dados reais de sessões).
- O módulo `migracao_pausados.rs` (dados reais de pedidos), o fixture de snapshot real e o golden de prompts antigo (ambos regerados com dados fictícios).
- Rotinas que dependiam de sistemas internos (`prs-prontos`, `taskdex-pronto-revisao`, `arquivo-sessoes-claude`) e as skills correspondentes.
- Nenhum `maestro.db`, `STATE.md`, `LESSONS.md` ou `lessons.md` real foi incluído.

## O que foi generalizado

- Nome da empresa e do modo de trabalho: `acme`; organização GitHub: `acme-org`; hosts: `*.acme.example`.
- Nomes de rigs e de cadeiras internas viraram nomes genéricos (`dados`, `gcp`, `aws`).
- Nomes de terceiros, IDs de Slack, IDs de cards e tasks, UUIDs, commits e caminhos de usuário foram trocados por exemplos fictícios.
- A identidade de assinatura do app em `tauri.conf.json` virou assinatura ad hoc (`"-"`).
- Números de cards e de pedidos reais saíram de comentários e de documentos.

## Pendências de decisão do dono

- Licença (o repositório está sem `LICENSE`).
- Tornar o repositório público: só com o OK explícito do dono e uma nova varredura.
