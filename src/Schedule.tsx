import { useState } from 'react'
import { ago, call, Schedule, Snapshot } from './api'
import { ask, tell } from './dialog'

const DAYS = ['Dom', 'Seg', 'Ter', 'Qua', 'Qui', 'Sex', 'Sáb']
const ALL = 0x7f
const WEEK = 0b0111110

function daysLabel(m: number) {
  if (m === ALL) return 'Todo dia'
  if (m === WEEK) return 'Seg a sex'
  if (m === 0b1000001) return 'Fim de semana'
  return DAYS.filter((_, i) => m & (1 << i)).join(', ')
}

function when(ms: number | null) {
  if (!ms) return '—'
  const d = new Date(ms)
  const today = new Date()
  const tomorrow = new Date(); tomorrow.setDate(today.getDate() + 1)
  const hm = d.toLocaleTimeString('pt-BR', { hour: '2-digit', minute: '2-digit' })
  if (d.toDateString() === today.toDateString()) return `hoje ${hm}`
  if (d.toDateString() === tomorrow.toDateString()) return `amanhã ${hm}`
  return `${d.toLocaleDateString('pt-BR', { weekday: 'short', day: '2-digit', month: '2-digit' })} ${hm}`
}

type Draft = { id?: number; title: string; prompt: string; cwd: string; taskdex: string; days: number; time: string }
const BLANK: Draft = { title: '', prompt: '', cwd: '', taskdex: '', days: WEEK, time: '09:00' }

export function ScheduleView({ snap }: { snap: Snapshot }) {
  const [d, setD] = useState<Draft | null>(null)
  const [err, setErr] = useState('')
  const list = snap.schedules ?? []
  const act = (a: string, id: number) => call(`/api/schedules/${a}`, { id }).catch((e) => tell(e.message))
  const save = async () => {
    if (!d) return
    setErr('')
    try { await call('/api/schedules/save', d); setD(null) } catch (e: any) { setErr(String(e.message || e)) }
  }
  // `last_task` guarda o id do último pedido da agenda (antes da V1, o id de uma tarefa).
  const pedido = (id: string | null) => (id ? snap.cards.find((c) => c.tipo === 'pedido' && String(c.id) === id) : undefined)

  return (
    <div className="card" style={{ flex: 1, display: 'flex', flexDirection: 'column' }}>
      <div className="card-h">
        <h3>Agenda</h3>
        {!d && <button className="btn small" onClick={() => { setErr(''); setD({ ...BLANK }) }}>＋ Nova agenda</button>}
      </div>
      <div className="list">
        {d && (
          <div className="task sched-form">
            <div className="form">
              <input value={d.title} onChange={(e) => setD({ ...d, title: e.target.value })} placeholder="nome (ex.: Resumo diário do TaskDex)" />
              <textarea value={d.prompt} onChange={(e) => setD({ ...d, prompt: e.target.value })} placeholder="o pedido que a orquestradora recebe em cada execução" />
              <div className="sched-days">
                {DAYS.map((l, i) => (
                  <button key={i} className={'chip' + (d.days & (1 << i) ? ' on' : '')} onClick={() => setD({ ...d, days: d.days ^ (1 << i) })}>{l}</button>
                ))}
                <span className="sched-presets">
                  <button className="btn ghost small" onClick={() => setD({ ...d, days: ALL })}>Todo dia</button>
                  <button className="btn ghost small" onClick={() => setD({ ...d, days: WEEK })}>Seg a sex</button>
                </span>
              </div>
              <div className="form row">
                <input type="time" value={d.time} onChange={(e) => setD({ ...d, time: e.target.value })} style={{ flex: '0 0 120px' }} />
                <input value={d.cwd} onChange={(e) => setD({ ...d, cwd: e.target.value })} placeholder="pasta (opcional)" />
                <input value={d.taskdex} onChange={(e) => setD({ ...d, taskdex: e.target.value })} placeholder="card do TaskDex (opcional)" />
              </div>
              {err && <div className="small" style={{ color: 'var(--bad)' }}>{err}</div>}
              <div style={{ display: 'flex', gap: 8, justifyContent: 'flex-end' }}>
                <button className="btn ghost small" onClick={() => setD(null)}>Cancelar</button>
                <button className="btn small" disabled={!d.prompt.trim() || !d.days} onClick={save}>Salvar</button>
              </div>
            </div>
          </div>
        )}
        {!list.length && !d && <div className="empty"><div><b>Nada agendado</b>Crie uma agenda para virar pedido da orquestradora em dias e horário fixos. Com o pedido anterior ainda aberto, a execução é pulada.</div></div>}
        {list.map((s: Schedule) => {
          const last = pedido(s.last_task)
          return (
            <div className={'task' + (s.enabled ? '' : ' off')} key={s.id}>
              <div className="top">
                <span className={'dot ' + (s.enabled ? 'ok' : 'off')} />
                <b>{s.title}</b>
                <span className="pill">{s.time} · {daysLabel(s.days)}</span>
                <span className="muted small">{s.enabled ? `próxima: ${when(s.next_at)}` : 'pausada'}</span>
                <span style={{ marginLeft: 'auto', display: 'flex', gap: 6 }}>
                  <button className="btn ghost small" onClick={() => act('run', s.id)}>Rodar agora</button>
                  <button className="btn ghost small" onClick={() => act('toggle', s.id)}>{s.enabled ? 'Pausar' : 'Retomar'}</button>
                  <button className="btn ghost small" onClick={() => { setErr(''); setD({ id: s.id, title: s.title, prompt: s.prompt, cwd: s.cwd ?? '', taskdex: s.taskdex ?? '', days: s.days, time: s.time }) }}>Editar</button>
                  <button className="btn danger small" onClick={async () => (await ask(`Excluir a agenda "${s.title}"?`, { danger: true, ok: 'Excluir' })) && act('remove', s.id)}>Excluir</button>
                </span>
              </div>
              <div className="p">{s.prompt.length > 300 ? s.prompt.slice(0, 300) + '…' : s.prompt}</div>
              <div className="muted small">
                {s.last_at ? <>última: {ago(s.last_at)}{last ? ` · pedido #${last.id} ${last.status}` : ''}</> : 'ainda não rodou'}
                {s.cwd ? <span style={{ fontFamily: 'var(--mono)' }}> · {s.cwd}</span> : null}
              </div>
            </div>
          )
        })}
      </div>
    </div>
  )
}
