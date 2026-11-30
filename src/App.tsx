import { useEffect, useMemo, useRef, useState } from 'react'
import { getCurrentWebview } from '@tauri-apps/api/webview'
import { ago, aprovacoesPendentes, call, clock, canPick, connect, isTauri, fmtGB, fmtTokens, Live, Metrics, pickAnexos, pickPath, RigErro, Sess, Snapshot, STATUS } from './api'
import { comAnexos } from './anexoRegras'
import { Rig } from './Rig'
import { Terminal } from './Terminal'
import { Board, McpView } from './Board'
import { SlackView } from './Slack'
import { ScheduleView } from './Schedule'
import { DailyView } from './Daily'
import { ask, DialogHost, tell } from './dialog'
import { fimDoChat, loteAberto, mesaDoHash, View, viewDoHash } from './rigRegras'
import { placarDoChat } from './placarRegras'
import logo from './assets/maestro.png'

const EMPTY: Snapshot = {
  tasks: [], sessions: [], messages: [], chat: [], questions: [], switches: [], events: [],
  metrics: {}, account: {}, live: 0, max_live: 30,
  cards: [], notes: [], mcps: [], mcp_status: {}, connectors: {}, claudeai_connectors: false, ctx_limit: 200000,
}

function makeBus() {
  const subs = new Set<(sid: string, d: Uint8Array) => void>()
  return {
    emit: (sid: string, d: Uint8Array) => subs.forEach((f) => f(sid, d)),
    on: (f: (sid: string, d: Uint8Array) => void) => { subs.add(f); return () => { subs.delete(f) } },
  }
}

// Imagem arrastada para uma sessão: o caminho do arquivo é entregue ao campo de recado dela.
const IMG_RE = /\.(png|jpe?g|gif|webp|bmp|svg|heic|heif|avif|tiff?)$/i
const imgDrop = (() => {
  const subs = new Set<(sid: string, path: string) => void>()
  return {
    emit: (sid: string, path: string) => subs.forEach((f) => f(sid, path)),
    on: (f: (sid: string, path: string) => void) => { subs.add(f); return () => { subs.delete(f) } },
  }
})()

// Arquivos arrastados para o chat da orquestradora: qualquer tipo (a imagem das sessões é só imagem).
const chatDrop = (() => {
  const subs = new Set<(paths: string[]) => void>()
  return {
    emit: (paths: string[]) => subs.forEach((f) => f(paths)),
    on: (f: (paths: string[]) => void) => { subs.add(f); return () => { subs.delete(f) } },
  }
})()

