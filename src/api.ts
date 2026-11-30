import type { PlacarSnap } from './placarRegras'
import type { Daily } from './dailyRegras'
import { eTravado, parecerQueVale, soOsProntos } from './feedRegras'
export type Task = {
  id: string; title: string; prompt: string; cwd: string; status: string
  created_at: number; finished_at: number | null; summary: string | null; chief: string | null; taskdex_url: string | null; personal: number | null
}
export type Sess = {
  id: string; task_id: string; name: string; role: string; cwd: string; status: string
  parent: string | null; created_at: number; ended_at: number | null
  tokens_in: number; tokens_out: number; tokens_cache: number; ctx: number; card_id: number | null; lote_id: number | null
  /** Cadeira em que a sessão está sentada (null = orquestradora ou sessão avulsa da V1). */
  cadeira?: string | null
}
export type Card = {
  id: number; task_id: string; title: string; description: string; criteria: string; status: string
  assignee: string | null; reviewer: string | null; created_by: string; created_at: number; updated_at: number
  done_at: number | null; taskdex_synced: number
  tipo: 'pedido' | 'card'; pai_id: number | null; lote_id: number | null; pasta: string | null; pessoal: number
  taskdex_url: string | null; origem: string | null; origem_ref: string | null; agenda_id: number | null
  arquivado: string | null; taskdex_dia: string | null
  cadeira?: string | null
  /** Predecessor do mesmo pedido: este card só anda depois de ele passar na revisão. */
  depende_de?: number | null
  /** Fatia 17 (ADR 007): o normal a revisora aprova; o alto vai à mesa. null = card de antes da V2.3 (vai à mesa). */
  risco?: 'normal' | 'alto' | null
  /** Por que o card é de alto risco. */
  risco_motivo?: string | null
  /** ADR 008: 1 = muda comportamento (vai ao QA), 0 = não muda; null = card de antes da marca (legado). */
  muda_comportamento?: number | null
  /** Fatia 03 (ADR 008): etapa derivada do card em Revisão ("revisao" | "qa"); null fora de Revisão. */
  etapa?: 'revisao' | 'qa' | null
  /** nota de quem devolveu o card travado de Fazendo para A fazer; fora da fila até ser solto. */
  bloqueio?: string | null
}
/** `resumo`: no parecer, a linha leiga escrita pelo LLM depois de gravado; null/ausente = vale o veredito. */
export type Note = { id: number; card_id: number; ts: number; sid: string; kind: string; text: string; resumo?: string | null }
export type Licao = {
  id: number; ts: number; origem: 'reprovacao' | 'parecer' | 'aprovacao' | 'revisora' | 'slack'; peso: 'alto' | 'normal' | 'estilo'; card_id: number | null
  pedido_id: number | null; lote_id: number | null; pasta: string | null; texto: string; sid: string | null
}
export type McpRow = { name: string; url: string; header: string | null; secret: string | null; enabled: number }
export type McpStatus = { ok: boolean; ms: number; at: number; code?: string; error?: string | null }
export type Connector = { name: string; account: boolean; ok: boolean; state: string; slug?: string; blocked?: boolean; url?: string }
export type Msg = { id: number; ts: number; task_id: string; from_sid: string; to_sid: string; text: string; delivered_at: number | null }
export type Question = { id: number; ts: number; task_id: string; sid: string; kind: string; question: string; answer: string | null; answered_at: number | null; meta?: string | null }
export type Switch = { id: number; limit_at: number; switched_at: number; resumed_at: number | null; trigger_sid: string | null; origin: string; ok: number; account: string | null; detail: string }
export type Schedule = { id: number; title: string; prompt: string; cwd: string | null; taskdex: string | null; days: number; time: string; enabled: number; next_at: number | null; last_at: number | null; last_task: string | null }
export type Ev = { id: number; ts: number; kind: string; task_id: string | null; sid: string | null; text: string }
export type Metrics = {
  cpu?: number; cores?: number; mem_used?: number; mem_total?: number; swap_used?: number; swap_total?: number
  claude_mem?: number; claude_procs?: number; mem_cap?: number; hist_cpu?: number[]; hist_mem?: number[]
}
export type Account = { email?: string; load?: number; h5?: number; d7?: number; ok?: boolean; updated_at?: number }
/** Erro do `rig.yaml` (o Maestro segue com o último catálogo válido). */
export type RigErro = { mensagem: string; linha: number | null; coluna: number | null }
/** Assento de uma cadeira (um por cadeira e equipe, no modo do rig dela; fatia 14). Datas em ms. */
export type Assento = {
  /** Equipe do assento = o pedido dela (0 = avulsa da orquestradora; null = cadeira sem nenhum assento). */
  equipe?: number | null
  /** Número curto da equipe no rig (1..3). */
  numero?: number | null
  pessoal: boolean; sid: string | null; status: string; card_em_maos: number | null; pedido: number | null
  /** Cards na ordem em que serão feitos (no revisor: a fila de pareceres). */
  fila: number[]
  /** Os da fila que voltaram reprovados (vão na frente). */
  reprovados?: number[]
  /** Quando a sessão sentou. */
  desde?: number | null
  /** Última entrega do card em mãos a esta cadeira. */
  em_maos_desde?: number | null
  /** Stop que a deixou ociosa: a ociosidade encerra a sessão `ociosidade_min` depois. */
  ociosa_desde?: number | null
  /** Cards do lote desta cadeira que esperam o predecessor passar na revisão ("#B aguarda #A"). */
  aguardando?: { card: number; aguarda: number }[]
}
export type CadeiraSnap = {
  nome: string; papel: 'orquestradora' | 'trabalhador' | 'revisor' | 'qa' | string; descricao: string; mcps: string[] | null
  tem_skills: boolean; padrao: boolean; assentos: Assento[]; licoes: number
  /** A cadeira que escreve no sistema do rig (a fila de escrita: um card por vez). */
  escreve?: boolean
  /** ADR 008: onde o QA testa (o ambiente de dev/sandbox do rig, ou "nenhum"); null nas outras cadeiras. */
  teste?: string | null
}
/** Por que a equipe aguarda: "rig" = teto do rig cheio, "total" = teto somando os rigs, "worktree" = o preparo do worktree falhou. */
export type MotivoDaEspera = 'rig' | 'total' | 'worktree'
/**
 * Fatia 14: a equipe de um rig para um pedido; `aguardando` = sem vaga (sem número), em ordem de chegada (`chegou`,
 * ms). `motivo` só em quem aguarda (sem teto cheio e sem falha, nenhum); `erro` = a falha do worktree, com "worktree".
 */
