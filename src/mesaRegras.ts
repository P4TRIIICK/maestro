import type { Card, NaRevisao, Note, Snapshot } from './api'

/** Parecer que decide na mesa como "passa" (fatia 03): o do revisor no card sem QA e o do QA. Igual ao `ePassa` de
 * feedRegras.ts: os módulos de regras não importam valores entre si (o `node --test` pediria a extensão). */
const ePassa = (kind: string) => kind === 'parecer_passa' || kind === 'qa_passa' || kind === 'qa_sem_ambiente'

/**
 * Regras da mesa de papéis (fatia 10): a pilha na sala da orquestradora, o papel lido da entrega e a prova em
 * trechos. As regras de gesto do feed (congelar card e parecer, janela de 800 ms) seguem em `feedRegras.ts` e
 * valem igual na mesa. Puras: rodam com `npm test`.
 */

export type Papel = { resumo: string; suposicoes: string; prova: string }

/** Rótulos das seções do papel na nota `entrega`, os mesmos de `board::ROTULOS`. */
const ROTULOS: [string, keyof Papel][] = [['resumo:', 'resumo'], ['suposições:', 'suposicoes'], ['suposicoes:', 'suposicoes'], ['prova:', 'prova']]

const tiraDoComeco = (s: string, cs: string) => { let i = 0; while (i < s.length && cs.includes(s[i])) i++; return s.slice(i) }

/**
 * Lê o papel de uma nota `entrega` como o servidor (`board::papel_da_entrega`): cada seção começa numa linha
 * com o rótulo (sem diferença de maiúsculas, com `-`, `*` ou `#` antes) e vai até o próximo rótulo. Entrega
 * sem nenhuma seção (anterior à fatia 09) vira o resumo inteiro, para o papel nunca abrir em branco.
 */
export function papelDaEntrega(texto: string): Papel {
  const partes: Record<keyof Papel, string[]> = { resumo: [], suposicoes: [], prova: [] }
  let atual: keyof Papel | null = null
  for (const linha of texto.split('\n')) {
    const limpa = tiraDoComeco(linha.trimStart(), '-*# ')
    const r = ROTULOS.find(([rot]) => limpa.toLowerCase().startsWith(rot))
    if (r) {
      atual = r[1]
      partes[atual].push(tiraDoComeco(limpa.slice(r[0].length), '* '))
    } else if (atual) partes[atual].push(linha)
  }
  const junta = (v: string[]) => v.join('\n').trim()
  const p = { resumo: junta(partes.resumo), suposicoes: junta(partes.suposicoes), prova: junta(partes.prova) }
  return p.resumo || p.suposicoes || p.prova ? p : { resumo: texto.trim(), suposicoes: '', prova: '' }
}

/**
 * V2.4: limites do papel e da linha de veredito, em caracteres, os mesmos de `mcp::LIMITE_*`. A entrega nova
 * acima deles é recusada no servidor; o papel antigo (de antes da V2.4) aparece cortado com "ver mais".
 */
export const LIMITES = { resumo: 400, suposicoes: 500, prova: 600, veredito: 200 } as const

/** Contagem em caracteres (code points), como `chars().count()` no servidor. */
export const caracteres = (t: string) => Array.from(t).length

export type Corte = { texto: string; cortado: boolean }

/**
 * Corta o texto no limite para a mesa (V2.4): até `limite` caracteres, terminando no último espaço quando ele
 * cai no quinto final ou quando o corte cairia no meio de um link, com reticências. Texto no limite volta inteiro.
 * Limite 0 esconde tudo atrás do "ver mais".
 */
export function corteDaMesa(t: string, limite: number): Corte {
  const cs = Array.from(t)
  if (cs.length <= limite) return { texto: t, cortado: false }
  let corte = cs.slice(0, limite).join('')
  const espaco = corte.search(/\s\S*$/)
  // Um link cortado no meio vira href quebrado: recua até antes dele, mesmo longe do fim do trecho.
  const noMeioDeLink = espaco >= 0 && /\S/.test(cs[limite]) && /https?:\/\//.test(corte.slice(espaco))
  if (espaco > limite * 0.8 || noMeioDeLink) corte = corte.slice(0, espaco)
  return { texto: corte.trimEnd() + (limite > 0 ? '…' : ''), cortado: true }
}

export type ParecerNaMesa = { veredito: string; detalhe: string }

/**
 * V2.4: o parecer começa com a linha "Veredito: ..." (o que conferiu e o resultado); o resto é o detalhe. O
 * parecer antigo, sem a linha, fica sem veredito e com o texto todo no detalhe (a mesa o mostra cortado).
 */
