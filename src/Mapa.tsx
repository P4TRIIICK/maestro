import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import type { Assento, CadeiraSnap, Card, RigSnap, Snapshot } from './api'
import {
  baloesDaLinha, chegadaAoLado, comprimento, contagemDeEquipes, entregasNovas, Entrega, equipeDaEntrega, Faixa, faixasDaSala, filaDePasseios,
  larguraDoBalao, layoutDoMapa, LinhaDeEquipe, linhasDaSala, linhasDoAguardando, lugaresNaSala, mesaNaSala, ocupacaoDaSala, Ponto, posicaoNaRota,
  rigDaCadeira, riscoDaEquipe, rotaDaEntrega, rotuloDaLinha, Sala, seloNaEquipe, semOCardEmVoo,
} from './mapaRegras'
import { avatarDaCadeira, avatarDoAssento, iniciais, nomeCurto } from './rigRegras'

/** Velocidade da orquestradora andando (px/ms) e quanto ela fica na sala do rig antes de voltar (ms). */
const PASSO = 0.34
const PAUSA = 650
/** Destaque da cadeira que recebeu o card quando o sistema pede menos movimento (ms). */
const DESTAQUE = 1600

/** Tom de cada rig no piso e na parede (os de fora do padrão giram nesta lista). */
const TONS: Record<string, string> = { comando: '#8d7bff', dados: '#5ee1ff', gcp: '#c792ea', aws: '#ffb86b', pessoal: '#f78fb3' }
const EXTRA = ['#9be37a', '#7fd1c7', '#e6c86e']
const tomDoRig = (rig: string, i: number) => TONS[rig] ?? EXTRA[i % EXTRA.length]

/** Um avatar no mapa: a cadeira numa linha de equipe (`n`; null na sala do comando) com o assento dessa equipe. */
type Lugar = { cadeira: CadeiraSnap; rig: string; ponto: Ponto; i: number; n: number | null; assento: Assento | null; chave: string }
const chaveDoLugar = (cadeira: string, n: number | null) => `${cadeira}#${n ?? 0}`
type Andando = { entrega: Entrega; chave: string; rota: Ponto[]; total: number; d: number; fase: 'ida' | 'pausa' | 'volta'; ate: number }
/** Até dois balões por avatar; o resto vira "+N" na segunda linha. */
function linhasDoBalao(baloes: string[]): string[] {
  const dois = baloes.slice(0, 2)
  const extra = baloes.length - dois.length
  return extra > 0 ? [dois[0], `${dois[1]} +${extra}`] : dois
}

const menosMovimento = () => typeof matchMedia !== 'undefined' && matchMedia('(prefers-reduced-motion: reduce)').matches

/** Largura do contêiner, medida: o mapa desenha 1:1 nela (o texto não encolhe e nunca há rolagem horizontal). */
function useLargura<T extends HTMLElement>() {
  const ref = useRef<T>(null)
  const [w, setW] = useState(0)
  useLayoutEffect(() => {
    const el = ref.current
    if (!el) return
    const ro = new ResizeObserver(([e]) => setW(Math.floor(e.contentRect.width)))
    ro.observe(el)
    setW(Math.floor(el.getBoundingClientRect().width))
    return () => ro.disconnect()
  }, [])
  return [ref, w] as const
}

/**
 * Mapa de salas visto de cima (fatia 10): uma sala por rig, as cadeiras como avatares com a cor do estado e os
 * balões ("escrevendo #N", "#B aguarda #A"). A sala do comando tem a orquestradora e a mesa de papéis. Quando
 * um evento diz que um card foi entregue a uma cadeira, a orquestradora anda até a sala do rig e volta (com
 * `prefers-reduced-motion`, a cadeira que recebeu só pisca, sem andar).
 *
 * V2.2 (fatia 16): a sala de cada rig tem uma linha por equipe (equipe N · #pedido · título, com os avatares do
 * dev, do pesquisador, do revisor e do QA daquela equipe) e as linhas "aguardando equipe"; a sala cresce em altura e
 * a orquestradora entra pela porta da linha da equipe que recebeu o card e para ao lado do avatar (a linha
 * inteira acende). Snapshot sem equipes = uma linha por rig.
 */
