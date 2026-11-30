import type { Assento, CadeiraSnap } from './api'

/**
 * Telas principais (proposta V2 §6): o app abre no Chat. Fatia 10: o Feed sai da navegação; a aprovação é na
 * mesa de papéis, na sala da orquestradora da tela Rig.
 */
export type View = 'chat' | 'rig' | 'daily' | 'mais'
/** Fatia 19: a Daily entra entre Rig e Mais, no Mac e no celular. */
export const VIEWS: View[] = ['chat', 'rig', 'daily', 'mais']

/** Endereços que abrem a mesa de papéis: o `#feed` antigo vira atalho para ela. */
const DA_MESA = ['mesa', 'feed']

/** View do endereço (`#rig`, `#mesa`…); qualquer outra coisa, inclusive as telas antigas, cai no Chat. */
export function viewDoHash(hash: string): View {
  const v = hash.replace(/^#/, '')
  if (DA_MESA.includes(v)) return 'rig'
  return VIEWS.includes(v as View) ? (v as View) : 'chat'
}

/** O endereço abre a tela Rig com a mesa de papéis aberta (`#mesa`, ou o `#feed` de antes da fatia 10). */
export const mesaDoHash = (hash: string) => DA_MESA.includes(hash.replace(/^#/, ''))

/** Minutos inteiros desde `ts` (nunca negativo). */
export const minutosDesde = (ts: number, agora: number) => Math.max(0, Math.floor((agora - ts) / 60_000))

/** Minutos (arredondados para cima) até a ociosidade encerrar a sessão sentada; 0 quando já passou. */
export const encerraEm = (ociosaDesde: number, ociosidadeMin: number, agora: number) =>
  Math.max(0, Math.ceil((ociosaDesde + ociosidadeMin * 60_000 - agora) / 60_000))

/** Linha de estado do assento na tela Rig, pelo papel da cadeira. `tom` segue as classes de `.dot`. */
export function situacaoDoAssento(a: Assento, ociosidadeMin: number, agora: number, papel = 'trabalhador'): { texto: string; tom: 'ok' | 'warn' | 'bad' | 'idle' | 'off' } {
  if (!a.sid) return { texto: 'ninguém sentado', tom: 'off' }
  if (a.card_em_maos != null) {
    return { texto: `#${a.card_em_maos} em mãos${a.em_maos_desde ? ` há ${minutosDesde(a.em_maos_desde, agora)} min` : ''}`, tom: 'ok' }
  }
  if (a.ociosa_desde) return { texto: `vazia, encerra em ${encerraEm(a.ociosa_desde, ociosidadeMin, agora)} min`, tom: 'idle' }
  if (['encerrada', 'hibernada'].includes(a.status)) return { texto: 'desligada: volta quando chegar trabalho', tom: 'off' }
  if (a.status === 'erro') return { texto: 'erro: retomando', tom: 'bad' }
  if (['limite', 'aguardando_voce', 'pausada'].includes(a.status)) return { texto: a.status === 'aguardando_voce' ? 'esperando você' : a.status === 'limite' ? 'limite: trocando conta' : 'pausada (RAM)', tom: 'warn' }
  if (papel === 'revisor' && a.status === 'trabalhando') return { texto: 'dando parecer', tom: 'ok' }
  if (papel === 'qa' && a.status === 'trabalhando') return { texto: 'testando', tom: 'ok' }
  return { texto: a.status === 'trabalhando' ? 'trabalhando' : 'vazia', tom: a.status === 'trabalhando' ? 'ok' : 'idle' }
}

/** Rótulo da fila no painel da cadeira: a do revisor é a de pareceres, a do QA a de testes (ADR 008). */
/** Rótulo da aba de lições no painel da cadeira: o arquivo do modo (lessons.md ou lessons-pessoal.md) na cadeira que o
 * tem; o QA (ADR 008, ainda sem lessons.md) e a orquestradora (lê o LESSONS.md) ficam com "Lições". */
export const rotuloDaAbaDeLicoes = (papel: string, orq: boolean, pessoal: boolean | undefined) =>
  orq || papel === 'qa' ? 'Lições' : pessoal ? 'lessons-pessoal.md' : 'lessons.md'

/** I6 na tela: o terminal de uma cadeira de trabalho é só leitura. A orquestradora fica de fora: ela não tem
 * `cadeira` na sessão, o servidor aceita `input` dela, e o Patrick precisa falar direto com ela. */
export const terminalSoLeitura = (papel: string) => papel !== 'orquestradora'

export const rotuloDaFila = (papel: string) => (papel === 'revisor' ? 'Fila de pareceres' : papel === 'qa' ? 'Fila de testes' : 'Fila')

/** Fila na ordem em que será feita, com o reprovado marcado (o servidor já o põe na frente). */
export const filaMarcada = (a: Assento) => a.fila.map((id) => ({ id, reprovado: (a.reprovados ?? []).includes(id) }))

/** "#B aguarda #A" de cada card da cadeira que espera o predecessor passar na revisão. */
export const aguardandoDoAssento = (a: Assento) => (a.aguardando ?? []).map((x) => `#${x.card} aguarda #${x.aguarda}`)

/** Rótulo do assento: só aparece o modo quando a cadeira tem mais de um. */
export const rotuloDoAssento = (a: Assento, varios: boolean) => {
  if (!varios) return ''
  const modo = a.pessoal ? 'pessoal' : 'Acme'
  // Fatia 14: um assento por equipe; a aba diz a equipe e o pedido dela (a avulsa da orquestradora é a equipe 0).
  if (a.equipe == null) return modo
  if (a.equipe === 0) return `${modo} · avulsa`
  return `${modo} · ${a.numero ? `equipe ${a.numero} · ` : ''}#${a.equipe}`
}

/** Chave estável do assento numa cadeira (modo e equipe). */
export const chaveDoAssento = (a: Assento) => `${a.pessoal ? 'p' : 's'}-${a.equipe ?? 'x'}`

/** Fatia 14: o lote `n` (o do pedido `n`) está aberto. */
export const loteAberto = (lotes: number[] | undefined, n: number | null | undefined) => n != null && (lotes ?? []).includes(n)

/** Selo dos lotes abertos no topo das telas: nenhum, o lote ou quantos (um por pedido). */
export const rotuloDosLotes = (lotes: number[] | undefined) => {
  const v = lotes ?? []
  return v.length === 0 ? null : v.length === 1 ? `lote ${v[0]} aberto` : `${v.length} lotes abertos`
}

/**
 * Chave do terminal no painel da cadeira: muda a cada conexão do WebSocket (`epoch`) para recarregar o scrollback
 * perdido na queda, sem remontar a tela Rig (o painel da cadeira aberta continua aberto).
 */
export const chaveDoTerminal = (sid: string, epoch: number) => `${sid}:${epoch}`

/** Id da última bolha do Chat: o auto-scroll depende dele, não do tamanho (o Snapshot traz só as últimas 200). */
export const fimDoChat = (chat: { id: number }[]) => chat[chat.length - 1]?.id ?? 0

/** Estado do avatar no mapa (a cor dele). */
export type EstadoDoAvatar = 'trabalhando' | 'ociosa' | 'esperando' | 'erro' | 'desligada'
const ESTADO_DO_TOM: Record<string, EstadoDoAvatar> = { ok: 'trabalhando', idle: 'ociosa', warn: 'esperando', bad: 'erro', off: 'desligada' }

export type Avatar = { estado: EstadoDoAvatar; texto: string; baloes: string[]; fila: number }

/** Status da sessão que valem mais que o card em mãos na cor do avatar (esperando, erro, desligada). */
const SESSAO_MANDA = ['aguardando_voce', 'limite', 'pausada', 'erro', 'encerrada', 'hibernada']

/**
 * Avatar de uma cadeira no mapa (fatia 10). A cor segue a linha do assento (`situacaoDoAssento`): trabalhando,
 * ociosa, esperando (você, troca de conta ou RAM), erro, desligada; com card em mãos, a sessão esperando, em erro
 * ou desligada manda na cor (`SESSAO_MANDA`). Vale o assento com alguém sentado. Os
 * balões: "escrevendo #N" na cadeira que escreve (a fila de escrita do rig), "lendo #N" na que só lê,
 * "parecer #N" no revisor, "teste #N" no QA, e "#B aguarda #A" de cada card que espera o predecessor. A orquestradora não tem
 * assento: o estado vem da sessão dela (`orq`).
 */
export function avatarDaCadeira(c: CadeiraSnap, ociosidadeMin: number, agora: number, orq?: { sid: string; status: string } | null): Avatar {
  if (c.papel === 'orquestradora') {
    if (!orq) return { estado: 'desligada', texto: 'subindo…', baloes: [], fila: 0 }
    const s = situacaoDoAssento({ pessoal: false, sid: orq.sid, status: orq.status, card_em_maos: null, pedido: null, fila: [] }, ociosidadeMin, agora)
    return { estado: ESTADO_DO_TOM[s.tom], texto: s.texto, baloes: [], fila: 0 }
  }
  return avatarDoAssento(c, c.assentos.find((x) => x.sid) ?? c.assentos[0] ?? null, ociosidadeMin, agora)
}

/**
 * Avatar de um assento da cadeira (V2.2: um por equipe na linha dela da sala). Mesmas regras de `avatarDaCadeira`,
 * que é este com o assento de antes das equipes (o sentado, senão o primeiro).
 */
export function avatarDoAssento(c: CadeiraSnap, a: Assento | null, ociosidadeMin: number, agora: number): Avatar {
  if (!a) return { estado: 'desligada', texto: 'ninguém sentado', baloes: [], fila: 0 }
  const n = a.card_em_maos
  // Com card em mãos a linha do assento diz "#N em mãos" (verde) qualquer que seja a sessão. No mapa, a sessão
  // que espera você, deu erro ou caiu manda na cor: é justamente com um card em mãos que a dev pede permissão.
  const s = n != null && SESSAO_MANDA.includes(a.status)
    ? (({ texto, tom }) => ({ texto: `${texto} · #${n} em mãos`, tom }))(situacaoDoAssento({ ...a, card_em_maos: null }, ociosidadeMin, agora, c.papel))
    : situacaoDoAssento(a, ociosidadeMin, agora, c.papel)
  const emMaos = n == null ? [] : [c.papel === 'revisor' ? `parecer #${n}` : c.papel === 'qa' ? `teste #${n}` : c.escreve ? `escrevendo #${n}` : `lendo #${n}`]
  return { estado: ESTADO_DO_TOM[s.tom], texto: s.texto, baloes: [...emMaos, ...aguardandoDoAssento(a)], fila: a.fila.length }
}

/** Nome da cadeira sem o sufixo do rig (`dev-dados` no rig dados é "dev"). */
export const nomeCurto = (nome: string, rig: string) => (nome.endsWith('-' + rig) && nome.length > rig.length + 1 ? nome.slice(0, -rig.length - 1) : nome)

/** Iniciais do avatar: a primeira letra de até duas partes do nome curto. */
export const iniciais = (nome: string) => nome.split('-').filter(Boolean).slice(0, 2).map((p) => p[0].toUpperCase()).join('')

/** Número da equipe do assento (a linha dele na sala): sem número (a avulsa, ou snapshot de antes das equipes) é a 1. */
export const equipeDoAssento = (a: Assento) => a.numero ?? 1

/**
 * Assentos da cadeira que o painel mostra para a equipe clicada (as abas pessoal/Acme ficam dentro dela). Sem
 * equipe (`null`), ou equipe sem assento nesta cadeira, todos, como antes.
 */
export function assentosDaEquipe(c: CadeiraSnap, equipe: number | null): Assento[] {
  if (equipe == null) return c.assentos
  const d = c.assentos.filter((a) => equipeDoAssento(a) === equipe)
  return d.length ? d : c.assentos
}