export default function App() {
  const [phase, setPhase] = useState<'loading' | 'pair' | 'ready'>('loading')
  const [snap, setSnap] = useState<Snapshot>(EMPTY)
  const [metrics, setMetrics] = useState<Metrics>({})
  const [up, setUp] = useState(false)
  const [epoch, setEpoch] = useState(0)
  const [view, setViewState] = useState<View>(() => viewDoHash(location.hash))
  const [mais, setMais] = useState<MaisAba>('quadro')
  // A mesa de papéis abre sobre a tela Rig; `#mesa` (e o `#feed` de antes da fatia 10) chega direto nela.
  const [mesa, setMesa] = useState(() => mesaDoHash(location.hash))
  const setView = (v: View) => { setViewState(v); setMesa(false); try { history.replaceState(null, '', '#' + v) } catch {} }
  const abrirMesa = (on: boolean) => { setViewState('rig'); setMesa(on); try { history.replaceState(null, '', on ? '#mesa' : '#rig') } catch {} }
  useEffect(() => {
    const f = () => { setViewState(viewDoHash(location.hash)); setMesa(mesaDoHash(location.hash)) }
    window.addEventListener('hashchange', f)
    return () => window.removeEventListener('hashchange', f)
  }, [])
  // Sessão aberta por fora do Rig (Quadro, perguntas, tokens): terminal num painel sobre a tela.
  const [sessao, setSessao] = useState<string | null>(null)
  const [mobile, setMobile] = useState(() => typeof window !== 'undefined' && window.innerWidth <= 820)
  useEffect(() => { const f = () => setMobile(window.innerWidth <= 820); window.addEventListener('resize', f); return () => window.removeEventListener('resize', f) }, [])
  const stored = (k: string) => { try { return localStorage.getItem(k) === '1' } catch { return false } }
  const [hideL, setHideL] = useState(() => stored('maestro-hide-left'))
  const [hideR, setHideR] = useState(() => stored('maestro-hide-right'))
  useEffect(() => { try { localStorage.setItem('maestro-hide-left', hideL ? '1' : '0'); localStorage.setItem('maestro-hide-right', hideR ? '1' : '0') } catch {} }, [hideL, hideR])
  const liveRef = useRef<Live | null>(null)
  const bus = useMemo(makeBus, [])

  useEffect(() => {
    // No navegador do celular não há webview do Tauri: getCurrentWebview() lança e derruba a página.
    if (!isTauri()) return
    let un: (() => void) | undefined
    let hi: Element | null = null
    const setHi = (el: Element | null) => { if (hi !== el) { hi?.classList.remove('drag-over'); el?.classList.add('drag-over'); hi = el } }
    const cardAt = (pos: { x: number; y: number }) => {
      const r = window.devicePixelRatio || 1
      return document.elementFromPoint(pos.x / r, pos.y / r)?.closest('.term-card[data-sid], .chat-card') ?? null
    }
    getCurrentWebview().onDragDropEvent((e) => {
      const p = e.payload as any
      if (p.type === 'enter' || p.type === 'over') setHi(cardAt(p.position))
      else if (p.type === 'leave') setHi(null)
      else if (p.type === 'drop') {
        const card = cardAt(p.position); setHi(null)
        if (card?.classList.contains('chat-card')) { chatDrop.emit((p.paths as string[]) || []); return }
        const imgs = ((p.paths as string[]) || []).filter((f) => IMG_RE.test(f))
        if (!imgs.length) return
        const sid = card?.getAttribute('data-sid')
        if (!sid) { tell('Solte a imagem sobre uma sessão aberta (ou qualquer arquivo no chat da orquestradora).'); return }
        imgs.forEach((f) => imgDrop.emit(sid, f))
      }
    }).then((f) => { un = f })
    return () => { un?.(); setHi(null) }
  }, [])

  useEffect(() => {
    connect().then((c) => {
      if (!c) return setPhase('pair')
      setPhase('ready')
      // O token é o da janela: falha aqui é o servidor ainda subindo.
      const carregar = (n: number) => call<Snapshot>('/api/state').then((s) => { setSnap(s); setMetrics(s.metrics) })
        .catch(() => (isTauri() && n < 20 ? setTimeout(() => carregar(n + 1), 500) : setPhase('pair')))
      carregar(0)
      liveRef.current = new Live((m) => {
        if (m.t === 'snapshot') setSnap((old) => ({ ...m.data, desktop: old.desktop ?? m.data.desktop }))
        else if (m.t === 'metrics') setMetrics(m.data)
        else if (m.t === 'pty') bus.emit(m.sid, Uint8Array.from(atob(m.b64), (c) => c.charCodeAt(0)))
      }, (u) => { setUp(u); if (u) setEpoch((e) => e + 1) })
    })
    return () => liveRef.current?.close()
  }, [])

  // Perguntas abertas (no topo do Chat) e papéis esperando ✓ ou lixo (na mesa, na sala da orquestradora da tela Rig).
  const perguntas = snap.questions.filter((q) => !q.answered_at).length
  const aprovacoes = aprovacoesPendentes(snap)
  const pendingCount = perguntas + aprovacoes
  useEffect(() => {
    document.title = pendingCount ? `(${pendingCount}) Maestro · precisa de você` : 'Maestro'
    if (pendingCount && 'vibrate' in navigator) navigator.vibrate?.(200)
  }, [pendingCount])

  if (phase === 'loading') return <div className="empty">Conectando ao Maestro…</div>
  if (phase === 'pair') return (
    <div className="empty"><div><b>Abra pelo app do Maestro</b>O Maestro só funciona na janela do app no Mac.</div></div>
  )

  const pedidos = snap.cards.filter((c) => c.tipo === 'pedido' && c.status === 'aberto').sort((a, b) => b.id - a.id)
  const live = liveRef.current!
  const aberta = sessao ? snap.sessions.find((s) => s.id === sessao) : undefined
  const pill = (k: View) =>
    k === 'chat' && perguntas > 0 ? <span className="pill warn" title="perguntas esperando você">{perguntas}</span>
    : k === 'rig' && aprovacoes > 0 ? <span className="pill warn" title="papéis na mesa esperando você">{aprovacoes}</span>
    : k === 'mais' && (snap.slack_threads ?? []).some((t) => t.waiting) ? <span className="pill warn">!</span>
    : null
  const abas: [View, string][] = [['chat', 'Chat'], ['rig', 'Rig'], ['daily', 'Daily'], ['mais', 'Mais']]

  return (
    <div className={'app' + (hideL && !mobile ? ' no-left' : '')} style={mobile ? undefined : { gridTemplateColumns: `${hideL ? 0 : 236}px minmax(0, 1fr) ${hideR ? 0 : 352}px` }}>
      <aside className={'side' + (hideL && !mobile ? ' collapsed' : '')}>
        <div className="brand">
          <img className="brand-mark" src={logo} alt="" />
          <div><b>Maestro</b><small>ecossistema de agentes</small></div>
        </div>
        <div>
          <div className="nav-label">Vista</div>
          <nav className="nav">
            {abas.map(([k, l]) => (
              <button key={k} className={view === k ? 'on' : ''} onClick={() => setView(k)}>{l}{pill(k)}</button>
            ))}
          </nav>
        </div>
        <div className="nav-label" style={{ paddingBottom: 0 }}>Pedidos abertos</div>
        <div className="tasks-mini">
          {pedidos.slice(0, 30).map((p) => (
            <button key={p.id} onClick={() => { setMais('quadro'); setView('mais') }} title={`pedido #${p.id}`}>
              <span className={'dot ' + (snap.cards.some((c) => c.pai_id === p.id && loteAberto(snap.lotes_abertos, c.lote_id)) ? 'ok pulse' : 'idle')} />
              <span className="t">{p.pessoal ? '🔒 ' : ''}#{p.id} {p.title}</span>
            </button>
          ))}
          {!pedidos.length && <span className="muted small" style={{ padding: '0 10px' }}>nenhum aberto</span>}
        </div>
        <div className="side-foot">
          <select className="alertas" value={snap.notificacoes ?? 'todas'} disabled={!snap.desktop}
            title="Alertas do Maestro na Central de Notificações do Mac"
            onChange={(e) => call('/api/notificacoes', { modo: e.target.value }).catch((x) => tell(x.message))}>
            <option value="todas">🔔 Todos os alertas</option>
            <option value="so_acao">🔔 Só os que pedem ação</option>
            <option value="silencio">🔕 Silêncio</option>
          </select>
          <div className="conn"><span className={'dot ' + (up ? 'ok' : 'bad')} />{up ? 'motor conectado' : 'reconectando…'} · {snap.live}/{snap.max_live} sessões</div>
        </div>
      </aside>

      <main className="main">
        {!mobile && (
          <div className="panel-toggles">
            <button className={'pt' + (hideL ? '' : ' on')} title={hideL ? 'Mostrar painel esquerdo' : 'Recolher painel esquerdo'} onClick={() => setHideL(!hideL)}>{hideL ? '⟩' : '⟨'}</button>
            <button className={'pt right' + (hideR ? '' : ' on')} title={hideR ? 'Mostrar painel direito' : 'Recolher painel direito'} onClick={() => setHideR(!hideR)}>{hideR ? '⟨' : '⟩'}</button>
          </div>
        )}
        {snap.rig_erro && <RigErroFaixa e={snap.rig_erro} />}
        <div className="stage">
          {view === 'chat' && <ChatView snap={snap} onSelect={setSessao} />}
          {view === 'rig' && live && <Rig epoch={epoch} snap={snap} live={live} bus={bus} desktop={!!snap.desktop} mobile={mobile} mesa={mesa} onMesa={abrirMesa} />}
          {view === 'daily' && <DailyView snap={snap} />}
          {view === 'mais' && <MaisView snap={snap} aba={mais} setAba={setMais} onSelect={setSessao} metrics={metrics} mobile={mobile} />}
        </div>
      </main>

      {!mobile && (
        <aside className={'right' + (hideR ? ' collapsed' : '')}>
          <SystemPanel m={metrics} />
          <AccountPanel snap={snap} />
          <TokensPanel sessions={snap.sessions} limit={snap.ctx_limit} onSelect={setSessao} />
        </aside>
      )}

      <nav className="mtabs">
        {abas.map(([k, l]) => (
          <button key={k} className={view === k ? 'on' : ''} onClick={() => setView(k)}>{l}{pill(k)}</button>
        ))}
      </nav>

      {aberta && live && (
        <div className="overlay sessao-ov" onClick={() => setSessao(null)}>
          <div className="sessao-modal" onClick={(e) => e.stopPropagation()}>
            <SessionPanel key={aberta.id + ':' + epoch} s={aberta} live={live} bus={bus} desktop={!!snap.desktop} onClose={() => setSessao(null)} />
          </div>
        </div>
      )}
      <DialogHost />
    </div>
  )
}

