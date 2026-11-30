// V2.2 (fatia 16): a sala que cresce — uma linha por equipe e as "aguardando equipe", contra o Snapshot que o
// servidor da fatia 14 produz (`rig::snapshot`: `equipe`/`numero` no assento, `equipes` no rig; fixture em
// tests/fixtures/snapshot-equipes.json). Rodam com `npm test`.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import {
  alturaDaSala, baloesDaLinha, chegadaAoLado, contagemDeEquipes, entregasNovas, equipeDaEntrega, faixasDaSala, larguraDoBalao, layoutDoMapa,
  linhasDaSala, linhasDoAguardando, lugaresNaSala, ocupacaoDaSala, rotaDaEntrega, rotuloDaEquipe, rotuloDaLinha, rotuloDoAguardando, semOCardEmVoo,
  type Faixa, type LinhaDeEquipe,
} from '../src/mapaRegras.ts'
import { assentosDaEquipe, avatarDaCadeira, avatarDoAssento } from '../src/rigRegras.ts'

const FX = JSON.parse(readFileSync(new URL('./fixtures/snapshot-equipes.json', import.meta.url), 'utf8'))
const AGORA: number = FX.agora
const RIG = FX.rig
const CARDS = FX.cards
const rigDe = (r: any, nome: string) => r.rigs.find((x: any) => x.nome === nome)
const equipes = (ls: LinhaDeEquipe[]) => ls.filter((l): l is Extract<LinhaDeEquipe, { tipo: 'equipe' }> => l.tipo === 'equipe')

/** O snapshot de antes da fatia 14: sem `equipe`/`numero` nos assentos e sem `equipes` nos rigs. */
function semEquipes(rig: any) {
  const r = structuredClone(rig)
  delete r.equipes_por_rig; delete r.equipes_total
  for (const x of r.rigs) {
    delete x.equipes
    for (const p of x.pods) for (const c of p.cadeiras) for (const a of c.assentos) { delete a.equipe; delete a.numero }
  }
  return r
}
/** Snapshot de hoje de verdade: um assento por cadeira (o da equipe 1). */
function deHoje(rig: any) {
  const r = semEquipes(rig)
  for (const x of r.rigs) for (const p of x.pods) for (const c of p.cadeiras) c.assentos = c.assentos.slice(0, 1)
  return r
}

test('linhas da sala do dados: equipes 1, 2 e 3 por número, depois a #351 aguardando equipe', () => {
  const ls = linhasDaSala(rigDe(RIG, 'dados'), CARDS)
  assert.deepEqual(ls.map((l) => [l.tipo, l.tipo === 'equipe' ? l.n : null, l.pedido]), [
    ['equipe', 1, 340], ['equipe', 2, 344], ['equipe', 3, 347], ['aguardando', null, 351],
  ])
  const [e1, e2, e3] = equipes(ls)
  assert.equal(e2.titulo, 'Repontar job-de-carga para uma base Dados')
  assert.ok(equipes(ls).every((l) => !l.implicita))
  // Um assento por cadeira, na ordem do catálogo (dev, pesquisador, revisor), cada um da sua equipe.
  assert.deepEqual(e1.assentos.map((x) => x.cadeira.nome), ['dev-dados', 'pesquisador-dados', 'revisor-dados'])
  assert.deepEqual(e1.assentos.map((x) => x.assento?.sid), ['s-dn1', 's-pn1', 's-rn1'])
  assert.deepEqual(e2.assentos.map((x) => x.assento?.sid ?? null), ['s-dn2', 's-pn2', null])
  assert.deepEqual(e3.assentos.map((x) => x.assento?.card_em_maos ?? null), [355, null, null])
  const ag = ls[3]
  assert.ok(ag.tipo === 'aguardando' && ag.titulo === 'Notebook de despesas no Hub de KPIs' && ag.motivo === 'rig' && ag.desde === 1794495420000)
})

