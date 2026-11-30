import { useEffect, useMemo, useState } from 'react'
import { ask, tell } from './dialog'
import { ago, call, Card, clock, Snapshot, STATUS } from './api'
import { loteAberto, rotuloDosLotes } from './rigRegras'
import { NOTAS_DO_CHAT, seloDeRisco } from './mesaRegras'
import { destinoDoArrasto, etapaDoCard, seloDeMudaComportamento } from './quadroRegras'

const COLS: [string, string, string][] = [
  ['a_fazer', 'A fazer', 'var(--idle)'],
  ['fazendo', 'Fazendo', 'var(--accent-2)'],
  ['revisao', 'Revisão', 'var(--warn)'],
  ['feito', 'Feito', 'var(--ok)'],
]
const KIND: Record<string, string> = {
  entrega: '📦 entrega', revisao: '✅ verificação', reprovado: '↩︎ devolvido', doc: '📝 doc',
  evidencia: '🔎 evidência', bloqueio: '⛔ bloqueio', decisao: '⚖︎ decisão',
  parecer_passa: '🟢 parecer: passa', parecer_nao_passa: '🔴 parecer: não passa', lote: '▦ lote', conclusao: '🏁 conclusão',
  aprovado: '✅ aprovado', aprovado_revisora: '✅ aprovado pela revisora',
  qa_passa: '🟢 QA: passa', qa_nao_passa: '🔴 QA: não passa', qa_sem_ambiente: '🟠 QA: sem ambiente de teste', aprovado_qa: '✅ aprovado pelo QA',
  ...NOTAS_DO_CHAT,
}

/** Fatia 17: selo "alto risco" do card, com o motivo no title. O normal e o legado não levam selo. */
export function SeloDeRisco({ card }: { card: Pick<Card, 'risco' | 'risco_motivo'> }) {
  const s = seloDeRisco(card)
  return s ? <span className="selo risco" title={s.motivo || 'alto risco'}>{s.texto}</span> : null
}

/** ADR 008: selo "muda comportamento" do card marcado; o que não muda e o legado não levam selo. */
export function SeloDeMudaComportamento({ card }: { card: Pick<Card, 'muda_comportamento'> }) {
  const s = seloDeMudaComportamento(card)
  return s ? <span className="selo muda" title={s.dica}>{s.texto}</span> : null
}

/** Fatia 03 (ADR 008): etapa do card em Revisão ("em revisão" / "em QA"). */
function SeloDeEtapa({ card }: { card: Pick<Card, 'status' | 'etapa'> }) {
  const e = etapaDoCard(card)
  return e ? <span className={'selo etapa' + (e.texto === 'em QA' ? ' qa' : '')} title={e.dica}>{e.texto}</span> : null
}

/** selo "bloqueado" do card devolvido por estar travado, com a nota no title. Mover o card no Quadro o solta. */
function SeloDeBloqueio({ card }: { card: Pick<Card, 'bloqueio'> }) {
  return card.bloqueio ? <span className="selo bloqueio" title={`${card.bloqueio}\n(mover o card o solta: ele volta à fila)`}>⛔ bloqueado</span> : null
}

/** Selo do lote no card; o do lote aberto fica destacado. */
function Selo({ lote, abertos }: { lote: number | null; abertos?: number[] }) {
  if (!lote) return null
  const aberto = loteAberto(abertos, lote)
  return <span className={'pill' + (aberto ? ' warn' : '')} title={aberto ? 'lote aberto' : 'lote fechado'}>lote {lote}</span>
}