/** Faixa vermelha do `rig.yaml` inválido: o app segue com o último catálogo válido. */
function RigErroFaixa({ e }: { e: RigErro }) {
  const onde = e.linha != null ? `linha ${e.linha}${e.coluna != null ? `, coluna ${e.coluna}` : ''}: ` : ''
  return (
    <div className="rig-erro" role="alert">
      <b>rig.yaml inválido</b> · {onde}{e.mensagem}. O Maestro segue com o último catálogo válido até o arquivo ser corrigido.
    </div>
  )
}

type MaisAba = 'quadro' | 'agenda' | 'slack' | 'mcps' | 'atividade' | 'sistema'

/** "Mais" (decisão 3): as telas antigas, sem mudança de comportamento. No celular, também o painel Sistema do Mac. */
function MaisView({ snap, aba, setAba, onSelect, metrics, mobile }: {
  snap: Snapshot; aba: MaisAba; setAba: (a: MaisAba) => void; onSelect: (sid: string) => void; metrics: Metrics; mobile: boolean
}) {
  const abas: [MaisAba, string][] = [['quadro', 'Quadro'], ['agenda', 'Agenda'], ['slack', 'Slack'], ['mcps', 'MCPs'], ['atividade', 'Atividade'], ...(mobile ? [['sistema', 'Sistema'] as [MaisAba, string]] : [])]
  const v = !mobile && aba === 'sistema' ? 'quadro' : aba
  return (
    <div className="mais">
      <div className="tabs mais-abas">
        {abas.map(([k, l]) => (
          <button key={k} className={v === k ? 'on' : ''} onClick={() => setAba(k)}>
            {l}
            {k === 'quadro' && <span className="pill" style={{ marginLeft: 6 }}>{snap.cards.filter((c) => c.tipo !== 'pedido' && c.status !== 'feito').length}</span>}
            {k === 'agenda' && (snap.schedules ?? []).some((x) => x.enabled) && <span className="pill" style={{ marginLeft: 6 }}>{(snap.schedules ?? []).filter((x) => x.enabled).length}</span>}
            {k === 'slack' && (snap.slack_threads ?? []).some((t) => t.waiting) && <span className="pill warn" style={{ marginLeft: 6 }}>{(snap.slack_threads ?? []).filter((t) => t.waiting).length}</span>}
            {k === 'mcps' && Object.values(snap.mcp_status).some((m) => !m.ok) && <span className="pill warn" style={{ marginLeft: 6 }}>!</span>}
          </button>
        ))}
      </div>
      {v === 'quadro' && <Board snap={snap} onSelect={onSelect} />}
      {v === 'agenda' && <ScheduleView snap={snap} />}
      {v === 'slack' && <SlackView snap={snap} />}
      {v === 'mcps' && <McpView snap={snap} />}
      {v === 'atividade' && <AtividadeView snap={snap} />}
      {v === 'sistema' && <div className="mais-sistema"><SystemPanel m={metrics} /><AccountPanel snap={snap} /><TokensPanel sessions={snap.sessions} limit={snap.ctx_limit} onSelect={onSelect} /></div>}
    </div>
  )
}

