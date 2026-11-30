import type { Assento, CadeiraSnap, Card, Ev, MotivoDaEspera, RigDoSnap, RigSnap } from './api'

/**
 * Regras do mapa de salas (fatia 10): a aba Rig vista de cima, uma sala por rig. Coordenadas em unidades do
 * `viewBox` do SVG (1 unidade = 1 px). Puras: rodam com `npm test`.
 *
 * Planta (V2.2): as salas ficam em 1 a 3 colunas (pela largura), a do comando no topo da primeira; cada sala
 * nova entra na coluna mais baixa, então uma sala alta não estica as vizinhas. À esquerda de cada coluna corre
 * um corredor (o da primeira é a espinha) e, no Mac, um corredor no alto liga as colunas. As portas ficam na
 * parede da esquerda, uma por linha de equipe: a orquestradora entra direto na linha da equipe, sem cruzar as
 * outras.
 */

export type Ponto = { x: number; y: number }
export type Retangulo = { x: number; y: number; w: number; h: number }
export type Sala = Retangulo & {
  rig: string
  /** A sala da orquestradora (rig de comando), onde fica a mesa de papéis. */
  comando: boolean
  /** Coluna da planta (0 = a da espinha). */
  coluna: number
  /** x do corredor que corre à esquerda da sala (a espinha, na coluna 0): as portas dão para ele. */
  corredorX: number
}
export type Mapa = {
  largura: number; altura: number; espinha: number; salas: Sala[]; corredores: Retangulo[]; celular: boolean
  /** y do corredor do alto, que liga as colunas (só com mais de uma coluna). */
  alto: number
}

/** V2.2: quantas linhas a sala de um rig tem — equipes sentadas e pedidos "aguardando equipe". */
export type Ocupacao = { equipes: number; aguardando: number }

/** Cabeçalho da sala (nome do rig), altura de cada linha de equipe e de cada "aguardando equipe" (duas linhas de texto). */
export const CABECALHO = { mac: 30, celular: 24 }
export const LINHA_EQUIPE = { mac: 170, celular: 186 }
export const LINHA_AGUARDANDO = 44
/** Altura da sala do comando (orquestradora e mesa de papéis): não cresce com as equipes dos rigs. */
export const ALTURA_COMANDO = { mac: 200, celular: 190 }

/**
 * Altura da sala pelas linhas dela (V2.2: a sala cresce). Com uma equipe e ninguém aguardando, 200 no Mac e
 * 210 no celular.
 */
export function alturaDaSala(o: Ocupacao | undefined, celular: boolean): number {
  const eq = Math.max(1, o?.equipes ?? 1), ag = Math.max(0, o?.aguardando ?? 0)
  const k = celular ? 'celular' : 'mac'
  return CABECALHO[k] + eq * LINHA_EQUIPE[k] + (ag ? ag * LINHA_AGUARDANDO + 10 : 0)
}

/** Colunas da planta pela largura disponível: uma no celular, duas no Mac com os painéis abertos, três sem eles. */
export const colunasDoMapa = (largura: number) => (largura < 600 ? 1 : largura < 1100 ? 2 : 3)

/**
 * Planta do mapa na largura da tela (1 unidade = 1 px, para o texto não encolher): o rig de comando vai primeiro,
 * no topo da primeira coluna (é de onde a orquestradora sai); os outros, na ordem do catálogo, cada um na coluna
 * que está mais baixa (empate: a da esquerda). Sem equipes (salas iguais) é a grade de antes, linha por linha.
 */
