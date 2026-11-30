import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { call, Snapshot } from './api'
import { tell } from './dialog'
import { anteriores, daHoje, Daily, destaqueDeSexta, precisaSalvar, textoDoCampo } from './dailyRegras'

const DIAS = ['domingo', 'segunda', 'terça', 'quarta', 'quinta', 'sexta', 'sábado']

function rotulo(dia: string) {
  const [y, m, d] = dia.split('-').map(Number)
  const w = new Date(Date.UTC(y, m - 1, d)).getUTCDay()
  return `${DIAS[w]}, ${String(d).padStart(2, '0')}/${String(m).padStart(2, '0')}`
}

/** Hoje em Brasília (UTC-3), se o snapshot ainda não trouxe `daily_hoje`. */
const hojeBrt = () => new Date(Date.now() - 3 * 3600_000).toISOString().slice(0, 10)

/** Texto de uma daily em edição direta: salva ao sair do campo e mostra "salvo". */
function Editor({ d, rows, onSalvo }: { d: Daily; rows: number; onSalvo: () => void }) {
  const [txt, setTxt] = useState(d.atual)
  const [foco, setFoco] = useState(false)
  // O texto do servidor quando a edição saiu: enquanto ele não mudar (PUT em voo ou que falhou), a edição fica na tela.
  const [base, setBase] = useState<string | null>(null)
  const [estado, setEstado] = useState<'' | 'salvando' | 'salvo' | 'erro'>('')
  // Texto novo do servidor (refazer, outra tela) entra quando o Patrick não está digitando nem esperando gravar.
  useEffect(() => {
    const r = textoDoCampo({ foco, base, local: txt, servidor: d.atual })
    if (r.txt !== txt) setTxt(r.txt)
    if (r.base !== base) setBase(r.base)
  }, [d.atual, foco, base])
  // O campo some sem blur (virada do dia em Brasília): grava o que estava sendo digitado.
  const ultimo = useRef({ txt, foco, base, d })
  ultimo.current = { txt, foco, base, d }
  useEffect(() => () => {
    const u = ultimo.current
    if ((u.foco || u.base !== null) && precisaSalvar(u.txt, u.d.atual)) {
      call(`/api/dailies/${u.d.dia}`, { texto: u.txt }, 'PUT').catch(() => {})
    }
  }, [])
  const salvar = async () => {
    setFoco(false)
    if (!precisaSalvar(txt, d.atual)) { setBase(null); return }
    setBase(d.atual)
    setEstado('salvando')
    try {
      await call(`/api/dailies/${d.dia}`, { texto: txt }, 'PUT')
      setEstado('salvo')
      onSalvo()
    } catch (e: any) {
      setEstado('erro')
      tell(String(e.message || e))
    }
  }
  return (
    <div className="daily-editor">
      <textarea value={txt} rows={rows} onFocus={() => { setFoco(true); setEstado('') }} onChange={(e) => setTxt(e.target.value)} onBlur={salvar} aria-label={`daily de ${d.dia}`} />
      <div className="daily-meta small muted">
        {estado === 'salvando' ? 'salvando…' : estado === 'salvo' ? <span className="daily-salvo">salvo</span> : estado === 'erro' ? 'não salvou' : ''}
        {d.editada && d.atual === d.editada && <span className="pill">editada por você</span>}
      </div>
    </div>
  )
}

export function DailyView({ snap }: { snap: Snapshot }) {
  const hoje = snap.daily_hoje ?? hojeBrt()
  const [historico, setHistorico] = useState<Daily[]>([])
  const [pedindo, setPedindo] = useState(false)
  // O histórico inteiro vem da rota; o snapshot traz as mais recentes ao vivo (o texto novo das 18h ou do refazer).
  const chaveSnap = (snap.dailies ?? []).map((x) => `${x.dia}:${x.gerada_em}:${x.editada_em}`).join(',')
  // Também depois de cada edição salva: a daily antiga (fora das do snapshot) só muda por aqui.
  const buscar = useCallback(() => {
    call<{ dailies: Daily[] }>('/api/dailies').then((r) => setHistorico(r.dailies)).catch(() => {})
  }, [])
  useEffect(buscar, [chaveSnap, buscar])
  const lista = useMemo(() => {
    const m = new Map<string, Daily>()
    for (const x of historico) m.set(x.dia, x)
    for (const x of snap.dailies ?? []) m.set(x.dia, x)
    return [...m.values()].sort((a, b) => (a.dia < b.dia ? 1 : -1))
  }, [historico, snap.dailies])
  const atual = daHoje(lista, hoje)
  const sexta = destaqueDeSexta(lista, hoje)
  const antes = anteriores(lista, hoje)

  const refazer = async () => {
    setPedindo(true)
    try {
      await call('/api/dailies/refazer', {})
      tell('Pedido mandado à orquestradora: a daily de hoje volta nesta aba.')
    } catch (e: any) {
      tell(String(e.message || e))
    } finally {
      setPedindo(false)
    }
  }

  return (
    <div className="card daily" style={{ flex: 1, display: 'flex', flexDirection: 'column' }}>
      <div className="card-h">
        <h3>Daily · {rotulo(hoje)}</h3>
        <button className="btn small" onClick={refazer} disabled={pedindo}>{pedindo ? 'pedindo…' : '↻ refazer agora'}</button>
      </div>
      <div className="list daily-list">
        {sexta && (
          <section className="daily-dia daily-destaque">
            <h4>De sexta ({rotulo(sexta.dia)}): o que ficou antes do fim de semana</h4>
            <Editor d={sexta} rows={8} onSalvo={buscar} />
          </section>
        )}
        <section className="daily-dia daily-hoje">
          <h4>Hoje</h4>
          {atual
            ? <Editor key={atual.dia} d={atual} rows={14} onSalvo={buscar} />
            : <p className="muted">A daily de hoje sai às 18h de Brasília, de segunda a sexta. Para ter agora, use “refazer agora”.</p>}
        </section>
        {antes.length > 0 && <h4 className="daily-sub">Dias anteriores</h4>}
        {antes.map((x) => (
          <details key={x.dia} className="daily-dia">
            <summary>{rotulo(x.dia)}{x.editada && x.atual === x.editada ? ' · editada' : ''}<span className="muted small"> — {x.atual.split('\n')[0].slice(0, 90)}</span></summary>
            <Editor d={x} rows={10} onSalvo={buscar} />
          </details>
        ))}
      </div>
    </div>
  )
}