/** "Novo pedido": vira card-pai em código e a orquestradora é avisada para quebrá-lo em cards. */
function Composer({ onDone }: { onDone?: () => void }) {
  const [text, setText] = useState('')
  const [cwd, setCwd] = useState('')
  const [taskdex, setTaskdex] = useState('')
  const [personal, setPersonal] = useState(false)
  const [busy, setBusy] = useState(false)
  const [err, setErr] = useState('')
  const send = async () => {
    if (!text.trim()) return
    setBusy(true); setErr('')
    try {
      await call('/api/pedidos', { texto: text, pasta: cwd, taskdex: personal ? '' : taskdex, pessoal: personal })
      setText(''); setTaskdex(''); onDone?.()
    } catch (e: any) { setErr(String(e.message || e)) }
    setBusy(false)
  }
  return (
    <div>
      <div className="composer">
        <textarea rows={1} value={text} placeholder="Descreva o pedido… (⌘↵ para enviar)"
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => { if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) send() }} />
        <input value={cwd} onChange={(e) => setCwd(e.target.value)} placeholder="pasta ou arquivo (opcional)"
          readOnly={canPick()} onClick={async () => { if (canPick()) { const p = await pickPath(); if (p) setCwd(p) } }}
          title={canPick() ? 'Clique para escolher no Finder' : undefined} style={canPick() ? { cursor: 'pointer' } : undefined} />
        {cwd && canPick() && <button className="btn ghost small" title="limpar" onClick={() => setCwd('')}>✕</button>}
        {!personal && <input value={taskdex} onChange={(e) => setTaskdex(e.target.value)} placeholder="card do TaskDex (opcional)" />}
        <label className="personal" title="Sem Slack, TaskDex, plugins, esteira ou MCPs da Acme">
          <input type="checkbox" checked={personal} onChange={(e) => setPersonal(e.target.checked)} /> Pessoal
        </label>
        <button className="btn" disabled={busy || !text.trim()} onClick={send}>Criar pedido</button>
      </div>
      {err && <div className="small" style={{ color: 'var(--bad)', marginTop: 6 }}>{err}</div>}
    </div>
  )
}

/**
 * Terminal de uma sessão num painel sobre a tela. Sessão com cadeira é só leitura (I6): sem digitação nem
 * recado, porque o trabalho dela chega pela fila; encerrar continua. As outras (a orquestradora, avulsas da
 * V1) seguem como antes: digitação no Mac e recado.
 */