export function layoutDoMapa(rigs: string[], comando: string | null, largura: number, ocupacao: Record<string, Ocupacao> = {}): Mapa {
  const colunas = colunasDoMapa(largura)
  const celular = colunas === 1
  const k = celular ? 'celular' : 'mac'
  const corredorH = celular ? 40 : 46, espinhaW = celular ? 28 : 40, margem = celular ? 8 : 12, vao = 14
  const faixa = corredorH - 16
  const ordem = comando && rigs.includes(comando) ? [comando, ...rigs.filter((r) => r !== comando)] : rigs
  // Entre as colunas corre um corredor da largura da espinha.
  const salaW = (largura - espinhaW - margem - (colunas - 1) * espinhaW) / colunas
  const alto = margem + corredorH / 2
  const topo = celular ? margem : margem + corredorH
  const fundo: number[] = Array(colunas).fill(topo)
  const salas: Sala[] = ordem.map((rig) => {
    const h = rig === comando ? ALTURA_COMANDO[k] : alturaDaSala(ocupacao[rig], celular)
    const col = fundo.reduce((m, f, i) => (f < fundo[m] - 1e-6 ? i : m), 0)
    const x = espinhaW + col * (salaW + espinhaW), y = fundo[col]
    fundo[col] = y + h + vao
    return { rig, comando: rig === comando, coluna: col, corredorX: col === 0 ? espinhaW / 2 : x - espinhaW / 2, x, y, w: salaW, h }
  })
  const altura = Math.max(...fundo) - vao + margem
  // Piso dos corredores: a espinha e um à esquerda de cada outra coluna, até a última sala dela; no Mac, o do alto.
  const corredores: Retangulo[] = Array.from({ length: colunas }, (_, c) => {
    const cx = c === 0 ? espinhaW / 2 : espinhaW + c * (salaW + espinhaW) - espinhaW / 2
    const y0 = celular ? margem : alto - faixa / 2
    return { x: cx - faixa / 2, y: y0, w: faixa, h: Math.max(faixa, fundo[c] - vao - y0) }
  })
  if (!celular) {
    const ultima = corredores[colunas - 1]
    corredores.push({ x: corredores[0].x, y: alto - faixa / 2, w: ultima.x + faixa - corredores[0].x, h: faixa })
  }
  return { largura, altura, espinha: espinhaW / 2, salas, corredores, celular, alto }
}

/**
 * Lugar de cada cadeira na sala, numa fileira a 55% da altura, espaçados por igual. No comando os lugares
 * ficam na metade da esquerda: a da direita é da mesa de papéis.
 */
export function lugaresNaSala(sala: Retangulo, n: number, comando = false): Ponto[] {
  const vao = comando ? sala.w * 0.5 : sala.w
  return Array.from({ length: n }, (_, i) => ({ x: sala.x + ((i + 1) * vao) / (n + 1), y: sala.y + sala.h * 0.55 }))
}

/** A mesa de papéis, na metade da direita da sala do comando. */
export const mesaNaSala = (sala: Retangulo): Retangulo => ({ x: sala.x + sala.w * 0.56, y: sala.y + sala.h * 0.22, w: sala.w * 0.36, h: sala.h * 0.46 })

/** Quanto à esquerda do avatar a orquestradora para quando entrega o card (raio dela + o do avatar + folga). */
export const VISITA = 46

/** Onde a orquestradora para ao entregar: ao lado esquerdo do avatar, na altura dele (não cobre nome nem rótulo). */
export const chegadaAoLado = (avatar: Ponto): Ponto => ({ x: avatar.x - VISITA, y: avatar.y })

/**
 * Caminho da orquestradora quando um card é entregue: sai do lugar dela pela porta da esquerda do comando, desce
 * ou sobe pelo corredor da coluna (pelo corredor do alto, quando a sala está em outra coluna), entra pela porta da
 * linha da equipe (na parede da esquerda, na altura de `chegada`) e anda pela linha até `chegada`. A volta é o
 * mesmo caminho ao contrário. Null quando não há para onde ir (rig desconhecido, o próprio comando, sem comando).
 */
export function rotaDaEntrega(m: Mapa, orq: Ponto, rig: string, chegada: Ponto): Ponto[] | null {
  const c = m.salas.find((s) => s.comando)
  const a = m.salas.find((s) => s.rig === rig)
  if (!c || !a || a === c) return null
  const r: Ponto[] = [orq, { x: c.x, y: orq.y }, { x: c.corredorX, y: orq.y }]
  if (a.corredorX !== c.corredorX) r.push({ x: c.corredorX, y: m.alto }, { x: a.corredorX, y: m.alto })
  r.push({ x: a.corredorX, y: chegada.y }, { x: a.x, y: chegada.y }, chegada)
  return r
}

const dist = (a: Ponto, b: Ponto) => Math.hypot(b.x - a.x, b.y - a.y)

/** Comprimento do caminho. */
export const comprimento = (r: Ponto[]) => r.slice(1).reduce((t, p, i) => t + dist(r[i], p), 0)

