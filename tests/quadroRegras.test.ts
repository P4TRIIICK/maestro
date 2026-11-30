// Regras do arrastar no Quadro (src/quadroRegras.ts). Rodam com `npm test`.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { destinoDoArrasto, etapaDoCard, seloDeMudaComportamento } from '../src/quadroRegras.ts'

test('arrastar entre A fazer e Fazendo move o card (o Patrick devolve o travado ou solta o bloqueado)', () => {
  assert.equal(destinoDoArrasto('fazendo', 'a_fazer'), 'mover')
  assert.equal(destinoDoArrasto('a_fazer', 'fazendo'), 'mover')
})

test('soltar em Revisão ou Feito abre o popup: a entrega pede o papel e Feito só sai pela mesa', () => {
  assert.equal(destinoDoArrasto('fazendo', 'revisao'), 'popup')
  assert.equal(destinoDoArrasto('a_fazer', 'feito'), 'popup')
})

test('mesma coluna, ou card em Revisão ou Feito, não faz nada', () => {
  assert.equal(destinoDoArrasto('fazendo', 'fazendo'), 'nada')
  assert.equal(destinoDoArrasto('revisao', 'a_fazer'), 'nada')
  assert.equal(destinoDoArrasto('feito', 'fazendo'), 'nada')
})

// Revisor e QA separados, fatia 02 (ADR 008): selo "muda comportamento" no card do Quadro.
test('card marcado que muda comportamento leva o selo; o que não muda e o legado (NULL) não levam', () => {
  assert.deepEqual(seloDeMudaComportamento({ muda_comportamento: 1 }), { texto: 'muda comportamento', dica: 'Muda comportamento: vai ao QA depois do revisor' })
  assert.equal(seloDeMudaComportamento({ muda_comportamento: 0 }), null)
  assert.equal(seloDeMudaComportamento({ muda_comportamento: null }), null)
  assert.equal(seloDeMudaComportamento({}), null)
})

// Fatia 03 (ADR 008): o card em Revisão mostra a etapa que o snapshot deriva ("em revisão" / "em QA").
test('card em Revisão mostra a etapa; fora de Revisão, nenhuma', () => {
  assert.deepEqual(etapaDoCard({ status: 'revisao', etapa: 'qa' }), { texto: 'em QA', dica: 'O revisor deu "passa": falta o parecer do QA' })
  assert.deepEqual(etapaDoCard({ status: 'revisao', etapa: 'revisao' }), { texto: 'em revisão', dica: 'Com o revisor (ou na mesa do Patrick)' })
  assert.equal(etapaDoCard({ status: 'revisao' }), null, 'snapshot sem a etapa')
  assert.equal(etapaDoCard({ status: 'feito', etapa: null }), null)
})