test('gcp e pessoal têm uma equipe; aws vazio vira a equipe 1 implícita, sem pedido e sem ninguém sentado', () => {
  assert.deepEqual(linhasDaSala(rigDe(RIG, 'gcp'), CARDS).map((l) => l.pedido), [342])
  assert.deepEqual(linhasDaSala(rigDe(RIG, 'pessoal'), CARDS).map((l) => l.pedido), [345])
  const [aws, ...resto] = linhasDaSala(rigDe(RIG, 'aws'), CARDS)
  assert.equal(resto.length, 0)
  assert.ok(aws.tipo === 'equipe')
  assert.equal(aws.n, 1)
  assert.equal(aws.pedido, null)
  assert.equal(aws.implicita, true)
  assert.equal(aws.assentos.length, 3)
  assert.ok(aws.assentos.every((x) => x.assento === null))
})

test('aguardando equipe por ordem de chegada, mesmo fora de ordem no snapshot; ausente vale []', () => {
  const dados = structuredClone(rigDe(RIG, 'dados'))
  dados.equipes = [
    ...dados.equipes.filter((e: any) => !e.aguardando),
    { numero: null, pedido: 360, titulo: 'b', aguardando: true, chegou: 30 },
    { numero: null, pedido: 351, titulo: 'a', aguardando: true, chegou: 10, motivo: 'total' },
  ]
  const ags = linhasDaSala(dados).filter((l) => l.tipo === 'aguardando')
  assert.deepEqual(ags.map((l) => l.pedido), [351, 360])
  assert.deepEqual(ags.map((l) => l.tipo === 'aguardando' && [l.desde, l.motivo]), [[10, 'total'], [30, undefined]])
  delete dados.equipes
  assert.equal(linhasDaSala(dados).filter((l) => l.tipo === 'aguardando').length, 0)
})

test('equipes fora de ordem nos assentos saem por número; a equipe 1 liberada não deixa linha fantasma', () => {
  const dados = structuredClone(rigDe(RIG, 'dados'))
  for (const c of dados.pods[0].cadeiras) c.assentos = c.assentos.slice(1).reverse()
  dados.equipes = dados.equipes.filter((e: any) => e.numero !== 1)
  assert.deepEqual(equipes(linhasDaSala(dados)).map((l) => l.n), [2, 3])
})

test('compatibilidade: sem equipes cada rig vira uma linha "equipe 1" implícita, com o avatar de hoje por cadeira', () => {
  for (const rig of [semEquipes(RIG), deHoje(RIG)]) {
    for (const r of rig.rigs) {
      const ls = linhasDaSala(r, CARDS)
      assert.equal(ls.length, 1, r.nome)
      const [l] = ls
      assert.ok(l.tipo === 'equipe' && l.n === 1 && l.implicita)
      for (const x of l.assentos) {
        assert.deepEqual(avatarDoAssento(x.cadeira, x.assento, rig.ociosidade_min, AGORA), avatarDaCadeira(x.cadeira, rig.ociosidade_min, AGORA), `${r.nome}/${x.cadeira.nome}`)
      }
    }
  }
  // O pedido sai do primeiro Assento.pedido da linha; o título, dos cards (sem cards, só "equipe 1").
  const [g] = linhasDaSala(rigDe(deHoje(RIG), 'gcp'), CARDS)
  assert.ok(g.tipo === 'equipe' && g.pedido === 342 && g.titulo === 'Consulta agendada atualiza_ofertas falhando')
  const [g2] = linhasDaSala(rigDe(deHoje(RIG), 'gcp'))
  assert.ok(g2.tipo === 'equipe' && g2.titulo === '')
  assert.equal(rotuloDaEquipe({ n: 1, pedido: null, titulo: '' }, 40), 'equipe 1')
})

test('snapshot misto (transição): assento sem equipe se junta à equipe 1 de verdade, sem duplicar a linha', () => {
  const gcp = structuredClone(rigDe(RIG, 'gcp'))
  delete gcp.pods[0].cadeiras[2].assentos[0].equipe; delete gcp.pods[0].cadeiras[2].assentos[0].numero
  const ls = linhasDaSala(gcp, CARDS)
  assert.equal(ls.length, 1)
  assert.ok(ls[0].tipo === 'equipe' && !ls[0].implicita && ls[0].pedido === 342)
  assert.deepEqual(ls[0].assentos.map((x) => x.assento?.sid), ['s-dg1', 's-pg1', 's-rg1'])
})