export function Mapa({ snap, rig, agora, papeis, onCadeira, onMesa }: {
  snap: Snapshot; rig: RigSnap; agora: number; papeis: number
  onCadeira: (nome: string, equipe: number | null) => void; onMesa: () => void
}) {
  const [ref, largura] = useLargura<HTMLDivElement>()
  const comando = rig.rigs.find((r) => r.pods.some((p) => p.cadeiras.some((c) => c.papel === 'orquestradora')))?.nome ?? null
  const linhas = useMemo(() => Object.fromEntries(rig.rigs.map((r) => [r.nome, linhasDaSala(r, snap.cards)])), [rig, snap.cards])
  const planta = useMemo(() => layoutDoMapa(rig.rigs.map((r) => r.nome), comando, largura || 800,
    Object.fromEntries(Object.entries(linhas).map(([k, v]) => [k, ocupacaoDaSala(v)]))), [rig, comando, largura, linhas])
  const faixas: Record<string, Faixa[]> = Object.fromEntries(planta.salas.filter((s) => !s.comando).map((s) => [s.rig, faixasDaSala(s, linhas[s.rig], planta.celular)]))
  const cadeiras = (nome: string) => rig.rigs.find((r) => r.nome === nome)?.pods.flatMap((p) => p.cadeiras) ?? []
  const lugares: Lugar[] = planta.salas.flatMap((s): Lugar[] => {
    if (s.comando) {
      const cs = cadeiras(s.rig)
      const orq = cs.filter((c) => c.papel === 'orquestradora')
      const outras = cs.filter((c) => c.papel !== 'orquestradora')
      // No comando, a orquestradora tem o lugar dela à esquerda da mesa; as outras cadeiras do comando vêm depois.
      const pts = lugaresNaSala(s, cs.length, true)
      return [...orq, ...outras].map((cadeira, i) => ({ cadeira, rig: s.rig, ponto: pts[i], i, n: null, assento: null, chave: chaveDoLugar(cadeira.nome, null) }))
    }
    const ls = linhas[s.rig]
    return faixas[s.rig].flatMap((f, k): Lugar[] => {
      const l = ls[k]
      if (f.tipo !== 'equipe' || l.tipo !== 'equipe') return []
      return l.assentos.map(({ cadeira, assento }, i) => ({ cadeira, rig: s.rig, ponto: f.lugares[i], i, n: l.n, assento, chave: chaveDoLugar(cadeira.nome, l.n) }))
    })
  })
  const lugarOrq = lugares.find((l) => l.cadeira.papel === 'orquestradora')

  // Entregas lidas dos eventos: viram passeios em fila (um de cada vez, também no destaque sem andar).
  const visto = useRef<number | null>(null)
  const andando = useRef<Andando | null>(null)
  const [pos, setPos] = useState<{ p: Ponto; carregando: number | null; chave: string } | null>(null)
  /** O que fica escrito no lugar da orquestradora enquanto ela está fora ("levando #357 · dados, equipe 2"). */
  const [fora, setFora] = useState<string | null>(null)
  const [destaque, setDestaque] = useState<string | null>(null)
  const [aviso, setAviso] = useState<string | null>(null)
  const plantaRef = useRef({ planta, lugares, lugarOrq, rig, cards: snap.cards })
  plantaRef.current = { planta, lugares, lugarOrq, rig, cards: snap.cards }
  const iniciarRef = useRef<(e: Entrega, fim: () => void) => void>(() => {})
  const passeios = useRef<ReturnType<typeof filaDePasseios<Entrega>> | null>(null)
  const raf = useRef(0)
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  // Criada no mount e parada no unmount (com o timer do destaque e o quadro da animação).
  useEffect(() => {
    const f = filaDePasseios<Entrega>((e, fim) => iniciarRef.current(e, fim))
    passeios.current = f
    return () => { f.parar(); andando.current = null; cancelAnimationFrame(raf.current); clearTimeout(timer.current) }
  }, [])

  useEffect(() => {
    const r = entregasNovas(snap.events, visto.current)
    visto.current = r.visto
    if (r.entregas.length) passeios.current?.chegam(r.entregas)
  }, [snap.events])

  iniciarRef.current = (e, fim) => {
    const { planta: pl, lugares: ls, lugarOrq: lo, rig: rg, cards } = plantaRef.current
    const rigAlvo = rigDaCadeira(rg, e.cadeira)
    const doRig = rg.rigs.find((r) => r.nome === rigAlvo)
    // V2.2: o alvo é o avatar da cadeira na linha da equipe que recebeu o card (sem equipes, a linha 1).
    const n = doRig ? equipeDaEntrega(doRig, e, cards) : 1
    const alvo = ls.find((l) => l.cadeira.nome === e.cadeira && l.n === n) ?? ls.find((l) => l.cadeira.nome === e.cadeira)
    const chave = alvo?.chave ?? chaveDoLugar(e.cadeira, n)
    const temEquipes = doRig?.pods.some((p) => p.cadeiras.some((c) => c.assentos.some((a) => a.numero != null)))
    setAviso(`orquestradora levou o #${e.card} à ${e.cadeira}${temEquipes ? ` (equipe ${n})` : ''}`)
    const para = `${rigAlvo ?? ''}${temEquipes ? ` · equipe ${n}` : ''}`
    if (menosMovimento() || !lo || !alvo || !rigAlvo) {
      setDestaque(chave)
      timer.current = setTimeout(() => { setDestaque(null); fim() }, DESTAQUE)
      return
    }
    const rota = rotaDaEntrega(pl, lo.ponto, rigAlvo, chegadaAoLado(alvo.ponto))
    if (!rota) { fim(); return }
    setFora(`levando #${e.card}\n${para}`)
    andando.current = { entrega: e, chave, rota, total: comprimento(rota), d: 0, fase: 'ida', ate: 0 }
    let antes = performance.now()
    const passo = (t: number) => {
      const a = andando.current
      if (!a) return
      // Com mais entregas na fila ela anda mais rápido, para o lote inteiro não virar um desfile.
      const v = PASSO * (passeios.current?.pendentes() ? 1.8 : 1)
      const dt = Math.min(64, t - antes); antes = t
      if (a.fase === 'ida') { a.d = Math.min(a.total, a.d + v * dt); if (a.d >= a.total) { a.fase = 'pausa'; a.ate = t + PAUSA; setDestaque(a.chave) } }
      else if (a.fase === 'pausa') { if (t >= a.ate) { a.fase = 'volta'; setDestaque(null); setFora('voltando') } }
      else { a.d = Math.max(0, a.d - v * dt); if (a.d <= 0) { andando.current = null; setPos(null); setFora(null); fim(); return } }
      setPos({ p: posicaoNaRota(a.rota, a.d), carregando: a.fase === 'ida' ? a.entrega.card : null, chave: a.chave })
      raf.current = requestAnimationFrame(passo)
    }
    raf.current = requestAnimationFrame(passo)
  }

  const sidOrq = snap.tasks.find((t) => t.id === 'orquestradora')?.chief ?? null
  const sOrq = sidOrq ? snap.sessions.find((s) => s.id === sidOrq) : undefined
  const avs = new Map(lugares.map((l) => {
    const av = l.cadeira.papel === 'orquestradora'
      ? avatarDaCadeira(l.cadeira, rig.ociosidade_min, agora, sOrq ? { sid: sOrq.id, status: sOrq.status } : null)
      : avatarDoAssento(l.cadeira, l.assento, rig.ociosidade_min, agora)
    // Enquanto ela leva o card, a cadeira de destino ainda não fala dele (o balão aparece quando ela chega).
    return [l.chave, pos?.carregando != null && pos.chave === l.chave ? { ...av, baloes: semOCardEmVoo(av.baloes, pos.carregando) } : av]
  }))
  // Balões de cada fileira (sala + equipe) afastados uns dos outros dentro das paredes da sala.
  const baloes = new Map<string, { linhas: string[]; esq: number; sobe: number }>()
  for (const s of planta.salas) {
    const grupos = new Map<number | null, Lugar[]>()
    for (const l of lugares) if (l.rig === s.rig) grupos.set(l.n, [...(grupos.get(l.n) ?? []), l])
    for (const g of grupos.values()) {
      const ord = [...g].sort((a, b) => a.ponto.x - b.ponto.x)
      const ls = ord.map((l) => linhasDoBalao(avs.get(l.chave)!.baloes))
      const bs = baloesDaLinha(ord.map((l, i) => ({ x: l.ponto.x, w: larguraDoBalao(ls[i]), linhas: ls[i].length })), s.x + 6, s.x + s.w - 6)
      ord.forEach((l, i) => baloes.set(l.chave, { linhas: ls[i], ...bs[i] }))
    }
  }
  const chegou = destaque ? lugares.find((l) => l.chave === destaque) : undefined

  return (
    <div className="mapa" ref={ref}>
      {largura > 0 && (
        <svg className="mapa-svg" width={planta.largura} height={planta.altura} viewBox={`0 0 ${planta.largura} ${planta.altura}`}
          role="group" aria-label="Mapa das salas do rig">
          <defs>
            <pattern id="piso" width="24" height="24" patternUnits="userSpaceOnUse">
              <path d="M24 0H0V24" fill="none" stroke="rgba(255,255,255,.035)" strokeWidth="1" />
            </pattern>
          </defs>
          {planta.corredores.map((c, i) => <rect key={i} className="corredor" x={c.x} y={c.y} width={c.w} height={c.h} rx={c.h / 2} />)}
          {planta.salas.map((s, i) => (
            <SalaDesenho key={s.rig} s={s} tom={tomDoRig(s.rig, i)} modo={rig.rigs.find((r) => r.nome === s.rig)?.modo ?? ''}
              papeis={s.comando ? papeis : null} onMesa={onMesa} celular={planta.celular} linhas={linhas[s.rig] ?? []} cards={snap.cards}
              faixas={faixas[s.rig] ?? []} teto={rig.equipes_por_rig ?? 3} agora={agora}
              chegada={chegou && chegou.rig === s.rig ? chegou.n : null} />
          ))}
          {lugarOrq && fora && (
            <g className="orq-fora" transform={`translate(${lugarOrq.ponto.x} ${lugarOrq.ponto.y})`}>
              <circle r={22} />
              {fora.split('\n').map((t, i) => <text key={i} textAnchor="middle" y={38 + i * 14}>{t}</text>)}
            </g>
          )}
          {[...lugares].sort((a, b) => Number(a.cadeira.papel === 'orquestradora') - Number(b.cadeira.papel === 'orquestradora')).map((l) => {
            const orq = l.cadeira.papel === 'orquestradora'
            const av = avs.get(l.chave)!
            const p = orq && pos ? pos.p : l.ponto
            const b = baloes.get(l.chave) ?? { linhas: [], esq: p.x, sobe: 0 }
            return (
              <AvatarDesenho key={l.chave} p={p} nome={nomeCurto(l.cadeira.nome, l.rig)} completo={l.cadeira.nome} av={av} orq={orq}
                balao={orq && pos ? { ...b, esq: p.x - larguraDoBalao(b.linhas) / 2 } : b} andando={orq && !!pos} carregando={orq ? pos?.carregando ?? null : null}
                destaque={destaque === l.chave} equipe={l.n} onClick={() => onCadeira(l.cadeira.nome, l.n)} />
            )
          })}
        </svg>
      )}
      <div className="sr-only" aria-live="polite">{aviso}</div>
    </div>
  )
}

