// Contrato do snapshot real com a sala (achado A6 da revisão da integração da V2.2). A fixture
// tests/fixtures/snapshot-real.json é gerada pelo `rig::snapshot` do motor no teste
// `snapshot_real_bate_com_a_fixture_do_contrato_da_sala` (src-tauri/src/rig.rs), que falha no `cargo test` quando o
// Rust muda e a fixture não. Aqui ela passa pelas regras da sala (src/mapaRegras.ts), e a fixture escrita à mão
// (snapshot-equipes.json, a dos cenários da sala) tem de ter o mesmo formato. Rodam com `npm test`.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { contagemDeEquipes, linhasDaSala, linhasDoAguardando, rotuloDaLinha, rotuloDoAguardando, type LinhaDeEquipe } from '../src/mapaRegras.ts'

const ler = (nome: string) => JSON.parse(readFileSync(new URL(`./fixtures/${nome}`, import.meta.url), 'utf8'))
const REAL = ler('snapshot-real.json')
const MAO = ler('snapshot-equipes.json')
const rigDe = (snap: any, nome: string) => snap.rig.rigs.find((x: any) => x.nome === nome)
const equipes = (ls: LinhaDeEquipe[]) => ls.filter((l): l is Extract<LinhaDeEquipe, { tipo: 'equipe' }> => l.tipo === 'equipe')
const aguardando = (ls: LinhaDeEquipe[]) => ls.filter((l): l is Extract<LinhaDeEquipe, { tipo: 'aguardando' }> => l.tipo === 'aguardando')

test('snapshot real: dados com 3 equipes por número e o 4º pedido aguardando pelo teto do rig', () => {
  const ls = linhasDaSala(rigDe(REAL, 'dados'), REAL.cards)
  assert.deepEqual(equipes(ls).map((l) => [l.n, l.pedido, l.implicita]), [[1, 1, false], [2, 3, false], [3, 5, false]])
  assert.deepEqual(equipes(ls)[0].assentos.map((x) => x.assento?.sid ?? null), ['s-dn1', null, null, null])
  // ADR 008: a equipe é o quarteto dev, pesquisador, revisor e QA, cada um com o assento dele.
  assert.deepEqual(equipes(ls)[0].assentos.map((x) => [x.cadeira.nome, x.assento?.numero ?? null]), [['dev-dados', 1], ['pesquisador-dados', 1], ['revisor-dados', 1], ['qa-dados', 1]])
  assert.deepEqual(aguardando(ls).map((l) => [l.pedido, l.motivo]), [[7, 'rig']])
  assert.equal(contagemDeEquipes(ls, REAL.rig.equipes_por_rig), '3/3 equipes')
})

test('snapshot real: rig sem equipe (assento-placeholder do motor) é "sem equipe" e "0/3 equipes"', () => {
  for (const nome of ['aws', 'pessoal']) {
    const ls = linhasDaSala(rigDe(REAL, nome), REAL.cards)
    assert.equal(ls.length, 1, nome)
    const [l] = equipes(ls)
    assert.ok(l.implicita && l.pedido === null, nome)
    assert.ok(l.assentos.every((x) => x.assento === null), `${nome}: o placeholder não é gente sentada`)
    assert.equal(rotuloDaLinha(l, 40).n, 'sem equipe', nome)
    assert.equal(contagemDeEquipes(ls), '0/3 equipes', nome)
  }
})

test('snapshot real: quem aguarda pelo worktree que falhou diz isso, não um teto', () => {
  const ls = linhasDaSala(rigDe(REAL, 'gcp'), REAL.cards)
  assert.deepEqual(equipes(ls).map((l) => l.pedido), [9])
  const [ag] = aguardando(ls)
  assert.equal(ag.motivo, 'worktree')
  assert.equal(ag.erro, 'worktree não preparado: a pasta já existe')
  const t = rotuloDoAguardando(ag, REAL.agora, 200)
  assert.ok(t.includes(' · worktree falhou') && !t.includes('teto'), t)
  const [, baixo] = linhasDoAguardando(ag, REAL.agora, 42)
  assert.ok(baixo.endsWith(' · worktree falhou') && baixo.length <= 42, baixo)
})

/** As chaves de cada objeto do tipo (assento, equipe do rig, cadeira, rig) no snapshot. */
function formatos(snap: any) {
  const f = { assento: new Set<string>(), equipe: new Set<string>(), cadeira: new Set<string>(), rig: new Set<string>() }
  for (const r of snap.rig.rigs) {
    Object.keys(r).forEach((k) => f.rig.add(k))
    for (const e of r.equipes ?? []) Object.keys(e).forEach((k) => f.equipe.add(k))
    for (const p of r.pods) for (const c of p.cadeiras) {
      Object.keys(c).forEach((k) => f.cadeira.add(k))
      for (const a of c.assentos) Object.keys(a).forEach((k) => f.assento.add(k))
    }
  }
  return f
}

test('a fixture escrita à mão tem o formato do snapshot real (assento, equipe, cadeira e rig)', () => {
  const real = formatos(REAL)
  const mao = formatos(MAO)
  for (const tipo of ['assento', 'cadeira', 'rig'] as const) {
    assert.deepEqual([...mao[tipo]].sort(), [...real[tipo]].sort(), `${tipo}: a fixture à mão divergiu do snapshot real`)
  }
  // `motivo`/`erro` só aparecem em quem aguarda: a fixture à mão não pode ter chave que o motor não manda.
  assert.deepEqual([...mao.equipe].filter((k) => !real.equipe.has(k)), [])
  // Cadeira de rig sem equipe: o motor manda um assento-placeholder (equipe null), nunca a lista vazia.
  for (const snap of [REAL, MAO]) {
    for (const p of rigDe(snap, 'aws').pods) for (const c of p.cadeiras) {
      assert.equal(c.assentos.length, 1, c.nome)
      assert.equal(c.assentos[0].equipe, null, c.nome)
    }
  }
})
