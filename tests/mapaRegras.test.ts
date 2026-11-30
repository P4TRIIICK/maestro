// Regras do mapa de salas (src/Mapa.tsx) sem React: posição das salas, lugares, rota da orquestradora e as
// entregas lidas dos eventos. Rodam com `npm test`.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { colunasDoMapa, comprimento, entregasNovas, layoutDoMapa, lugaresNaSala, mesaNaSala, posicaoNaRota, rigDaCadeira, rotaDaEntrega } from '../src/mapaRegras.ts'

const RIGS = ['comando', 'dados', 'gcp', 'aws', 'pessoal']
const dentro = (p: { x: number; y: number }, s: { x: number; y: number; w: number; h: number }) => p.x > s.x && p.x < s.x + s.w && p.y > s.y && p.y < s.y + s.h
const sobrepoe = (a: { x: number; y: number; w: number; h: number }, b: { x: number; y: number; w: number; h: number }) =>
  a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h

test('mapa do Mac sem os painéis (1200): 5 salas, a do comando primeiro, em 2 fileiras de 3, sem sobreposição e dentro da largura', () => {
  const m = layoutDoMapa(RIGS, 'comando', 1200)
  assert.deepEqual(m.salas.map((s) => s.rig), RIGS)
  assert.equal(m.salas[0].comando, true)
  assert.ok(m.salas.slice(1).every((s) => !s.comando))
  // Três por fileira: dados e gcp ao lado do comando; aws e pessoal na de baixo.
  const ys = [...new Set(m.salas.map((s) => s.y))]
  assert.equal(ys.length, 2)
  assert.deepEqual(m.salas.map((s) => s.y === ys[0]), [true, true, true, false, false])
  for (const [i, a] of m.salas.entries()) {
    assert.ok(a.x >= 0 && a.x + a.w <= m.largura, `${a.rig} cabe na largura`)
    assert.ok(a.y >= 0 && a.y + a.h <= m.altura, `${a.rig} cabe na altura`)
    for (const b of m.salas.slice(i + 1)) assert.ok(!sobrepoe(a, b), `${a.rig} × ${b.rig}`)
  }
})

test('mapa do celular (358 = 390 menos as margens): salas empilhadas numa coluna, mesma largura, uma por fileira', () => {
  const m = layoutDoMapa(RIGS, 'comando', 358)
  assert.equal(new Set(m.salas.map((s) => s.x)).size, 1)
  assert.equal(new Set(m.salas.map((s) => s.y)).size, 5)
  assert.ok(m.salas.every((s, i) => i === 0 || s.y > m.salas[i - 1].y + m.salas[i - 1].h), 'de cima para baixo, sem sobreposição')
  assert.ok(m.largura < m.altura, 'mais alto que largo')
  assert.ok(m.salas.every((s) => s.x + s.w <= m.largura))
})

test('colunas pela largura: 1 no celular, 2 no Mac com os painéis abertos, 3 sem eles; nunca passa da largura', () => {
  assert.equal(colunasDoMapa(358), 1)
  assert.equal(colunasDoMapa(820), 2)
  assert.equal(colunasDoMapa(1200), 3)
  const m = layoutDoMapa(RIGS, 'comando', 820)
  assert.deepEqual(m.salas.map((s) => s.y === m.salas[0].y), [true, true, false, false, false])
  // Sem rolagem horizontal em largura nenhuma: salas e corredores cabem.
  for (let w = 300; w <= 1700; w += 37) {
    const k = layoutDoMapa(RIGS, 'comando', w)
    assert.equal(k.largura, w)
    for (const r of [...k.salas, ...k.corredores]) assert.ok(r.x >= 0 && r.x + r.w <= w + 1e-9, `largura ${w}`)
  }
})

test('o comando vai primeiro mesmo fora da ordem do catálogo; sem rig de comando, ninguém é marcado', () => {
  const m = layoutDoMapa(['dados', 'comando', 'gcp'], 'comando', 1200)
  assert.deepEqual(m.salas.map((s) => s.rig), ['comando', 'dados', 'gcp'])
  assert.ok(!layoutDoMapa(['dados', 'gcp'], null, 1200).salas.some((s) => s.comando))
})

test('portas na parede da esquerda: cada sala tem o corredor da coluna à esquerda, fora de qualquer sala', () => {
  for (const largura of [1200, 820, 358]) {
    const m = layoutDoMapa(RIGS, 'comando', largura)
    for (const s of m.salas) {
      assert.ok(s.corredorX < s.x, `corredor à esquerda de ${s.rig}`)
      assert.ok(!m.salas.some((o) => dentro({ x: s.corredorX, y: s.y + s.h / 2 }, o)), `corredor de ${s.rig} fora das salas`)
      assert.ok(m.corredores.some((c) => s.corredorX > c.x && s.corredorX < c.x + c.w && s.y >= c.y && s.y + s.h <= c.y + c.h + 1e-9), `piso do corredor de ${s.rig}`)
    }
    assert.ok(m.espinha > 0 && m.salas.every((s) => s.x > m.espinha), 'a espinha corre à esquerda das salas')
    assert.ok(m.salas.filter((s) => s.coluna === 0).every((s) => s.corredorX === m.espinha))
  }
})

