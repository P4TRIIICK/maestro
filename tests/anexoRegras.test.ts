// Anexos do chat da orquestradora (src/App.tsx) sem React: roda com `npm test`.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { caminhosUnicos, comAnexos, linhaDeAnexo } from '../src/anexoRegras.ts'

test('campo vazio: cada arquivo vira uma linha e o cursor fica numa linha nova', () => {
  assert.equal(comAnexos('', ['/a/b.png']), `${linhaDeAnexo('/a/b.png')}\n`)
})

test('texto já digitado vem antes, sem espaço sobrando, e vários anexos ficam um por linha', () => {
  const r = comAnexos('olha isso  \n', ['/a/b.png', '/c/d e.pdf'])
  assert.equal(r, `olha isso\n${linhaDeAnexo('/a/b.png')}\n${linhaDeAnexo('/c/d e.pdf')}\n`)
})

test('caminho com espaço não é quebrado nem aspeado', () => {
  assert.ok(comAnexos('', ['/Users/x/Meu Arquivo.pdf']).includes('leia com o Read): /Users/x/Meu Arquivo.pdf\n'))
})

test('o mesmo arquivo largado duas vezes (ou repetido na lista) entra uma vez só', () => {
  const um = comAnexos('', ['/a.png', '/a.png'])
  assert.equal(um.split('Anexo').length - 1, 1)
  assert.equal(comAnexos(um, ['/a.png']), um)
})

test('caminhos vazios ou só com espaço são ignorados', () => {
  assert.deepEqual(caminhosUnicos(['', '  ', '/a', ' /a ']), ['/a'])
  assert.equal(comAnexos('oi', ['', ' ']), 'oi')
})