/** Onde está quem andou `d` pelo caminho (preso às pontas). */
export function posicaoNaRota(r: Ponto[], d: number): Ponto {
  if (d <= 0 || r.length < 2) return r[0]
  let resta = d
  for (let i = 1; i < r.length; i++) {
    const t = dist(r[i - 1], r[i])
    if (resta <= t) {
      const f = t ? resta / t : 0
      return { x: r[i - 1].x + (r[i].x - r[i - 1].x) * f, y: r[i - 1].y + (r[i].y - r[i - 1].y) * f }
    }
    resta -= t
  }
  return r[r.length - 1]
}

export type Entrega = { evento: number; card: number; cadeira: string; equipe?: number }

/**
 * Texto do evento "lote" gravado quando um card é entregue a uma cadeira (`board::texto_entregue`). V2.2: o motor
 * pode acrescentar " (equipe K)"; sem ele, a equipe sai do card (`equipeDaEntrega`).
 */
const ENTREGUE = /^card #(\d+) entregue à cadeira (\S+)(?: \(equipe (\d+)\))?$/

/**
 * Entregas que chegaram desde o último evento visto, da mais antiga para a mais nova (o snapshot traz os
 * eventos do mais novo para o mais antigo). Com `visto` null (a tela acabou de abrir), nada anda: as entregas
 * de antes só marcam o visto.
 */
export function entregasNovas(events: Ev[], visto: number | null): { entregas: Entrega[]; visto: number } {
  const max = events.reduce((m, e) => Math.max(m, e.id), visto ?? 0)
  if (visto == null) return { entregas: [], visto: max }
  const entregas = events
    .filter((e) => e.id > visto && e.kind === 'lote')
    .flatMap((e) => {
      const m = ENTREGUE.exec(e.text)
      if (!m) return []
      const x: Entrega = { evento: e.id, card: Number(m[1]), cadeira: m[2] }
      if (m[3]) x.equipe = Number(m[3])
      return [x]
    })
    .sort((a, b) => a.evento - b.evento)
  return { entregas, visto: max }
}

/** Rig em que a cadeira está no catálogo. */
export function rigDaCadeira(rig: RigSnap, cadeira: string): string | null {
  return rig.rigs.find((r) => r.pods.some((p) => p.cadeiras.some((c) => c.nome === cadeira)))?.nome ?? null
}

/**
 * Fila dos passeios da orquestradora: um de cada vez, no passeio andando e no destaque sem andar (menos
 * movimento, ou cadeira fora do mapa). `iniciar` recebe o item e o `fim` dele; só o `fim` do item em curso
 * solta o seguinte (o timer de um destaque antigo não aborta o passeio novo). `parar` (unmount) esvazia.
 */
export function filaDePasseios<T>(iniciar: (item: T, fim: () => void) => void) {
  const fila: T[] = []
  let atual = 0
  let ocupada = false
  let parada = false
  const proxima = () => {
    const item = fila.shift()
    if (item === undefined || parada) { ocupada = false; return }
    ocupada = true
    const meu = ++atual
    iniciar(item, () => { if (meu === atual && !parada) proxima() })
  }
  return {
    chegam(itens: T[]) { if (parada) return; fila.push(...itens); if (!ocupada) proxima() },
    ocupada: () => ocupada,
    pendentes: () => fila.length,
    parar() { parada = true; fila.length = 0; ocupada = false; atual++ },
  }
}

// ---------------------------------------------------------------------------------------------------------
// V2.2 — sala que cresce: uma linha por equipe (dev, pesquisador, revisor e QA do pedido) e as "aguardando equipe".
// ---------------------------------------------------------------------------------------------------------

export type AssentoNaLinha = { cadeira: CadeiraSnap; assento: Assento | null }
export type LinhaDeEquipe =
  | { tipo: 'equipe'; n: number; pedido: number | null; titulo: string; implicita: boolean; assentos: AssentoNaLinha[] }
  | { tipo: 'aguardando'; pedido: number; titulo: string; desde: number; motivo?: MotivoDaEspera; erro?: string }