test('lugares das cadeiras ficam dentro da sala, em ordem e sem empilhar; a mesa de papéis fica na sala', () => {
  const m = layoutDoMapa(RIGS, 'comando', 1200)
  const s = m.salas[1]
  const l = lugaresNaSala(s, 3)
  assert.equal(l.length, 3)
  assert.ok(l.every((p) => dentro(p, s)))
  assert.ok(l[0].x < l[1].x && l[1].x < l[2].x)
  assert.deepEqual(lugaresNaSala(s, 0), [])
  // No comando, a orquestradora fica à esquerda da mesa.
  const c = m.salas[0]
  const [orq] = lugaresNaSala(c, 1, true)
  const mesa = mesaNaSala(c)
  assert.ok(dentro(orq, c) && dentro({ x: mesa.x + mesa.w / 2, y: mesa.y + mesa.h / 2 }, c))
  assert.ok(orq.x < mesa.x)
})

test('rota da entrega: sai pela esquerda do comando, sobe ao corredor do alto, desce o da coluna e entra na altura da cadeira', () => {
  const m = layoutDoMapa(RIGS, 'comando', 1200)
  const c = m.salas[0], gcp = m.salas[2]
  const orq = lugaresNaSala(c, 1, true)[0], alvo = lugaresNaSala(gcp, 3)[0]
  const r = rotaDaEntrega(m, orq, 'gcp', alvo)!
  assert.deepEqual(r[0], orq)
  assert.deepEqual(r[1], { x: c.x, y: orq.y }, 'porta do comando na altura dela')
  assert.deepEqual(r[2], { x: m.espinha, y: orq.y })
  assert.ok(r.some((p) => p.y === m.alto && p.x === gcp.corredorX), 'passa pelo corredor do alto até a coluna do gcp')
  assert.deepEqual(r[r.length - 2], { x: gcp.x, y: alvo.y }, 'entra pela porta da linha')
  assert.deepEqual(r[r.length - 1], alvo)
  // Cada trecho é reto (horizontal ou vertical): nunca atravessa parede na diagonal.
  for (let i = 1; i < r.length - 1; i++) assert.ok(r[i].x === r[i + 1].x || r[i].y === r[i + 1].y, `trecho ${i}`)
  // Fora das salas, menos o primeiro e o último trecho (dentro do comando e dentro da linha da equipe).
  for (const p of r.slice(2, -2)) assert.ok(!m.salas.some((s) => dentro(p, s)), `ponto ${p.x},${p.y} fora das salas`)
})

test('rota para a mesma coluna desce só pela espinha, sem o corredor do alto; no celular toda entrega é assim', () => {
  const m = layoutDoMapa(RIGS, 'comando', 1200)
  const aws = m.salas[3]
  assert.equal(aws.coluna, 0)
  const r = rotaDaEntrega(m, { x: 100, y: 100 }, 'aws', lugaresNaSala(aws, 3)[1])!
  assert.ok(!r.some((p) => p.y === m.alto))
  assert.ok(r.filter((p) => p.x === m.espinha).length === 2)
  const cel = layoutDoMapa(RIGS, 'comando', 358)
  const r2 = rotaDaEntrega(cel, lugaresNaSala(cel.salas[0], 1, true)[0], 'dados', lugaresNaSala(cel.salas[1], 3)[0])!
  assert.ok(r2.filter((p) => p.x === cel.espinha).length === 2)
})

test('sem rota para o próprio comando, rig desconhecido ou mapa sem comando', () => {
  const m = layoutDoMapa(RIGS, 'comando', 1200)
  assert.equal(rotaDaEntrega(m, { x: 1, y: 1 }, 'comando', { x: 2, y: 2 }), null)
  assert.equal(rotaDaEntrega(m, { x: 1, y: 1 }, 'azure', { x: 2, y: 2 }), null)
  assert.equal(rotaDaEntrega(layoutDoMapa(['dados'], null, 1200), { x: 1, y: 1 }, 'dados', { x: 2, y: 2 }), null)
})