test('altura: uma equipe é 200 no Mac e 210 no celular; cada equipe e cada aguardando somam', () => {
  assert.equal(alturaDaSala(undefined, false), 200)
  assert.equal(alturaDaSala(undefined, true), 210)
  assert.equal(alturaDaSala({ equipes: 1, aguardando: 0 }, false), 200)
  assert.ok(alturaDaSala({ equipes: 2, aguardando: 0 }, false) > 200)
  assert.ok(alturaDaSala({ equipes: 3, aguardando: 1 }, false) > alturaDaSala({ equipes: 3, aguardando: 0 }, false))
  assert.deepEqual(ocupacaoDaSala(linhasDaSala(rigDe(RIG, 'dados'))), { equipes: 3, aguardando: 1 })
})

const RIGS = ['comando', 'dados', 'gcp', 'aws', 'pessoal']
const ocupacao = (rig: any) => Object.fromEntries(rig.rigs.map((r: any) => [r.nome, ocupacaoDaSala(linhasDaSala(r))]))

test('a sala do dados cresce sozinha: o comando não estica e gcp/aws empilham embaixo dele, à vista', () => {
  for (const w of [820, 1200]) {
    const antes = layoutDoMapa(RIGS, 'comando', w)
    const m = layoutDoMapa(RIGS, 'comando', w, ocupacao(RIG))
    const s = (mm: typeof m, r: string) => mm.salas.find((x) => x.rig === r)!
    assert.ok(s(m, 'dados').h > s(antes, 'dados').h)
    assert.equal(s(m, 'dados').h, alturaDaSala({ equipes: 3, aguardando: 1 }, false))
    // O comando e as salas de uma equipe ficam com a altura delas (não sobra chão vazio).
    assert.equal(s(m, 'comando').h, 200)
    for (const r of ['gcp', 'aws', 'pessoal']) assert.equal(s(m, r).h, 200, r)
    assert.ok(m.salas.every((a, i) => m.salas.slice(i + 1).every((b) => !(a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h))), 'nada se sobrepõe')
    assert.ok(m.salas.every((x) => x.y + x.h <= m.altura && x.x + x.w <= m.largura))
  }
  // Mac com os painéis (2 colunas): comando, gcp e aws na primeira coluna; dados e pessoal na segunda. Todas as
  // salas começam acima de 720 (a dobra do Mac), então o Patrick vê as equipes de cada rig sem rolar.
  const m = layoutDoMapa(RIGS, 'comando', 820, ocupacao(RIG))
  assert.deepEqual(m.salas.map((x) => [x.rig, x.coluna]), [['comando', 0], ['dados', 1], ['gcp', 0], ['aws', 0], ['pessoal', 1]])
  assert.ok(m.salas.every((x) => x.y < 720), m.salas.map((x) => `${x.rig}@${x.y}`).join(' '))
})

test('compatibilidade: sem equipes o layout é o de hoje, igual com ou sem a ocupação', () => {
  for (const w of [1200, 820, 358]) {
    assert.deepEqual(layoutDoMapa(RIGS, 'comando', w, ocupacao(semEquipes(RIG))), layoutDoMapa(RIGS, 'comando', w))
  }
  assert.ok(layoutDoMapa(RIGS, 'comando', 1200).salas.every((s) => s.h === 200))
  // Salas iguais: a grade de antes, linha por linha (3 colunas: comando, dados, gcp em cima; aws, pessoal embaixo).
  assert.deepEqual(layoutDoMapa(RIGS, 'comando', 1200).salas.map((s) => s.coluna), [0, 1, 2, 0, 1])
  assert.deepEqual(layoutDoMapa(RIGS, 'comando', 358).salas.map((s) => s.h), [190, 210, 210, 210, 210])
})