/** Largura média de um caractere do rótulo (11px), para cortar o título na largura do tapete. */
const CH = 5.9

function SalaDesenho({ s, tom, modo, papeis, onMesa, celular, linhas, faixas, teto, agora, chegada, cards }: {
  s: Sala; tom: string; modo: string; papeis: number | null; onMesa: () => void
  celular: boolean; linhas: LinhaDeEquipe[]; faixas: Faixa[]; teto: number; agora: number; chegada: number | null; cards: Card[]
}) {
  const mesa = s.comando ? mesaNaSala(s) : null
  const lado = s.comando ? 'orquestradora' : `${modo === 'pessoal' ? 'pessoal' : 'Acme'} · ${contagemDeEquipes(linhas, teto)}`
  // As portas ficam na parede da esquerda: a do comando na altura da orquestradora, a do rig uma por linha de equipe.
  const portas = s.comando ? [lugaresNaSala(s, 1, true)[0].y] : faixas.flatMap((f) => (f.tipo === 'equipe' && f.lugares[0] ? [f.lugares[0].y] : []))
  const tapeteOrq = lugaresNaSala(s, 1, true)[0]
  return (
    <g className={'sala' + (s.comando ? ' comando' : '')} style={{ ['--tom' as string]: tom }}>
      <rect className="sala-piso" x={s.x} y={s.y} width={s.w} height={s.h} rx={12} />
      <rect x={s.x} y={s.y} width={s.w} height={s.h} rx={12} fill="url(#piso)" />
      <rect className="sala-parede" x={s.x} y={s.y} width={s.w} height={s.h} rx={12} />
      {portas.map((y, i) => <rect key={i} className="sala-porta" x={s.x - 4} y={y - 22} width={8} height={44} />)}
      <text className="sala-nome" x={s.x + 14} y={s.y + 22}>{s.rig}</text>
      <text className="sala-modo" x={s.x + s.w - 14} y={s.y + 22} textAnchor="end">{lado}</text>
      {/* Comando: um tapete sob a orquestradora. Rig: um tapete por equipe, com o rótulo no alto, e as "aguardando equipe". */}
      {s.comando && <rect className="sala-tapete" x={s.x + 16} y={tapeteOrq.y - 36} width={s.w * 0.5 - 24} height={84} rx={14} />}
      {!s.comando && faixas.map((f, k) => {
        const l = linhas[k]
        if (f.tipo === 'equipe' && l?.tipo === 'equipe') {
          // Fatia 17: o selo "alto risco" à direita do rótulo quando cabe; senão desce e come a largura do título.
          const risco = riscoDaEquipe(l.pedido, cards)
          const selo = risco ? seloNaEquipe(l, f.tapete.w - 24, CH) : null
          const r = rotuloDaLinha(l, selo ? selo.maxTitulo : Math.floor((f.tapete.w - 24) / CH))
          return (
            <g key={'e' + l.n} className={'equipe-linha' + (r.pedido || !l.implicita ? '' : ' implicita') + (chegada === l.n ? ' chegada' : '')}>
              <title>{r.completo}</title>
              <rect className="sala-tapete" x={f.tapete.x} y={f.tapete.y} width={f.tapete.w} height={f.tapete.h} rx={14} />
              <text className="equipe-rotulo" x={f.rotulo.x} y={f.rotulo.y}>
                <tspan className="equipe-n">{r.n}</tspan>{r.pedido ? <tspan className="equipe-pedido">{` · ${r.pedido}`}</tspan> : null}
              </text>
              {r.titulo && <text className="equipe-titulo" x={f.titulo.x} y={f.titulo.y}>{r.titulo}</text>}
              {risco && (
                <text className="equipe-risco" x={f.tapete.x + f.tapete.w - 12} y={selo?.linha === 'titulo' ? f.titulo.y : f.rotulo.y} textAnchor="end">
                  <title>{`alto risco: ${risco.motivo}`}</title>⚠ {risco.texto}
                </text>
              )}
            </g>
          )
        }
        if (f.tipo === 'aguardando' && l?.tipo === 'aguardando') {
          const [cima, baixo] = linhasDoAguardando(l, agora, Math.floor((f.caixa.w - 40) / CH))
          const cx = f.caixa.x + 16, cy = f.caixa.y + f.caixa.h / 2
          return (
            <g key={'a' + l.pedido} className="aguardando-linha">
              <title>{`#${l.pedido} ${l.titulo} — aguardando equipe${l.motivo === 'rig' ? ' (teto do rig)' : l.motivo === 'total' ? ' (teto total)' : l.motivo === 'worktree' ? ` (worktree falhou: ${l.erro ?? ''})` : ''}`}</title>
              <rect x={f.caixa.x} y={f.caixa.y} width={f.caixa.w} height={f.caixa.h} rx={10} />
              {/* Ampulheta (na cor do rig): espera vaga, não pede nada ao Patrick (o âmbar é só do "esperando você"). */}
              <path className="ampulheta" d={`M${cx - 5} ${cy - 7}H${cx + 5}L${cx - 5} ${cy + 7}H${cx + 5}Z`} />
              <text className="aguardando-1" x={f.caixa.x + 30} y={f.caixa.y + 16}>{cima}</text>
              <text className="aguardando-2" x={f.caixa.x + 30} y={f.caixa.y + 31}>{baixo}</text>
            </g>
          )
        }
        return null
      })}
      {mesa && papeis != null && <MesaDesenho m={mesa} papeis={papeis} onMesa={onMesa} />}
    </g>
  )
}

