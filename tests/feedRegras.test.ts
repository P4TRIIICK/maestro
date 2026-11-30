// Regras do feed de validação (src/Feed.tsx) sem React: rodam com `npm test` (node --test, tipos removidos pelo Node).
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { acaoDaTecla, acoesDoCard, conferirExibido, corpoDaReprovacao, eTravado, focoSolto, soOsProntos, gestoVale, JANELA_MUDOU_MS, MOTIVOS, paraAprovarEmLote, PARECERES, parecerQueVale } from '../src/feedRegras.ts'
import { readFileSync } from 'node:fs'

const item = (id: number, parecer: string | null, parecerId = id * 10) => ({
  card: { id } as any,
  entrega: { id: parecerId - 1, card_id: id, ts: 0, sid: '', kind: 'entrega', text: 'e' },
  parecer: parecer && { id: parecerId, card_id: id, ts: 0, sid: '', kind: parecer, text: 'p' },
})
// Lote da fatia: 2 "passa" e 1 "não passa".
const lote = [item(11, 'parecer_passa'), item(12, 'parecer_passa'), item(13, 'parecer_nao_passa')]

test('"Aprovar todos que passaram (N)": N é o total de "passa" do lote, sem depender de qual card está na tela', () => {
  assert.deepEqual(paraAprovarEmLote(lote), [{ id: 11, parecer: 110 }, { id: 12, parecer: 120 }])
  // O "não passa" vindo primeiro não zera o botão.
  assert.deepEqual(paraAprovarEmLote([lote[2], lote[0], lote[1]]).map((x) => x.id), [11, 12])
})

test('aprovar em lote nunca manda o "não passa" nem o card que ainda espera o revisor', () => {
  assert.deepEqual(paraAprovarEmLote([item(13, 'parecer_nao_passa'), item(14, null)]), [])
})

test('cada card vai com o id do parecer exibido: o servidor pula se o parecer que vale mudou', () => {
  assert.deepEqual(paraAprovarEmLote([item(12, 'parecer_passa', 125)]), [{ id: 12, parecer: 125 }])
})

test('→ aprova e ← reprova só na primeira descida da tecla: segurar não aprova em cadeia', () => {
  assert.equal(acaoDaTecla({ key: 'ArrowRight', repeat: false }), 'aprovar')
  assert.equal(acaoDaTecla({ key: 'ArrowLeft', repeat: false }), 'reprovar')
  assert.equal(acaoDaTecla({ key: 'ArrowRight', repeat: true }), null)
  assert.equal(acaoDaTecla({ key: 'ArrowLeft', repeat: true }), null)
  assert.equal(acaoDaTecla({ key: 'Enter', repeat: false }), null)
})

// B1: o (card, parecer) da tela fica congelado; troca vinda do snapshot cancela o gesto e abre uma janela sem →.
test('troca do parecer na mesma posição cancela o gesto e → só volta a valer depois da janela', () => {
  const a = conferirExibido(null, 12, 120, 1000)
  assert.equal(a.mudou, false, 'a primeira aparição não é troca')
  assert.equal(gestoVale(a.exibido, 12, 120, 1000), true)
  const b = conferirExibido(a.exibido, 12, 121, 5000)
  assert.equal(b.mudou, true)
  assert.equal(gestoVale(a.exibido, 12, 121, 5000), false, 'gesto armado sobre o parecer velho não aprova o novo')
  assert.equal(gestoVale(b.exibido, 12, 121, 5000 + JANELA_MUDOU_MS - 1), false)
  assert.equal(conferirExibido(b.exibido, 12, 121, 5100).mudou, false, 'o mesmo conteúdo não reabre a janela')
})

test('troca do card na mesma posição cancela o gesto', () => {
  const a = conferirExibido(null, 12, 120, 0).exibido
  const b = conferirExibido(a, 13, 130, 2000)
  assert.equal(b.mudou, true)
  assert.equal(gestoVale(a, 13, 130, 2000), false)
  assert.equal(gestoVale(b.exibido, 13, 130, 2000 + 100), false)
  // Card sem parecer ganhando parecer também é troca.
  assert.equal(conferirExibido(conferirExibido(null, 14, null, 0).exibido, 14, 140, 10).mudou, true)
})

test('ação nova depois da janela passa', () => {
  const b = conferirExibido(conferirExibido(null, 12, 120, 0).exibido, 12, 121, 2000).exibido
  assert.equal(gestoVale(b, 12, 121, 2000 + JANELA_MUDOU_MS), true)
  assert.equal(gestoVale(null, 12, 121, 9999), false, 'sem nada congelado não aprova')
})

// B3: o feed retoma o foco (setas) só quando ninguém está digitando.
test('o foco volta ao feed só se estiver solto (body), nunca roubado de um campo de texto', () => {
  assert.equal(focoSolto(null), true)
  assert.equal(focoSolto({ tagName: 'BODY', isContentEditable: false }), true)
  assert.equal(focoSolto({ tagName: 'TEXTAREA', isContentEditable: false }), false)
  assert.equal(focoSolto({ tagName: 'INPUT', isContentEditable: false }), false)
  assert.equal(focoSolto({ tagName: 'SELECT', isContentEditable: false }), false)
  assert.equal(focoSolto({ tagName: 'DIV', isContentEditable: true }), false)
})