test('celular: salas empilhadas, a do dados mais alta, nada se sobrepõe e nada passa da largura', () => {
  const m = layoutDoMapa(RIGS, 'comando', 358, ocupacao(RIG))
  assert.equal(m.celular, true)
  assert.equal(new Set(m.salas.map((s) => s.x)).size, 1)
  const dados = m.salas[1]
  assert.equal(dados.h, alturaDaSala({ equipes: 3, aguardando: 1 }, true))
  assert.ok(m.salas.every((s, i) => i === 0 || s.y > m.salas[i - 1].y + m.salas[i - 1].h))
  assert.ok(m.salas.every((s) => s.x + s.w <= m.largura))
})

test('faixas: cada equipe numa fileira própria, de cima para baixo, dentro da sala; os aguardando embaixo delas', () => {
  for (const w of [1200, 358]) {
    const m = layoutDoMapa(RIGS, 'comando', w, ocupacao(RIG))
    const sala = m.salas.find((s) => s.rig === 'dados')!
    const fs = faixasDaSala(sala, linhasDaSala(rigDe(RIG, 'dados')), m.celular)
    assert.deepEqual(fs.map((f) => f.tipo), ['equipe', 'equipe', 'equipe', 'aguardando'])
    const eq = fs.filter((f) => f.tipo === 'equipe') as Extract<(typeof fs)[number], { tipo: 'equipe' }>[]
    for (const [i, f] of eq.entries()) {
      assert.equal(f.n, i + 1)
      assert.equal(f.lugares.length, 3)
      assert.ok(f.lugares.every((p) => p.x > sala.x && p.x < sala.x + sala.w && p.y > sala.y && p.y < sala.y + sala.h))
      assert.ok(f.lugares[0].x < f.lugares[1].x && f.lugares[1].x < f.lugares[2].x)
      if (i) assert.ok(f.tapete.y > eq[i - 1].tapete.y + eq[i - 1].tapete.h, 'tapetes não se sobrepõem')
    }
    const ag = fs[3]
    assert.ok(ag.tipo === 'aguardando' && ag.caixa.y > eq[2].tapete.y + eq[2].tapete.h && ag.caixa.y + ag.caixa.h <= sala.y + sala.h)
  }
})

test('entrega com " (equipe K)" no texto e sem ele; a equipe sai do evento quando vem', () => {
  const r = entregasNovas(FX.events, 9000)
  assert.deepEqual(r.entregas, [
    { evento: 9012, card: 355, cadeira: 'dev-dados', equipe: 3 },
    { evento: 9013, card: 353, cadeira: 'dev-dados' },
  ])
})

test('alvo do passeio = a linha da equipe do card: #355 pelo texto (3), #353 pelo pedido pai 344 (2)', () => {
  const dados = rigDe(RIG, 'dados')
  const [e355, e353] = entregasNovas(FX.events, 9000).entregas
  assert.equal(equipeDaEntrega(dados, e355, CARDS), 3)
  assert.equal(equipeDaEntrega(dados, e353, CARDS), 2)
  // Sem o card nos cards: o assento da cadeira com ele em mãos ou na fila; senão a 1.
  assert.equal(equipeDaEntrega(dados, { card: 354, cadeira: 'dev-dados' }, []), 2)
  assert.equal(equipeDaEntrega(dados, { card: 999, cadeira: 'dev-dados' }, []), 1)
  // Snapshot de hoje: tudo vai para a linha 1, como antes.
  assert.equal(equipeDaEntrega(rigDe(deHoje(RIG), 'dados'), e353, CARDS), 1)
})

