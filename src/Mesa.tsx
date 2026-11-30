import { KeyboardEvent, MouseEvent, ReactNode, useEffect, useRef, useState } from 'react'
import { ago, call, openExternal, revisaoDoLote, Snapshot } from './api'
import { acaoDaTecla, acoesDoCard, conferirExibido, corpoDaReprovacao, ePassa, Exibido, focoSolto, gestoVale, MOTIVOS, paraAprovarEmLote } from './feedRegras'
import { aprovadosNoChat, corteDaMesa, decididosPorEla, DecididoPorEla, LIMITES, listaDeSuposicoes, papelAberto, papelDaEntrega, PapelNaPilha, parecerParaOPatrick, pilhaDaMesa, rotuloDoParecer, seloDeRisco, trechosDaProva } from './mesaRegras'
import { rotuloDosLotes } from './rigRegras'

type Msg = { t: string; erro?: boolean } | null

/**
 * Mesa de papéis da orquestradora (fatia 10; substitui o Feed da 07). Na pilha só chega trabalho pronto: o card
 * com "passa" da revisora do rig e o travado (I1). Clicar num papel abre o que a dev fez em linguagem humana, as
 * suposições, a prova e o parecer da revisora. ✓ aprova com o parecer da tela (a rota recusa se ele mudou);
 * a lixeira reprova com um motivo pronto de um clique e texto opcional, e o card volta à dev com a lição. O
 * travado tem o selo e "tentar de novo". "✓ todos que passaram (N)" é a aprovação em lote da 07.
 * Fatia 17 (ADR 007): a pilha só recebe o alto risco (com o selo e o motivo), o legado e o travado; o normal a
 * revisora aprova sozinha e aparece na aba "decididos por ela" (7 dias, só leitura, com "insistir").
 */