test('fatia 09: reprovar exige um motivo pronto; o texto é opcional', () => {
  assert.equal(corpoDaReprovacao('', 'faltou a data', 'insistir'), null)
  assert.equal(corpoDaReprovacao('faltou a data no arquivo', '', 'insistir'), null)
  assert.deepEqual(corpoDaReprovacao('faltou prova', '  o print não tem a data ', 'insistir'), { motivo: 'faltou prova', texto: 'o print não tem a data', destino: 'insistir' })
  assert.deepEqual(corpoDaReprovacao('refazer', '', 'replanejar'), { motivo: 'refazer', texto: '', destino: 'replanejar' })
})

test('fatia 09: os motivos prontos do app são os mesmos da rota (board::MOTIVOS)', () => {
  const rs = readFileSync(new URL('../src-tauri/src/board.rs', import.meta.url), 'utf8')
  const m = rs.match(/pub const MOTIVOS: \[&str; \d+\] = \[([^\]]*)\]/)
  assert.ok(m, 'board::MOTIVOS')
  assert.deepEqual([...m![1].matchAll(/"([^"]*)"/g)].map((x) => x[1]), [...MOTIVOS])
})

test('fatia 09: o feed só lista o que o servidor manda em para_aprovacao (o "não passa" nunca aparece)', () => {
  const cards = [{ id: 1 }, { id: 2 }, { id: 3 }]
  assert.deepEqual(soOsProntos(cards, [{ card: 1 }]).map((c) => c.id), [1])
  assert.deepEqual(soOsProntos(cards, undefined), [])
  assert.deepEqual(soOsProntos(cards, [{ card: 3 }, { card: 9 }]).map((c) => c.id), [3])
})

test('I1: o card travado vem marcado de para_aprovacao e mostra os 3 botões; o "passa", os 2 de sempre', () => {
  const lista = [{ card: 1 }, { card: 2, travado: true }, { card: 3, travado: false }]
  assert.equal(eTravado(2, lista), true)
  assert.equal(eTravado(1, lista), false)
  assert.equal(eTravado(3, lista), false)
  assert.equal(eTravado(2, undefined), false)
  assert.deepEqual(acoesDoCard({ ...item(2, 'parecer_nao_passa'), travado: true }), ['reprovar', 'tentar_de_novo', 'aprovar'])
  assert.deepEqual(acoesDoCard({ ...item(1, 'parecer_passa'), travado: false }), ['reprovar', 'aprovar'])
  assert.deepEqual(acoesDoCard({ ...item(4, 'parecer_nao_passa'), travado: false }), [], 'o "não passa" de antes do limite não se decide aqui')
  assert.deepEqual(acoesDoCard({ ...item(5, null), travado: false }), [])
  // "Aprovar todos que passaram" nunca leva o travado: ele é decidido um a um.
  assert.deepEqual(paraAprovarEmLote([{ ...item(2, 'parecer_nao_passa'), travado: true }]), [])
})

// Revisor e QA separados, fatia 03 (ADR 008): no card que precisa de QA, o parecer que vale na mesa é o do QA.
test('mesa com QA: qa_passa e qa_sem_ambiente decidem como o "passa"; qa_nao_passa não', () => {
  assert.deepEqual(acoesDoCard({ ...item(1, 'qa_passa'), travado: false }), ['reprovar', 'aprovar'])
  assert.deepEqual(acoesDoCard({ ...item(2, 'qa_sem_ambiente'), travado: false }), ['reprovar', 'aprovar'])
  assert.deepEqual(acoesDoCard({ ...item(3, 'qa_nao_passa'), travado: false }), [])
  assert.deepEqual(acoesDoCard({ ...item(3, 'qa_nao_passa'), travado: true }), ['reprovar', 'tentar_de_novo', 'aprovar'])
  assert.deepEqual(paraAprovarEmLote([item(1, 'qa_passa'), item(2, 'qa_sem_ambiente'), item(3, 'qa_nao_passa')]), [{ id: 1, parecer: 10 }, { id: 2, parecer: 20 }])
})

test('parecer que vale: o mais recente do revisor ou do QA depois da última entrega (igual ao board.rs)', () => {
  const n = (id: number, kind: string) => ({ id, card_id: 1, ts: id, sid: 's', kind, text: kind })
  const notas = [n(1, 'entrega'), n(2, 'parecer_passa'), n(3, 'doc'), n(4, 'qa_passa')]
  assert.equal(parecerQueVale(notas, 1)?.id, 4)
  assert.equal(parecerQueVale([...notas, n(5, 'entrega')], 5), null)
  assert.equal(parecerQueVale(notas.slice(0, 3), 1)?.kind, 'parecer_passa')
  const rs = readFileSync(new URL('../src-tauri/src/board.rs', import.meta.url), 'utf8')
  assert.ok(rs.includes(`kind IN (${PARECERES.map((k) => `'${k}'`).join(',')})`), 'os tipos de parecer batem com o parecer_que_vale do board.rs')
})
