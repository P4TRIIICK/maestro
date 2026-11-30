/** Fatia 19: uma daily do snapshot (`dailies`) ou do `GET /api/dailies`. `atual` é o que a aba mostra. */
export type Daily = {
  dia: string
  texto: string | null
  gerada_em: number | null
  editada: string | null
  editada_em: number | null
  atual: string
}

/** Dia da semana (0 = domingo) da data `AAAA-MM-DD`, sem fuso: a data já é a de Brasília. */
export function diaDaSemana(dia: string): number {
  const [y, m, d] = dia.split('-').map(Number)
  return new Date(Date.UTC(y, m - 1, d)).getUTCDay()
}

/** A sexta antes de `dia` (`AAAA-MM-DD`). */
export function sextaAnterior(dia: string): string {
  const [y, m, d] = dia.split('-').map(Number)
  const t = new Date(Date.UTC(y, m - 1, d))
  do t.setUTCDate(t.getUTCDate() - 1)
  while (t.getUTCDay() !== 5)
  return t.toISOString().slice(0, 10)
}

/** Na segunda, a daily de sexta (para lembrar o que foi feito antes do fim de semana); nos outros dias, null. */
export function destaqueDeSexta(lista: Daily[], hoje: string): Daily | null {
  if (diaDaSemana(hoje) !== 1) return null
  const sexta = sextaAnterior(hoje)
  return lista.find((x) => x.dia === sexta) ?? null
}

export const daHoje = (lista: Daily[], hoje: string): Daily | null => lista.find((x) => x.dia === hoje) ?? null

/** O histórico: tudo menos a de hoje e a de sexta em destaque, mais recentes primeiro. */
export function anteriores(lista: Daily[], hoje: string): Daily[] {
  const fora = new Set([hoje, destaqueDeSexta(lista, hoje)?.dia])
  return lista.filter((x) => !fora.has(x.dia)).sort((a, b) => (a.dia < b.dia ? 1 : -1))
}

/** Há edição a gravar: o texto mudou e não ficou vazio (vazio não apaga). */
export const precisaSalvar = (local: string, servidor: string): boolean => local !== servidor && local.trim() !== ''

/**
 * O que o campo mostra quando chega o texto do servidor. Enquanto o Patrick digita, ou enquanto o servidor ainda
 * tem o texto de antes da edição dele (`base`: PUT em voo ou que falhou), fica o texto dele; quando o servidor
 * muda (a edição voltou, ou um refazer trouxe texto novo), entra o do servidor e a espera acaba.
 */
export function textoDoCampo(s: { foco: boolean; base: string | null; local: string; servidor: string }): { txt: string; base: string | null } {
  if (s.foco) return { txt: s.local, base: s.base }
  if (s.base !== null && s.servidor === s.base) return { txt: s.local, base: s.base }
  return { txt: s.servidor, base: null }
}
