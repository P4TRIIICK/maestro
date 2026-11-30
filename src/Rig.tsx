import { useEffect, useState } from 'react'
import { CadeiraSnap, call, Live, revisaoDoLote, Snapshot, STATUS } from './api'
import { CardDetalhe } from './Board'
import { Mapa } from './Mapa'
import { Mesa } from './Mesa'
import { pilhaDaMesa } from './mesaRegras'
import { Terminal } from './Terminal'
import { aguardandoDoAssento, assentosDaEquipe, chaveDoAssento, chaveDoTerminal, filaMarcada, rotuloDaAbaDeLicoes, rotuloDaFila, rotuloDoAssento, rotuloDosLotes, situacaoDoAssento, terminalSoLeitura } from './rigRegras'

type Bus = { on: (fn: (sid: string, data: Uint8Array) => void) => () => void }
/** Cadeira aberta no painel; V2.2: com a equipe da linha clicada (null = sala do comando ou snapshot sem equipes). */
type Aberta = { cadeira: string; pessoal: boolean | null; equipe: number | null }

/** Relógio da tela: os "há N min" andam sem esperar um snapshot novo. */
function useAgora(ms = 15_000) {
  const [agora, setAgora] = useState(() => Date.now())
  useEffect(() => { const i = setInterval(() => setAgora(Date.now()), ms); return () => clearInterval(i) }, [ms])
  return agora
}

/** Sid da orquestradora vigente (a cadeira dela não tem assento: ela é sempre viva). */
const sidDaOrquestradora = (snap: Snapshot) => snap.tasks.find((t) => t.id === 'orquestradora')?.chief ?? null

/** Legenda das cores dos avatares (estado do assento). */
const LEGENDA: [string, string][] = [['trabalhando', 'trabalhando'], ['ociosa', 'ociosa'], ['esperando', 'esperando você'], ['erro', 'erro'], ['desligada', 'desligada']]

/**
 * Tela Rig (fatia 10): o mapa de salas visto de cima, uma sala por rig, com as cadeiras como avatares. A sala
 * da orquestradora tem a mesa de papéis, que substitui o Feed como lugar de aprovar. Clicar num avatar abre o
 * painel da cadeira (terminal só leitura da sessão sentada, card em mãos e lessons.md); clicar na mesa abre a
 * pilha de papéis.
 */
export function Rig({ snap, live, bus, desktop, mobile, epoch, mesa, onMesa }: {
  snap: Snapshot; live: Live; bus: Bus; desktop: boolean; mobile: boolean; epoch: number; mesa: boolean; onMesa: (aberta: boolean) => void
}) {
  const agora = useAgora()
  const [aberta, setAberta] = useState<Aberta | null>(null)
  const rig = snap.rig
  if (!rig) return <div className="card rig-card"><div className="empty">Lendo o rig.yaml…</div></div>
  const titulo = (id: number) => snap.cards.find((c) => c.id === id)?.title ?? ''
  const cadeiraAberta = aberta && rig.rigs.flatMap((r) => r.pods.flatMap((p) => p.cadeiras)).find((c) => c.nome === aberta.cadeira)
  const papeis = pilhaDaMesa(revisaoDoLote(snap)).length
  return (
    <div className="card rig-card">
      <div className="card-h">
        <h3>Rig {rotuloDosLotes(snap.lotes_abertos) ? <span className="pill warn">{rotuloDosLotes(snap.lotes_abertos)}</span> : null}</h3>
        <button className={'btn small' + (papeis ? '' : ' ghost')} onClick={() => onMesa(true)}>
          Mesa de papéis {papeis > 0 && <span className="pill warn">{papeis}</span>}
        </button>
      </div>
      <div className="rig-mapa">
        <Mapa snap={snap} rig={rig} agora={agora} papeis={papeis} onCadeira={(nome, equipe) => setAberta({ cadeira: nome, pessoal: null, equipe })} onMesa={() => onMesa(true)} />
        <div className="legenda small">
          {LEGENDA.map(([k, l]) => <span key={k}><i className={'leg ' + k} />{l}</span>)}
          <span className="muted">· cadeira ociosa encerra em {rig.ociosidade_min} min</span>
        </div>
      </div>
      {cadeiraAberta && (
        <CadeiraPainel key={`${aberta!.cadeira}#${aberta!.equipe ?? 0}`} c={cadeiraAberta} pessoalInicial={aberta!.pessoal} equipe={aberta!.equipe} snap={snap} live={live} bus={bus} desktop={desktop}
          mobile={mobile} epoch={epoch} agora={agora} ociosidade={rig.ociosidade_min} titulo={titulo} onClose={() => setAberta(null)} />
      )}
      {mesa && <Mesa snap={snap} onClose={() => onMesa(false)} />}
    </div>
  )
}