/** Revisão (ADR 008): de quem é o parecer que o papel mostra (o do QA quando o card passou por ele) e o veredito. */
export function rotuloDoParecer(kind: string): string {
  const quem = kind.startsWith('qa_') ? 'Parecer do QA' : 'Parecer da revisora'
  const v = kind === 'qa_sem_ambiente' ? 'sem ambiente de teste' : ePassa(kind) ? 'passa' : 'não passa'
  return `${quem} · ${v}`
}

export function parecerNaMesa(texto: string): ParecerNaMesa {
  const t = texto.trim()
  const quebra = t.indexOf('\n')
  const primeira = quebra < 0 ? t : t.slice(0, quebra)
  const m = /^[-*#\s]*veredito:[*\s]*(.*)$/i.exec(primeira.trim())
  if (!m || !m[1].trim()) return { veredito: '', detalhe: t }
  return { veredito: m[1].trim(), detalhe: quebra < 0 ? '' : t.slice(quebra + 1).trim() }
}

/**
 * o parecer como o Patrick lê na mesa. Com o resumo leigo do LLM (`card_notes.resumo`), ele é a linha e o
 * parecer inteiro (com o "Veredito:") vai para o "ver detalhe"; sem ele (o LLM falhou ou ainda não voltou), é o
 * `parecerNaMesa` de antes. O passa/não passa nunca vem do resumo: vem do tipo da nota (`rotuloDoParecer`).
 */
export function parecerParaOPatrick(texto: string, resumo?: string | null): ParecerNaMesa {
  const r = (resumo ?? '').trim()
  return r ? { veredito: r, detalhe: texto.trim() } : parecerNaMesa(texto)
}

/** O parecer numa linha para as listas (decididos por ela): o resumo do LLM, o veredito ou, no antigo, o começo cortado. */
export const parecerCurto = (texto: string, resumo?: string | null) => {
  const p = parecerParaOPatrick(texto, resumo)
  return p.veredito || corteDaMesa(p.detalhe, LIMITES.veredito).texto
}

/** As suposições ("assumi X porque Y"), uma por linha, sem marcador. */
export const listaDeSuposicoes = (t: string) => t.split('\n').map((l) => tiraDoComeco(l.trim(), '-*• ').trim()).filter(Boolean)

export type Parte = { texto: string; link?: string }
export type Trecho = { tipo: 'texto'; partes: Parte[] } | { tipo: 'codigo'; texto: string }

/** Só http(s) vira link; a pontuação que fecha a frase fica fora dele. */
const URL = /https?:\/\/[^\s<>"'`]+/g
const FIM_DE_FRASE = /[.,;:!?)\]}…]+$/

function comLinks(t: string): Parte[] {
  const partes: Parte[] = []
  let de = 0
  for (const m of t.matchAll(URL)) {
    const url = m[0].replace(FIM_DE_FRASE, '')
    if (m.index! > de) partes.push({ texto: t.slice(de, m.index) })
    partes.push({ texto: url, link: url })
    de = m.index! + url.length
  }
  if (de < t.length) partes.push({ texto: t.slice(de) })
  return partes
}

/** A prova em trechos: texto com os links clicáveis e código cercado por ``` em bloco (cerca aberta vai até o fim). */
export function trechosDaProva(prova: string): Trecho[] {
  const trechos: Trecho[] = []
  let buf: string[] = []
  let codigo = false
  const fecha = () => {
    if (codigo) trechos.push({ tipo: 'codigo', texto: buf.join('\n') })
    else { const t = buf.join('\n').trim(); if (t) trechos.push({ tipo: 'texto', partes: comLinks(t) }) }
    buf = []
  }
  for (const linha of prova.split('\n')) {
    if (linha.trim().startsWith('```')) { fecha(); codigo = !codigo } else buf.push(linha)
  }
  if (buf.length || codigo) fecha()
  return trechos.filter((t) => t.tipo === 'texto' || t.texto.trim())
}

/** Selo "alto risco" de um card (fatia 17, ADR 007), com o motivo; o normal e o legado não levam selo. */
export type Selo = { texto: 'alto risco'; motivo: string }

export const seloDeRisco = (c: Pick<Card, 'risco' | 'risco_motivo'>): Selo | null =>
  c.risco === 'alto' ? { texto: 'alto risco', motivo: (c.risco_motivo ?? '').trim() } : null

export type PapelNaPilha = { id: number; titulo: string; travado: boolean; resumo: string; cadeira: string | null; parecer: number; risco: Selo | null; item: NaRevisao }

const corta = (t: string, n: number) => (t.length > n ? t.slice(0, n) + '…' : t)

/**
 * A pilha da mesa: só trabalho pronto, ou seja, o card com parecer "passa" e o travado (I1). Cada papel leva o
 * resumo de uma linha, a cadeira que fez e o id do parecer da tela (o ✓ manda este id; se mudou, o servidor recusa).
 */