export type EquipeSnap = { numero: number | null; pedido: number; titulo: string; aguardando: boolean; chegou: number; motivo?: MotivoDaEspera; erro?: string }
export type RigDoSnap = {
  nome: string; modo: string; pods: { nome: string; cadeiras: CadeiraSnap[] }[]
  /** As sentadas (por número) e as que aguardam equipe (por chegada). Ausente = snapshot de antes das equipes. */
  equipes?: EquipeSnap[]
}
export type RigSnap = {
  erro: RigErro | null; ociosidade_min: number
  /** Teto de equipes por rig e no total (rig.yaml; padrões 3 e 6). */
  equipes_por_rig?: number; equipes_total?: number
  /** Assentos: com as equipes, um por (cadeira, pessoal, equipe). */
  rigs: RigDoSnap[]
}

export type Snapshot = {
  tasks: Task[]; sessions: Sess[]; messages: Msg[]; questions: Question[]; switches: Switch[]; events: Ev[]
  metrics: Metrics; account: Account; live: number; max_live: number; notificacoes?: 'todas' | 'so_acao' | 'silencio'; desktop?: boolean
  cards: Card[]; notes: Note[]; mcps: McpRow[]; mcp_status: Record<string, McpStatus>
  connectors: { items?: Connector[]; at?: number; account?: string }; claudeai_connectors: boolean; ctx_limit: number
  schedules?: Schedule[]
  /** Chat com a orquestradora (últimas 200, da mais antiga para a mais nova). */
  chat?: Msg[]
  /** Fatia 14: lotes abertos agora, um por pedido (o id do lote é o do pedido). */
  lotes_abertos?: number[]
  /** Fatia 09/17: cards do lote em Revisão com "passa" de alto risco ou legados, e os travados: os únicos que esperam o Patrick. */
  para_aprovacao?: { card: number; entrega: number; parecer: number; travado?: boolean }[]
  /** Fatia 17: cards que a revisora aprovou sozinha nos últimos 7 dias (aba "decididos por ela"), do mais recente. */
  decididos_por_ela?: number[]
  /** Troca diária da orquestradora em andamento (passo 1 feito ou `orq_troca` gravada). */
  troca_pendente?: boolean
  /** As 30 lições mais recentes e o total no banco. */
  licoes?: Licao[]
  licoes_total?: number
  /** Catálogo das cadeiras com os assentos (tela Rig). */
  rig?: RigSnap
  rig_erro?: RigErro | null
  /** Fatia 13: placar das métricas de uso de IA (topo do Chat); null antes da primeira rodada. */
  placar?: PlacarSnap | null
  /** Fatia 19: as dailies mais recentes (aba Daily) e o dia de hoje em Brasília. */
  dailies?: Daily[]
  daily_hoje?: string
  slack?: { ok?: boolean; user?: string; team?: string; error?: string; enabled?: boolean }
  slack_threads?: { id: number; task_id: string; sid: string; channel: string; label: string; thread_ts: string; waiting: number; created_at: number; last_reply_at: number | null; link: string }[]
  slack_msgs?: { id: number; thread_id: number; ts_ms: number; user_name: string; text: string; direction: string }[]
}