test('a rota entra pela porta da linha da equipe 2 e para ao lado do revisor, sem cruzar a equipe 3', () => {
  for (const w of [820, 358]) {
    const m = layoutDoMapa(RIGS, 'comando', w, ocupacao(RIG))
    const sala = m.salas.find((s) => s.rig === 'dados')!
    const fs = faixasDaSala(sala, linhasDaSala(rigDe(RIG, 'dados')), m.celular) as Extract<Faixa, { tipo: 'equipe' }>[]
    const rq = fs[1].lugares[2]
    const fim = chegadaAoLado(rq)
    const r = rotaDaEntrega(m, lugaresNaSala(m.salas[0], 1, true)[0], 'dados', fim)!
    assert.deepEqual(r[r.length - 1], fim)
    // Para ao lado do avatar, na altura dele: não cobre o nome (embaixo) nem o rótulo (no alto da linha).
    assert.equal(fim.y, rq.y)
    assert.ok(rq.x - fim.x >= 41, 'não encosta no avatar')
    assert.ok(fim.x - fs[1].lugares[1].x > rq.x - fim.x && fim.x - fs[1].lugares[1].x >= 41 + 8, 'mais perto do revisor que do pesquisador, sem encostar nele')
    // Dentro da sala só anda na linha da equipe 2 (entra pela porta da esquerda na altura dela).
    const dentroDaSala = r.filter((p) => p.x >= sala.x && p.x <= sala.x + sala.w && p.y >= sala.y && p.y <= sala.y + sala.h)
    assert.ok(dentroDaSala.every((p) => p.y === rq.y), 'não cruza outra equipe')
  }
})

test('rótulo no alto da linha (antes dos balões e dos avatares) e tapetes com o mesmo vão entre si', () => {
  for (const w of [820, 358]) {
    const m = layoutDoMapa(RIGS, 'comando', w, ocupacao(RIG))
    const sala = m.salas.find((s) => s.rig === 'dados')!
    const fs = faixasDaSala(sala, linhasDaSala(rigDe(RIG, 'dados')), m.celular) as Extract<Faixa, { tipo: 'equipe' }>[]
    for (const f of fs.slice(0, 3)) {
      assert.ok(f.rotulo.y < f.titulo.y && f.titulo.y < f.lugares[0].y - 19 - 10 - 37, 'rótulo e título acima do balão de duas linhas')
      assert.ok(f.rotulo.y > f.tapete.y && f.lugares[0].y + 37 < f.tapete.y + f.tapete.h, 'tudo dentro do tapete')
    }
    const vaos = fs.slice(1, 3).map((f, i) => f.tapete.y - (fs[i].tapete.y + fs[i].tapete.h))
    assert.equal(new Set(vaos).size, 1)
    // A orquestradora cabe parada à esquerda do primeiro avatar, dentro da sala.
    assert.ok(chegadaAoLado(fs[0].lugares[0]).x - 22 > sala.x)
  }
})

test('balões: centrados quando cabem, afastados para os lados quando encostam, e só sobem sem saída', () => {
  // Cabem: cada um no seu avatar.
  assert.deepEqual(baloesDaLinha([{ x: 100, w: 60, linhas: 1 }, { x: 220, w: 60, linhas: 1 }], 0, 400), [{ esq: 70, sobe: 0 }, { esq: 190, sobe: 0 }])
  // Encostam (125 e 80 a 96px): afastam-se para os lados, sem subir, e o rabo continua sob o balão.
  const it = [{ x: 100, w: 125, linhas: 2 }, { x: 196, w: 80, linhas: 1 }]
  const b = baloesDaLinha(it, 0, 400)
  assert.ok(b.every((x) => x.sobe === 0))
  assert.ok(b[0].esq + 125 + 6 <= b[1].esq + 1e-9)
  assert.ok(b.every((x, i) => x.esq <= it[i].x - 12 && x.esq + it[i].w >= it[i].x + 12))
  // Presos na parede e sem espaço: o da direita sobe um degrau (mais 15 porque o vizinho tem duas linhas).
  const apertado = baloesDaLinha([{ x: 60, w: 125, linhas: 2 }, { x: 110, w: 125, linhas: 1 }], 0, 400)
  assert.equal(apertado[1].sobe, 27 + 15)
  // Avatar sem balão não conta; nunca passa das paredes.
  const c = baloesDaLinha([{ x: 10, w: 90, linhas: 1 }, { x: 200, w: 0, linhas: 0 }, { x: 390, w: 90, linhas: 1 }], 0, 400)
  assert.ok(c[0].esq >= 0 && c[2].esq + 90 <= 400)
  // Fixture: equipe 2 do dados (com o #357 entregue ao revisor), no Mac e no celular: os três balões lado a lado, sem subir.
  // No celular estreito (330) não cabem: o do meio sobe, mas fica abaixo do título da equipe.
  for (const w of [820, 358, 330]) {
    const m = layoutDoMapa(RIGS, 'comando', w, ocupacao(RIG))
    const sala = m.salas.find((s) => s.rig === 'dados')!
    const f = (faixasDaSala(sala, linhasDaSala(rigDe(RIG, 'dados')), m.celular) as Extract<Faixa, { tipo: 'equipe' }>[])[1]
    const ls = [['escrevendo #353', '#354 aguarda #353'], ['lendo #352'], ['parecer #357']]
    const r = baloesDaLinha(f.lugares.map((p, i) => ({ x: p.x, w: larguraDoBalao(ls[i]), linhas: ls[i].length })), sala.x + 6, sala.x + sala.w - 6)
    if (w >= 358) assert.ok(r.every((x) => x.sobe === 0), `largura ${w}`)
    for (const [i, x] of r.entries()) assert.ok(f.lugares[i].y - 19 - 10 - (ls[i].length * 15 + 7) - x.sobe > f.titulo.y + 4, `largura ${w}: balão ${i} abaixo do título`)
  }
})

