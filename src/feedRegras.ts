import type { NaRevisao, Note } from './api'

/** Os pareceres do revisor e do QA (revisor e QA separados, fatia 03, ADR 008), como o `parecer_que_vale` do board.rs. */
export const PARECERES = ['parecer_passa', 'parecer_nao_passa', 'qa_passa', 'qa_nao_passa', 'qa_sem_ambiente'] as const

/** O parecer que vale: o mais recente (do revisor ou do QA) depois da entrega `entrega` (id da nota; 0 sem entrega). */
export function parecerQueVale<T extends Pick<Note, 'id' | 'kind'>>(notas: T[], entrega: number): T | null {
  return notas.filter((n) => (PARECERES as readonly string[]).includes(n.kind) && n.id > entrega).sort((a, b) => b.id - a.id)[0] ?? null
}

/** Parecer que decide na mesa como "passa": o do revisor no card sem QA, e o do QA (`qa_passa`, ou `qa_sem_ambiente`,
 * que leva o card à mesa como alto risco). O servidor só lista em `para_aprovacao` o que já está pronto. */
export const ePassa = (kind: string) => kind === 'parecer_passa' || kind === 'qa_passa' || kind === 'qa_sem_ambiente'

/**
 * Fatia 09: só trabalho pronto chega ao Patrick. Dos cards do lote em Revisão, ficam só os que o servidor lista
 * em `para_aprovacao` (parecer "passa"); sem a lista, nenhum.
 */
export function soOsProntos<T extends { id: number }>(cards: T[], paraAprovacao?: { card: number }[]): T[] {
  const prontos = new Set((paraAprovacao ?? []).map((x) => x.card))
  return cards.filter((c) => prontos.has(c.id))
}

/** I1: o card travado (3 "não passa" seguidos) vem em `para_aprovacao` marcado `travado`. */
export function eTravado(card: number, paraAprovacao?: { card: number; travado?: boolean }[]): boolean {
  return !!(paraAprovacao ?? []).find((x) => x.card === card)?.travado
}

export type AcaoDoCard = 'reprovar' | 'tentar_de_novo' | 'aprovar'

/**
 * Botões do card no feed: o "passa" tem ← Reprovar e Aprovar →; o travado (I1) tem também "Tentar de novo"
 * (mais 3 rodadas com a revisora) e o Aprovar vale "mesmo assim". Sem parecer, ou "não passa" de antes do limite, nada.
 */
export function acoesDoCard(x: { parecer: { kind: string } | null; travado?: boolean }): AcaoDoCard[] {
  if (!x.parecer) return []
  if (x.travado) return ['reprovar', 'tentar_de_novo', 'aprovar']
  return ePassa(x.parecer.kind) ? ['reprovar', 'aprovar'] : []
}

/** Motivos prontos da reprovação (iguais aos de `board::MOTIVOS`): um é obrigatório; o texto é opcional. */
export const MOTIVOS = ['não era isso', 'faltou prova', 'estilo errado', 'refazer'] as const

/** Corpo de `POST /api/cards/:id/reprovar`: sem motivo pronto não há reprovação (a rota recusa também). */
export function corpoDaReprovacao(motivo: string, texto: string, destino: string): { motivo: string; texto: string; destino: string } | null {
  if (!(MOTIVOS as readonly string[]).includes(motivo)) return null
  return { motivo, texto: texto.trim(), destino }
}

/**
 * Ação de uma tecla no feed: → aprova, ← abre a reprovação. Só a primeira descida conta: a repetição de
 * tecla segurada aprovaria em cadeia cada card que entra na tela (inclusive "não passa"), sem o Patrick lê-lo.
 */
export function acaoDaTecla(e: { key: string; repeat: boolean }): 'aprovar' | 'reprovar' | null {
  if (e.repeat) return null
  return e.key === 'ArrowRight' ? 'aprovar' : e.key === 'ArrowLeft' ? 'reprovar' : null
}

/**
 * Corpo de "Aprovar todos que passaram (N)": todos os cards do lote com parecer "passa", cada um com o id do
 * parecer exibido. O servidor pula o card cujo parecer que vale já não é esse (entrega ou parecer chegados
 * depois do snapshot da tela), então o app nunca aprova um parecer que o Patrick não teve na tela.
 */
export function paraAprovarEmLote(itens: (Omit<NaRevisao, 'travado'> & { travado?: boolean })[]): { id: number; parecer: number }[] {
  return itens.flatMap((x) => (x.parecer && ePassa(x.parecer.kind) && !x.travado ? [{ id: x.card.id, parecer: x.parecer.id }] : []))
}

/** Depois que o (card, parecer) da tela troca sozinho, → e arrasto ficam ignorados por este tempo (ms). */
export const JANELA_MUDOU_MS = 800

/** O (card, parecer) congelado quando apareceu na tela e desde quando vale para um gesto. */
export type Exibido = { card: number; parecer: number | null; desde: number }

/**
 * Congela o que a tela mostra. A primeira aparição vale na hora; se o snapshot troca o card ou o parecer da
 * posição atual, é `mudou`: o gesto em curso cai e → só volta a valer depois de `JANELA_MUDOU_MS`, para o
 * Patrick precisar de uma ação nova sobre o conteúdo novo (um "não passa" recém-chegado nunca vai a Feito
 * pelo gesto armado sobre o "passa" de antes).
 */
export function conferirExibido(ant: Exibido | null, card: number, parecer: number | null, agora: number): { exibido: Exibido; mudou: boolean } {
  if (ant && ant.card === card && ant.parecer === parecer) return { exibido: ant, mudou: false }
  if (!ant) return { exibido: { card, parecer, desde: -Infinity }, mudou: false }
  return { exibido: { card, parecer, desde: agora }, mudou: true }
}

/** O gesto de aprovar vale só sobre o (card, parecer) congelado e passada a janela da última troca. */
export function gestoVale(ex: Exibido | null, card: number, parecer: number | null, agora: number): boolean {
  return !!ex && ex.card === card && ex.parecer === parecer && agora - ex.desde >= JANELA_MUDOU_MS
}

/** O foco está solto (nada focado ou o body): o feed pode retomá-lo sem tirar ninguém de um campo de texto. */
export function focoSolto(el: { tagName: string; isContentEditable: boolean } | null): boolean {
  return !el || el.tagName === 'BODY'
}
