import { useState } from 'react'
import { ago, call, clock, openExternal, Snapshot } from './api'

const MANIFEST = {
  display_information: {
    name: 'Maestro IA',
    description: 'Agentes de IA do Patrick (Maestro) enviando e lendo mensagens em nome dele, sempre identificados como IA.',
    background_color: '#1b1f3a',
  },
  oauth_config: {
    scopes: {
      user: [
        'chat:write', 'channels:history', 'groups:history', 'im:history', 'mpim:history',
        'channels:read', 'groups:read', 'im:read', 'mpim:read', 'im:write',
        'users:read', 'users:read.email', 'search:read',
      ],
    },
  },
  settings: { org_deploy_enabled: false, socket_mode_enabled: false, token_rotation_enabled: false },
}
const CREATE_URL = 'https://api.slack.com/apps?new_app=1&manifest_json=' + encodeURIComponent(JSON.stringify(MANIFEST))

export function SlackView({ snap }: { snap: Snapshot }) {
  const st = snap.slack ?? {}
  const [tok, setTok] = useState('')
  const [msg, setMsg] = useState('')
  const [open, setOpen] = useState<number | null>(null)
  const save = async () => {
    setMsg('')
    try { const r: any = await call('/api/slack/token', { token: tok }); setTok(''); setMsg(r.ok ? `Conectado como ${r.user} (${r.team})` : `Token salvo, mas o Slack recusou: ${r.error}`) }
    catch (e: any) { setMsg(String(e.message || e)) }
  }
  const name = (sid: string) => snap.sessions.find((s) => s.id === sid)?.name ?? sid.slice(0, 8)
  const threads = snap.slack_threads ?? []
  return (
    <div className="card" style={{ flex: 1, display: 'flex', flexDirection: 'column' }}>
      <div className="card-h">
        <h3>Slack</h3>
        <div style={{ display: 'flex', gap: 10, alignItems: 'center' }}>
          {st.ok && <span className="small"><span className="dot ok" style={{ display: 'inline-block', marginRight: 6 }} />{st.user} · {st.team}</span>}
          {st.ok && (
            <label className="toggle small">
              <input type="checkbox" checked={st.enabled !== false} onChange={(e) => call('/api/slack/toggle', { on: e.target.checked })} />
              <span>agentes podem usar</span>
            </label>
          )}
        </div>
      </div>
      <div className="list">
        {!st.ok && (
          <div className="mcp-sec">
            <h4>Conectar o seu Slack <span className="muted small">uma vez só; o token fica no seu Keychain</span></h4>
            <ol className="steps">
              <li><a onClick={() => openExternal(CREATE_URL)}>Criar o app “Maestro IA”</a> no workspace da Acme (já vem preenchido). Confirme em <i>Next</i> e <i>Create</i>.</li>
              <li>Em <b>Install App</b>, clique em <i>Install to Workspace</i> / <i>Request to Install</i>. Se o workspace exigir, um admin aprova o pedido.</li>
              <li>Copie o <b>User OAuth Token</b> (começa com <code>xoxp-</code>) e cole aqui:</li>
            </ol>
            <div className="form row">
              <input type="password" placeholder="xoxp-…" value={tok} onChange={(e) => setTok(e.target.value)} />
              <button className="btn small" disabled={!tok.startsWith('xoxp-') || !snap.desktop} onClick={save}>Salvar no Keychain</button>
            </div>
            {!snap.desktop && <div className="muted small">O token só pode ser salvo pelo Mac.</div>}
            {(msg || st.error) && <div className="small" style={{ marginTop: 6, color: st.ok ? 'var(--ok)' : 'var(--warn)' }}>{msg || st.error}</div>}
            <div className="muted small" style={{ marginTop: 10 }}>
              Permissões só do seu usuário: enviar mensagens como você, ler canais e conversas em que você está, buscar mensagens e achar pessoas. Toda mensagem enviada leva “🤖 Mensagem enviada por IA (Maestro) em nome do Patrick”, e o Slack mostra “Sent using Maestro IA”.
            </div>
          </div>
        )}
        <div className="mcp-sec">
          <h4>Conversas dos agentes <span className="muted small">{threads.filter((t) => t.waiting).length} aguardando resposta</span></h4>
          {!threads.length && <div className="muted small">Nenhuma ainda. Quando um agente precisar falar com alguém, a conversa aparece aqui.</div>}
          {threads.map((t) => {
            const msgs = (snap.slack_msgs ?? []).filter((m) => m.thread_id === t.id).sort((a, b) => a.id - b.id)
            return (
              <div key={t.id} className="sthread">
                <div className="sth" onClick={() => setOpen(open === t.id ? null : t.id)}>
                  <span className={'dot ' + (t.waiting ? 'warn pulse' : t.last_reply_at ? 'ok' : 'idle')} />
                  <b>{t.label}</b>
                  <span className="muted small">por {name(t.sid)} · {ago(t.created_at)}</span>
                  <span className="small" style={{ marginLeft: 'auto' }}>{t.waiting ? 'aguardando resposta' : t.last_reply_at ? 'respondida' : 'sem espera'}</span>
                  {t.link && <a className="small" onClick={(e) => { e.stopPropagation(); openExternal(t.link) }}>abrir no Slack</a>}
                  {!!t.waiting && <button className="btn ghost small" onClick={(e) => { e.stopPropagation(); call('/api/slack/stop', { id: t.id }) }}>Parar de aguardar</button>}
                </div>
                {open === t.id && (
                  <div className="smsgs">
                    {msgs.map((m) => (
                      <div key={m.id} className={'smsg ' + m.direction}><span className="t">{clock(m.ts_ms)}</span><b>{m.user_name}</b><div>{m.text}</div></div>
                    ))}
                  </div>
                )}
              </div>
            )
          })}
        </div>
      </div>
    </div>
  )
}