export function Board({ snap, onSelect }: { snap: Snapshot; onSelect: (sid: string) => void }) {
  // Abas = pedidos abertos; os pedidos ficam fora das colunas e os filhos entram por pai_id.
  const pedidos = useMemo(() => snap.cards.filter((c) => c.tipo === 'pedido' && c.status === 'aberto').sort((a, b) => a.id - b.id), [snap.cards])
  const [ped, setPed] = useState<number | 'todos'>('todos')
  const [open, setOpen] = useState<number | null>(null)
  const [adding, setAdding] = useState(false)
  const [sobre, setSobre] = useState<string | null>(null)
  useEffect(() => {
    if (ped === 'todos' && pedidos.length === 1) setPed(pedidos[0].id)
    if (ped !== 'todos' && !pedidos.some((p) => p.id === ped)) setPed('todos')
  }, [pedidos.map((p) => p.id).join(',')])
  const abertos = new Set(pedidos.map((p) => p.id))
  const cards = snap.cards.filter((c) => c.tipo !== 'pedido' && c.pai_id != null && (ped === 'todos' ? abertos.has(c.pai_id) : c.pai_id === ped))
  const name = nomeDe(snap)
  const sess = (sid: string | null) => snap.sessions.find((s) => s.id === sid)
  const card = snap.cards.find((c) => c.id === open)
  const lotes = rotuloDosLotes(snap.lotes_abertos)
  // Cancelar só arquiva (nada é apagado): os cards abertos do pedido saem do lote e os trabalhadores dele são encerrados.
  const cancelarPedido = async (id: number) => {
    if (!(await ask(`Cancelar o pedido #${id}? Os cards abertos dele são arquivados e saem do lote, e os trabalhadores dele são encerrados. Nada é apagado.`, { danger: true, ok: 'Cancelar pedido' }))) return
    try { await call(`/api/cards/${id}/cancelar`, {}) } catch (e: any) { tell(String(e.message || e)) }
  }

  // arrastar entre colunas usa o mesmo "Mover para" do popup; Revisão e Feito pedem o papel ou a mesa,
  // então soltar ali abre o popup do card em vez de mover.
  const soltar = async (k: string, e: React.DragEvent) => {
    e.preventDefault()
    setSobre(null)
    const id = Number(e.dataTransfer.getData('text/plain'))
    const c = snap.cards.find((x) => x.id === id)
    if (!c) return
    const d = destinoDoArrasto(c.status, k)
    if (d === 'nada') return
    if (d === 'popup') { setOpen(id); return }
    try { await call(`/api/cards/${id}/move`, { to: k, text: '' }) } catch (err: any) { tell(String(err.message || err)) }
  }

  return (
    <div className="card board-card">
      <div className="card-h">
        <h3>Quadro {lotes ? <span className="pill warn" title="um lote por pedido">{lotes}</span> : null}</h3>
        <div className="tabs" style={{ overflow: 'auto', maxWidth: '75%' }}>
          <button className={ped === 'todos' ? 'on' : ''} onClick={() => setPed('todos')}>Todos</button>
          {pedidos.map((p) => (
            <button key={p.id} className={ped === p.id ? 'on' : ''} onClick={() => setPed(p.id)} title={`pedido #${p.id}: ${p.title}`}>
              {p.pessoal ? '🔒 ' : p.taskdex_url ? '◆ ' : ''}#{p.id} {p.title.length > 24 ? p.title.slice(0, 23) + '…' : p.title}
            </button>
          ))}
          {ped !== 'todos' && <button onClick={() => setAdding(true)}>+ card</button>}
          {ped !== 'todos' && <button onClick={() => cancelarPedido(ped)}>cancelar pedido</button>}
        </div>
      </div>
      <div className="board">
        {COLS.map(([k, label, color]) => {
          const list = cards.filter((c) => c.status === k)
          return (
            <div className={'col' + (sobre === k ? ' drop' : '')} key={k}
              onDragOver={(e) => { e.preventDefault(); if (sobre !== k) setSobre(k) }}
              onDragLeave={(e) => { if (!e.currentTarget.contains(e.relatedTarget as Node)) setSobre(null) }}
              onDrop={(e) => soltar(k, e)}>
              <div className="col-h"><span className="dot" style={{ background: color, boxShadow: `0 0 8px ${color}` }} />{label}<span className="pill">{list.length}</span></div>
              <div className="col-b">
                {list.map((c) => {
                  const s = sess(c.assignee)
                  const n = snap.notes.filter((x) => x.card_id === c.id).length
                  return (
                    <div className="kcard" key={c.id} onClick={() => setOpen(c.id)} style={{ borderLeftColor: color }}
                      draggable={c.status !== 'revisao' && c.status !== 'feito'}
                      onDragStart={(e) => { e.dataTransfer.setData('text/plain', String(c.id)); e.dataTransfer.effectAllowed = 'move' }}>
                      <div className="kid">#{c.id}{ped === 'todos' ? ` · pedido #${c.pai_id}` : ''} <Selo lote={c.lote_id} abertos={snap.lotes_abertos} /> <SeloDeRisco card={c} /> <SeloDeMudaComportamento card={c} /> <SeloDeEtapa card={c} /> <SeloDeBloqueio card={c} /></div>
                      <div className="kt">{c.pessoal ? '🔒 ' : ''}{c.title}</div>
                      <div className="km">
                        {s ? <span className="who"><span className={'dot ' + (STATUS[s.status]?.tone ?? 'off')} />{s.name}</span> : <span className="muted">sem trabalhador</span>}
                        <span className="muted">{n ? `${n} nota${n > 1 ? 's' : ''} · ` : ''}{ago(c.updated_at)}</span>
                      </div>
                    </div>
                  )
                })}
                {!list.length && <div className="col-empty">—</div>}
              </div>
            </div>
          )
        })}
      </div>
      {!cards.length && <div className="muted small" style={{ padding: '0 14px 14px' }}>{pedidos.length ? 'A orquestradora ainda não quebrou este pedido em cards.' : 'Nenhum pedido aberto. Mande um pedido no chat: a orquestradora o quebra em cards e abre um lote; cada trabalhador leva o seu card até a Revisão, onde o revisor do lote dá o parecer.'}</div>}
      {card && <CardModal card={card} snap={snap} name={name} onClose={() => setOpen(null)} onSelect={onSelect} />}
      {adding && ped !== 'todos' && <NewCard pedido={ped} onClose={() => setAdding(false)} />}
    </div>
  )
}

