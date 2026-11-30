// Fatia 17 (ADR 007): o selo "alto risco" (mesa, card e sala) e a aba "decididos por ela" da mesa, sem React.
// Rodam com `npm test`.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { decididosPorEla, pilhaDaMesa, seloDeRisco } from '../src/mesaRegras.ts'
import { riscoDaEquipe } from '../src/mapaRegras.ts'

const card = (id: number, x: Record<string, unknown> = {}) => ({ id, title: `card ${id}`, cadeira: 'dev-dados', tipo: 'card', status: 'revisao', arquivado: null, pai_id: 1, done_at: null, ...x }) as any
const nota = (id: number, card_id: number, kind: string, text: string) => ({ id, card_id, ts: id, sid: 's', kind, text })

test('selo de risco: só o alto, com o motivo; o normal e o legado (null) não levam selo', () => {
  assert.deepEqual(seloDeRisco(card(1, { risco: 'alto', risco_motivo: 'deploy em produção' })), { texto: 'alto risco', motivo: 'deploy em produção' })
  assert.deepEqual(seloDeRisco(card(2, { risco: 'alto', risco_motivo: null })), { texto: 'alto risco', motivo: '' })
  assert.equal(seloDeRisco(card(3, { risco: 'normal' })), null)
  assert.equal(seloDeRisco(card(4, { risco: null })), null)
  assert.equal(seloDeRisco(card(5)), null)
})

test('pilha da mesa: o papel de alto risco leva o selo e o motivo', () => {
  const itens = [
    { card: card(1, { risco: 'alto', risco_motivo: 'apaga partição' }), entrega: nota(10, 1, 'entrega', 'Resumo: plano\nProva: PR'), parecer: nota(11, 1, 'parecer_passa', 'ok'), travado: false },
    { card: card(2), entrega: nota(12, 2, 'entrega', 'Resumo: legado\nProva: x'), parecer: nota(13, 2, 'parecer_passa', 'ok'), travado: false },
  ]
  const p = pilhaDaMesa(itens)
  assert.deepEqual(p.map((x) => [x.id, x.risco?.motivo ?? null]), [[1, 'apaga partição'], [2, null]])
})

test('decididos por ela: os ids do snapshot, na ordem dele, com o resumo da entrega e o "passa" da revisora', () => {
  const cards = [
    card(7, { status: 'feito', reviewer: 'revisora', done_at: 200, title: 'normal 1' }),
    card(8, { status: 'feito', reviewer: 'revisora', done_at: 300, title: 'normal 2' }),
    card(9, { status: 'feito', reviewer: 'patrick', done_at: 400 }),
  ]
  const notes = [nota(1, 7, 'entrega', 'Resumo: troquei a fonte\nProva: query'), nota(2, 7, 'parecer_passa', 'conferi a query'), nota(3, 8, 'entrega', 'fiz tudo')]
  const d = decididosPorEla({ cards, notes, decididos_por_ela: [8, 7, 99] } as any)
  assert.deepEqual(d.map((x) => [x.id, x.titulo, x.resumo, x.parecer, x.quando]), [
    [8, 'normal 2', 'fiz tudo', '', 300],
    [7, 'normal 1', 'troquei a fonte', 'conferi a query', 200],
  ])
  // Snapshot de antes da fatia 17: aba vazia.
  assert.deepEqual(decididosPorEla({ cards, notes } as any), [])
})

// Débito da demanda revisor e QA separados (ADR 008): o card de risco normal aprovado pelo QA (`reviewer='qa'`)
// entra na aba com o veredito do qa_passa e o rótulo do QA; o da revisora segue com o "passa" dela.
test('decididos por ela: o aprovado pelo QA leva o veredito do qa_passa e o rótulo do QA', () => {
  const cards = [
    card(7, { status: 'feito', reviewer: 'revisora', done_at: 200 }),
    card(8, { status: 'feito', reviewer: 'qa', done_at: 300 }),
  ]
  const notes = [
    nota(1, 7, 'entrega', 'Resumo: troquei a fonte\nProva: query'), nota(2, 7, 'parecer_passa', 'Veredito: conferi a query'),
    nota(3, 8, 'entrega', 'Resumo: fiz a tela\nProva: print'), nota(4, 8, 'parecer_passa', 'Veredito: li o diff'),
    nota(5, 8, 'qa_passa', 'Veredito: testei no worktree o caminho feliz\nAmbiente: local'),
  ]
  const d = decididosPorEla({ cards, notes, decididos_por_ela: [8, 7] } as any)
  assert.deepEqual(d.map((x) => [x.id, x.quem, x.parecer]), [
    [8, 'passa do QA', 'testei no worktree o caminho feliz'],
    [7, 'passa da revisora', 'conferi a query'],
  ])
})

test('sala: a linha da equipe leva o selo quando o pedido tem card de alto risco ainda aberto', () => {
  const cards = [
    card(10, { pai_id: 5, risco: 'alto', risco_motivo: 'schema de outro time', status: 'revisao' }),
    card(11, { pai_id: 5, risco: 'normal', status: 'a_fazer' }),
    card(12, { pai_id: 6, risco: 'alto', risco_motivo: 'já aplicado', status: 'feito' }),
    card(13, { pai_id: 7, risco: 'alto', risco_motivo: 'arquivado', status: 'a_fazer', arquivado: 'arquivado' }),
  ]
  assert.deepEqual(riscoDaEquipe(5, cards), { texto: 'alto risco', motivo: '#10 schema de outro time' })
  assert.equal(riscoDaEquipe(6, cards), null, 'o alto já em Feito não marca mais a equipe')
  assert.equal(riscoDaEquipe(7, cards), null)
  assert.equal(riscoDaEquipe(null, cards), null)
})

test('sala: o selo fica na linha do rótulo quando cabe (o título não perde largura); senão desce e come o título', async () => {
  const { seloNaEquipe } = await import('../src/mapaRegras.ts')
  const l = { tipo: 'equipe', n: 2, pedido: 1234, titulo: 'trocar a fonte da meta de ocupação no Sirius', implicita: false, assentos: [] } as any
  // Tapete largo: cabe "EQUIPE 2 · #1234" e o selo na mesma linha; o título usa a largura toda.
  const largo = seloNaEquipe(l, 400 - 24, 5.9)
  assert.equal(largo.linha, 'rotulo')
  assert.equal(largo.maxTitulo, Math.floor((400 - 24) / 5.9))
  // Layout de 2 colunas estreito (tapete ~222px): rótulo e selo se encostariam; o selo desce para o título.
  const estreito = seloNaEquipe(l, 222 - 24, 5.9)
  assert.equal(estreito.linha, 'titulo')
  assert.ok(estreito.maxTitulo < Math.floor((222 - 24) / 5.9))
})