test('rótulo da linha: duas linhas com o título inteiro no <title>; sala vazia diz "sem equipe" (bate com 0/3)', () => {
  const [, e2] = equipes(linhasDaSala(rigDe(RIG, 'dados'), CARDS))
  const r = rotuloDaLinha(e2, 30)
  assert.deepEqual([r.n, r.pedido], ['equipe 2', '#344'])
  assert.equal(r.titulo.length, 30)
  assert.equal(r.completo, 'equipe 2 · #344 · Repontar job-de-carga para uma base Dados')
  // No celular o título tem a linha dele inteira: "Repontar job-de-carga para uma base Dados" (41) cabe em 45.
  assert.equal(rotuloDaLinha(e2, 45).titulo, 'Repontar job-de-carga para uma base Dados')
  const [aws] = equipes(linhasDaSala(rigDe(RIG, 'aws'), CARDS))
  assert.equal(rotuloDaLinha(aws, 40).n, 'sem equipe')
  assert.equal(contagemDeEquipes(linhasDaSala(rigDe(RIG, 'aws'))), '0/3 equipes')
  // Snapshot de hoje (sem equipes, com gente sentada) continua "equipe 1".
  const [g] = equipes(linhasDaSala(rigDe(deHoje(RIG), 'gcp'), CARDS))
  assert.equal(rotuloDaLinha(g, 40).n, 'equipe 1')
  const ag = linhasDaSala(rigDe(RIG, 'dados'))[3] as Extract<LinhaDeEquipe, { tipo: 'aguardando' }>
  assert.deepEqual(linhasDoAguardando(ag, AGORA, 60), ['aguardando equipe · #351 · teto do rig · há 3 min', 'Notebook de despesas no Hub de KPIs'])
  // Estreito (celular): o motivo desce para a linha do título, que é cortada para ele caber.
  const [c1, c2] = linhasDoAguardando(ag, AGORA, 42)
  assert.equal(c1, 'aguardando equipe · #351 · há 3 min')
  assert.ok(c2.endsWith(' · teto do rig') && c2.length <= 42 && c2.startsWith('Notebook de despesa'))
})

test('o balão do card em voo só aparece quando a orquestradora chega', () => {
  assert.deepEqual(semOCardEmVoo(['parecer #357', '#358 aguarda #357', 'lendo #3570'], 357), ['lendo #3570'])
  assert.deepEqual(semOCardEmVoo(['parecer #357'], null), ['parecer #357'])
})