type Conn = { base: string; token: string }
let conn: Conn | null = null

export const isTauri = () => typeof (window as any).__TAURI_INTERNALS__ !== 'undefined'

/** Abre link externo: no app desktop pelo navegador padrão; no celular em nova aba. */
export async function openExternal(url: string) {
  if (isTauri()) {
    const { invoke } = await import('@tauri-apps/api/core')
    await invoke('open_url', { url })
  } else window.open(url, '_blank', 'noopener')
}

/** Abre o Finder para escolher pasta ou arquivo (só no app desktop). */
export async function pickPath(): Promise<string | null> {
  const { invoke } = await import('@tauri-apps/api/core')
  return invoke<string | null>('pick_path')
}

/** Finder para anexar arquivos ao chat da orquestradora (vários, só arquivos); [] se cancelar. */
export async function pickAnexos(): Promise<string[]> {
  const { invoke } = await import('@tauri-apps/api/core')
  return invoke<string[]>('pick_anexos')
}

export const canPick = () => isTauri()

/** Só o app desktop (Tauri) tem conexão: o token vem da janela. No navegador não há como entrar. */
export async function connect(): Promise<Conn | null> {
  if (isTauri()) {
    const { invoke } = await import('@tauri-apps/api/core')
    conn = await invoke<Conn>('connection')
    return conn
  }
  return null
}