/** Nome curto de quem escreveu (sessão, Patrick ou Maestro). */
export const nomeDe = (snap: Snapshot) => (sid: string | null) =>
  !sid ? '' : sid === 'patrick' ? 'Patrick' : sid === 'maestro' ? 'Maestro' : snap.sessions.find((s) => s.id === sid)?.name ?? sid.slice(0, 6)

/** Miolo do card (só leitura): pedido, lote, objetivo, critérios, quem está com ele e a linha do tempo das notas. */
export function CardDetalhe({ card, snap, name = nomeDe(snap), onSelect }: {
  card: Card; snap: Snapshot; name?: (s: string | null) => string; onSelect?: (s: string) => void
}) {
  const notes = snap.notes.filter((n) => n.card_id === card.id).sort((a, b) => a.id - b.id)
  const pedido = snap.cards.find((c) => c.id === card.pai_id)
  return (
    <>
      <div className="muted small">#{card.id}{pedido ? ` · pedido #${pedido.id}: ${pedido.title}` : ''} <Selo lote={card.lote_id} abertos={snap.lotes_abertos} /> <SeloDeRisco card={card} /> <SeloDeMudaComportamento card={card} /> <SeloDeEtapa card={card} /></div>
      <h2 style={{ margin: '4px 0 10px' }}>{card.pessoal ? '🔒 ' : ''}{card.title}</h2>
      {seloDeRisco(card)?.motivo && <div className="kv"><b>Por que é alto risco</b><p>{card.risco_motivo}</p></div>}
      {card.bloqueio && <div className="kv"><b>⛔ Bloqueado (fora da fila até ser solto)</b><p>{card.bloqueio}</p></div>}
      <div className="kv"><b>Objetivo e contexto</b><p>{card.description || '—'}</p></div>
      <div className="kv"><b>Critérios de aceite</b><p>{card.criteria || '—'}</p></div>
      <div className="kv row2">
        <span>Trabalhador: {card.assignee ? (onSelect ? <a onClick={() => onSelect(card.assignee!)}>{name(card.assignee)}</a> : name(card.assignee)) : '—'}{card.cadeira ? ` · cadeira ${card.cadeira}` : ''}</span>
        {card.pasta && <span className="small" style={{ fontFamily: 'var(--mono)' }}>{card.pasta}</span>}
      </div>
      <div className="timeline">
        {notes.map((n) => (
          <div key={n.id} className={'tl ' + n.kind}>
            <div className="h"><b>{KIND[n.kind] ?? n.kind}</b> · {name(n.sid)} · {clock(n.ts)}</div>
            <div className="b">{n.text}</div>
          </div>
        ))}
        {!notes.length && <div className="muted small">Sem notas ainda.</div>}
      </div>
    </>
  )
}