/** Linha do assento na sala: o número da equipe (fatia 14); sem número (avulsa ou snapshot de antes das equipes) é a 1. */
const nDoAssento = (a: Assento) => a.numero ?? 1
/** O assento-placeholder que o motor manda na cadeira sem nenhuma equipe (`equipe: null`): não é gente sentada. */
const ehPlaceholder = (a: Assento) => a.equipe === null
/** Texto do motivo de quem aguarda equipe, como sai no rótulo (vazio sem motivo). */
const textoDoMotivo = (m?: MotivoDaEspera) => m === 'rig' ? ' · teto do rig' : m === 'total' ? ' · teto total' : m === 'worktree' ? ' · worktree falhou' : ''

/**
 * Linhas da sala do rig: as equipes por número crescente, depois os pedidos "aguardando equipe" por ordem de
 * chegada. Nunca vazia: rig sem assento nenhum (ou snapshot de antes das equipes) tem a equipe 1 implícita.
 * Assento sem `numero` (a avulsa da orquestradora, ou snapshot de antes das equipes) conta como da equipe 1
 * (junta-se à equipe 1 de verdade, se houver). O pedido e o título da linha vêm de `rig.equipes` (a sentada com
 * aquele número); as "aguardando equipe" são as de `rig.equipes` sem número. Em cada linha, um assento por cadeira
 * não-orquestradora, na ordem do catálogo; com mais de um (pessoal e Acme, ou a avulsa), o sentado, senão o
 * primeiro — o mesmo que `avatarDaCadeira` escolhe.
 */
export function linhasDaSala(rig: RigDoSnap, cards: Pick<Card, 'id' | 'title'>[] = []): LinhaDeEquipe[] {
  const cadeiras = rig.pods.flatMap((p) => p.cadeiras).filter((c) => c.papel !== 'orquestradora')
  const todos = cadeiras.flatMap((c) => c.assentos).filter((a) => !ehPlaceholder(a))
  const ns = [...new Set(todos.map(nDoAssento))].sort((a, b) => a - b)
  const equipes: LinhaDeEquipe[] = (ns.length ? ns : [1]).map((n) => {
    const assentos = cadeiras.map((cadeira) => {
      const da = cadeira.assentos.filter((a) => !ehPlaceholder(a) && nDoAssento(a) === n)
      return { cadeira, assento: da.find((a) => a.sid) ?? da[0] ?? null }
    })
    const ref = (rig.equipes ?? []).find((e) => !e.aguardando && e.numero === n) ?? null
    const pedido = ref?.pedido ?? assentos.find((x) => x.assento?.pedido != null)?.assento?.pedido ?? null
    const titulo = ref?.titulo || (pedido != null ? cards.find((c) => c.id === pedido)?.title ?? '' : '')
    return { tipo: 'equipe', n, pedido, titulo, implicita: !ref, assentos }
  })
  const aguardando: LinhaDeEquipe[] = (rig.equipes ?? [])
    .filter((e) => e.aguardando)
    .sort((a, b) => a.chegou - b.chegou)
    .map((a) => ({ tipo: 'aguardando', pedido: a.pedido, titulo: a.titulo, desde: a.chegou, ...(a.motivo ? { motivo: a.motivo } : {}), ...(a.erro ? { erro: a.erro } : {}) }))
  return [...equipes, ...aguardando]
}

/** Ocupação da sala (para `layoutDoMapa`): quantas linhas de equipe e de "aguardando equipe". */
export function ocupacaoDaSala(linhas: LinhaDeEquipe[]): Ocupacao {
  return { equipes: linhas.filter((l) => l.tipo === 'equipe').length, aguardando: linhas.filter((l) => l.tipo === 'aguardando').length }
}

/**
 * Linha (número da equipe) que recebeu o card entregue: a do evento, se o motor a escreveu; senão a equipe do
 * pedido pai do card; senão a do assento da cadeira com o card em mãos ou na fila; senão a 1 (o de antes).
 */