function SessionPanel({ s, live, bus, onClose, desktop }: { s: Sess; live: Live; bus: any; onClose: () => void; desktop: boolean }) {
  const [say, setSay] = useState('')
  const sayRef = useRef<HTMLTextAreaElement>(null)
  const st = STATUS[s.status]
  const readOnly = !!s.cadeira
  const send = () => { if (say.trim()) { call(`/api/sessions/${s.id}/prompt`, { text: say }); setSay('') } }
  useEffect(() => imgDrop.on((sid, path) => {
    if (sid !== s.id || readOnly) return
    setSay((v) => (v && !/\s$/.test(v) ? v + ' ' : v) + path)
    sayRef.current?.focus()
  }), [s.id, readOnly])
  return (
    <div className="card term-card full" data-sid={readOnly ? undefined : s.id}>
      <div className="card-h">
        <div className="term-meta">
          <span className={'dot ' + (st?.tone ?? 'off') + (s.status === 'trabalhando' ? ' pulse' : '')} />
          <b>{s.name}</b><span>{s.cadeira ? `cadeira ${s.cadeira}` : s.role}</span><span>· {st?.label ?? s.status}</span>
          <span>· {fmtTokens(s.tokens_in + s.tokens_out)} tokens</span>
          <span className="small" style={{ fontFamily: 'var(--mono)' }}>{s.id.slice(0, 8)}</span>
          {readOnly && <span className="pill" title="o Patrick não digita no terminal de uma cadeira (I6)">só leitura</span>}
        </div>
        <div className="tabs">
          {s.status !== 'encerrada' && s.role !== 'orquestradora' && <button onClick={async () => { if (await ask(`Encerrar a sessão ${s.name}?`, { danger: true, ok: 'Encerrar' })) call(`/api/sessions/${s.id}/kill`, {}) }}>Encerrar</button>}
          <button className="term-x" title="Fechar terminal" onClick={onClose}>×</button>
        </div>
      </div>
      <Terminal sid={s.id} live={live} bus={bus} desktop={desktop} readOnly={readOnly} />
      {s.status !== 'encerrada' && !readOnly && (
        <div className="say">
          <textarea ref={sayRef} rows={1} value={say} onChange={(e) => setSay(e.target.value)} placeholder={`Mandar recado para ${s.name}…`}
            onKeyDown={(e) => { if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); send() } }} />
          <button className="btn small" onClick={send}>Enviar</button>
        </div>
      )}
    </div>
  )
}

function Question({ q, who, onSelect, desktop }: { q: Snapshot['questions'][0]; who: string; onSelect: () => void; desktop: boolean }) {
  const [a, setA] = useState('')
  const [busy, setBusy] = useState(false)
  if (q.kind === 'permissao') return (
    <div className="q">
      <div className="who"><span style={{ cursor: 'pointer' }} onClick={onSelect}>{who} · 🛡 permissão</span><span>{ago(q.ts)}</span></div>
      <p>{q.question}</p>
      <div className="row" style={{ gap: 8 }}>
        <button className="btn ghost small" disabled={busy} onClick={() => { setBusy(true); call(`/api/questions/${q.id}/answer`, { answer: '3' }) }}>Negar</button>
        <button className="btn ghost small" disabled={busy} onClick={() => { setBusy(true); call(`/api/questions/${q.id}/answer`, { answer: '1' }) }}>Permitir</button>
        <button className="btn small" disabled={busy} onClick={() => { setBusy(true); call(`/api/questions/${q.id}/answer`, { answer: '2' }) }} title="Se o menu do Claude não oferecer &quot;sempre&quot; (comando composto), permite só esta vez">Permitir sempre</button>
      </div>
    </div>
  )
  // Sem meta (pedido de entrada de um MCP ou do agente no terminal): resposta por texto, no cartão comum.
  if (q.kind === 'acesso' && q.meta) return (
    <div className="q">
      <div className="who"><span style={{ cursor: 'pointer' }} onClick={onSelect}>{who} · 🔑 acesso a MCP</span><span>{ago(q.ts)}</span></div>
      <p>{q.question}</p>
      {desktop ? (
        <div className="row" style={{ gap: 8 }}>
          <button className="btn ghost small" onClick={() => call(`/api/questions/${q.id}/answer`, { answer: 'Patrick negou o acesso a este MCP; siga sem ele.' })}>Negar</button>
          <button className="btn small" disabled={busy} onClick={() => { setBusy(true); call('/api/mcps/login', { name: q.meta, question: q.id }).catch(() => setBusy(false)) }}>
            {busy ? 'Login aberto no navegador…' : `Entrar no ${q.meta}`}
          </button>
        </div>
      ) : <div className="muted small">O login abre o navegador do Mac: faça pelo Mac.</div>}
    </div>
  )
  return (
    <div className="q">
      <div className="who"><span style={{ cursor: 'pointer' }} onClick={onSelect}>{who} · {q.kind === 'compra' ? '💳 compra' : q.kind === 'producao' ? '🚦 aprovar produção' : q.kind === 'credencial' || q.kind === 'acesso' ? '🔑 acesso ou credencial' : 'decisão de negócio'}</span><span>{ago(q.ts)}</span></div>
      <p>{q.question}</p>
      <textarea value={a} onChange={(e) => setA(e.target.value)} placeholder="Sua resposta…" />
      <div className="row"><button className="btn small" disabled={!a.trim()} onClick={() => call(`/api/questions/${q.id}/answer`, { answer: a })}>Responder</button></div>
    </div>
  )
}