export function Mesa({ snap, onClose }: { snap: Snapshot; onClose: () => void }) {
  const itens = revisaoDoLote(snap)
  const pilha = pilhaDaMesa(itens)
  const decididos = decididosPorEla(snap)
  const [aba, setAba] = useState<'papeis' | 'decididos'>('papeis')
  const [aberto, setAberto] = useState<number | null>(null)
  const agiu = useRef<number | null>(null)
  const [msg, setMsg] = useState<Msg>(null)
  const [busy, setBusy] = useState(false)
  const pa = papelAberto(aberto, pilha, agiu.current, aprovadosNoChat(snap.notes))
  const papel = pa.id == null ? null : pilha.find((p) => p.id === pa.id) ?? null

  // O papel aberto saiu da pilha: volta à pilha (com aviso, se o Patrick não agiu nele; fatia 21: aprovado no Chat).
  useEffect(() => {
    if (aberto != null && pa.id == null) {
      setAberto(null)
      if (pa.aviso) setMsg({ t: pa.aviso, erro: pa.erro })
    }
  })
  useEffect(() => {
    const esc = (e: globalThis.KeyboardEvent) => {
      if (e.key !== 'Escape' || (e.target as HTMLElement)?.closest?.('textarea, input, select')) return
      if (aberto != null) setAberto(null)
      else onClose()
    }
    window.addEventListener('keydown', esc)
    return () => window.removeEventListener('keydown', esc)
  }, [aberto, onClose])

  const passaram = paraAprovarEmLote(itens)
  const aprovarPassaram = async () => {
    if (!passaram.length || busy) return
    setBusy(true); setMsg(null)
    try {
      const res = await call<{ aprovados: number[]; pulados: number[] }>('/api/cards/aprovar_passaram', { itens: passaram })
      const p = res.pulados.length ? `; ${res.pulados.length} pulado${res.pulados.length > 1 ? 's' : ''} (mudou desde a tela)` : ''
      setMsg({ t: `${res.aprovados.length} aprovado${res.aprovados.length === 1 ? '' : 's'}${p}` })
    } catch (e: any) { setMsg({ t: String(e.message || e), erro: true }) }
    setBusy(false)
  }

  return (
    <div className="overlay mesa-ov" onClick={onClose}>
      <div className="modal mesa" onClick={(e) => e.stopPropagation()} role="dialog" aria-label="Mesa de papéis">
        <div className="card-h mesa-h">
          <h3>
            {papel ? <button className="mesa-voltar" onClick={() => setAberto(null)} title="Voltar à pilha">‹ pilha</button> : 'Mesa de papéis'}
            {rotuloDosLotes(snap.lotes_abertos) ? <span className="pill warn">{rotuloDosLotes(snap.lotes_abertos)}</span> : null}
          </h3>
          <div className="row" style={{ gap: 8 }}>
            {!papel && aba === 'papeis' && pilha.length > 0 && (
              <button className="btn small" disabled={busy || !passaram.length} onClick={aprovarPassaram} title="Aprova cada um com o parecer que está na tela">
                ✓ todos que passaram ({passaram.length})
              </button>
            )}
            <button className="term-x" title="Fechar (Esc)" onClick={onClose}>×</button>
          </div>
        </div>
        {!papel && (
          <div className="mesa-abas" role="tablist">
            <button role="tab" aria-selected={aba === 'papeis'} className={aba === 'papeis' ? 'on' : ''} onClick={() => setAba('papeis')}>papéis ({pilha.length})</button>
            <button role="tab" aria-selected={aba === 'decididos'} className={aba === 'decididos' ? 'on' : ''} onClick={() => setAba('decididos')}
              title="Cards de risco normal que a revisora (ou o QA, no card que muda comportamento) aprovou sozinha nos últimos 7 dias">decididos por ela ({decididos.length})</button>
          </div>
        )}
        {msg && <div className={'mesa-msg small' + (msg.erro ? ' erro' : '')}>{msg.t}</div>}
        <div className="mesa-corpo">
          {!papel && aba === 'decididos' ? (
            <Decididos itens={decididos} onMsg={setMsg} />
          ) : papel ? (
            <PapelAberto key={papel.id} p={papel} snap={snap} onAgiu={(id) => { agiu.current = id }} onMsg={setMsg} />
          ) : pilha.length ? (
            <div className="pilha">
              {pilha.map((p) => (
                <button key={p.id} className={'papel-mini' + (p.travado ? ' travado' : '')} onClick={() => { setMsg(null); agiu.current = null; setAberto(p.id) }}>
                  <div className="papel-mini-h"><b>#{p.id}</b><span className="t">{p.titulo}</span>{p.travado && <span className="selo">travado</span>}
                    {p.risco && <span className="selo risco" title={p.risco.motivo}>{p.risco.texto}</span>}</div>
                  {p.risco?.motivo && <div className="small papel-risco">⚠ {p.risco.motivo}</div>}
                  <div className="papel-mini-r">{p.resumo || <span className="muted">sem resumo</span>}</div>
                  <div className="muted small">{p.cadeira ?? 'cadeira ?'} · {ago(p.item.card.updated_at)}</div>
                </button>
              ))}
            </div>
          ) : (
            <div className="empty mesa-vazia-t">
              <div><b>Mesa vazia</b>Aqui só chega o alto risco: quando um card de alto risco passar na revisora do rig, o papel dele aparece aqui. O de risco normal a revisora aprova sozinha (aba "decididos por ela"); o "não passa" volta sozinho à dev.</div>
            </div>
          )}
        </div>
      </div>
    </div>
  )
}

/**
 * Um papel aberto. Vale a regra do feed: o (card, parecer) fica congelado na tela; se o snapshot troca o parecer,
 * aparece "mudou — confira" e o ✓ fica ignorado por 800 ms. → aprova e ← abre a lixeira com o papel em foco.
 */