export function pilhaDaMesa(itens: NaRevisao[]): PapelNaPilha[] {
  return itens.flatMap((x) => {
    if (!x.parecer || !(x.travado || ePassa(x.parecer.kind))) return []
    const resumo = papelDaEntrega(x.entrega?.text ?? '').resumo.split('\n')[0].trim()
    return [{ id: x.card.id, titulo: x.card.title, travado: x.travado, resumo: corta(resumo, 120), cadeira: x.card.cadeira ?? null, parecer: x.parecer.id, risco: seloDeRisco(x.card), item: x }]
  })
}

export type DecididoPorEla = { id: number; titulo: string; cadeira: string | null; resumo: string; quem: string; parecer: string; quando: number; card: Card }

/**
 * Aba "decididos por ela" da mesa (fatia 17): os cards de risco normal que a revisora aprovou sozinha nos
 * últimos 7 dias (`decididos_por_ela`, na ordem do servidor), só leitura, com o resumo da última entrega e o
 * veredito do "passa" dela (V2.4; o parecer antigo, cortado). O Patrick reabre qualquer um com "insistir".
 * ADR 008: o card aprovado pelo QA (`reviewer='qa'`) também entra, com o veredito do `qa_passa` e o rótulo do QA.
 */
export function decididosPorEla(snap: Pick<Snapshot, 'cards' | 'notes' | 'decididos_por_ela'>): DecididoPorEla[] {
  return (snap.decididos_por_ela ?? []).flatMap((id) => {
    const card = snap.cards.find((c) => c.id === id)
    if (!card) return []
    const notas = snap.notes.filter((n) => n.card_id === id).sort((a, b) => b.id - a.id)
    const entrega = notas.find((n) => n.kind === 'entrega')
    const doQa = card.reviewer === 'qa'
    const parecer = notas.find((n) => n.kind === (doQa ? 'qa_passa' : 'parecer_passa'))
    const resumo = papelDaEntrega(entrega?.text ?? '').resumo.split('\n')[0].trim()
    return [{ id, titulo: card.title, cadeira: card.cadeira ?? null, resumo: corta(resumo, 120), quem: doQa ? 'passa do QA' : 'passa da revisora',
      parecer: parecerCurto(parecer?.text ?? '', parecer?.resumo), quando: card.done_at ?? card.updated_at, card }]
  })
}

/**
 * O papel aberto segue o card enquanto ele está na pilha. Se o card sai sem o Patrick ter agido nele (outro
 * aparelho, a revisora mudou o parecer), o papel fecha e a mesa avisa para conferir.
 */
export function papelAberto(aberto: number | null, pilha: { id: number }[], agiu: number | null, noChat: number[] = []): { id: number | null; aviso: string | null; erro: boolean } {
  if (aberto == null || pilha.some((p) => p.id === aberto)) return { id: aberto, aviso: null, erro: false }
  if (agiu === aberto) return { id: null, aviso: null, erro: false }
  // Fatia 21: aprovado no Chat é confirmação (sem o estilo de erro); o resto pede para conferir.
  if (noChat.includes(aberto)) return { id: null, aviso: `#${aberto} aprovado por você no Chat`, erro: false }
  return { id: null, aviso: `#${aberto} saiu da mesa — confira`, erro: true }
}

/** Fatia 21: rótulos das notas da aprovação pelo Chat no histórico do card (os tipos de board.rs). */
export const NOTAS_DO_CHAT: Record<string, string> = {
  aprovado_no_chat: '💬 aprovado no Chat',
  ok_do_patrick: '💬 OK do Patrick no Chat',
}

/** Notas que mudam onde o card está (entrega, parecer, decisão): a última delas diz por que ele saiu da mesa. */
const NOTAS_DE_DESTINO = new Set(['entrega', 'parecer_passa', 'parecer_nao_passa', 'aprovado', 'reprovado', 'aprovado_revisora', 'tentar_de_novo', 'aprovado_no_chat',
  'qa_passa', 'qa_nao_passa', 'qa_sem_ambiente', 'aprovado_qa'])

/**
 * Fatia 21: os cards cuja última nota de destino é a `aprovado_no_chat` (a orquestradora aprovou pela frase do
 * Patrick; o servidor grava a `aprovado` e logo depois a `aprovado_no_chat`). Um card aprovado no Chat que voltou
 * (insistir, nova entrega, parecer novo) e saiu de novo da mesa por outro motivo não entra.
 */
export function aprovadosNoChat(notas: Pick<Note, 'id' | 'card_id' | 'kind'>[]): number[] {
  const ultima = new Map<number, Pick<Note, 'id' | 'kind'>>()
  for (const n of notas) {
    if (!NOTAS_DE_DESTINO.has(n.kind)) continue
    const u = ultima.get(n.card_id)
    if (!u || n.id > u.id) ultima.set(n.card_id, n)
  }
  return [...ultima].filter(([, n]) => n.kind === 'aprovado_no_chat').map(([c]) => c)
}