function Spark({ data, color }: { data?: number[]; color: string }) {
  const d = data?.length ? data : [0]
  const pts = d.map((v, i) => `${(i / Math.max(1, d.length - 1)) * 100},${40 - Math.min(100, v) * 0.38}`).join(' ')
  return (
    <svg className="spark" viewBox="0 0 100 40" preserveAspectRatio="none">
      <polygon points={`0,40 ${pts} 100,40`} fill={color} opacity=".12" />
      <polyline points={pts} fill="none" stroke={color} strokeWidth="1.4" vectorEffect="non-scaling-stroke" />
    </svg>
  )
}

const barTone = (p: number) => (p >= 90 ? 'bad' : p >= 75 ? 'warn' : '')

function SystemPanel({ m }: { m: Metrics }) {
  const cpu = Math.round(m.cpu ?? 0)
  const mem = m.mem_total ? Math.round(((m.mem_used ?? 0) / m.mem_total) * 100) : 0
  const swap = m.swap_total ? Math.round(((m.swap_used ?? 0) / m.swap_total) * 100) : 0
  return (
    <section className="sec card" style={{ padding: 14 }}>
      <h4>Sistema <span className="muted small">{m.cores ?? '–'} núcleos</span></h4>
      <div className="metric"><span className="k">CPU</span><span className="v">{cpu}%</span><div className="bar"><i className={barTone(cpu)} style={{ width: cpu + '%' }} /></div></div>
      <Spark data={m.hist_cpu} color="#5ee1ff" />
      <div className="metric"><span className="k">Memória</span><span className="v">{fmtGB(m.mem_used)} / {fmtGB(m.mem_total)} GB</span>
        <div className="bar" style={{ position: 'relative' }}><i className={barTone(mem)} style={{ width: mem + '%' }} />
          {m.mem_cap && m.mem_total ? <b style={{ position: 'absolute', top: -2, bottom: -2, width: 2, background: 'var(--bad)', left: (m.mem_cap / m.mem_total) * 100 + '%' }} /> : null}</div></div>
      <div className="muted small" style={{ marginTop: -4, marginBottom: 6 }}>Teto {fmtGB(m.mem_cap)} GB: acima dele hiberna ou pausa agentes; abaixo de {fmtGB((m.mem_cap ?? 0) - 1024 ** 3)} GB retoma.</div>
      <Spark data={m.hist_mem} color="#8d7bff" />
      <div className="metric"><span className="k">Swap</span><span className="v">{fmtGB(m.swap_used)} GB</span><div className="bar"><i className={barTone(swap)} style={{ width: swap + '%' }} /></div></div>
      <div className="metric"><span className="k">Processos claude</span><span className="v">{m.claude_procs ?? 0} · {fmtGB(m.claude_mem)} GB</span></div>
    </section>
  )
}

function AccountPanel({ snap }: { snap: Snapshot }) {
  const a = snap.account
  const h5 = a.h5 ?? 0, d7 = a.d7 ?? 0
  return (
    <section className="sec card" style={{ padding: 14 }}>
      <h4>Conta Claude <button className="btn ghost small" onClick={() => call('/api/switch', {})}>Trocar agora</button></h4>
      <div className="small" style={{ marginBottom: 10, fontFamily: 'var(--mono)' }}>{a.email ?? 'lendo switcher…'}</div>
      <div className="metric"><span className="k">Janela de 5h</span><span className="v">{h5}%</span><div className="bar"><i className={barTone(h5)} style={{ width: h5 + '%' }} /></div></div>
      <div className="metric"><span className="k">Semana</span><span className="v">{d7}%</span><div className="bar"><i className={barTone(d7)} style={{ width: d7 + '%' }} /></div></div>
      <div className="muted small" style={{ margin: '4px 0 8px' }}>Troca preventiva a partir de 90%; no limite, troca e retoma sozinho. Abaixo, todas as trocas: do Maestro e do switcher.</div>
      {snap.switches.slice(0, 5).map((s) => (
        <div className="sw" key={s.id}>
          <span className="t">{clock(s.switched_at)}</span>
          <span className={'dot ' + (s.ok ? 'ok' : 'bad')} />
          <span className="what" title={s.detail}>{({ preventiva: 'preventiva', manual: 'manual', 'sessao-externa': 'externa', switcher: s.detail?.includes('outra pessoa') ? 'pool: foi para outra pessoa' : 'pelo switcher' } as Record<string, string>)[s.origin] ?? 'no limite'}{s.resumed_at ? ` · voltou em ${Math.max(1, Math.round((s.resumed_at - s.limit_at) / 1000))}s` : ''}</span>
          <span className="acct" title={s.account ?? ''}>{s.ok ? (s.account ?? '').split('@')[0].replace('tecnologia.', '') : 'sem folga'}</span>
        </div>
      ))}
    </section>
  )
}

