// Regras da aba Daily (src/Daily.tsx, fatia 19) sem React: rodam com `npm test`.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { anteriores, daHoje, destaqueDeSexta, diaDaSemana, precisaSalvar, sextaAnterior, textoDoCampo } from '../src/dailyRegras.ts'
import { VIEWS, viewDoHash } from '../src/rigRegras.ts'

const d = (dia: string, atual = `daily de ${dia}`) => ({ dia, texto: atual, gerada_em: 1, editada: null, editada_em: null, atual })

test('a aba Daily fica entre Rig e Mais e abre por #daily', () => {
  assert.deepEqual(VIEWS, ['chat', 'rig', 'daily', 'mais'])
  assert.equal(viewDoHash('#daily'), 'daily')
})

test('dia da semana e a sexta anterior pela data (sem fuso)', () => {
  assert.equal(diaDaSemana('2026-11-16'), 1, 'segunda')
  assert.equal(diaDaSemana('2026-11-13'), 5, 'sexta')
  assert.equal(sextaAnterior('2026-11-16'), '2026-11-13')
  assert.equal(sextaAnterior('2026-03-02'), '2026-02-27', 'virada de mês')
  assert.equal(sextaAnterior('2027-01-04'), '2027-01-01', 'virada de ano')
})

test('na segunda, a de sexta em destaque; nos outros dias, nenhuma', () => {
  const lista = [d('2026-11-16'), d('2026-11-13'), d('2026-11-12')]
  assert.equal(destaqueDeSexta(lista, '2026-11-16')?.dia, '2026-11-13')
  assert.equal(destaqueDeSexta(lista, '2026-11-17'), null, 'terça')
  assert.equal(destaqueDeSexta([d('2026-11-16')], '2026-11-16'), null, 'segunda sem a de sexta')
})

test('a de hoje no topo e o histórico sem ela (nem a de sexta em destaque)', () => {
  const lista = [d('2026-11-16'), d('2026-11-13'), d('2026-11-12')]
  assert.equal(daHoje(lista, '2026-11-16')?.dia, '2026-11-16')
  assert.equal(daHoje(lista, '2026-11-17'), null)
  assert.deepEqual(anteriores(lista, '2026-11-16').map((x) => x.dia), ['2026-11-12'])
  assert.deepEqual(anteriores(lista, '2026-11-14').map((x) => x.dia), ['2026-11-16', '2026-11-13', '2026-11-12'])
})

// Achados da revisão: o campo não pode voltar ao texto antigo antes de o servidor confirmar a edição.
test('ao sair do campo, a edição fica na tela até o servidor devolvê-la (e se o PUT falha, não some)', () => {
  // Digitando: o local manda.
  assert.deepEqual(textoDoCampo({ foco: true, base: null, local: 'meu', servidor: 'velho' }), { txt: 'meu', base: null })
  // Saiu do campo, PUT em voo ou falhou: o servidor ainda tem o texto de antes, a tela fica com o dele.
  assert.deepEqual(textoDoCampo({ foco: false, base: 'velho', local: 'meu', servidor: 'velho' }), { txt: 'meu', base: 'velho' })
  // O servidor devolveu a edição: libera.
  assert.deepEqual(textoDoCampo({ foco: false, base: 'velho', local: 'meu', servidor: 'meu' }), { txt: 'meu', base: null })
  // Um refazer trouxe texto novo depois da edição: entra o novo.
  assert.deepEqual(textoDoCampo({ foco: false, base: 'velho', local: 'meu', servidor: 'novo dela' }), { txt: 'novo dela', base: null })
  // Sem espera, o texto novo do servidor entra.
  assert.deepEqual(textoDoCampo({ foco: false, base: null, local: 'velho', servidor: 'novo' }), { txt: 'novo', base: null })
})

test('o que precisa salvar (ao sair do campo ou quando o campo some na virada do dia)', () => {
  assert.equal(precisaSalvar('meu', 'velho'), true)
  assert.equal(precisaSalvar('velho', 'velho'), false)
  assert.equal(precisaSalvar('   ', 'velho'), false, 'vazio não apaga')
})