/** A mesa de papéis da orquestradora: a pilha cresce com os papéis esperando o Patrick. */
function MesaDesenho({ m, papeis, onMesa }: { m: { x: number; y: number; w: number; h: number }; papeis: number; onMesa: () => void }) {
  const folhas = Math.min(papeis, 6)
  const fw = Math.min(64, m.w * 0.42), fh = fw * 1.25
  const cx = m.x + m.w / 2, cy = m.y + m.h / 2 - 6
  return (
    <g className={'mesa-obj' + (papeis ? ' com-papel' : '')} role="button" tabIndex={0} aria-label={`Mesa de papéis: ${papeis} ${papeis === 1 ? 'papel' : 'papéis'}`}
      onClick={onMesa} onKeyDown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); onMesa() } }}>
      <rect className="mesa-tampo" x={m.x} y={m.y} width={m.w} height={m.h} rx={10} />
      {Array.from({ length: folhas }, (_, i) => (
        <g key={i} transform={`translate(${cx - fw / 2 + i * 2.5} ${cy - fh / 2 - i * 3.5}) rotate(${(i % 2 ? 1 : -1) * (2 + i)} ${fw / 2} ${fh / 2})`}>
          <rect className="mesa-folha" width={fw} height={fh} rx={3} />
          <path className="mesa-linhas" d={`M8 ${fh * 0.3}H${fw - 8}M8 ${fh * 0.45}H${fw - 14}M8 ${fh * 0.6}H${fw - 10}`} />
        </g>
      ))}
      {!folhas && <text className="mesa-vazia" x={cx} y={cy + 4} textAnchor="middle">vazia</text>}
      <text className="mesa-rotulo" x={cx} y={m.y + m.h + 18} textAnchor="middle">mesa de papéis{papeis ? ` · ${papeis}` : ''}</text>
      {papeis > 0 && (
        <g transform={`translate(${m.x + m.w - 6} ${m.y + 6})`}>
          <circle className="mesa-conta" r={12} />
          <text className="mesa-conta-t" textAnchor="middle" y={4}>{papeis}</text>
        </g>
      )}
    </g>
  )
}

