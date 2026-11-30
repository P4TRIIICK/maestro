// Regras do arrastar no Quadro (src/Board.tsx) sem React: rodam com `npm test`.

/** O que fazer ao soltar um card arrastado da coluna `de` na coluna `para`:
 * - 'mover': chama o mesmo "Mover para" do popup (A fazer ↔ Fazendo; também solta o card bloqueado);
 * - 'popup': Revisão pede o papel da entrega e Feito só sai da mesa, então abre o popup do card;
 * - 'nada': mesma coluna, ou card que já está em Revisão/Feito (sai pela mesa de papéis). */
export function destinoDoArrasto(de: string, para: string): 'mover' | 'popup' | 'nada' {
  if (de === para || de === 'revisao' || de === 'feito') return 'nada'
  if (para === 'revisao' || para === 'feito') return 'popup'
  return 'mover'
}

/** Revisor e QA separados, fatia 02 (ADR 008): selo "muda comportamento" do card. Só o marcado (1) leva selo;
 * o que não muda (0) e o legado (null, card de antes da marca) não levam. */
export type SeloMuda = { texto: 'muda comportamento'; dica: string }

/** Revisor e QA separados, fatia 03 (ADR 008): a etapa do card em Revisão, derivada pelo servidor (sem coluna nova). */
export type EtapaDoCard = { texto: 'em revisão' | 'em QA'; dica: string }

export function etapaDoCard(c: { status: string; etapa?: 'revisao' | 'qa' | null }): EtapaDoCard | null {
  if (c.status !== 'revisao') return null
  if (c.etapa === 'qa') return { texto: 'em QA', dica: 'O revisor deu "passa": falta o parecer do QA' }
  if (c.etapa === 'revisao') return { texto: 'em revisão', dica: 'Com o revisor (ou na mesa do Patrick)' }
  return null
}

export function seloDeMudaComportamento(c: { muda_comportamento?: number | null }): SeloMuda | null {
  return c.muda_comportamento === 1 ? { texto: 'muda comportamento', dica: 'Muda comportamento: vai ao QA depois do revisor' } : null
}