function PapelAberto({ p, snap, onAgiu, onMsg }: { p: PapelNaPilha; snap: Snapshot; onAgiu: (id: number) => void; onMsg: (m: Msg) => void }) {
  const r = p.item
  const raiz = useRef<HTMLDivElement>(null)
  const exibido = useRef<Exibido | null>(null)
  const tratado = useRef<Exibido | null>(null)
  const [mudou, setMudou] = useState(false)
  const [lixo, setLixo] = useState(false)
  const [busy, setBusy] = useState(false)
  exibido.current = conferirExibido(exibido.current, r.card.id, r.parecer?.id ?? null, Date.now()).exibido
  useEffect(() => {
    const ex = exibido.current, ant = tratado.current
    if (!ex || ex === ant) return
    tratado.current = ex
    if (!ant) { if (focoSolto(document.activeElement as HTMLElement | null)) raiz.current?.focus({ preventScroll: true }); return }
    setMudou(true)
  })

  const papel = papelDaEntrega(r.entrega?.text ?? '')
  const parecer = parecerParaOPatrick(r.parecer?.text ?? '', r.parecer?.resumo)
  const pedido = snap.cards.find((c) => c.id === r.card.pai_id)
  const acoes = acoesDoCard(r)
  const passa = !!r.parecer && ePassa(r.parecer.kind)
  const risco = seloDeRisco(r.card)

  const aprovar = async () => {
    if (!r.parecer || busy || lixo) return
    if (!gestoVale(exibido.current, r.card.id, r.parecer.id, Date.now())) return
    setBusy(true); onMsg(null); setMudou(false); onAgiu(r.card.id)
    try { await call(`/api/cards/${r.card.id}/aprovar`, { parecer: r.parecer.id }); onMsg({ t: `#${r.card.id} aprovado ✓` }) }
    catch (e: any) { onMsg({ t: String(e.message || e), erro: true }); setBusy(false) }
  }
  const tentarDeNovo = async () => {
    if (!r.travado || busy || lixo) return
    setBusy(true); onMsg(null); setMudou(false); onAgiu(r.card.id)
    try { onMsg({ t: (await call<{ ok: string }>(`/api/cards/${r.card.id}/tentar_de_novo`, {})).ok }) }
    catch (e: any) { onMsg({ t: String(e.message || e), erro: true }); setBusy(false) }
  }
  const tecla = (e: KeyboardEvent) => {
    if ((e.target as HTMLElement).closest('textarea, input, select, button')) return
    if (e.key !== 'ArrowRight' && e.key !== 'ArrowLeft') return
    e.preventDefault()
    const a = acaoDaTecla(e)
    if (a === 'aprovar' && acoes.includes('aprovar')) aprovar()
    else if (a === 'reprovar' && acoes.includes('reprovar') && !busy) setLixo(true)
  }

  return (
    <div className="papel-wrap" tabIndex={0} ref={raiz} onKeyDown={tecla}>
      <article className={'papel' + (r.travado ? ' travado' : '')}>
        {r.travado && <div className="selo grande" title='3 "não passa" seguidos da revisora: decida você'>travado</div>}
        <header>
          <div className="papel-num">#{r.card.id} · {r.card.pessoal ? '🔒 ' : ''}{r.card.cadeira ?? 'cadeira ?'}</div>
          <h2>{r.card.title}</h2>
          {pedido && <div className="muted small">pedido #{pedido.id}: {pedido.title}</div>}
          {risco && <div className="papel-risco"><span className="selo risco">{risco.texto}</span> {risco.motivo}{' · o ✓ é o OK de produção'}</div>}
        </header>
        <section>
          <h4>O que fiz</h4>
          {papel.resumo
            ? <Cortado texto={papel.resumo} limite={LIMITES.resumo}>{(t) => <p className="papel-resumo">{t}</p>}</Cortado>
            : <p className="muted">a entrega não trouxe resumo</p>}
        </section>
        <section>
          <h4>Suposições</h4>
          {papel.suposicoes.trim()
            ? <Cortado texto={papel.suposicoes} limite={LIMITES.suposicoes}>{(t) => <ul className="papel-sup">{listaDeSuposicoes(t).map((s, i) => <li key={i}>{s}</li>)}</ul>}</Cortado>
            : <p className="muted small">nenhuma: decidiu sem precisar assumir nada</p>}
        </section>
        <section>
          <h4>Prova</h4>
          {papel.prova.trim()
            ? <Cortado texto={papel.prova} limite={LIMITES.prova}>{(t) => trechosDaProva(t).map((x, i) => x.tipo === 'codigo'
              ? <pre key={i} className="papel-codigo">{x.texto}</pre>
              : <p key={i} className="papel-prova">{x.partes.map((y, j) => y.link
                ? <a key={j} href={y.link} onClick={(e: MouseEvent) => { e.preventDefault(); openExternal(y.link!) }}>{y.texto}</a>
                : <span key={j}>{y.texto}</span>)}</p>)}</Cortado>
            : <p className="muted small">sem prova</p>}
        </section>
        <section className={'papel-parecer ' + (passa ? 'passa' : 'nao')}>
          <h4>{rotuloDoParecer(r.parecer?.kind ?? '')}</h4>
          {parecer.veredito && <p className="papel-veredito"><b>{parecer.veredito}</b></p>}
          {parecer.detalhe && (
            <Cortado texto={parecer.detalhe} limite={parecer.veredito ? 0 : LIMITES.veredito} rotulo={parecer.veredito ? 'ver detalhe' : 'ver mais'}>
              {(t) => t ? <p className="papel-parecer-detalhe">{t}</p> : null}
            </Cortado>
          )}
        </section>
      </article>
      {mudou && <div className="small" style={{ color: 'var(--warn)' }}>mudou — confira</div>}
      {lixo ? (
        <Lixeira id={r.card.id} onVoltar={() => { setLixo(false); raiz.current?.focus({ preventScroll: true }) }} onAntes={() => { onMsg(null); onAgiu(r.card.id) }}
          onFeito={(t) => onMsg({ t })} />
      ) : (
        <div className="papel-acoes">
          {acoes.includes('reprovar') && <button className="btn ghost lixo" disabled={busy} onClick={() => setLixo(true)} title="Jogar no lixo (←)">🗑 Lixo</button>}
          {acoes.includes('tentar_de_novo') && <button className="btn ghost" disabled={busy} onClick={tentarDeNovo}>↻ Tentar de novo</button>}
          {acoes.includes('aprovar') && <button className="btn check" disabled={busy} onClick={aprovar} title="Aprovar (→)">✓ {r.travado ? 'Aprovar mesmo assim' : 'Aprovar'}</button>}
        </div>
      )}
      <div className="muted small papel-dica">→ aprova · ← lixo, com o papel em foco · Esc volta à pilha</div>
    </div>
  )
}

/**
 * V2.4: o texto acima do limite aparece cortado, com "ver mais" que expande e "ver menos" que volta. O papel
 * novo já chega curto (o servidor recusa acima do limite); o corte é para os papéis antigos e o detalhe do parecer.
 */
function Cortado({ texto, limite, rotulo = 'ver mais', children }: { texto: string; limite: number; rotulo?: string; children: (t: string) => ReactNode }) {
  const [aberto, setAberto] = useState(false)
  const c = corteDaMesa(texto, limite)
  return (
    <>
      {children(aberto || !c.cortado ? texto : c.texto)}
      {c.cortado && <button className="ver-mais" onClick={() => setAberto(!aberto)}>{aberto ? 'ver menos' : rotulo}</button>}
    </>
  )
}

const DESTINOS: [string, string][] = [
  ['insistir', 'volta à dev, na frente da fila'],
  ['tirar_do_lote', 'sai do lote, volta a A fazer'],
  ['replanejar', 'arquiva e a orquestradora refaz'],
]

/**
 * Aba "decididos por ela" (fatia 17): os cards de risco normal que a revisora aprovou sozinha nos últimos 7 dias,
 * só leitura. "Insistir" reabre o card na frente da fila da dev, com um motivo pronto (vira lição de peso alto).
 */
function Decididos({ itens, onMsg }: { itens: DecididoPorEla[]; onMsg: (m: Msg) => void }) {
  const [insistindo, setInsistindo] = useState<number | null>(null)
  if (!itens.length) {
    return <div className="empty mesa-vazia-t"><div><b>Nada decidido por ela</b>Nos últimos 7 dias a revisora não aprovou sozinha nenhum card de risco normal.</div></div>
  }
  return (
    <div className="decididos">
      {itens.map((d) => (
        <div key={d.id} className="decidido">
          <div className="decidido-h"><b>#{d.id}</b><span className="t">{d.titulo}</span><span className="muted small">{d.cadeira ?? 'cadeira ?'} · {ago(d.quando)}</span></div>
          <div className="small">{d.resumo || <span className="muted">sem resumo</span>}</div>
          {d.parecer && <div className="muted small">{d.quem}: {d.parecer}</div>}
          {insistindo === d.id ? (
            <Lixeira id={d.id} soInsistir onVoltar={() => setInsistindo(null)} onAntes={() => onMsg(null)}
              onFeito={() => { setInsistindo(null); onMsg({ t: `#${d.id} reaberto: voltou à frente da fila da dev, com a lição` }) }} />
          ) : (
            <div><button className="btn ghost small" onClick={() => setInsistindo(d.id)} title="Reabre o card: volta à dev, na frente da fila">↩ Insistir</button></div>
          )}
        </div>
      ))}
    </div>
  )
}

/** A lixeira: um clique no motivo pronto reprova (o texto opcional vai junto na lição, palavra por palavra). */
function Lixeira({ id, soInsistir = false, onVoltar, onAntes, onFeito }: { id: number; soInsistir?: boolean; onVoltar: () => void; onAntes: () => void; onFeito: (t: string) => void }) {
  const [texto, setTexto] = useState('')
  const [destino, setDestino] = useState('insistir')
  const [busy, setBusy] = useState(false)
  const [err, setErr] = useState('')
  const jogar = async (motivo: string) => {
    const corpo = corpoDaReprovacao(motivo, texto, destino)
    if (!corpo || busy) return
    setBusy(true); setErr(''); onAntes()
    try { await call(`/api/cards/${id}/reprovar`, corpo); onFeito(`#${id} no lixo (${motivo}): a lição foi gravada`) }
    catch (e: any) { setErr(String(e.message || e)); setBusy(false) }
  }
  return (
    <div className="lixeira">
      <div className="muted small">{soInsistir ? 'Por que reabrir? Um clique no motivo devolve o card à dev.' : 'Por que vai para o lixo? Um clique no motivo reprova.'}</div>
      <div className="lixeira-motivos">
        {MOTIVOS.map((m) => <button key={m} className="btn danger small" disabled={busy} onClick={() => jogar(m)}>{soInsistir ? "↩" : "🗑"} {m}</button>)}
      </div>
      <textarea value={texto} onChange={(e) => setTexto(e.target.value)} placeholder="Texto opcional (vai junto na lição)" />
      {!soInsistir && (
        <label className="small muted lixeira-destino">depois:
          <select value={destino} onChange={(e) => setDestino(e.target.value)}>
            {DESTINOS.map(([k, l]) => <option key={k} value={k}>{l}</option>)}
          </select>
        </label>
      )}
      <button className="btn ghost small" disabled={busy} onClick={onVoltar}>{soInsistir ? 'Cancelar' : 'Voltar ao papel'}</button>
      {err && <div className="small" style={{ color: 'var(--bad)' }}>{err}</div>}
    </div>
  )
}