export function equipeDaEntrega(rig: RigDoSnap, e: { card: number; cadeira: string; equipe?: number }, cards: Pick<Card, 'id' | 'title' | 'pai_id'>[]): number {
  if (e.equipe != null) return e.equipe
  const linhas = linhasDaSala(rig, cards).filter((l): l is Extract<LinhaDeEquipe, { tipo: 'equipe' }> => l.tipo === 'equipe')
  const pai = cards.find((c) => c.id === e.card)?.pai_id
  const doPai = pai != null ? linhas.find((l) => l.pedido === pai) : undefined
  if (doPai) return doPai.n
  const cadeira = rig.pods.flatMap((p) => p.cadeiras).find((c) => c.nome === e.cadeira)
  const comCard = cadeira?.assentos.find((a) => a.card_em_maos === e.card || a.fila.includes(e.card))
  return comCard ? nDoAssento(comCard) : 1
}

/** Faixa de uma linha na sala: equipe (tapete, rótulo de duas linhas no alto, lugares das cadeiras) ou "aguardando equipe". */
export type Faixa =
  | { tipo: 'equipe'; n: number; topo: number; tapete: Retangulo; lugares: Ponto[]; rotulo: Ponto; titulo: Ponto }
  | { tipo: 'aguardando'; pedido: number; caixa: Retangulo }

/** Margens da fileira de avatares: à esquerda cabe a orquestradora parada ao lado do primeiro (`VISITA`). */
const MARGEM_AVATAR = { esq: 72, dir: 56 }

/**
 * Onde cada linha fica dentro da sala (já com a altura de `layoutDoMapa`), de cima para baixo: cada equipe num
 * tapete com o rótulo no alto ("EQUIPE N · #pedido" e, embaixo, o título), depois os balões e a fileira de
 * avatares, para quem lê de cima para baixo ver primeiro de que equipe é aquilo; as "aguardando equipe" em
 * seguida, uma caixa de duas linhas por pedido.
 */
export function faixasDaSala(sala: Retangulo, linhas: LinhaDeEquipe[], celular: boolean): Faixa[] {
  const k = celular ? 'celular' : 'mac'
  const cab = CABECALHO[k], lh = LINHA_EQUIPE[k]
  // Rótulo nas linhas 20 e 35; os balões (até duas linhas) entre o rótulo e o avatar. No celular os balões
  // não cabem lado a lado tantas vezes: a linha é mais alta para o que sobe não cobrir o título.
  const avatarY = celular ? 133 : 115
  let i = 0, j = 0
  const nEq = linhas.filter((l) => l.tipo === 'equipe').length
  return linhas.map((l) => {
    if (l.tipo === 'equipe') {
      const topo = sala.y + cab + i++ * lh
      const n = l.assentos.length
      const ini = sala.x + MARGEM_AVATAR.esq, fim = sala.x + sala.w - MARGEM_AVATAR.dir
      const lugares = Array.from({ length: n }, (_, c) => ({ x: n === 1 ? sala.x + sala.w / 2 : ini + (c * (fim - ini)) / (n - 1), y: topo + avatarY }))
      const tapete = { x: sala.x + 16, y: topo + 4, w: sala.w - 32, h: lh - 14 }
      return { tipo: 'equipe', n: l.n, topo, tapete, lugares, rotulo: { x: tapete.x + 12, y: topo + 20 }, titulo: { x: tapete.x + 12, y: topo + 35 } }
    }
    const y = sala.y + cab + nEq * lh + 2 + j++ * LINHA_AGUARDANDO
    return { tipo: 'aguardando', pedido: l.pedido, caixa: { x: sala.x + 16, y, w: sala.w - 32, h: LINHA_AGUARDANDO - 6 } }
  })
}

/** Corta o texto em `max` caracteres com reticências. */
export const cortar = (t: string, max: number) => (t.length <= max ? t : t.slice(0, Math.max(0, max - 1)).trimEnd() + '…')

/**
 * Selo "alto risco" da linha da equipe na sala (fatia 17): o pedido tem card de alto risco ainda aberto (fora de
 * Feito, não arquivado). O motivo leva o número do card ("#10 deploy em produção"), o primeiro deles.
 */
export function riscoDaEquipe(pedido: number | null, cards: Pick<Card, 'id' | 'pai_id' | 'status' | 'arquivado' | 'risco' | 'risco_motivo'>[]): { texto: 'alto risco'; motivo: string } | null {
  if (pedido == null) return null
  const altos = cards.filter((c) => c.pai_id === pedido && c.risco === 'alto' && c.status !== 'feito' && !c.arquivado).sort((a, b) => a.id - b.id)
  return altos.length ? { texto: 'alto risco', motivo: `#${altos[0].id} ${(altos[0].risco_motivo ?? '').trim()}`.trim() } : null
}