function CardModal({ card, snap, name, onClose, onSelect }: {
  card: Card; snap: Snapshot; name: (s: string | null) => string; onClose: () => void; onSelect: (s: string) => void
}) {
  const [txt, setTxt] = useState('')
  const [err, setErr] = useState('')
  const act = async (path: string, body: any) => {
    setErr('')
    try { await call(path, body); setTxt('') } catch (e: any) { setErr(String(e.message || e)) }
  }
  return (
    <div className="overlay" onClick={onClose}>
      <div className="modal wide" onClick={(e) => e.stopPropagation()}>
        <CardDetalhe card={card} snap={snap} name={name} onSelect={(s) => { onClose(); onSelect(s) }} />
        <textarea className="note-in" value={txt} onChange={(e) => setTxt(e.target.value)} placeholder="Nota sua (vai para o card) ou motivo ao mover…" />
        {err && <div className="small" style={{ color: 'var(--bad)' }}>{err}</div>}
        <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', marginTop: 8 }}>
          <button className="btn small" disabled={!txt.trim()} onClick={() => act(`/api/cards/${card.id}/note`, { text: txt })}>Anotar</button>
          {card.status === 'revisao'
            ? <span className="muted small" style={{ alignSelf: 'center' }}>Na Revisão, o card sai pela mesa de papéis da tela Rig: ✓ aprova, o lixo reprova.</span>
            : COLS.filter(([k]) => k !== card.status && k !== 'feito' && (k !== 'revisao' || loteAberto(snap.lotes_abertos, card.lote_id))).map(([k, l]) => (
              <button key={k} className="btn ghost small" onClick={() => act(`/api/cards/${card.id}/move`, { to: k, text: txt })}>Mover para {l}</button>
            ))}
          {card.lote_id && card.status !== 'feito' && (
            <button className="btn ghost small" disabled={!txt.trim()} title="Escreva o motivo na nota"
              onClick={() => act(`/api/cards/${card.id}/tirar_do_lote`, { motivo: txt })}>Tirar do lote</button>
          )}
          <span style={{ flex: 1 }} />
          <button className="btn ghost small" onClick={onClose}>Fechar</button>
        </div>
      </div>
    </div>
  )
}

function NewCard({ pedido, onClose }: { pedido: number; onClose: () => void }) {
  const [f, setF] = useState({ title: '', description: '', criteria: '' })
  const [err, setErr] = useState('')
  const set = (k: keyof typeof f) => (e: any) => setF({ ...f, [k]: e.target.value })
  return (
    <div className="overlay" onClick={onClose}>
      <div className="modal" onClick={(e) => e.stopPropagation()}>
        <h2>Novo card no pedido #{pedido}</h2>
        <div className="form">
          <input placeholder="Título" value={f.title} onChange={set('title')} />
          <textarea placeholder="Objetivo e contexto mínimo" value={f.description} onChange={set('description')} />
          <textarea placeholder="Critérios de aceite" value={f.criteria} onChange={set('criteria')} />
        </div>
        {err && <div className="small" style={{ color: 'var(--bad)' }}>{err}</div>}
        <div style={{ textAlign: 'right', marginTop: 12, display: 'flex', gap: 8, justifyContent: 'flex-end' }}>
          <button className="btn ghost" onClick={onClose}>Cancelar</button>
          <button className="btn" disabled={!f.title.trim()} onClick={() => call('/api/cards', { pai_id: pedido, ...f }).then(onClose).catch((e) => setErr(String(e.message || e)))}>Criar</button>
        </div>
      </div>
    </div>
  )
}