test('posição na rota anda pelos trechos na distância pedida e para nas pontas', () => {
  const r = [{ x: 0, y: 0 }, { x: 10, y: 0 }, { x: 10, y: 20 }]
  assert.equal(comprimento(r), 30)
  assert.deepEqual(posicaoNaRota(r, 0), { x: 0, y: 0 })
  assert.deepEqual(posicaoNaRota(r, 5), { x: 5, y: 0 })
  assert.deepEqual(posicaoNaRota(r, 15), { x: 10, y: 5 })
  assert.deepEqual(posicaoNaRota(r, 99), { x: 10, y: 20 })
  assert.deepEqual(posicaoNaRota(r, -3), { x: 0, y: 0 })
  assert.deepEqual(posicaoNaRota([{ x: 3, y: 4 }], 7), { x: 3, y: 4 })
})

const ev = (id: number, kind: string, text: string) => ({ id, ts: id, kind, task_id: null, sid: null, text })

test('entregas dos eventos: só "card #N entregue à cadeira X" do lote, depois do último visto, da mais antiga para a mais nova', () => {
  // O snapshot traz os eventos do mais novo para o mais antigo.
  const evs = [
    ev(9, 'lote', 'card #12 entregue à cadeira dev-gcp'),
    ev(8, 'card', 'card #12 entregue à cadeira dev-gcp'),
    ev(7, 'lote', 'card #11 enviado à revisor-dados para o parecer'),
    ev(6, 'lote', 'card #11 entregue à cadeira dev-dados'),
    ev(5, 'lote', 'card #10 entregue à cadeira pesquisador-dados'),
  ]
  const r = entregasNovas(evs, 5)
  assert.deepEqual(r.entregas, [{ evento: 6, card: 11, cadeira: 'dev-dados' }, { evento: 9, card: 12, cadeira: 'dev-gcp' }])
  assert.equal(r.visto, 9)
  assert.deepEqual(entregasNovas(evs, 9), { entregas: [], visto: 9 })
})

test('no primeiro snapshot nada anda: as entregas de antes da tela abrir só marcam o visto', () => {
  const evs = [ev(4, 'lote', 'card #3 entregue à cadeira dev-dados')]
  assert.deepEqual(entregasNovas(evs, null), { entregas: [], visto: 4 })
  assert.deepEqual(entregasNovas([], null), { entregas: [], visto: 0 })
  // Sem evento novo o visto não volta.
  assert.deepEqual(entregasNovas([], 4), { entregas: [], visto: 4 })
})

test('rig da cadeira pelo catálogo', () => {
  const rig = {
    erro: null, ociosidade_min: 15,
    rigs: [
      { nome: 'comando', modo: 'acme', pods: [{ nome: 'p', cadeiras: [{ nome: 'orquestradora' }] }] },
      { nome: 'gcp', modo: 'acme', pods: [{ nome: 'p', cadeiras: [{ nome: 'dev-gcp' }, { nome: 'revisor-gcp' }] }] },
    ],
  } as any
  assert.equal(rigDaCadeira(rig, 'dev-gcp'), 'gcp')
  assert.equal(rigDaCadeira(rig, 'orquestradora'), 'comando')
  assert.equal(rigDaCadeira(rig, 'faxineira'), null)
})

test('o texto da entrega que o mapa lê é o mesmo que o servidor grava (board::texto_entregue)', () => {
  const rs = readFileSync(new URL('../src-tauri/src/board.rs', import.meta.url), 'utf8')
  const m = rs.match(/pub fn texto_entregue\(card: i64, cadeira: &str\) -> String \{\s*format!\("([^"]*)"\)/)
  assert.ok(m, 'board::texto_entregue')
  const texto = m![1].replace('{card}', '42').replace('{cadeira}', 'dev-gcp')
  assert.deepEqual(entregasNovas([ev(2, 'lote', texto)], 1).entregas, [{ evento: 2, card: 42, cadeira: 'dev-gcp' }])
})

test('fila de passeios: um de cada vez, inclusive no destaque sem andar; o fim velho não solta o seguinte', async () => {
  const { filaDePasseios } = await import('../src/mapaRegras.ts')
  const inicios: string[] = []
  const fins: (() => void)[] = []
  const f = filaDePasseios<string>((x, fim) => { inicios.push(x); fins.push(fim) })
  f.chegam(['gcp'])
  f.chegam(['aws'])
  assert.deepEqual(inicios, ['gcp'], 'a segunda espera o destaque da primeira acabar')
  assert.equal(f.ocupada(), true)
  fins[0]()
  assert.deepEqual(inicios, ['gcp', 'aws'])
  fins[0]()
  assert.deepEqual(inicios, ['gcp', 'aws'], 'o timer velho não aborta nem solta o passeio em curso')
  assert.equal(f.ocupada(), true)
  fins[1]()
  assert.equal(f.ocupada(), false)
  f.chegam(['pessoal'])
  assert.deepEqual(inicios, ['gcp', 'aws', 'pessoal'])
  f.parar()
  fins[2]()
  f.chegam(['x'])
  assert.deepEqual(inicios, ['gcp', 'aws', 'pessoal'], 'parada (unmount), não começa mais nada')
})