/** Largura estimada do selo "⚠ ALTO RISCO" (10px, negrito, maiúsculo, letter-spacing 1px). */
export const LARGURA_DO_SELO = 90

/**
 * Onde o selo "alto risco" cabe na linha da equipe (fatia 17): à direita do rótulo "EQUIPE N · #pedido" se os
 * dois cabem em `largura` (px úteis do tapete), e o título fica com a largura toda; senão o selo desce para a
 * linha do título, que perde a largura dele. `ch` = px por caractere do título.
 */
export function seloNaEquipe(l: Extract<LinhaDeEquipe, { tipo: 'equipe' }>, largura: number, ch: number): { linha: 'rotulo' | 'titulo'; maxTitulo: number } {
  const r = rotuloDaLinha(l, Infinity)
  // EQUIPE N: 10.5px maiúsculo com letter-spacing (~7.4px/car.); " · #pedido": 11px seminegrito (~6.4px/car.).
  const rotulo = r.n.length * 7.4 + (r.pedido ? (r.pedido.length + 3) * 6.4 : 0)
  const cheio = Math.floor(largura / ch)
  return rotulo + 8 + LARGURA_DO_SELO <= largura
    ? { linha: 'rotulo', maxTitulo: cheio }
    : { linha: 'titulo', maxTitulo: Math.floor((largura - LARGURA_DO_SELO - 8) / ch) }
}

/** Rótulo da linha de equipe: "equipe N · #pedido · título", cortado para caber (`max` caracteres). */
export function rotuloDaEquipe(l: { n: number; pedido: number | null; titulo: string }, max: number): string {
  const base = `equipe ${l.n}` + (l.pedido != null ? ` · #${l.pedido}` : '')
  return l.titulo ? cortar(`${base} · ${l.titulo}`, Math.max(base.length, max)) : base
}

/** Rótulo da linha "aguardando equipe": o pedido, o título, o motivo (teto do rig, total ou worktree que falhou) e há quanto tempo. */
export function rotuloDoAguardando(l: { pedido: number; titulo: string; desde: number; motivo?: MotivoDaEspera }, agora: number, max: number): string {
  const min = Math.max(0, Math.floor((agora - l.desde) / 60_000))
  const motivo = textoDoMotivo(l.motivo)
  // Sem espaço, sai primeiro o título, depois o motivo, e por fim "equipe" ("aguardando #351 · há 3 min").
  for (const [ini, fim] of [[`aguardando equipe · #${l.pedido}`, `${motivo} · há ${min} min`], [`aguardando equipe · #${l.pedido}`, ` · há ${min} min`]]) {
    const sobra = max - ini.length - fim.length
    if (sobra >= 0) return ini + (l.titulo && sobra > 6 ? cortar(` · ${l.titulo}`, sobra) : '') + fim
  }
  return `aguardando #${l.pedido} · há ${min} min`
}

/** "2/3 equipes" do cabeçalho da sala (teto do rig.yaml; padrão 3). */
export const contagemDeEquipes = (linhas: LinhaDeEquipe[], teto = 3) => {
  const n = linhas.filter((l) => l.tipo === 'equipe' && !(l.implicita && l.assentos.every((x) => !x.assento))).length
  return `${n}/${teto} ${n === 1 ? 'equipe' : 'equipes'}`
}

/**
 * Rótulo de duas linhas da equipe: no alto "EQUIPE N · #pedido", embaixo o título (cortado em `max`, com o
 * texto inteiro em `completo` para o <title>). Sala sem ninguém sentado (equipe 1 implícita e vazia) não
 * mostra "equipe 1": diz "sem equipe", de acordo com o "0/3 equipes" do cabeçalho.
 */
export function rotuloDaLinha(l: Extract<LinhaDeEquipe, { tipo: 'equipe' }>, max: number): { n: string; pedido: string; titulo: string; completo: string } {
  if (l.implicita && l.assentos.every((x) => !x.assento)) return { n: 'sem equipe', pedido: '', titulo: 'ninguém sentado', completo: 'sem equipe · ninguém sentado' }
  return { n: `equipe ${l.n}`, pedido: l.pedido != null ? `#${l.pedido}` : '', titulo: cortar(l.titulo, max), completo: rotuloDaEquipe(l, Infinity) }
}