function AvatarDesenho({ p, nome, completo, av, orq, balao, andando, carregando, destaque, equipe, onClick }: {
  p: Ponto; nome: string; completo: string; av: ReturnType<typeof avatarDaCadeira>; orq: boolean; balao: { linhas: string[]; esq: number; sobe: number }
  andando: boolean; carregando: number | null; destaque: boolean; equipe: number | null; onClick: () => void
}) {
  const quem = equipe != null ? `${completo} (equipe ${equipe})` : completo
  const r = orq ? 22 : 19
  const { linhas, sobe } = balao
  const bw = larguraDoBalao(linhas)
  const bh = linhas.length * 15 + 7
  const by = -r - 10 - bh - sobe
  // O balão pode ter sido afastado do vizinho: o rabo continua apontando o avatar.
  const bx = balao.esq - p.x, rabo = -bx
  return (
    <g className={`avatar ${av.estado}${orq ? ' orq' : ''}${andando ? ' andando' : ''}${destaque ? ' destaque' : ''}`}
      transform={`translate(${p.x} ${p.y})`} role="button" tabIndex={0}
      aria-label={`${quem}: ${av.texto}${av.baloes.length ? ', ' + av.baloes.join(', ') : ''}`}
      onClick={onClick} onKeyDown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); onClick() } }}>
      <title>{`${quem} · ${av.texto}${av.fila ? ` · fila ${av.fila}` : ''}`}</title>
      <ellipse className="avatar-sombra" cx={0} cy={r - 2} rx={r * 0.9} ry={5} />
      {destaque && <circle className="avatar-chegada" r={r + 5} />}
      <circle className="avatar-halo" r={r + 6} />
      <circle className="avatar-corpo" r={r} />
      <circle className="avatar-anel" r={r} />
      <text className="avatar-ini" textAnchor="middle" y={5}>{orq ? 'O' : iniciais(nome)}</text>
      {av.fila > 0 && (
        <g transform={`translate(${r * 0.78} ${-r * 0.78})`}>
          <circle className="avatar-fila" r={9} />
          <text className="avatar-fila-t" textAnchor="middle" y={3.5}>{av.fila}</text>
        </g>
      )}
      {!andando && <text className="avatar-nome" textAnchor="middle" y={r + 18}>{nome}</text>}
      {!andando && linhas.length > 0 && (
        <g className="balao" transform={`translate(${bx} ${by})`}>
          <rect width={bw} height={bh} rx={8} />
          <path d={`M${rabo - 5} ${bh} L${rabo} ${bh + 6 + sobe} L${rabo + 5} ${bh}`} />
          {linhas.map((l, i) => <text key={i} x={bw / 2} y={16 + i * 15} textAnchor="middle">{l}</text>)}
        </g>
      )}
      {carregando != null && (
        // O card vai atrás dela (à esquerda): ela entra pela porta da esquerda e não cobre os avatares da linha.
        <g className="carga" transform={`translate(${-r - 26} ${-10})`}>
          <rect width={30} height={20} rx={3} />
          <text x={15} y={14} textAnchor="middle">#{carregando}</text>
        </g>
      )}
    </g>
  )
}
