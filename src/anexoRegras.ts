/** Anexos do chat da orquestradora: o Maestro entrega o CAMINHO do arquivo no Mac e a orquestradora o lê com o Read. */

/** Uma linha por arquivo (o caminho pode ter espaço, então não vai no meio da frase). */
export const linhaDeAnexo = (caminho: string) => `Anexo (arquivo no Mac, leia com o Read): ${caminho}`

/** Caminhos limpos e sem repetição, na ordem em que chegaram. */
export function caminhosUnicos(caminhos: string[]): string[] {
  const vistos = new Set<string>()
  return caminhos.map((c) => c.trim()).filter((c) => c && !vistos.has(c) && vistos.add(c))
}

/** Texto do campo com os anexos no fim, cada um na sua linha; um anexo já presente não entra de novo. */
export function comAnexos(texto: string, caminhos: string[]): string {
  const novos = caminhosUnicos(caminhos).filter((c) => !texto.includes(linhaDeAnexo(c)))
  if (!novos.length) return texto
  const base = texto.replace(/\s+$/, '')
  return (base ? base + '\n' : '') + novos.map(linhaDeAnexo).join('\n') + '\n'
}
