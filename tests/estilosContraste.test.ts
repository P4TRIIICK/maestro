// Contraste dos estilos que caem no papel claro da Mesa (src/styles.css). Rodam com `npm test`.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'

const css = readFileSync(new URL('../src/styles.css', import.meta.url), 'utf8')
const PAPEL = '#ece6d6'

/** As declarações da regra com exatamente este seletor (a última vence). */
function regra(sel: string): Record<string, string> {
  const out: Record<string, string> = {}
  const esc = sel.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
  for (const m of css.matchAll(new RegExp(`(?:^|\\n|\\})\\s*${esc}\\s*\\{([^}]*)\\}`, 'g'))) {
    for (const d of m[1].split(';')) {
      const i = d.indexOf(':')
      if (i > 0) out[d.slice(0, i).trim()] = d.slice(i + 1).trim()
    }
  }
  return out
}
const lum = (hex: string) => {
  const n = hex.replace('#', '')
  const c = [0, 2, 4].map((i) => parseInt(n.slice(i, i + 2), 16) / 255).map((v) => (v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4))
  return 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}
const contraste = (a: string, b: string) => { const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p); return (x + 0.05) / (y + 0.05) }
const hex = (v: string | undefined, campo: string) => { const m = v?.match(/#[0-9a-fA-F]{6}\b/); assert.ok(m, `${campo} sem cor #rrggbb: ${v}`); return m[0] }

test('aba "decididos por ela": a lixeira do insistir é legível no papel claro (motivos e textarea, >= 4.5:1)', () => {
  const ta = regra('.decidido .lixeira textarea')
  assert.ok(contraste(hex(ta.color, 'textarea color'), hex(ta.background, 'textarea background')) >= 4.5, JSON.stringify(ta))
  const bt = regra('.decidido .btn.danger')
  const fundo = bt.background ? hex(bt.background, 'botão background') : PAPEL
  assert.ok(contraste(hex(bt.color, 'botão color'), fundo) >= 4.5, JSON.stringify(bt))
})