export function McpView({ snap }: { snap: Snapshot }) {
  const [f, setF] = useState({ name: '', url: '', header: '', secret: '' })
  const [err, setErr] = useState('')
  const [busy, setBusy] = useState(false)
  const conn = snap.connectors.items ?? []
  const acct = conn.filter((c) => c.account)
  const local = conn.filter((c) => !c.account)
  const save = async () => {
    setErr('')
    try { await call('/api/mcps/save', f); setF({ name: '', url: '', header: '', secret: '' }) } catch (e: any) { setErr(String(e.message || e)) }
  }
  const check = async () => { setBusy(true); await call('/api/mcps/check', {}).catch(() => {}); setTimeout(() => setBusy(false), 4000) }
  return (
    <div className="card" style={{ flex: 1, display: 'flex', flexDirection: 'column' }}>
      <div className="card-h">
        <h3>MCPs</h3>
        <button className="btn ghost small" onClick={check} disabled={busy}>{busy ? 'Conferindo…' : 'Reconferir agora'}</button>
      </div>
      <div className="list">
        <div className="mcp-sec">
          <h4>Fixos do Maestro <span className="muted small">entram em toda sessão com chave própria; não caem ao trocar de conta</span></h4>
          {[{ name: 'maestro', url: 'local', header: null, secret: null, enabled: 1 }, ...snap.mcps].map((m) => {
            const st = snap.mcp_status[m.name]
            return (
              <div className="mcp" key={m.name}>
                <span className={'dot ' + (!m.enabled ? 'off' : st?.ok ? 'ok' : st ? 'bad' : 'idle')} />
                <b>{m.name}</b>
                <span className="muted small url">{m.url}</span>
                <span className="small">{!m.enabled ? 'desligado' : st ? (st.ok ? `ok · ${st.ms}ms` : st.error ?? 'falhou') : 'conferindo…'}</span>
                {m.name !== 'maestro' && <>
                  <button className="btn ghost small" onClick={() => call('/api/mcps/toggle', { name: m.name })}>{m.enabled ? 'Desligar' : 'Ligar'}</button>
                  <button className="btn danger small" onClick={async () => (await ask(`Remover o MCP ${m.name} das sessões?`, { danger: true, ok: 'Remover' })) && call('/api/mcps/remove', { name: m.name })}>Remover</button>
                </>}
              </div>
            )
          })}
          <div className="form row">
            <input placeholder="nome (ex.: dados)" value={f.name} onChange={(e) => setF({ ...f, name: e.target.value })} />
            <input placeholder="URL https://…/mcp" value={f.url} onChange={(e) => setF({ ...f, url: e.target.value })} />
            <input placeholder="cabeçalho (ex.: X-MCP-Key)" value={f.header} onChange={(e) => setF({ ...f, header: e.target.value })} />
            <input placeholder="segredo: keychain:servico ou env:VAR" value={f.secret} onChange={(e) => setF({ ...f, secret: e.target.value })} />
            <button className="btn small" onClick={save}>Adicionar</button>
          </div>
          {err && <div className="small" style={{ color: 'var(--bad)' }}>{err}</div>}
          <div className="muted small" style={{ marginTop: 6 }}>O segredo nunca fica no Maestro: é lido do Keychain ou da variável na hora de abrir cada sessão. Sessões abertas antes de uma mudança aqui só a recebem quando forem reabertas.</div>
        </div>

        <div className="mcp-sec">
          <h4>
            Conectores da conta Claude <span className="muted small">conta {String(snap.connectors.account ?? snap.account.email ?? '…')} · mudam a cada troca</span>
          </h4>
          <label className="toggle">
            <input type="checkbox" checked={snap.claudeai_connectors} onChange={(e) => call('/api/mcps/connectors', { on: e.target.checked })} />
            <span>Usar conectores da conta nas sessões do Maestro</span>
          </label>
          <div className="muted small" style={{ margin: '4px 0 10px' }}>
            {snap.claudeai_connectors
              ? 'Ligado: as sessões veem os conectores da conta ativa. Não faça login neles: o login fica na conta do pool e outra pessoa passaria a usar como você.'
              : 'Desligado (recomendado): as sessões usam os MCPs fixos e os locais. Para usar um conector, traga-o para local: o login fica no seu Keychain e vale para qualquer conta.'}
          </div>
          {acct.map((c) => {
            const isLocal = local.some((l) => l.slug === c.slug)
            return (
              <div className="mcp" key={c.name}>
                <span className={'dot ' + (c.blocked ? 'off' : c.ok ? 'ok' : 'warn')} /><b>{c.name.replace('claude.ai ', '')}</b>
                <span className="small muted" style={{ flex: 1 }}>{c.blocked ? 'bloqueado para agentes' : isLocal ? 'já existe local (abaixo)' : c.state}</span>
                {!c.blocked && !isLocal && <button className="btn ghost small" onClick={() => call('/api/mcps/local', { name: c.name }).catch((e) => tell(e.message))}>Trazer para local</button>}
                <button className="btn ghost small" onClick={() => call('/api/mcps/block', { name: c.name })}>{c.blocked ? 'Desbloquear' : 'Bloquear'}</button>
              </div>
            )
          })}
          <h4 style={{ marginTop: 14 }}>Locais (login no seu Keychain) <span className="muted small">não dependem da conta; o switcher preserva esses logins a cada troca</span></h4>
          {!local.length && <div className="muted small">Nenhum ainda. Use “Trazer para local” num conector acima, ou deixe os agentes pedirem com pedir_mcp.</div>}
          {local.map((c) => (
            <div className="mcp" key={c.name}>
              <span className={'dot ' + (c.blocked ? 'off' : c.ok ? 'ok' : 'warn')} /><b>{c.name}</b>
              <span className="small muted" style={{ flex: 1 }}>{c.blocked ? 'bloqueado para agentes' : c.ok ? 'conectado (login local, vale para qualquer conta)' : 'precisa de login'}</span>
              {!c.ok && !c.blocked && snap.desktop && <button className="btn small" onClick={() => call('/api/mcps/login', { name: c.name })}>Entrar</button>}
              <button className="btn ghost small" onClick={() => call('/api/mcps/block', { name: c.name })}>{c.blocked ? 'Desbloquear' : 'Bloquear'}</button>
            </div>
          ))}
          {!conn.length && <div className="muted small">Lendo os conectores…</div>}
          {snap.connectors.at && <div className="muted small" style={{ marginTop: 8 }}>Conferido às {clock(snap.connectors.at)}. O Maestro reconfere sozinho depois de cada troca de conta.</div>}
        </div>
      </div>
    </div>
  )
}