test('dev-dados da equipe 2: esperando você, com "escrevendo #353" e "#354 aguarda #353"', () => {
  const [, e2] = equipes(linhasDaSala(rigDe(RIG, 'dados'), CARDS))
  const dev = e2.assentos[0]
  const av = avatarDoAssento(dev.cadeira, dev.assento, RIG.ociosidade_min, AGORA)
  assert.equal(av.estado, 'esperando')
  assert.deepEqual(av.baloes, ['escrevendo #353', '#354 aguarda #353'])
  assert.equal(av.fila, 1)
})

test('rótulos: equipe cortada para caber, aguardando com motivo e minutos, contagem "N/3 equipes"', () => {
  const [e2] = equipes(linhasDaSala(rigDe(RIG, 'dados'))).slice(1)
  assert.equal(rotuloDaEquipe(e2, 100), 'equipe 2 · #344 · Repontar job-de-carga para uma base Dados')
  const curto = rotuloDaEquipe(e2, 30)
  assert.equal(curto.length, 30)
  assert.ok(curto.startsWith('equipe 2 · #344 · ') && curto.endsWith('…'))
  const ag = linhasDaSala(rigDe(RIG, 'dados'))[3] as Extract<LinhaDeEquipe, { tipo: 'aguardando' }>
  const t = rotuloDoAguardando(ag, AGORA, 200)
  assert.equal(t, 'aguardando equipe · #351 · Notebook de despesas no Hub de KPIs · teto do rig · há 3 min')
  // Sem espaço sai o título, depois o motivo, depois "equipe"; nunca passa do pedido.
  assert.equal(rotuloDoAguardando(ag, AGORA, 50), 'aguardando equipe · #351 · teto do rig · há 3 min')
  assert.equal(rotuloDoAguardando(ag, AGORA, 40), 'aguardando equipe · #351 · há 3 min')
  assert.equal(rotuloDoAguardando(ag, AGORA, 30), 'aguardando #351 · há 3 min')
  for (const max of [36, 45, 60, 80]) assert.ok(rotuloDoAguardando(ag, AGORA, max).length <= max, `cabe em ${max}`)
  assert.equal(contagemDeEquipes(linhasDaSala(rigDe(RIG, 'dados')), RIG.equipes_por_rig), '3/3 equipes')
  assert.equal(contagemDeEquipes(linhasDaSala(rigDe(RIG, 'gcp'))), '1/3 equipe')
  assert.equal(contagemDeEquipes(linhasDaSala(rigDe(RIG, 'aws'))), '0/3 equipes')
})

test('painel da cadeira: o clique na linha escolhe o assento da equipe; sem equipe, todos como antes', () => {
  const dev = rigDe(RIG, 'dados').pods[0].cadeiras[0]
  assert.deepEqual(assentosDaEquipe(dev, 2).map((a: any) => a.sid), ['s-dn2'])
  assert.equal(assentosDaEquipe(dev, null).length, 3)
  assert.equal(assentosDaEquipe(dev, 7).length, 3, 'equipe que não existe nesta cadeira cai em todos')
  const hoje = rigDe(deHoje(RIG), 'dados').pods[0].cadeiras[0]
  assert.deepEqual(assentosDaEquipe(hoje, 1), hoje.assentos)
})

test('avulsa da orquestradora (equipe 0, sem número) divide a linha 1 com a equipe 1; o painel mostra as duas', () => {
  const gcp = structuredClone(rigDe(RIG, 'gcp'))
  const dev = gcp.pods[0].cadeiras[0]
  dev.assentos.unshift({ pessoal: false, sid: null, status: 'vazia', card_em_maos: null, pedido: null, fila: [], aguardando: [], equipe: 0, numero: null })
  const ls = linhasDaSala(gcp, CARDS)
  assert.equal(ls.length, 1)
  assert.ok(ls[0].tipo === 'equipe' && ls[0].n === 1 && ls[0].pedido === 342 && ls[0].titulo === 'Consulta agendada atualiza_ofertas falhando')
  // Na linha vai o sentado (o da equipe 1), não a avulsa vazia.
  assert.equal(ls[0].assentos[0].assento?.sid, 's-dg1')
  assert.deepEqual(assentosDaEquipe(dev, 1).map((a: any) => a.equipe), [0, 342])
})