/** Painel da cadeira: terminal ao vivo da sessão sentada (só leitura, menos o da orquestradora), o card em mãos e o lessons*.md do assento. */
function CadeiraPainel({ c, pessoalInicial, equipe, snap, live, bus, desktop, mobile, epoch, agora, ociosidade, titulo, onClose }: {
  c: CadeiraSnap; pessoalInicial: boolean | null; equipe: number | null; snap: Snapshot; live: Live; bus: Bus; desktop: boolean; mobile: boolean; epoch: number
  agora: number; ociosidade: number; titulo: (id: number) => string; onClose: () => void
}) {
  const orq = c.papel === 'orquestradora'
  // V2.2: os assentos da equipe da linha clicada (fatia 16); as abas escolhem o assento dentro dela (modo, ou a
  // avulsa que divide a linha 1), pela chave do assento (fatia 14).
  const assentos = assentosDaEquipe(c, equipe)
  const primeiro = assentos.find((a) => a.pessoal === pessoalInicial) ?? assentos.find((a) => a.sid) ?? assentos[0]
  const [chave, setChave] = useState<string | null>(primeiro ? chaveDoAssento(primeiro) : null)
  const [aba, setAba] = useState<'terminal' | 'card' | 'licoes'>('terminal')
  const a = assentos.find((x) => chaveDoAssento(x) === chave) ?? primeiro ?? null
  const sid = orq ? sidDaOrquestradora(snap) : a?.sid ?? null
  const sess = sid ? snap.sessions.find((s) => s.id === sid) : undefined
  const temTerminal = !!sess && sess.status !== 'encerrada'
  const card = a?.card_em_maos != null ? snap.cards.find((x) => x.id === a.card_em_maos) : undefined
  useEffect(() => {
    const esc = (e: KeyboardEvent) => { if (e.key === 'Escape') onClose() }
    window.addEventListener('keydown', esc)
    return () => window.removeEventListener('keydown', esc)
  }, [])

  const terminal = temTerminal
    ? <Terminal key={chaveDoTerminal(sid!, epoch)} sid={sid!} live={live} bus={bus} desktop={desktop} readOnly={terminalSoLeitura(c.papel)} />
    : <div className="empty">{sid ? 'A sessão sentada está desligada: volta quando chegar trabalho para a cadeira.' : 'Ninguém sentado agora: a sessão sobe quando a cadeira receber trabalho.'}</div>
  // A fila do assento (o mapa só mostra quantos): na ordem em que será feita, o reprovado marcado na frente.
  const fila = a ? filaMarcada(a) : []
  const filaEl = a && (
    <div className="fila" style={{ marginTop: 10 }}>
      <span className="muted small">{rotuloDaFila(c.papel)} ({fila.length})</span>
      {fila.map((f, i) => (
        <span key={f.id} className={'chip mini' + (f.reprovado ? ' reprovado' : '')} title={titulo(f.id)}>
          {i + 1}. {f.reprovado ? '↩ ' : ''}#{f.id} {titulo(f.id).slice(0, 28)}{titulo(f.id).length > 28 ? '…' : ''}
        </span>
      ))}
      {aguardandoDoAssento(a).map((t) => <span key={t} className="chip mini" title="espera o predecessor passar na revisão">{t}</span>)}
    </div>
  )
  const cardEl = card
    ? <><CardDetalhe card={card} snap={snap} />{filaEl}</>
    : <div className="muted small" style={{ padding: 4 }}>{orq ? 'A orquestradora não pega card: ela quebra os pedidos e cuida do lote.' : 'Sem card em mãos.'}{filaEl}</div>
  const licoes = orq
    ? <div className="muted small" style={{ padding: 4 }}>A orquestradora não tem lessons.md: ela lê o LESSONS.md com todas as lições.</div>
    : c.papel === 'qa'
    ? <div className="muted small" style={{ padding: 4 }}>O QA ainda não tem lessons.md: a lição do "não passa" dele vai para a dev do rig.</div>
    : a ? <Licoes cadeira={c.nome} pessoal={a.pessoal} versao={c.licoes} /> : null

  return (
    <div className="overlay cadeira-ov" onClick={onClose}>
      <div className="modal cadeira-painel" onClick={(e) => e.stopPropagation()}>
        <div className="card-h">
          <div className="term-meta">
            <span className={'dot ' + (a ? situacaoDoAssento(a, ociosidade, agora, c.papel).tom : sess ? STATUS[sess.status]?.tone ?? 'off' : 'off')} />
            <b>{c.nome}</b>
            {a?.numero != null && a.equipe ? <span className="pill" title={titulo(a.equipe)}>equipe {a.numero} · #{a.equipe}</span> : null}
            {a && <span>{situacaoDoAssento(a, ociosidade, agora, c.papel).texto}</span>}
            {c.papel === 'qa' && <span className="pill" title="ambiente de teste do QA (rig.yaml)">teste: {c.teste ?? 'nenhum'}</span>}
            {sid && <code>{sid.slice(0, 8)}</code>}
            {terminalSoLeitura(c.papel) && <span className="pill" title="o Patrick não digita no terminal de uma cadeira (I6)">só leitura</span>}
          </div>
          <div className="tabs">
            {assentos.length > 1 && assentos.map((x) => (
              <button key={chaveDoAssento(x)} className={a && chaveDoAssento(a) === chaveDoAssento(x) ? 'on' : ''} onClick={() => setChave(chaveDoAssento(x))}>{rotuloDoAssento(x, true)}</button>
            ))}
            <button className="term-x" title="Fechar" onClick={onClose}>×</button>
          </div>
        </div>
        {mobile ? (
          <>
            <div className="tabs cadeira-abas">
              {([['terminal', 'Terminal'], ['card', 'Card em mãos'], ['licoes', rotuloDaAbaDeLicoes(c.papel, orq, a?.pessoal)]] as const).map(([k, l]) => (
                <button key={k} className={aba === k ? 'on' : ''} onClick={() => setAba(k)}>{l}</button>
              ))}
            </div>
            <div className="cadeira-corpo">
              {aba === 'terminal' && <div className="cadeira-term">{terminal}</div>}
              {aba === 'card' && <div className="cadeira-lado">{cardEl}</div>}
              {aba === 'licoes' && <div className="cadeira-lado">{licoes}</div>}
            </div>
          </>
        ) : (
          <div className="cadeira-grade">
            <div className="cadeira-term">{terminal}</div>
            <div className="cadeira-lado">
              <div className="tabs">
                <button className={aba !== 'licoes' ? 'on' : ''} onClick={() => setAba('card')}>Card em mãos</button>
                <button className={aba === 'licoes' ? 'on' : ''} onClick={() => setAba('licoes')}>{rotuloDaAbaDeLicoes(c.papel, orq, a?.pessoal)}</button>
              </div>
              <div className="cadeira-lado-b">{aba === 'licoes' ? licoes : cardEl}</div>
            </div>
          </div>
        )}
      </div>
    </div>
  )
}

/** `GET /api/cadeiras/:nome/lessons?pessoal=0|1`: o arquivo que o hook reinjeta na sessão sentada. */
function Licoes({ cadeira, pessoal, versao }: { cadeira: string; pessoal: boolean; versao: number }) {
  const [r, setR] = useState<{ arquivo: string; md: string } | null>(null)
  const [err, setErr] = useState('')
  useEffect(() => {
    let vivo = true
    setErr('')
    call<{ arquivo: string; md: string }>(`/api/cadeiras/${encodeURIComponent(cadeira)}/lessons?pessoal=${pessoal ? 1 : 0}`)
      .then((x) => { if (vivo) setR(x) })
      .catch((e) => { if (vivo) setErr(String(e.message || e)) })
    return () => { vivo = false }
  }, [cadeira, pessoal, versao])
  if (err) return <div className="small" style={{ color: 'var(--bad)' }}>{err}</div>
  if (!r) return <div className="muted small">Lendo…</div>
  return (
    <div>
      <div className="muted small" style={{ fontFamily: 'var(--mono)', marginBottom: 6 }}>rig/cadeiras/{cadeira}/{r.arquivo}</div>
      <pre className="licoes-md">{r.md.trim() || '(sem lições ainda)'}</pre>
    </div>
  )
}