function TokensPanel({ sessions, limit, onSelect }: { sessions: Sess[]; limit: number; onSelect: (s: string) => void }) {
  const list = [...sessions].sort((a, b) => (b.tokens_in + b.tokens_out) - (a.tokens_in + a.tokens_out)).slice(0, 10)
  const max = Math.max(1, ...list.map((s) => s.tokens_in + s.tokens_out))
  const total = sessions.reduce((n, s) => n + s.tokens_in + s.tokens_out, 0)
  const cache = sessions.reduce((n, s) => n + s.tokens_cache, 0)
  return (
    <section className="sec card" style={{ padding: 14 }}>
      <h4>Tokens por sessão <span className="muted small">{fmtTokens(total)} · cache {fmtTokens(cache)}</span></h4>
      {!list.length && <div className="muted small">Sem sessões ainda.</div>}
      {list.map((s) => {
        const t = s.tokens_in + s.tokens_out
        return (
          <div className="tok" key={s.id} onClick={() => onSelect(s.id)}>
            <span className="name"><span className={'dot ' + (STATUS[s.status]?.tone ?? 'off')} />{s.name}</span>
            <span className="v">{fmtTokens(t)}{s.status !== 'encerrada' && s.ctx ? ` · ctx ${Math.round((s.ctx / limit) * 100)}%` : ''}</span>
            <div className="bar"><i className={s.ctx > limit ? 'warn' : ''} style={{ width: (t / max) * 100 + '%' }} /></div>
          </div>
        )
      })}
    </section>
  )
}

/**
 * Chat com a orquestradora (o canal único do Patrick, Mac e celular): bolhas, as perguntas abertas como
 * cartões fixos no topo, o "Novo pedido" com o Composer e o campo de mensagem embaixo.
 */
function ChatView({ snap, onSelect }: { snap: Snapshot; onSelect: (sid: string) => void }) {
  const [txt, setTxt] = useState('')
  const [busy, setBusy] = useState(false)
  const [novo, setNovo] = useState(false)
  const end = useRef<HTMLDivElement>(null)
  const txtRef = useRef<HTMLTextAreaElement>(null)
  const chat = snap.chat ?? []
  const sid = snap.tasks.find((t) => t.id === 'orquestradora')?.chief ?? null
  const s = sid ? snap.sessions.find((x) => x.id === sid) : undefined
  const viva = !!s && s.status !== 'encerrada'
  const st = s ? STATUS[s.status] : undefined
  const ctx = viva && s!.ctx ? Math.round((s!.ctx / snap.ctx_limit) * 100) : 0
  const troca = !!snap.troca_pendente
  const perguntas = snap.questions.filter((q) => !q.answered_at)
  const name = (x: string) => snap.sessions.find((y) => y.id === x)?.name ?? x.slice(0, 8)
  useEffect(() => { end.current?.scrollIntoView({ block: 'end' }) }, [fimDoChat(chat)])
  const anexar = (caminhos: string[]) => { setTxt((v) => comAnexos(v, caminhos)); txtRef.current?.focus() }
  useEffect(() => chatDrop.on(anexar), [])
  const escolher = async () => { try { anexar(await pickAnexos()) } catch (e: any) { tell(e.message) } }
  const send = async () => {
    if (!txt.trim()) return
    setBusy(true)
    try { await call('/api/orquestradora/mensagem', { texto: txt }); setTxt('') } catch (e: any) { tell(e.message) } finally { setBusy(false) }
  }
  const parada = viva && ['erro', 'limite', 'ociosa', 'aguardando_voce'].includes(s!.status)
  const retomar = () => call('/api/orquestradora/retomar', {}).then((r: any) => r?.ok && tell(r.ok)).catch((e) => tell(e.message))
  const reiniciar = async () => {
    if (!(await ask('Reiniciar a orquestradora?\n\nEla é derrubada e volta em alguns segundos com o mesmo histórico. O que estiver no meio do turno é interrompido.', { danger: true, ok: 'Reiniciar' }))) return
    call('/api/orquestradora/reiniciar', {}).catch((e) => tell(e.message))
  }
  return (
    <div className="card chat-card">
      <div className="card-h">
        <div className="term-meta">
          <span className={'dot ' + (viva ? st?.tone ?? 'off' : 'off') + (s?.status === 'trabalhando' ? ' pulse' : '')} />
          <b>Orquestradora</b>
          <span>· {!s ? 'subindo…' : viva ? st?.label ?? s.status : 'fora do ar, voltando…'}</span>
          {ctx > 0 && <span>· contexto {ctx}%</span>}
          {troca && <span>· troca diária em andamento — suas mensagens vão para a sessão nova</span>}
        </div>
        <div className="tabs">
          <button className={novo ? 'on' : ''} onClick={() => setNovo(!novo)} title="Pedido com pasta, TaskDex ou modo pessoal: vira card-pai na hora">Novo pedido</button>
          <button className={parada && s!.status !== 'ociosa' ? 'on' : ''} disabled={!parada || troca} onClick={retomar} title="Manda &quot;continue&quot; sem derrubar a sessão: para quando ela parou por erro, limite ou login expirado">Retomar</button>
          <button disabled={!viva || troca} onClick={reiniciar} title={troca ? 'Troca diária em andamento: espere a sessão nova subir' : 'Derruba e reabre com o mesmo histórico'}>Reiniciar</button>
        </div>
      </div>
      <PlacarFaixa snap={snap} />
      {novo && <div className="chat-novo"><Composer onDone={() => setNovo(false)} /></div>}
      {perguntas.length > 0 && (
        <div className="chat-perguntas">
          {perguntas.map((q) => <Question key={q.id} q={q} who={name(q.sid)} desktop={!!snap.desktop} onSelect={() => onSelect(q.sid)} />)}
        </div>
      )}
      <div className="list chat-list">
        {!chat.length && <div className="empty">Fale com a orquestradora: peça um trabalho ou pergunte como está o lote.</div>}
        {chat.map((m) => {
          const eu = m.from_sid === 'patrick'
          const rotina = m.from_sid.startsWith('rotina:') ? m.from_sid.slice(7) : ''
          return (
            <div className={'bolha-linha' + (eu ? ' eu' : '')} key={m.id}>
              <div className={'bolha' + (eu ? ' eu' : '') + (rotina ? ' rotina' : '')}>
                <div className="bolha-t">{m.text}</div>
                <div className="bolha-m">{eu ? 'Você' : rotina ? `Rotina ${rotina}` : 'Orquestradora'} · {clock(m.ts)}{eu && !m.delivered_at && ' · na fila'}</div>
              </div>
            </div>
          )
        })}
        <div ref={end} />
      </div>
      <div className="say">
        {canPick() && <button className="btn small ghost" onClick={escolher} title="Anexar arquivo ou imagem (também dá para arrastar para cá)">📎</button>}
        <textarea ref={txtRef} rows={1} value={txt} onChange={(e) => setTxt(e.target.value)}
          onKeyDown={(e) => { if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); send() } }}
          placeholder="Mensagem para a orquestradora… (Enter envia, Shift+Enter quebra a linha; arraste arquivos ou imagens para cá)" />
        <button className="btn small" disabled={busy || !txt.trim()} onClick={send}>Enviar</button>
      </div>
    </div>
  )
}

