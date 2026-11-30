/** Placar das métricas de uso de IA no Snapshot (fatia 13): gravado pelo core a partir do `faixas.py --meta`. */
export type PlacarSnap = { texto?: string | null; ts?: number | null; erro?: string | null; erro_ts?: number | null }

export type CriterioAberto = {
  criterio: string; agora: string; meta: string; falta: string; cota: string
  /** Desde a meta Marrom (14/11), todos os critérios entram na cobrança. */
  cobrado: boolean
}

export type PlacarDoChat = {
  /** Cabeçalho do placar sem o "## " (semana, cor da meta, quando fecha). */
  titulo: string
  /** Só os critérios com falta, na ordem do placar. */
  abertos: CriterioAberto[]
  /** "⚠️ ALERTA" de pasta ampla como agente, quando o placar traz. */
  alerta: string | null
  ts: number | null
  /** Por que a última rodada do faixas.py falhou (o placar bom de antes continua). */
  erro: string | null
}


/**
 * O que o topo do Chat mostra do placar: os critérios abertos com a falta e a cota de hoje. A tabela vem do
 * `faixas.py --meta` (| Critério | Agora | Meta da semana | Falta | Cota de HOJE |); falta "—" é critério batido.
 */
export function placarDoChat(p?: PlacarSnap | null): PlacarDoChat | null {
  if (!p || (!p.texto && !p.erro)) return null
  const linhas = (p.texto ?? '').split('\n').map((l) => l.trim())
  const titulo = (linhas.find((l) => l.startsWith('## ')) ?? '').slice(3).trim()
  const alerta = linhas.find((l) => l.includes('ALERTA')) ?? null
  const abertos: CriterioAberto[] = []
  for (const l of linhas) {
    if (!l.startsWith('|')) continue
    const c = l.slice(1, l.endsWith('|') ? -1 : undefined).split('|').map((x) => x.trim())
    if (c.length < 5 || c[0] === 'Critério' || /^:?-+:?$/.test(c[0])) continue
    const [criterio, agora, meta, falta, cota] = c
    if (!falta || falta === '—') continue
    abertos.push({ criterio, agora, meta, falta, cota, cobrado: true })
  }
  return { titulo, abertos, alerta, ts: p.ts ?? null, erro: p.erro ?? null }
}
