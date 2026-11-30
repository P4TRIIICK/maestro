import { useEffect, useState } from 'react'

// O WebKit do app desktop não exibe confirm()/alert(); usamos um diálogo próprio.
type Req = { msg: string; danger?: boolean; ok?: string; info?: boolean; resolve: (v: boolean) => void }
let push: ((r: Req) => void) | null = null

export const ask = (msg: string, opts: { danger?: boolean; ok?: string } = {}) =>
  new Promise<boolean>((resolve) => (push ? push({ msg, ...opts, resolve }) : resolve(window.confirm(msg))))

export const tell = (msg: string) =>
  new Promise<boolean>((resolve) => (push ? push({ msg, info: true, resolve }) : (window.alert(msg), resolve(true))))

export function DialogHost() {
  const [req, setReq] = useState<Req | null>(null)
  useEffect(() => { push = setReq; return () => { push = null } }, [])
  if (!req) return null
  const done = (v: boolean) => { req.resolve(v); setReq(null) }
  return (
    <div className="overlay" onClick={() => done(false)}>
      <div className="modal" onClick={(e) => e.stopPropagation()} onKeyDown={(e) => e.key === 'Escape' && done(false)}>
        <p style={{ margin: '0 0 16px', whiteSpace: 'pre-wrap', lineHeight: 1.5 }}>{req.msg}</p>
        <div style={{ display: 'flex', gap: 8, justifyContent: 'flex-end' }}>
          {!req.info && <button className="btn ghost" onClick={() => done(false)}>Voltar</button>}
          <button autoFocus className={'btn' + (req.danger ? ' danger' : '')} onClick={() => done(true)}>{req.info ? 'Ok' : req.ok ?? 'Confirmar'}</button>
        </div>
      </div>
    </div>
  )
}
