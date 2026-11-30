import { useEffect, useRef } from 'react'
import { Terminal as XTerm } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'
import { WebLinksAddon } from '@xterm/addon-web-links'
import '@xterm/xterm/css/xterm.css'
import { call, Live, openExternal } from './api'

const b64 = (s: string) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0))

/**
 * Terminal ao vivo de uma sessão. `readOnly` (tela Rig, I6): sem `onData` e com `disableStdin`, e o tamanho
 * vai por `view`/`unview` também no Mac, como no celular, para não mexer no tamanho do PTY de vez.
 */
export function Terminal({ sid, live, bus, desktop, readOnly = false }: {
  sid: string; live: Live; bus: { on: (fn: (sid: string, data: Uint8Array) => void) => () => void }; desktop: boolean; readOnly?: boolean
}) {
  const ref = useRef<HTMLDivElement>(null)

  useEffect(() => {
    const term = new XTerm({
      fontFamily: "'SF Mono', Menlo, monospace",
      fontSize: desktop ? 12 : 11,
      cursorBlink: desktop && !readOnly,
      disableStdin: !desktop || readOnly,
      scrollback: 8000,
      theme: {
        background: '#05070a', foreground: '#e8ecf3', cursor: readOnly ? '#05070a' : '#8d7bff', selectionBackground: '#8d7bff55',
        black: '#0b0e14', brightBlack: '#5a6273', blue: '#5b8cff', cyan: '#5ee1ff', green: '#3ddc97',
        magenta: '#b7adff', red: '#ff5d6c', yellow: '#f6b93b', white: '#e8ecf3',
      },
    })
    const fit = new FitAddon()
    term.loadAddon(fit)
    // Links clicáveis no terminal: cmd/ctrl+click abre no navegador padrão (openExternal),
    // como nos terminais do macOS — clique simples não abre, pra não atrapalhar a seleção.
    term.loadAddon(new WebLinksAddon((e, uri) => { if (e.metaKey || e.ctrlKey) openExternal(uri) }))
    term.open(ref.current!)
    let ready = false
    const queue: Uint8Array[] = []
    const off = bus.on((s, data) => {
      if (s !== sid) return
      if (ready) term.write(data)
      else queue.push(data)
    })
    live.watch(sid)
    call<{ b64: string }>(`/api/sessions/${sid}/scrollback`, {})
      .then((r) => { term.write(b64(r.b64)) })
      .catch(() => {})
      .finally(() => { ready = true; queue.forEach((d) => term.write(d)); queue.length = 0 })

    // O PTY é um só: o Mac define o tamanho; o celular (e o só leitura) o encolhe enquanto olha, pelo WebSocket;
    // o servidor conta os visualizadores e só devolve o tamanho do Mac quando o último sai (unview ou queda).
    const define = desktop && !readOnly
    const sendSize = () => {
      try { fit.fit() } catch {}
      if (define) call(`/api/sessions/${sid}/resize`, { cols: term.cols, rows: term.rows }).catch(() => {})
      else live.view(sid, term.cols, term.rows)
    }
    const ro = new ResizeObserver(() => sendSize())
    ro.observe(ref.current!)
    // Ao abrir: manda uma coluna a menos e depois o tamanho real. A troca gera SIGWINCH e o Claude
    // redesenha a tela na largura deste painel (o histórico veio de PTYs com outras larguras).
    let nudge: ReturnType<typeof setTimeout> | undefined
    const first = setTimeout(() => {
      try { fit.fit() } catch {}
      if (!define || term.cols < 20) return sendSize()
      call(`/api/sessions/${sid}/resize`, { cols: term.cols - 1, rows: term.rows }).catch(() => {})
      nudge = setTimeout(sendSize, 120)
    }, 60)
    const sub = readOnly ? null : term.onData((d) => { if (desktop) live.input(sid, d) })
    return () => {
      clearTimeout(first); clearTimeout(nudge)
      off(); sub?.dispose(); ro.disconnect(); term.dispose(); live.unwatch(sid)
      if (!define) live.unview(sid)
    }
  }, [sid, readOnly])

  return <div className="term-wrap" ref={ref} />
}
