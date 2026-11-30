// Regra do placar no topo do Chat (fatia 13, src/App.tsx) sem React: roda com `npm test`.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { placarDoChat } from '../src/placarRegras.ts'

// Saída do `faixas.py --meta` da skill de faixas (formato de plano_meta).
const TEXTO = [
  '## Meta da semana 2026-W46: 🟣 Roxa — fecha sexta 13/11 17h, restam 2 dia(s) contando hoje',
  '',
  '| Critério | Agora | Meta da semana | Falta | Cota de HOJE |',
  '|---|---:|---:|---:|---:|',
  '| Sessões | 45 | 60 | 15 | 8 |',
  '| Mensagens | 900 | 500 | — | ✅ |',
  '| ~Trf Int. | 10 | 30 | 20 | 10 |',
  '| Skills novas | 0 | 2 | 2 | 1 |',
  '| Cron jobs | 0 | 5 | 5 | 3 |',
  '| Workflows | 4 | 30 | 26 | 13 |',
  '| Organização | 80 | 80 | — | manter |',
  '',
  '5 critério(s) abertos. Meta em /Users/usuario/.claude/skills/minhas-faixas/meta.json.',
].join('\n')

test('sem placar no Snapshot (antes da primeira rodada), nada no topo do Chat', () => {
  assert.equal(placarDoChat(undefined), null)
  assert.equal(placarDoChat(null), null)
  assert.equal(placarDoChat({}), null)
})

test('o topo do Chat mostra só os critérios abertos, com a falta e a cota de hoje', () => {
  const p = placarDoChat({ texto: TEXTO, ts: 1000 })!
  assert.equal(p.titulo, 'Meta da semana 2026-W46: 🟣 Roxa — fecha sexta 13/11 17h, restam 2 dia(s) contando hoje')
  assert.deepEqual(p.abertos.map((c) => [c.criterio, c.falta, c.cota]), [
    ['Sessões', '15', '8'], ['~Trf Int.', '20', '10'], ['Skills novas', '2', '1'], ['Cron jobs', '5', '3'], ['Workflows', '26', '13'],
  ])
  assert.equal(p.ts, 1000)
  assert.equal(p.erro, null)
  assert.equal(p.alerta, null)
})

test('meta Marrom: todos os critérios entram na cobrança', () => {
  const p = placarDoChat({ texto: TEXTO, ts: 1 })!
  const cobrado = Object.fromEntries(p.abertos.map((c) => [c.criterio, c.cobrado]))
  assert.deepEqual(cobrado, { 'Sessões': true, '~Trf Int.': true, 'Skills novas': true, 'Cron jobs': true, 'Workflows': true })
})

test('tudo batido: nenhum critério aberto', () => {
  const t = TEXTO.split('\n').filter((l) => !/\| (Sessões|~Trf Int\.|Skills novas|Cron jobs|Workflows) \|/.test(l)).join('\n')
  assert.deepEqual(placarDoChat({ texto: t, ts: 1 })!.abertos, [])
})

test('o ALERTA de pasta ampla como agente vai para o topo', () => {
  const p = placarDoChat({ texto: '⚠️ ALERTA: / virou pasta de agente. Corrija a rotina.\n\n' + TEXTO, ts: 1 })!
  assert.equal(p.alerta, '⚠️ ALERTA: / virou pasta de agente. Corrija a rotina.')
  assert.equal(p.abertos.length, 5)
})

test('falha do faixas.py: o último placar bom fica e o erro aparece; sem placar bom, só o erro', () => {
  const p = placarDoChat({ texto: TEXTO, ts: 1, erro: 'faixas.py passou de 45 s', erro_ts: 2 })!
  assert.equal(p.erro, 'faixas.py passou de 45 s')
  assert.equal(p.abertos.length, 5)
  const s = placarDoChat({ texto: null, erro: 'faixas.py não encontrado em /x', erro_ts: 2 })!
  assert.equal(s.erro, 'faixas.py não encontrado em /x')
  assert.deepEqual(s.abertos, [])
  assert.equal(s.titulo, '')
})

test('o Chat usa a regra do placar e o Snapshot traz o campo placar', () => {
  const app = readFileSync(new URL('../src/App.tsx', import.meta.url), 'utf8')
  assert.match(app, /placarDoChat\(snap\.placar\)/)
  const api = readFileSync(new URL('../src/api.ts', import.meta.url), 'utf8')
  assert.match(api, /placar\?: PlacarSnap \| null/)
})