export async function call<T = unknown>(path: string, body?: unknown, method?: 'PUT'): Promise<T> {
  if (!conn) throw new Error('sem conexão')
  const r = await fetch(conn.base + path, {
    method: method ?? (body === undefined ? 'GET' : 'POST'),
    headers: { Authorization: `Bearer ${conn.token}`, 'Content-Type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  })
  if (r.status === 401) throw new Error('não autorizado')
  if (!r.ok) throw new Error(await r.text())
  const ct = r.headers.get('content-type') || ''
  return (ct.includes('json') ? r.json() : (undefined as T)) as Promise<T>
}

type Handler = (m: any) => void
export class Live {
  private ws: WebSocket | null = null
  private subs = new Set<string>()
  /** Terminais que esta conexão olha com o tamanho dela; o servidor solta ao cair, então reenvia ao reconectar. */
  private views = new Map<string, { cols: number; rows: number }>()
  private closed = false
  constructor(private onMsg: Handler, private onState: (up: boolean) => void) { this.open() }
  private open() {
    if (!conn || this.closed) return
    const u = conn.base.replace(/^http/, 'ws') + `/ws?token=${conn.token}`
    const ws = new WebSocket(u)
    this.ws = ws
    ws.onopen = () => {
      this.onState(true)
      this.sendSubs()
      this.views.forEach((t, sid) => this.send({ t: 'view', sid, ...t }))
    }
    ws.onmessage = (e) => { try { this.onMsg(JSON.parse(e.data)) } catch {} }
    ws.onclose = () => {
      this.onState(false)
      if (this.closed) return
      setTimeout(() => this.open(), 1500)
    }
  }
  private send(m: object) {
    if (this.ws?.readyState === 1) this.ws.send(JSON.stringify(m))
  }
  private sendSubs() { this.send({ t: 'sub', sids: [...this.subs] }) }
  watch(sid: string) { this.subs.add(sid); this.sendSubs() }
  unwatch(sid: string) { this.subs.delete(sid); this.sendSubs() }
  input(sid: string, data: string) { this.send({ t: 'input', sid, data }) }
  /** Olha o terminal com o tamanho deste aparelho; o PTY volta ao tamanho do Mac quando o último visualizador sai. */
  view(sid: string, cols: number, rows: number) { this.views.set(sid, { cols, rows }); this.send({ t: 'view', sid, cols, rows }) }
  unview(sid: string) { if (this.views.delete(sid)) this.send({ t: 'unview', sid }) }
  close() { this.closed = true; this.ws?.close() }
}

const ACTIVE = ['rodando', 'na_fila']
/** Tarefa ativa, ou finalizada há menos de `ms` (somem das vistas depois disso). */
export const recentTask = (t: Task, ms: number) =>
  ACTIVE.includes(t.status) || Date.now() - (t.finished_at ?? t.created_at) < ms
export const HOUR = 3_600_000

export const fmtTokens = (n: number) =>
  n >= 1e6 ? (n / 1e6).toFixed(1) + 'M' : n >= 1e3 ? (n / 1e3).toFixed(0) + 'k' : String(n)
export const fmtGB = (b?: number) => ((b || 0) / 1024 ** 3).toFixed(1)
export const ago = (ts: number) => {
  const s = Math.max(0, (Date.now() - ts) / 1000)
  if (s < 60) return `${Math.floor(s)}s`
  if (s < 3600) return `${Math.floor(s / 60)}min`
  if (s < 86400) return `${Math.floor(s / 3600)}h`
  return `${Math.floor(s / 86400)}d`
}
export const clock = (ts: number) => new Date(ts).toLocaleTimeString('pt-BR', { hour: '2-digit', minute: '2-digit' })

export const STATUS: Record<string, { label: string; tone: 'ok' | 'warn' | 'bad' | 'idle' | 'off' }> = {
  trabalhando: { label: 'trabalhando', tone: 'ok' },
  ociosa: { label: 'ociosa', tone: 'idle' },
  limite: { label: 'limite: trocando conta', tone: 'warn' },
  aguardando_voce: { label: 'esperando você', tone: 'warn' },
  erro: { label: 'erro: retomando', tone: 'bad' },
  encerrada: { label: 'encerrada', tone: 'off' },
  hibernada: { label: 'hibernada (RAM)', tone: 'idle' },
  pausada: { label: 'pausada (RAM)', tone: 'warn' },
}

/** Card do lote aberto em Revisão, com a última entrega e o parecer que vale (o mais recente depois dela). */
export type NaRevisao = { card: Card; entrega: Note | null; parecer: Note | null; travado: boolean }

/**
 * Cards que esperam a palavra do Patrick. Fatia 09: só trabalho pronto, ou seja, os que o servidor lista em
 * `para_aprovacao` (em Revisão com parecer "passa", e os travados de I1, marcados); o "não passa" de antes do
 * limite volta sozinho à dev e nunca aparece aqui.
 */
export function revisaoDoLote(snap: Snapshot): NaRevisao[] {
  const abertos = snap.lotes_abertos ?? []
  if (!abertos.length) return []
  return soOsProntos(snap.cards.filter((c) => c.tipo === 'card' && c.lote_id != null && abertos.includes(c.lote_id) && c.status === 'revisao'), snap.para_aprovacao)
    .sort((a, b) => a.id - b.id)
    .map((card) => {
      const notas = snap.notes.filter((x) => x.card_id === card.id).sort((a, b) => b.id - a.id)
      const entrega = notas.find((x) => x.kind === 'entrega') ?? null
      // Fatia 03: o parecer que vale é o do revisor ou o do QA (o id que o ✓ manda tem de ser o do servidor).
      const parecer = parecerQueVale(notas, entrega?.id ?? 0)
      return { card, entrega, parecer, travado: eTravado(card.id, snap.para_aprovacao) }
    })
}

/** Quantos cards do lote esperam o Patrick aprovar ou reprovar (com parecer "passa"). */
export const aprovacoesPendentes = (snap: Snapshot) => revisaoDoLote(snap).filter((r) => r.parecer).length

/** Tamanho em bytes (as regras do Maestro medem bytes, não caracteres). */
export const bytes = (t: string) => new TextEncoder().encode(t).length