/**
 * As duas linhas da caixa "aguardando equipe": no alto o pedido, o motivo e há quanto tempo (o que cabe em `max`);
 * embaixo o título do pedido (com o motivo, se ele não coube no alto), para não virar só "#número" no celular.
 */
export function linhasDoAguardando(l: { pedido: number; titulo: string; desde: number; motivo?: MotivoDaEspera }, agora: number, max: number): [string, string] {
  const cima = rotuloDoAguardando({ ...l, titulo: '' }, agora, max)
  // Sem espaço no alto, o motivo desce para depois do título (o "porquê" da espera não some).
  const motivo = textoDoMotivo(l.motivo)
  if (!motivo || cima.includes(motivo)) return [cima, cortar(l.titulo, max)]
  return [cima, cortar(l.titulo, Math.max(8, max - motivo.length)) + motivo]
}

/** Largura de um balão de fala (11px mono) pelas linhas dele. */
export const larguraDoBalao = (linhas: string[]) => (linhas.length ? Math.max(...linhas.map((l) => l.length * 6.4 + 16)) : 0)

/** Quanto o balão sobe quando não há como afastar do vizinho (mais 15 se o vizinho tem duas linhas). */
export const SOBE = 27
/** O rabo do balão fica pelo menos a esta distância da ponta dele. */
const RABO = 12

/**
 * Posição dos balões de uma fileira de avatares (da esquerda para a direita): cada balão centrado no avatar e
 * preso entre `min` e `max` (as paredes da sala); se encosta no vizinho, os dois se afastam para os lados (o
 * rabo continua apontando o avatar); só se ainda assim encostam, o da direita sobe um degrau. `esq` é a borda
 * esquerda do balão; `w` 0 = avatar sem balão.
 */
export function baloesDaLinha(itens: { x: number; w: number; linhas: number }[], min: number, max: number, folga = 6): { esq: number; sobe: number }[] {
  const out = itens.map((it) => ({ esq: Math.min(Math.max(it.x - it.w / 2, min), max - it.w), sobe: 0 }))
  const vis = itens.flatMap((it, i) => (it.w ? [i] : []))
  // Quanto cada balão ainda pode andar sem o rabo sair de baixo dele nem passar da parede.
  const podeDir = (i: number) => Math.max(0, Math.min(itens[i].x - RABO - out[i].esq, max - itens[i].w - out[i].esq))
  const podeEsq = (i: number) => Math.max(0, out[i].esq - Math.max(min, itens[i].x + RABO - itens[i].w))
  // Relaxa: cada par que encosta se afasta, metade para cada lado (o que um não anda, o outro anda).
  for (let passo = 0; passo < 40; passo++) {
    let mexeu = false
    for (let k = 1; k < vis.length; k++) {
      const j = vis[k - 1], i = vis[k]
      const falta = out[j].esq + itens[j].w + folga - out[i].esq
      if (falta <= 1e-6) continue
      const dl = podeEsq(j), dr = podeDir(i)
      const d = Math.min(dr, Math.max(falta / 2, falta - dl))
      const e = Math.min(dl, falta - d)
      if (d + e < 1e-6) continue
      out[i].esq += d; out[j].esq -= e; mexeu = true
    }
    if (!mexeu) break
  }
  // Sem saída para os lados: o da direita sobe um degrau acima do vizinho que ficou embaixo.
  let ant = -1
  for (const i of vis) {
    if (ant >= 0 && out[ant].esq + itens[ant].w + folga - out[i].esq > 1e-6) out[i].sobe = SOBE + (itens[ant].linhas > 1 ? 15 : 0)
    else ant = i
  }
  return out
}

/**
 * Balões do avatar que vai receber o card enquanto a orquestradora ainda está a caminho: sem os que falam desse
 * card (o snapshot já o põe nas mãos da cadeira, mas a entrega só acontece quando ela chega).
 */
export const semOCardEmVoo = (baloes: string[], card: number | null) =>
  card == null ? baloes : baloes.filter((b) => !new RegExp(`#${card}(?!\\d)`).test(b))