/**
 * Fatia 13: placar da semana no topo do Chat (critérios abertos, falta e cota de hoje), do `faixas.py --meta`
 * que o core roda no boot e a cada 2h, das 8h às 22h de Brasília. Todos os critérios entram na cobrança (meta Marrom).
 */
function PlacarFaixa({ snap }: { snap: Snapshot }) {
  const p = placarDoChat(snap.placar)
  if (!p) return null
  return (
    <div className="chat-placar">
      <div className="placar-h">
        <b>Placar da semana</b>
        {p.titulo && <span>· {p.titulo}</span>}
        {p.ts != null && <span>· atualizado {clock(p.ts)}</span>}
      </div>
      {p.alerta && <div className="placar-alerta">{p.alerta}</div>}
      {p.abertos.length > 0 ? (
        <div className="placar-itens">
          {p.abertos.map((c) => (
            <span key={c.criterio} className={'placar-item' + (c.cobrado ? '' : ' fora')}
              title={c.cobrado ? `agora ${c.agora} de ${c.meta}` : 'fora da cobrança: skill e rotina só quando ajudam'}>
              <b>{c.criterio}</b> falta {c.falta} · hoje {c.cota}{c.cobrado ? '' : ' · fora da cobrança'}
            </span>
          ))}
        </div>
      ) : p.ts != null && <div className="placar-ok">todos os critérios da meta batidos</div>}
      {p.erro && <div className="placar-erro">não atualizou: {p.erro}</div>}
    </div>
  )
}

const EV_ICON: Record<string, string> = { slack: '💬', taskdex: '◆', card: '▦', mcp: '⚙︎', contexto: '⟲', memoria: '▤', tarefa: '◆', sessao: '●', limite: '⚠', troca: '⇄', retomada: '↻', erro: '✕', pergunta: '?', celular: '📱', protecao: '🛡', aviso: '!', placar: '◎' }

function AtividadeView({ snap }: { snap: Snapshot }) {
  return (
    <div className="card" style={{ flex: 1, display: 'flex', flexDirection: 'column' }}>
      <div className="card-h"><h3>Atividade</h3></div>
      <div className="list">
        {snap.events.map((e) => (
          <div className="msg ev" key={e.id}>
            <span className="t">{clock(e.ts)}</span>
            <div><div className="h"><b>{EV_ICON[e.kind] ?? '·'} {e.kind}</b></div><div className="b">{e.text}</div></div>
          </div>
        ))}
      </div>
    </div>
  )
}
