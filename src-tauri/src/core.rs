use crate::db::{self, now};
use crate::prompts;
use base64::Engine;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use regex::Regex;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::broadcast;

pub const MAX_LIVE: usize = 30;
/// Acima disso o agente registra o estado no card e a conversa é compactada.
const STALL_MS: i64 = 180_000;
pub const CTX_LIMIT: i64 = 200_000;
pub const CTX_WARNING_MARK: &str = "Seu contexto passou de";
/// Folga de RAM: o teto é a memória total menos 1 GB; retoma abaixo do teto menos 1 GB.
pub const MEM_RESERVE: u64 = 1 << 30;
/// Erros de API seguidos (hook StopFailure, fora de limite) até o Maestro parar de mandar "continue".
pub const MAX_ERROS_API: u32 = 5;
pub const MEM_EST_SESSION: u64 = 450 << 20;
const SCROLL_CAP: usize = 512 * 1024;

#[derive(Clone)]
pub enum Out {
    Snapshot(Arc<String>),
    Pty(String, String),
    Metrics(Arc<String>),
}

pub struct Session {
    pub id: String,
    pub task_id: String,
    pub name: String,
    pub role: String,
    pub cwd: String,
    /// Cadeira em que a sessão está sentada (proposta V2 §1); None na orquestradora e nas sessões da V1.
    pub cadeira: Option<String>,
    /// Ponta do PTY no Maestro (master e writer, cada um um fd de /dev/ptmx): `None` depois que a sessão
    /// saiu (`fechar_pty`). Ficavam abertos com a sessão encerrada ou hibernada no mapa e esgotavam os fds.
    pub writer: Mutex<Option<Box<dyn Write + Send>>>,
    pub master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    /// Pede à thread de leitura que pare quando o terminal ficar quieto (o processo saiu, mas um neto pode
    /// manter o slave aberto e o `read` nunca ver EOF).
    pub pty_fechar: AtomicBool,
    /// Thread de leitura do PTY, juntada pelo `fechar_pty`.
    pub leitor: Mutex<Option<std::thread::JoinHandle<()>>>,
    pub child: Mutex<Box<dyn Child + Send + Sync>>,
    pub scroll: Mutex<Vec<u8>>,
    pub inbox: Mutex<VecDeque<(i64, String)>>,
    pub transcript: Mutex<Option<String>>,
    /// Card: a sessão roda na VPS (o `pid` e o `child` são do `ssh` local). O `transcript` dela é o espelho
    /// no Mac; o caminho de lá (o do hook) fica em `transcript_remoto`, que o espelho copia.
    pub remota: bool,
    pub transcript_remoto: Mutex<Option<String>>,
    pub status: Mutex<String>,
    pub alive: AtomicBool,
    pub trusted: AtomicBool,
    pub retries: AtomicU32,
    pub last_limit: AtomicI64,
    pub killed: AtomicBool,
    pub hibernated: AtomicBool,
    pub paused: AtomicBool,
    pub pid: Option<u32>,
    pub created: i64,
    pub restarts: u32,
    pub compact_pending: AtomicBool,
    /// Troca diária: o passo 1 foi mandado e o Stop seguinte (ou 10 min) passa o bastão.
    pub troca_pendente: AtomicBool,
    /// Quando o `troca_pendente` foi ligado (ms).
    pub troca_desde: AtomicI64,
    /// /compact enviado pelo Maestro e ainda não terminado.
    pub compacting: AtomicBool,
    /// Quando o `compacting` foi ligado (ms), para o vigia de compactação presa.
    pub compacting_desde: AtomicI64,
    /// Chave só desta sessão para hooks e MCP (um agente não fala pela API como outro).
    pub key: String,
    /// O que o hook `SessionStart` reinjeta (ver `hooks_da_sessao`): é o que `GET /hook/licoes` serve à sessão remota.
    pub licoes: Vec<PathBuf>,
    pub ctx_warned: AtomicBool,
    pub reviving: AtomicBool,
    /// Tamanho do terminal no Mac; o celular (e o terminal só leitura) encolhe o PTY enquanto olha e devolve
    /// quando o último visualizador sai (`viewers`, contado por conexão do WebSocket em `server::Vistas`).
    pub desk_size: Mutex<(u16, u16)>,
    pub viewers: AtomicU32,
    /// Última mudança de status (ms).
    pub last_active: AtomicI64,
    /// Última saída do terminal (ms): a TUI anima sem parar enquanto trabalha.
    pub last_out: AtomicI64,
    /// Cutucadas seguidas do vigia sem o agente voltar a andar.
    pub nudges: AtomicU32,
    /// Mensagens já enviadas ao Claude (id, corpo), no prompt de abertura ou coladas pelo `deliver`:
    /// seguem pendentes no banco até ele aceitar o prompt (`UserPromptSubmit` ou `Stop`); se ele
    /// morrer antes, voltam ao inbox.
    pub aguardando_aceite: Mutex<Vec<(i64, String)>>,
    /// Quando o último Stop deixou a sessão `ociosa` (ms); 0 quando o status sai de `ociosa`. Só o hook Stop
    /// grava: o `ociosa` do `watch_stalled` (terminal mudo no meio do turno) não conta para a ociosidade (§3).
    pub ociosa_desde: AtomicI64,
    /// Caiu sozinha e o `try_reopen` não a reabriu (sem card em Fazendo, assento trocado ou já reaberta 3
    /// vezes): não volta sozinha, e o assento a trata como encerrada (§4: a dica do `criar_sessao`).
    pub nao_reabre: AtomicBool,
    /// Um diálogo do terminal (pedido de permissão ou pergunta do agente) está sendo tratado (fatia 11): o
    /// hook repetido do mesmo diálogo não manda uma segunda tecla nem abre outra pergunta.
    pub aceitando_permissao: AtomicBool,
    /// Último pedido de permissão com menu não reconhecido já notificado ao Patrick (achado J2): o mesmo
    /// diálogo avisado de novo pelo CLI não gera outra notificação.
    pub permissao_avisada: Mutex<Option<String>>,
    /// Pergunta da fila Você aberta por um diálogo do terminal (AskUserQuestion `negocio`, pedido de entrada
    /// `acesso`): fecha com o turno seguindo no terminal, como a `permissao`. A do perguntar_ao_patrick não entra.
    pub pergunta_do_dialogo: Mutex<Option<i64>>,
}

pub struct Core {
    pub db: Mutex<Connection>,
    pub sessions: Mutex<HashMap<String, Arc<Session>>>,
    pub tx: broadcast::Sender<Out>,
    pub dirty: AtomicBool,
    pub ui_token: String,
    pub port: u16,
    /// Instância de teste (`MAESTRO_DIR`): não age no ambiente real no boot.
    pub isolado: bool,
    pub dir: PathBuf,
    pub env_path: String,
    pub login: HashMap<String, String>,
    pub mcp_status: Mutex<Value>,
    pub connectors: Mutex<Value>,
    pub slack: Mutex<Value>,
    pub claude_bin: String,
    pub switcher_bin: String,
    /// `ssh` da sessão `host: vps` e o do espelho dos transcripts (card); nos testes, de mentira.
    pub ssh_bin: String,
    pub espelho_bin: String,
    /// Só nos testes: o `server::addresses()` fixo (sem consultar o Tailscale da máquina).
    pub addrs_fixos: Option<Value>,
    pub switching: tokio::sync::Mutex<()>,
    pub last_switch: Mutex<i64>,
    /// Card: a troca de conta da VPS (switcher de lá), uma por vez, a hora da última e a conta de lá.
    pub switching_vps: tokio::sync::Mutex<()>,
    pub last_switch_vps: Mutex<i64>,
    pub conta_vps: Mutex<Value>,
    /// Sessão da VPS → (troca `last_switch_vps` com que ela já foi retomada, hora da retomada): um limite novo dela
    /// pede troca nova; um gatilho de antes da retomada é do mesmo limite (rajada de StopFailure) e é descartado.
    pub retomada_vps: Mutex<HashMap<String, (i64, i64)>>,
    /// Card: sessão da VPS → conta de lá na hora do limite (ou a do último reinício dela). Conta ativa diferente
    /// com a sessão em `limite` = troca nova: reinicia uma vez com `--resume`; a mesma conta não reinicia (sem laço).
    pub conta_no_limite_vps: Mutex<HashMap<String, String>>,
    pub metrics: Mutex<Value>,
    pub account: Mutex<Value>,
    pub web_dir: Mutex<Option<PathBuf>>,
    pub rt: tokio::runtime::Handle,
    pub mem_used: AtomicU64,
    pub mem_total: AtomicU64,
    pub mem_action: AtomicI64,
    /// Último tamanho do terminal no Mac: sessão nova/retomada já nasce com ele (não 130x40 fixo).
    pub last_desk: Mutex<(u16, u16)>,
    /// Backoff e contagem de quedas do `garantir_orquestradora`.
    pub orq: Mutex<GuardaOrq>,
    /// Tamanho do `STATE.md` do último pedido de poda.
    pub state_avisado: AtomicU64,
    /// `abrir_lote`, `vigiar_lote` e `criar_sessao` (com card) não abrem trabalhador para o mesmo card ao mesmo tempo.
    pub lote_trava: Mutex<()>,
    /// Sids de cadeira que o `revive` está subindo com `--resume` (fora do mapa nesse meio-tempo): o assento
    /// os vê como `Acordando`, não como caídos (I1). Trava sempre depois da do banco, nunca antes.
    pub acordando: Mutex<HashSet<String>>,
    /// (card, gatilho) já mandados a quem dá o parecer: não repete o pedido a cada tick. O gatilho é a nota que
    /// pede o parecer (fatia 04, ADR 008): a última entrega, para a revisora; a nota `parecer_passa` que mandou o
    /// card ao QA, para o QA. Os ids de nota são únicos, então os dois papéis não se confundem.
    pub revisao_enviada: Mutex<HashSet<(i64, i64)>>,
    /// (card, gatilho) pulados pela revisora ou pelo QA (segundo Stop sem parecer) que o Maestro já repassou uma
    /// vez a uma sessão nova, com o sid da que pulou: ela não recebe o repasse (V2.4), e um segundo pulo não
    /// repassa de novo.
    pub parecer_repassado: Mutex<HashMap<(i64, i64), String>>,
    /// Card que a revisora ou o QA de cada equipe (pelo nome do rig, a equipe = o pedido e o papel: `revisor` ou
    /// `qa`) tem para dar o parecer: um por vez em cada papel (proposta V2 §3, ADR 006, ADR 008).
    pub parecer_em_maos: Mutex<HashMap<(String, i64, String), crate::board::ParecerEmMaos>>,
    /// Uma rodada do `taskdex_diario` por vez.
    pub taskdex_em_curso: AtomicBool,
    /// Catálogo das cadeiras vigente: o último `rig.yaml` válido (I9).
    pub rig: RwLock<Arc<crate::rig::Rig>>,
    /// mtime do último `rig.yaml` lido e o erro dele, para o `recarregar_rig` do tick.
    pub rig_carga: Mutex<crate::rig::CargaRig>,
    /// Login sozinho na AWS pelo Safari (fatia 12): comandos, trava e rigs esperando o login.
    pub logins: crate::login::Logins,
}

pub struct SessionSpec {
    pub task_id: String,
    pub name: String,
    pub role: String,
    pub cwd: String,
    pub prompt: String,
    pub parent: Option<String>,
    /// Reabre uma sessão existente com o mesmo histórico.
    pub resume_id: Option<String>,
    /// Sessão nova com um sid já escolhido (`--session-id`); sem ele, o Maestro sorteia.
    pub nova_id: Option<String>,
    pub restarts: u32,
    /// Mensagens (id, corpo) que já vão dentro do `prompt`: não se repetem pelo inbox e só contam como
    /// entregues quando o Claude aceitar o prompt.
    pub no_prompt: Vec<(i64, String)>,
    /// Cadeira da sessão: o spawn lê do catálogo vigente o CLAUDE.md em camadas, os MCPs e o plugin dela.
    pub cadeira: Option<String>,
}

/// A sessão parou de vez por erro de API: o turno terminou com StopFailure `MAX_ERROS_API` vezes seguidas e
/// o Maestro desistiu do "continue". Ela não recebe mais nada pelo `deliver` (que exige `ociosa`).
pub fn desistiu_por_erro(s: &Session) -> bool {
    s.status.lock().unwrap().as_str() == "erro" && s.retries.load(Ordering::Relaxed) >= MAX_ERROS_API
}

/// A orquestradora não se encerra pela rota de sessão (só pelo Reiniciar).
pub fn e_orquestradora(role: &str) -> bool {
    role == "orquestradora"
}

/// O `mem_guard` nunca hiberna nem pausa a orquestradora (nem o chefe das tarefas antigas).
fn poupada_pelo_mem_guard(role: &str) -> bool {
    role == "chefe" || e_orquestradora(role)
}

/// Vaga reservada: a orquestradora não passa por `mem_room` nem por `MAX_LIVE`; os outros papéis
/// param em `MAX_LIVE-1`, para nunca ocuparem a vaga dela. `live` é o número de cadeiras vivas SEM a
/// orquestradora (`live_cadeiras`): com ela viva, cabem 29 cadeiras + ela = 30 (card).
pub fn vaga_para(role: &str, live: usize, mem: Result<(), String>) -> Result<(), String> {
    if e_orquestradora(role) {
        return Ok(());
    }
    mem?;
    if live + 1 >= MAX_LIVE {
        return Err(format!(
            "limite de {} sessões ativas atingido (uma vaga fica reservada à orquestradora); encerre sessões que já terminaram (encerrar_sessao) ou aguarde",
            MAX_LIVE - 1
        ));
    }
    Ok(())
}

/// Abaixo disso de vida, a morte da orquestradora conta como "resume quebrado".
pub const ORQ_VIDA_SAUDAVEL_MS: i64 = 20_000;
pub const ORQ_BACKOFF_TETO_MS: i64 = 300_000;
/// `head -c` corta em bytes: 9.500 fica sempre abaixo dos 10.000 caracteres do hook.
pub const ORQ_HOOK_BYTES: usize = 9_500;
/// Acima disso o Maestro pede para ela podar o `STATE.md` (o hook corta em 9.500).
pub const STATE_TETO_BYTES: u64 = 9_000;
/// `compacting` ou `limite` preso há mais que isso aciona o vigia.
pub const VIGIA_PRESO_MS: i64 = 10 * 60_000;

/// Espera antes da tentativa seguinte: 5 s, 10 s, 20 s… até 5 min, sem teto de tentativas.
pub fn atraso_backoff(tentativas: u32) -> i64 {
    if tentativas == 0 {
        return 0;
    }
    (5_000i64 << (tentativas - 1).min(16)).min(ORQ_BACKOFF_TETO_MS)
}

/// Memória do `garantir_orquestradora` entre um tick e outro.
#[derive(Default, Debug)]
pub struct GuardaOrq {
    /// Tentativas seguidas sem ela ficar de pé (backoff).
    pub tentativas: u32,
    /// Não tenta antes disso (ms).
    pub proxima: i64,
    /// Mortes seguidas com menos de 20 s de vida.
    pub mortes_rapidas: u32,
    /// `created` da instância cuja morte já foi contada.
    pub morte_vista: Option<i64>,
}

impl GuardaOrq {
    pub fn tentou(&mut self, agora: i64) {
        self.tentativas += 1;
        self.proxima = agora + atraso_backoff(self.tentativas);
    }

    /// Vista de pé: depois de 20 s de vida, ela está saudável e o backoff zera.
    pub fn viva(&mut self, criada: i64, agora: i64) {
        if agora - criada >= ORQ_VIDA_SAUDAVEL_MS {
            self.tentativas = 0;
            self.mortes_rapidas = 0;
        }
    }

    /// Conta a morte de uma instância uma vez só.
    pub fn morreu(&mut self, criada: i64, fim: i64) {
        if self.morte_vista == Some(criada) {
            return;
        }
        self.morte_vista = Some(criada);
        if fim - criada < ORQ_VIDA_SAUDAVEL_MS {
            self.mortes_rapidas += 1;
        } else {
            self.mortes_rapidas = 0;
            self.tentativas = 0;
        }
    }

    /// O Reiniciar derruba de propósito: não é queda, e ela volta no próximo tick.
    pub fn reiniciou(&mut self, criada: i64) {
        self.morte_vista = Some(criada);
        self.mortes_rapidas = 0;
        self.tentativas = 0;
        self.proxima = 0;
    }
}

/// O que o `garantir_orquestradora` enxerga da orquestradora neste tick.
pub struct VistaOrq {
    /// `tasks.chief` das sentinelas.
    pub sid: Option<String>,
    /// O sid já nasceu alguma vez (dá para `--resume`).
    pub conhecida: bool,
    pub no_mapa: bool,
    pub viva: bool,
    /// `reviving`, `paused` ou `killed`: outro caminho cuida dela.
    pub travada: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AcaoOrq {
    Nada,
    Esperar,
    /// Nasce com `--session-id` (sid novo, ou o gravado que nunca nasceu).
    Nova,
    /// `--resume` do sid vigente.
    Retomar,
    /// Morreu duas vezes seguidas logo depois de lançada: abre um sid novo.
    ResumeQuebrado,
}

/// A primeira mensagem da orquestradora ao nascer, retomar ou recomeçar (turno do usuário), com a autorização do
/// Patrick para a ferramenta Workflow (fatia 20).
pub fn abertura_da_orquestradora(acao: &AcaoOrq) -> String {
    let base = match acao {
        AcaoOrq::Retomar => "[Maestro] O Maestro reabriu sua sessão com o mesmo histórico (queda, reinício do app ou Reiniciar). STATE.md e LESSONS.md já foram reinjetados. Continue de onde parou; se não havia nada em andamento, encerre o turno e espere a próxima mensagem.",
        AcaoOrq::Nova => "[Maestro] Você nasceu numa sessão nova. STATE.md e LESSONS.md, se existirem, chegaram pelo hook. Responda ao Patrick sempre com responder_ao_patrick; sem mensagem dele, encerre o turno e espere.",
        _ => "[Maestro] A sessão anterior não conseguia mais ser retomada e esta é uma sessão nova. Seu estado está no STATE.md e no LESSONS.md, que chegaram pelo hook; continue a partir deles.",
    };
    format!("{base}\n\n{}", crate::prompts::AUTORIZACAO_WORKFLOW)
}

pub fn decidir_orquestradora(v: &VistaOrq, g: &GuardaOrq, agora: i64) -> AcaoOrq {
    if v.no_mapa && (v.viva || v.travada) {
        return AcaoOrq::Nada;
    }
    if agora < g.proxima {
        return AcaoOrq::Esperar;
    }
    if v.sid.is_none() || !v.conhecida {
        return AcaoOrq::Nova;
    }
    if g.mortes_rapidas >= 2 {
        return AcaoOrq::ResumeQuebrado;
    }
    AcaoOrq::Retomar
}

/// Caminho entre aspas duplas para o shell (`Application Support` tem espaço).
fn aspas(p: &str) -> String {
    let mut o = String::from("\"");
    for c in p.chars() {
        if matches!(c, '"' | '\\' | '$' | '`') {
            o.push('\\');
        }
        o.push(c);
    }
    o.push('"');
    o
}

/// Hooks do `--settings` da sessão. No `SessionStart` (sem matcher: startup, resume, compact e clear), a
/// releitura de `arquivos`: a orquestradora recebe o `STATE.md` e o `LESSONS.md`; a cadeira, o seu
/// `lessons*.md` (proposta V2 §5).
#[cfg(test)]
pub fn hooks_da_sessao(port: u16, key: &str, arquivos: &[PathBuf]) -> Value {
    hooks_da_sessao_em(None, port, key, arquivos)
}

/// `hooks_da_sessao` com o host do Maestro: `None` = a sessão no Mac (127.0.0.1, lições pelo `head -c` do
/// arquivo); `Some(host)` = a sessão remota (host `vps`, card): os hooks vão ao host Tailscale do Mac e as
/// lições chegam por `curl` em `GET /hook/licoes` (o arquivo está no Mac), com o mesmo corte de 9.500 bytes.
pub fn hooks_da_sessao_em(remoto: Option<&str>, port: u16, key: &str, arquivos: &[PathBuf]) -> Value {
    let host = remoto.unwrap_or("127.0.0.1");
    let hook = |ev: &str| {
        json!([{ "hooks": [{
            "type": "command",
            "command": format!(
                "curl -s -m 5 -X POST -H 'Content-Type: application/json' --data-binary @- 'http://{host}:{port}/hook/{ev}?key={key}' >/dev/null 2>&1 || true")
        }]}])
    };
    let mut start = hook("SessionStart");
    let arr = start.as_array_mut().unwrap();
    for (i, f) in arquivos.iter().enumerate() {
        let command = match remoto {
            None => format!("head -c {ORQ_HOOK_BYTES} {} 2>/dev/null || true", aspas(&f.to_string_lossy())),
            Some(_) => format!("curl -sf -m 5 'http://{host}:{port}/hook/licoes?key={key}&i={i}' 2>/dev/null || true"),
        };
        arr.push(json!({ "hooks": [{ "type": "command", "command": command }]}));
    }
    json!({
        "UserPromptSubmit": hook("UserPromptSubmit"),
        "Stop": hook("Stop"),
        "StopFailure": hook("StopFailure"),
        "Notification": hook("Notification"),
        "SessionStart": start,
    })
}

/// A trava do clone compartilhado (card), em Python e embutida no comando: vai igual no settings do Mac e no
/// da VPS, sem arquivo a copiar. Recusa (saída 2) `git commit`/`checkout`/`switch` e afins no clone principal de um
/// repo fora de `raiz`, a pasta da sessão; o worktree próprio (`git worktree add ../wt/...`) segue livre.
pub const TRAVA_CLONE_PY: &str = include_str!("../hooks/trava_clone.py");

/// O `PreToolUse` (só `Bash`) com a trava do clone compartilhado para a sessão de cadeira com pasta `raiz`.
pub fn trava_do_clone(raiz: &str) -> Value {
    json!([{ "matcher": "Bash", "hooks": [{
        "type": "command",
        "command": format!("python3 -c {} {}", crate::remoto::sq(TRAVA_CLONE_PY), crate::remoto::sq(raiz)),
        "timeout": 30
    }]}])
}

/// IP do Tailscale do Mac em `server::addresses()` (sem cair na rede local: a VPS só alcança o Mac pelo Tailscale).
pub fn host_tailscale(addrs: Value) -> Option<String> {
    addrs["tailscale"].as_str().and_then(crate::server::ip_tailscale)
}

/// O host do Maestro que vai nas URLs da sessão: `None` na cadeira local (127.0.0.1, como sempre); na `vps`, o IP do
/// Tailscale do Mac, ou erro claro (o spawn não segue com URL quebrada) quando não há um IP válido.
pub fn host_remoto(cadeira: &str, host: crate::rig::Host, addrs: impl FnOnce() -> Value) -> Result<Option<String>, String> {
    match host {
        crate::rig::Host::Local => Ok(None),
        crate::rig::Host::Vps => host_tailscale(addrs()).map(Some).ok_or_else(|| format!(
            "a cadeira {cadeira} é host: vps, mas o Mac está sem IP do Tailscale (a VPS não alcançaria o Maestro): confira se o Tailscale está ligado")),
    }
}

/// O que `GET /hook/licoes?key=&i=` devolve: o `i`-ésimo arquivo que o `SessionStart` da sessão dona de `key`
/// reinjeta, cortado em `ORQ_HOOK_BYTES` bytes como o `head -c` (arquivo ausente = vazio, como o `2>/dev/null`).
/// Key vazia ou de nenhuma sessão: `Err(401)`; `i` fora da lista: `Err(404)`.
pub fn licoes_por_key(core: &Core, key: &str, i: usize) -> Result<Vec<u8>, u16> {
    if key.is_empty() {
        return Err(401);
    }
    let s = core.sessions.lock().unwrap().values().find(|s| s.key == key).cloned().ok_or(401u16)?;
    let f = s.licoes.get(i).ok_or(404u16)?;
    let mut b = std::fs::read(f).unwrap_or_default();
    b.truncate(ORQ_HOOK_BYTES);
    Ok(b)
}

/// Aviso de contexto grande. Começa com `CTX_WARNING_MARK`: é o que arma o `/compact` no Stop seguinte.
pub fn aviso_de_contexto(role: &str) -> String {
    let k = CTX_LIMIT / 1000;
    if e_orquestradora(role) {
        format!("{CTX_WARNING_MARK} {k}k tokens. Atualize AGORA o STATE.md (pedidos abertos, lote em andamento, decisões e próximos passos) e encerre o turno; o Maestro vai compactar a conversa e o STATE.md volta pelo hook.")
    } else {
        format!("{CTX_WARNING_MARK} {k}k tokens. Para não perder o fio nem alucinar: registre AGORA no seu card (comentar_card, tipo doc) o estado atual: o que já fez com evidências, decisões, próximos passos e arquivos. Depois encerre o turno; o Maestro vai compactar a conversa e você continua a partir do card.")
    }
}

pub fn pedido_de_compact(role: &str) -> &'static str {
    if e_orquestradora(role) {
        "/compact Preserve os pedidos abertos e o lote em andamento (números dos cards, quem está em cada um e o que falta), as decisões tomadas e os próximos passos. STATE.md e LESSONS.md voltam pelo hook."
    } else {
        "/compact Preserve o card atual (número, objetivo, critérios), o que já foi feito com evidências, decisões tomadas, próximos passos e caminhos de arquivos. Descarte explorações que não levaram a nada."
    }
}

pub fn releitura_pos_compact(role: &str, card: Option<i64>) -> String {
    if e_orquestradora(role) {
        "[Maestro] A conversa foi compactada. STATE.md e LESSONS.md já foram reinjetados; continue de onde parou.".into()
    } else {
        let ver = card.map(|c| format!(" (ver_card {c})")).unwrap_or_default();
        format!("[Maestro] A conversa foi compactada. Releia o seu card{ver} e continue de onde parou.")
    }
}

/// Pede a poda do `STATE.md` uma vez por tamanho (sem laço de recado a cada Stop).
pub fn precisa_podar_state(tamanho: u64, ja_avisado: u64) -> bool {
    tamanho > STATE_TETO_BYTES && tamanho != ja_avisado
}

pub fn compactacao_presa(desde: i64, agora: i64) -> bool {
    desde > 0 && agora - desde > VIGIA_PRESO_MS
}

/// Erro de API que é da conta, não da sessão: limite de uso ou login recusado (token expirado, conta
/// entregue a outra pessoa pelo pool). Os dois se resolvem trocando de conta e mandando "continue".
pub fn erro_de_conta(err: &str) -> bool {
    let e = err.to_lowercase();
    e.contains("rate_limit") || e.contains("usage limit") || e.contains("hit your") || e.contains("authentication_failed")
}

/// Status em que a orquestradora está parada esperando alguém mandá-la seguir (o botão Retomar).
pub fn retomavel(status: &str) -> bool {
    matches!(status, "erro" | "limite" | "ociosa" | "aguardando_voce")
}

pub fn limite_preso(status: &str, desde: i64, agora: i64) -> bool {
    status == "limite" && agora - desde > VIGIA_PRESO_MS
}

/// Texto da mensagem como chega à sessão (no inbox em memória ou recarregado do banco).
pub fn corpo_mensagem(de: &str, nome_de: Option<&str>, texto: &str) -> String {
    if let Some(rotina) = de.strip_prefix("rotina:") {
        return format!("[Maestro] Mensagem de {rotina} (rotina): {texto}");
    }
    let nome = nome_de.map(String::from).unwrap_or_else(|| match de {
        "patrick" => "Patrick".into(),
        "maestro" => "Maestro (sistema)".into(),
        _ => de.to_string(),
    });
    format!("[Maestro] Mensagem de {nome} ({}): {texto}", &de[..de.len().min(8)])
}

/// Teto das mensagens que vão no prompt de abertura da orquestradora (argumento do `claude`):
/// acima de ~1 MB o `exec` falha com E2BIG e ela nunca volta.
pub const LOTE_PROMPT_BYTES: usize = 64 * 1024;

/// Lote do prompt de abertura: as mais antigas primeiro, até `LOTE_PROMPT_BYTES`, sem pular a
/// ordem; as demais seguem com `delivered_at` NULL e chegam pelo inbox. A mais antiga sozinha
/// maior que o teto vai cortada, com aviso (o texto inteiro fica no banco).
pub fn lote_do_prompt(corpos: Vec<(i64, String)>) -> Vec<(i64, String)> {
    let mut lote = Vec::new();
    let mut usado = 0;
    for (id, corpo) in corpos {
        if lote.is_empty() && corpo.len() > LOTE_PROMPT_BYTES {
            let mut fim = LOTE_PROMPT_BYTES;
            while !corpo.is_char_boundary(fim) {
                fim -= 1;
            }
            let aviso = format!("\n\n[Maestro] Mensagem cortada: tinha {} bytes e só os primeiros {fim} cabem aqui.", corpo.len());
            lote.push((id, format!("{}{aviso}", &corpo[..fim])));
            break;
        }
        if usado + corpo.len() > LOTE_PROMPT_BYTES {
            break;
        }
        usado += corpo.len();
        lote.push((id, corpo));
    }
    lote
}

/// `~/x` vira `<home>/x`; o resto fica como veio.
pub fn expandir_home(home: &str, p: &str) -> String {
    match p.strip_prefix("~/") {
        Some(rest) => format!("{home}/{rest}"),
        None => p.to_string(),
    }
}

/// Pasta de um card que não trouxe pasta nem a herdou do pedido. O pessoal fica numa pasta própria e
/// privada; o da Acme, na pasta do pedido (os cards do mesmo pedido trabalham juntos, como na tarefa antiga).
pub fn pasta_padrao_do_card(home: &str, pessoal: bool, card: i64, pedido: i64) -> String {
    if pessoal {
        format!("{home}/maestro-tarefas/pessoal-{card}")
    } else {
        format!("{home}/maestro-tarefas/pedido-{pedido}")
    }
}

/// Texto e pasta de um pedido escrito pelo Patrick: `~` expandido e, quando a "pasta" é um arquivo, ele é a
/// especificação (o texto passa a apontar para ele e a pasta fica a padrão).
pub fn normalizar_pedido(home: &str, texto: &str, pasta: Option<&str>) -> (String, Option<String>) {
    let pasta = pasta.map(str::trim).filter(|p| !p.is_empty()).map(|p| expandir_home(home, p));
    match pasta {
        Some(p) if std::path::Path::new(&p).is_file() => (
            format!("{texto}\n\nA especificação completa está no arquivo {p}. Leia o arquivo inteiro antes de começar e siga o que ele pede."),
            None,
        ),
        p => (texto.to_string(), p),
    }
}

pub fn is_acme(s: &str) -> bool {
    s.to_lowercase().contains("acme")
}

/// Marcador do coletor de uso de IA da Acme: pasta privada (rótulo anonimizado), fora do git do projeto.
pub fn mark_private(cwd: &str) {
    let dir = std::path::Path::new(cwd);
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let _ = std::fs::write(dir.join(".uso-ia-privado"), "");
    let exclude = dir.join(".git/info/exclude");
    if exclude.parent().is_some_and(|p| p.is_dir()) {
        let cur = std::fs::read_to_string(&exclude).unwrap_or_default();
        if !cur.lines().any(|l| l.trim() == ".uso-ia-privado") {
            let _ = std::fs::write(&exclude, format!("{cur}{}.uso-ia-privado\n", if cur.is_empty() || cur.ends_with('\n') { "" } else { "\n" }));
        }
    }
}

/// Sempre confia na pasta da sessão: grava `hasTrustDialogAccepted` no `~/.claude.json` antes de
/// abrir o Claude, para o diálogo "trust this folder" nem aparecer (cada task tem pasta nova).
fn trust_folder(cwd: &str) {
    // Os testes sobem sessões de mentira e não podem gravar no `~/.claude.json` real.
    if cfg!(test) {
        return;
    }
    static LOCK: Mutex<()> = Mutex::new(());
    let _g = LOCK.lock();
    let path = PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".claude.json");
    let Some(mut v) = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { return };
    if !v.is_object() {
        return;
    }
    let mut keys = vec![cwd.trim_end_matches('/').to_string()];
    if let Ok(c) = std::fs::canonicalize(cwd) {
        let c = c.to_string_lossy().to_string();
        if !keys.contains(&c) {
            keys.push(c);
        }
    }
    if !v["projects"].is_object() {
        v["projects"] = json!({});
    }
    let projects = v["projects"].as_object_mut().unwrap();
    let mut changed = false;
    for k in keys {
        let e = projects.entry(k).or_insert_with(|| json!({}));
        if e.is_object() && e["hasTrustDialogAccepted"] != json!(true) {
            e["hasTrustDialogAccepted"] = json!(true);
            changed = true;
        }
    }
    if !changed {
        return;
    }
    // Escrita atômica (tmp + rename) e 0600 como o original: o Claude Code lê esse arquivo o tempo todo.
    let tmp = path.with_extension(format!("json.maestro-{}", std::process::id()));
    let Ok(bytes) = serde_json::to_vec_pretty(&v) else { return };
    if std::fs::write(&tmp, bytes).is_ok() {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).ok();
        if std::fs::rename(&tmp, &path).is_err() {
            std::fs::remove_file(&tmp).ok();
        }
    }
}

/// Teclas para levar o cursor do menu de confiança até "Yes, I trust this folder" (texto sem espaços,
/// minúsculo). Vazio = cursor já está no "Yes": só Enter.
fn trust_keys(flat: &str) -> &'static [u8] {
    let (Some(yes), Some(no)) = (flat.rfind("yes,itrustthisfolder"), flat.rfind("no,exit")) else { return b"" };
    let Some(cur) = flat.rfind('❯') else { return b"" };
    // A opção sob o cursor é a primeira que aparece depois do "❯".
    let on_yes = match (yes > cur, no > cur) {
        (true, true) => yes < no,
        (true, false) => true,
        _ => false,
    };
    if on_yes {
        b""
    } else if yes > no {
        b"\x1b[B"
    } else {
        b"\x1b[A"
    }
}

/// Nomes dos MCPs da aba MCPs (tabela `mcps`) e dos de escopo de usuário do `~/.claude.json`.
fn nomes_de_mcps(conn: &Connection, dir: &Path) -> Vec<String> {
    let mut nomes: Vec<String> = conn.prepare("SELECT name FROM mcps")
        .and_then(|mut st| st.query_map([], |r| r.get(0)).map(|it| it.filter_map(|x| x.ok()).collect()))
        .unwrap_or_default();
    nomes.extend(user_mcps(dir).into_iter().map(|(n, _)| n));
    nomes
}

/// MCPs de escopo de usuário do `~/.claude.json`. Nos testes, o `.claude.json` de mentira da pasta do teste
/// (`dir`): o resultado não depende dos servidores da máquina.
fn user_mcps(dir: &Path) -> Vec<(String, Value)> {
    let arquivo = if cfg!(test) { dir.join(".claude.json") } else { PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".claude.json") };
    std::fs::read(arquivo)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v["mcpServers"].as_object().cloned())
        .map(|m| m.into_iter().collect())
        .unwrap_or_default()
}

/// Ambiente do shell de login (PATH, chaves exportadas no .zshrc como TASKDEX_MCP_KEY).
fn login_env() -> HashMap<String, String> {
    let mut env: HashMap<String, String> = std::process::Command::new("/bin/zsh")
        .args(["-ilc", "env -0"])
        .output()
        .ok()
        .map(|o| {
            o.stdout
                .split(|b| *b == 0)
                .filter_map(|kv| {
                    let t = String::from_utf8_lossy(kv).to_string();
                    let (k, v) = t.split_once('=')?;
                    Some((k.to_string(), v.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    env.retain(|k, _| {
        !(k.starts_with("CLAUDE") || k.starts_with("ANTHROPIC_") || matches!(k.as_str(), "PWD" | "OLDPWD" | "SHLVL" | "_" | "TERM_SESSION_ID"))
    });
    let home = std::env::var("HOME").unwrap_or_default();
    let mut p = env.get("PATH").cloned().unwrap_or_else(|| std::env::var("PATH").unwrap_or_default());
    for extra in [format!("{home}/.local/bin"), "/opt/homebrew/bin".into(), "/usr/local/bin".into()] {
        if !p.split(':').any(|x| x == extra) {
            p = format!("{p}:{extra}");
        }
    }
    env.insert("PATH".into(), p);
    env
}

/// Variáveis do sistema que a sessão do QA leva do ambiente (conta, pasta, idioma, temporário): nenhuma é
/// credencial. O resto do login (chaves do .zshrc, AWS_*, GOOGLE_*, CLOUDSDK_*, tokens) fica de fora.
const BASICO_DO_QA: [&str; 7] = ["HOME", "USER", "LOGNAME", "SHELL", "TMPDIR", "TZ", "__CF_USER_TEXT_ENCODING"];

/// A sessão do papel herda a variável `k` do ambiente de login (e do processo do Maestro)? Todas, menos o QA
/// (ADR 008: "ela não herda a de produção"), que só leva o básico do sistema (`BASICO_DO_QA` e `LC_*`); a
/// credencial de dev/sandbox dele chega pelo `env` da cadeira.
pub fn herda_do_login(papel: &str, k: &str) -> bool {
    papel != "qa" || BASICO_DO_QA.contains(&k) || k.starts_with("LC_")
}

fn which(bin: &str, path: &str) -> String {
    for d in path.split(':') {
        let c = PathBuf::from(d).join(bin);
        if c.is_file() {
            return c.to_string_lossy().to_string();
        }
    }
    bin.to_string()
}

fn menu_key(screen: &str, choice: &str) -> &'static [u8] {
    if choice != "1" && choice != "2" {
        return b"\x1b";
    }
    let flat: String = screen.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
    let menu = flat.rfind("1.yes").map(|i| &flat[i..]).unwrap_or("");
    if choice == "2" && menu.contains("2.yes") { b"2" } else { b"1" }
}

/// Quanto o Maestro segue tentando reconhecer o menu de permissão (achado J2) antes de desistir com um aviso.
#[cfg(not(test))]
const ESPERA_TOTAL_MENU_PERMISSAO: Duration = Duration::from_secs(60);
#[cfg(test)]
const ESPERA_TOTAL_MENU_PERMISSAO: Duration = Duration::from_secs(14);

/// Notificações do macOS que o Maestro mandou (só nos testes: lá o `notify` não chama o osascript).
#[cfg(test)]
pub static NOTIFICACOES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

/// Menu de permissão aberto AGORA: "do you want..." seguido de "1. Yes" no fim da tela (um menu antigo, já
/// respondido, fica para trás no scroll e não conta).
fn menu_de_permissao_aberto(screen: &str) -> bool {
    let flat: String = screen.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
    match (flat.rfind("doyouwant"), flat.rfind("1.yes")) {
        (Some(q), Some(y)) => y > q && flat.len() - q < 2_500,
        _ => false,
    }
}

pub fn strip_ansi(s: &str) -> String {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(\x07|\x1b\\)|\x1b[PX^_][^\x1b]*\x1b\\|\x1b.").unwrap()
    });
    re.replace_all(s, "").to_string()
}

/// Pasta do banco e dos arquivos do Maestro. `MAESTRO_DIR` aponta para outra pasta (ex.: uma cópia do
/// banco para testar uma branch) sem abrir nem migrar o `maestro.db` real.
pub fn pasta_do_maestro(home: &str, maestro_dir: Option<String>) -> PathBuf {
    match maestro_dir.filter(|d| !d.trim().is_empty()) {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(home).join("Library/Application Support/maestro"),
    }
}

/// O `ui_token` (o da janela do Mac, que aprova e reprova card como o Patrick) vive só na memória e chega
/// ao front pelo IPC do Tauri (`connection`). Em disco qualquer sessão o leria (mesmo usuário, Bash
/// liberado); apaga o `<pasta>/token` que versões antigas gravavam. Nada no Maestro lia esse arquivo.
pub fn sem_token_em_disco(dir: &std::path::Path) {
    std::fs::remove_file(dir.join("token")).ok();
}

/// Porta do app real; hooks e MCP das sessões apontam para ela.
pub const PORTA_PADRAO: u16 = 47821;

/// `MAESTRO_DIR` preenchido = instância de teste sobre uma cópia do banco, isolada do ambiente real.
pub fn modo_isolado(maestro_dir: Option<&str>) -> bool {
    maestro_dir.is_some_and(|d| !d.trim().is_empty())
}

/// No modo isolado usa uma porta livre qualquer: com o app real aberto em 47821, os hooks e o MCP das
/// sessões da instância de teste iriam parar no servidor do app real.
pub fn porta_do_maestro(isolado: bool) -> u16 {
    if !isolado {
        return PORTA_PADRAO;
    }
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .unwrap_or(PORTA_PADRAO + 1)
}

/// Rotinas do boot que agem fora do banco (Claude, TaskDex, Slack).
pub struct EfeitosDeBoot {
    /// `claude --resume` das sessões anotadas em `retomar_no_boot`.
    pub retomar_sessoes: bool,
    /// Laço das agendas: cria pedidos reais no horário.
    pub agendas: bool,
    /// Resumo diário no TaskDex (no tick, às 18h BRT): comenta nos cards reais.
    pub taskdex_diario: bool,
    /// Vigia respostas no Slack e repassa às sessões.
    pub slack: bool,
}

/// A cópia do banco traz ids de sessão, agendas e cards do ambiente real: no modo isolado nada disso roda.
/// Modo dos alertas nativos (setting `notificacoes`): `todas` (padrão), `so_acao` (só os que pedem algo ao
/// Patrick) ou `silencio`. Qualquer outro valor vale `todas`.
pub fn modo_de_notificacao(valor: Option<&str>) -> &'static str {
    match valor {
        Some("silencio") => "silencio",
        Some("so_acao") => "so_acao",
        _ => "todas",
    }
}

/// O alerta sai neste modo? `informativo` = só conta o que houve, sem pedir nada ao Patrick.
pub fn aviso_permitido(modo: &str, informativo: bool) -> bool {
    match modo {
        "silencio" => false,
        "so_acao" => !informativo,
        _ => true,
    }
}

/// O modo vive num atômico, não no banco: vários `notify` são chamados com o banco travado.
static MODO_NOTIFICACAO: AtomicU32 = AtomicU32::new(0);

pub fn definir_modo_de_notificacao(modo: &str) {
    let n = match modo_de_notificacao(Some(modo)) { "silencio" => 2, "so_acao" => 1, _ => 0 };
    MODO_NOTIFICACAO.store(n, Ordering::Relaxed);
}

pub fn modo_de_notificacao_atual() -> &'static str {
    match MODO_NOTIFICACAO.load(Ordering::Relaxed) { 2 => "silencio", 1 => "so_acao", _ => "todas" }
}

pub fn efeitos_de_boot(isolado: bool) -> EfeitosDeBoot {
    let real = !isolado;
    EfeitosDeBoot { retomar_sessoes: real, agendas: real, taskdex_diario: real, slack: real }
}

impl Core {
    pub fn new(rt: tokio::runtime::Handle) -> Arc<Core> {
        let home = std::env::var("HOME").unwrap_or_default();
        let maestro_dir = std::env::var("MAESTRO_DIR").ok();
        let isolado = modo_isolado(maestro_dir.as_deref());
        let dir = pasta_do_maestro(&home, maestro_dir);
        let conn = db::open(&dir);
        definir_modo_de_notificacao(db::setting(&conn, "notificacoes").as_deref().unwrap_or("todas"));
        let (rig, rig_carga, rig_avisos) = crate::rig::carregar_no_boot(&dir, &conn, &nomes_de_mcps(&conn, &dir));
        let login = login_env();
        let env_path = login.get("PATH").cloned().unwrap_or_default();
        let claude_bin = which("claude", &env_path);
        let switcher_bin = which("switcher", &env_path);
        let logins = crate::login::Logins::novo(crate::login::Comandos::do_ambiente(&login, std::env::var("MAESTRO_LOGIN_PATH").ok()));
        let (tx, _) = broadcast::channel(4096);
        let core = Arc::new(Core {
            db: Mutex::new(conn),
            sessions: Mutex::new(HashMap::new()),
            tx,
            dirty: AtomicBool::new(true),
            ui_token: uuid::Uuid::new_v4().simple().to_string(),
            port: porta_do_maestro(isolado),
            isolado,
            dir,
            env_path,
            login,
            mcp_status: Mutex::new(json!({})),
            connectors: Mutex::new(json!({})),
            slack: Mutex::new(json!({})),
            claude_bin,
            switcher_bin,
            ssh_bin: "/usr/bin/ssh".into(),
            espelho_bin: "/usr/bin/ssh".into(),
            addrs_fixos: None,
            switching: tokio::sync::Mutex::new(()),
            last_switch: Mutex::new(0),
            switching_vps: tokio::sync::Mutex::new(()),
            last_switch_vps: Mutex::new(0),
            conta_vps: Mutex::new(serde_json::json!({})),
            retomada_vps: Mutex::new(HashMap::new()),
            conta_no_limite_vps: Mutex::new(HashMap::new()),
            metrics: Mutex::new(json!({})),
            account: Mutex::new(json!({})),
            web_dir: Mutex::new(None),
            rt,
            mem_used: AtomicU64::new(0),
            mem_total: AtomicU64::new(0),
            mem_action: AtomicI64::new(0),
            last_desk: Mutex::new((130, 40)),
            orq: Mutex::new(GuardaOrq::default()),
            state_avisado: AtomicU64::new(0),
            lote_trava: Mutex::new(()),
            acordando: Mutex::new(HashSet::new()),
            revisao_enviada: Mutex::new(HashSet::new()),
            parecer_repassado: Mutex::new(HashMap::new()),
            parecer_em_maos: Mutex::new(HashMap::new()),
            taskdex_em_curso: AtomicBool::new(false),
            rig: RwLock::new(Arc::new(rig)),
            rig_carga: Mutex::new(rig_carga),
            logins,
        });
        core.avisos_do_boot(&rig_avisos);
        core
    }

    /// Avisos do boot que só o Core dá: erro do `rig.yaml` (evento e uma mensagem à orquestradora),
    /// MCP desconhecido no catálogo, migração da V2 que não rodou e a 1ª mensagem pós-instalação (os cards
    /// abertos com a cadeira sugerida), uma vez só.
    pub fn avisos_do_boot(self: &Arc<Self>, rig_avisos: &[String]) {
        if let Some(e) = self.rig_erro() {
            self.avisar_rig_erro(&e);
        }
        for a in rig_avisos {
            self.log("rig", Some(db::ORQ), None, a);
        }
        let falha = db::setting(&self.db.lock().unwrap(), "migracao_v2_erro");
        if let Some(m) = falha {
            self.mensagem_para_orquestradora("maestro", &format!(
                "A migração do banco para a V2 não rodou ({m}). Nenhum lote abre até ela rodar: avise o Patrick."));
        }
        let aviso = db::setting(&self.db.lock().unwrap(), "migracao_v2_aviso");
        if let Some(t) = aviso {
            self.mensagem_para_orquestradora("maestro", &t);
            self.db.lock().unwrap().execute("DELETE FROM settings WHERE key='migracao_v2_aviso'", []).ok();
            self.log("migracao_v2", Some(db::ORQ), None, "1ª mensagem pós-instalação enviada à orquestradora: cards abertos com a cadeira sugerida");
        }
    }

    /// Nomes dos MCPs que o Maestro conhece agora (aba MCPs e `~/.claude.json`): o `rig.yaml` avisa dos outros.
    pub fn mcps_conhecidos(&self) -> Vec<String> {
        nomes_de_mcps(&self.db.lock().unwrap(), &self.dir)
    }

    pub fn touch(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn log(&self, kind: &str, task: Option<&str>, sid: Option<&str>, text: &str) {
        db::event(&self.db.lock().unwrap(), kind, task, sid, text);
        self.touch();
    }

    pub fn session(&self, sid: &str) -> Option<Arc<Session>> {
        self.sessions.lock().unwrap().get(sid).cloned()
    }

    /// Aceita id completo ou prefixo (os agentes costumam usar o id curto).
    pub fn resolve(&self, sid: &str) -> Option<Arc<Session>> {
        let s = self.sessions.lock().unwrap();
        if let Some(x) = s.get(sid) {
            return Some(x.clone());
        }
        let hits: Vec<_> = s.values().filter(|x| x.id.starts_with(sid) || x.name == sid).cloned().collect();
        if hits.len() == 1 {
            hits.into_iter().next()
        } else {
            None
        }
    }

    pub fn live_count(&self) -> usize {
        self.sessions.lock().unwrap().values().filter(|s| s.alive.load(Ordering::Relaxed)).count()
    }

    /// Sessões vivas que ocupam vaga de cadeira: todas menos a orquestradora, que tem a vaga reservada
    /// dela (card). É o que `vaga_para` compara com `MAX_LIVE - 1`.
    pub fn live_cadeiras(&self) -> usize {
        self.sessions.lock().unwrap().values()
            .filter(|s| s.alive.load(Ordering::Relaxed) && !e_orquestradora(&s.role)).count()
    }

    pub fn set_status(&self, s: &Session, status: &str) {
        *s.status.lock().unwrap() = status.to_string();
        // A ociosidade conta do Stop: qualquer outro status zera, e o próximo `ociosa` só vale com outro Stop.
        if status != "ociosa" {
            s.ociosa_desde.store(0, Ordering::Relaxed);
        }
        s.last_active.store(now(), Ordering::Relaxed);
        self.db
            .lock()
            .unwrap()
            .execute("UPDATE sessions SET status=?1 WHERE id=?2", params![status, s.id])
            .ok();
        self.touch();
    }

    pub fn snapshot(&self) -> Value {
        let mut v = db::snapshot(&self.db.lock().unwrap());
        v["metrics"] = self.metrics.lock().unwrap().clone();
        v["account"] = self.account.lock().unwrap().clone();
        v["live"] = json!(self.live_count());
        v["max_live"] = json!(MAX_LIVE);
        v["mcp_status"] = self.mcp_status.lock().unwrap().clone();
        v["connectors"] = self.connectors.lock().unwrap().clone();
        v["claudeai_connectors"] = json!(self.claudeai_connectors());
        let mut sl = self.slack.lock().unwrap().clone();
        sl["enabled"] = json!(crate::slack::enabled(self));
        v["slack"] = sl;
        v["ctx_limit"] = json!(CTX_LIMIT);
        // Catálogo das cadeiras e o erro do rig.yaml (faixa vermelha na UI; None quando o arquivo vale).
        v["rig"] = self.rig_snapshot();
        v["rig_erro"] = json!(self.rig_erro());
        // Troca diária em andamento: o chat avisa que as mensagens vão para a sessão nova e trava o Reiniciar.
        v["troca_pendente"] = json!(self.troca_em_curso());
        // Fatia 19: o dia de hoje em Brasília (no relógio do placar), para a aba Daily.
        v["daily_hoje"] = json!(crate::troca::data_brt(crate::placar::relogio(self.isolado)));
        v["notificacoes"] = json!(modo_de_notificacao_atual());
        v["graph_pos"] = db::setting(&self.db.lock().unwrap(), "graph_pos")
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(json!({}));
        v
    }

    /// `settings.json` e `mcp.json` da sessão. Com `lista` (os `mcps` da cadeira), só entram os MCPs com
    /// esses nomes, fora os bloqueados e, no modo pessoal, os da Acme; o do Maestro entra sempre.
    /// `arquivos` = o que o hook `SessionStart` reinjeta (ver `hooks_da_sessao`).
    /// `remoto` = o host Tailscale do Mac para a sessão da cadeira `host: vps` (card): MCP e hooks apontam
    /// para ele em vez de 127.0.0.1; `None` = a sessão no Mac, como sempre.
    /// `trava` = a pasta da sessão de cadeira: ganha o hook `PreToolUse` da trava do clone compartilhado (card).
    #[allow(clippy::too_many_arguments)]
    fn session_files(&self, id: &str, role: &str, key: &str, personal: bool, lista: Option<&[String]>, arquivos: &[PathBuf], remoto: Option<&str>, trava: Option<&str>) -> (PathBuf, PathBuf) {
        let d = self.dir.join("sessions").join(id);
        std::fs::create_dir_all(&d).ok();
        let mut hooks = hooks_da_sessao_em(remoto, self.port, key, arquivos);
        if let Some(raiz) = trava {
            hooks["PreToolUse"] = trava_do_clone(raiz);
        }
        let mut settings = json!({
            "hooks": hooks,
            "permissions": {
                "allow": ["Bash", "Edit", "Write", "Read", "Glob", "Grep", "WebFetch", "WebSearch",
                          "NotebookEdit", "TodoWrite", "Task", "mcp__maestro"],
                // Achado J1: pergunta ao Patrick é só pelo perguntar_ao_patrick (a AskUserQuestion parava a
                // sessão num diálogo do terminal que ninguém olha).
                "deny": ["AskUserQuestion"],
                "defaultMode": "bypassPermissions"
            },
            // Pedido do Patrick: agentes nunca param esperando permissão (--setting-sources não lê o aceite global).
            "skipDangerousModePermissionPrompt": true,
            "autoContinueAtUsageLimit": true
        });
        let mut servers = serde_json::Map::new();
        servers.insert("maestro".into(), json!({
            "type": "http",
            "url": format!("http://{}:{}/mcp?sid={}&key={}&role={}", remoto.unwrap_or("127.0.0.1"), self.port, id, key, role)
        }));
        let fora_da_lista = |name: &str| lista.is_some_and(|l| !l.iter().any(|x| crate::mcps::mesmo(x, name)) || crate::mcps::is_blocked(self, name));
        for (name, url, header, secret) in self.stable_mcps() {
            if (personal && is_acme(&url)) || fora_da_lista(&name) {
                continue;
            }
            let mut entry = json!({ "type": "http", "url": url });
            if let (Some(h), Some(v)) = (header.filter(|h| !h.is_empty()), crate::mcps::resolve_secret(&self.login, &secret)) {
                entry["headers"] = json!({ h: v });
            }
            servers.insert(name, entry);
        }
        if personal || lista.is_some() {
            // --strict-mcp-config ignora o ~/.claude.json; traz de volta os MCPs de usuário (fora da Acme no
            // modo pessoal; só os da lista na cadeira com lista).
            for (name, entry) in user_mcps(&self.dir) {
                if !(personal && is_acme(&entry.to_string())) && !fora_da_lista(&name) {
                    servers.entry(name).or_insert(entry);
                }
            }
        }
        // MCP que o Maestro entrega à sessão já está autorizado; não para a orquestra pedindo permissão.
        if let Some(allow) = settings["permissions"]["allow"].as_array_mut() {
            for name in servers.keys().filter(|n| *n != "maestro") {
                allow.push(json!(format!("mcp__{name}")));
            }
        }
        let mcp = json!({ "mcpServers": servers });
        let sp = d.join("settings.json");
        let mp = d.join("mcp.json");
        std::fs::write(&sp, serde_json::to_vec_pretty(&settings).unwrap()).ok();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&sp, std::fs::Permissions::from_mode(0o600)).ok();
        }
        std::fs::write(&mp, serde_json::to_vec_pretty(&mcp).unwrap()).ok();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&mp, std::fs::Permissions::from_mode(0o600)).ok();
        }
        (sp, mp)
    }

    /// Card: o comando do PTY da sessão `host: vps`. Antes, grava na VPS (por stdin, 0600) o settings e o mcp
    /// que o `session_files` montou, o `env` (só o da cadeira e as variáveis do Maestro), o system prompt e o prompt,
    /// e confia na pasta lá; depois, o PTY roda `ssh -tt` com conexão própria e o `claude` remoto em `exec`.
    #[allow(clippy::too_many_arguments)]
    fn comando_vps(&self, spec: &SessionSpec, id: &str, id_flag: &str, personal: bool, com_lista: bool, system: &str,
                   settings: &Path, mcp: &Path, cadeira: Option<&crate::rig::Cadeira>, plugin: Option<&Path>, host_mac: &str) -> Result<CommandBuilder, String> {
        let ler = |p: &Path| std::fs::read_to_string(p).map_err(|e| format!("arquivo da sessão ilegível ({}): {e}", p.display()));
        let mut vars: Vec<(String, String)> = cadeira.map(|c| c.env.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
        if personal || !self.claudeai_connectors() {
            vars.push(("ENABLE_CLAUDEAI_MCP_SERVERS".into(), "false".into()));
        }
        // A VPS só tem C.utf8 e en_US.utf8 (`locale -a`, 23/11): pt_BR daria aviso de locale no terminal.
        // O MCP e os hooks falam direto com o Maestro: pelo proxy do Mac (HTTP_PROXY do settings da VPS) o filtro
        // dele recusa o IP do Tailscale e o MCP não conecta (conferido em 23/11 no log do tinyproxy).
        // Card: os sistemas de trabalho (GitHub, GCP, AWS, Dados, Acme, PyPI) saem direto pela Azure; o
        // filtro do proxy do Mac só deixa passar a Anthropic.
        let sem_proxy = crate::remoto::no_proxy_da_vps(host_mac);
        for (k, v) in [("TERM", "xterm-256color"), ("COLORTERM", "truecolor"), ("LANG", "C.UTF-8"), ("LC_CTYPE", "C.UTF-8"),
                       ("NO_PROXY", sem_proxy.as_str()), ("no_proxy", sem_proxy.as_str()), ("MAESTRO_SID", id)] {
            vars.push((k.into(), v.into()));
        }
        let arquivos = [
            ("settings.json", ler(settings)?),
            ("mcp.json", ler(mcp)?),
            ("env", crate::remoto::arquivo_env(&vars)),
            ("system.txt", system.to_string()),
            ("prompt.txt", spec.prompt.clone()),
        ];
        let (argv, stdin) = crate::remoto::preparo(crate::remoto::VPS_SSH, id, &spec.cwd, &arquivos);
        let encerrados = crate::remoto::preparar(&self.ssh_bin, &argv, &stdin, Duration::from_secs(30))?;
        if !encerrados.is_empty() {
            // Card: o `claude` antigo deste sid ainda estava vivo na VPS (o ssh caiu, o processo ficou).
            self.log("retomada", Some(&spec.task_id), Some(id), &format!(
                "{}: claude antigo com o mesmo session id encerrado na VPS antes de abrir o novo (pid e sinal: {})",
                spec.name, encerrados.join(", ")));
        }
        let mut args: Vec<String> = vec![id_flag.into(), id.into(), "--dangerously-skip-permissions".into(), "-n".into(), spec.name.clone()];
        if personal {
            // Como no Mac, sem os plugins e hooks globais; mas com o settings de usuário da VPS, que é onde está o
            // proxy do Mac (card): a sessão remota herda o proxy e nunca sai pelo IP da Azure.
            args.extend(["--strict-mcp-config", "--setting-sources", "user,project,local"].map(String::from));
        } else if com_lista {
            args.push("--strict-mcp-config".into());
        }
        if plugin.is_some() {
            self.log("rig", Some(&spec.task_id), Some(id), &format!(
                "a cadeira {} tem plugin, mas ele fica no Mac: a sessão na VPS abre sem ele", spec.cadeira.as_deref().unwrap_or("?")));
        }
        let script = crate::remoto::comando_remoto(id, &spec.cwd, &args);
        let mut cmd = CommandBuilder::new(&self.ssh_bin);
        cmd.args(crate::remoto::argv_do_pty(crate::remoto::VPS_SSH, &script));
        cmd.cwd(&self.dir);
        // O ssh local leva só o necessário para conectar: nada do login do Mac vai para a VPS.
        cmd.env_clear();
        for k in ["HOME", "USER", "LOGNAME", "SSH_AUTH_SOCK", "TMPDIR"] {
            if let Ok(v) = std::env::var(k) {
                cmd.env(k, v);
            }
        }
        cmd.env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
        cmd.env("TERM", "xterm-256color");
        Ok(cmd)
    }

    pub fn spawn_session(self: &Arc<Self>, spec: SessionSpec) -> Result<String, String> {
        // A cadeira é lida do catálogo vigente a cada spawn (também no revive): CLAUDE.md, MCPs, plugin e host.
        let rig = self.rig();
        let cadeira = spec.cadeira.as_deref().and_then(|c| rig.cadeira(c)).map(|(_, c)| c);
        let host = self.host_da_sessao(spec.cadeira.as_deref(), &spec.cwd);
        if host != cadeira.map(|c| c.host).unwrap_or_default() {
            self.log("rig", Some(&spec.task_id), spec.resume_id.as_deref(), &format!(
                "{} é host: vps, mas a sessão fica no Mac: {} é worktree de equipe que nasceu no Mac", spec.name, spec.cwd));
        }
        vaga_para(&spec.role, self.live_cadeiras(), self.mem_room_da_cadeira(spec.cadeira.as_deref(), &spec.cwd))?;
        std::fs::create_dir_all(&spec.cwd).map_err(|e| format!("cwd inválido: {e}"))?;
        if host == crate::rig::Host::Local {
            trust_folder(&spec.cwd);
        }
        let id = spec.resume_id.clone().or_else(|| spec.nova_id.clone()).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let skey = uuid::Uuid::new_v4().simple().to_string();
        let personal = self.task_personal(&spec.task_id);
        let lista = cadeira.and_then(|c| c.mcps.clone());
        // O que volta pelo hook ao nascer, retomar e compactar (§5): a orquestradora, STATE.md e LESSONS.md;
        // a cadeira, o lessons*.md do seu assento (o modo vem da sentinela, como os MCPs).
        let arquivos: Vec<PathBuf> = if e_orquestradora(&spec.role) {
            let p = self.pasta_orquestradora();
            vec![p.join("STATE.md"), p.join("LESSONS.md")]
        } else {
            spec.cadeira.as_deref().and_then(|c| crate::board::caminho_das_licoes(&self.dir, &rig, c, personal)).into_iter().collect()
        };
        // Card: a cadeira `host: vps` fala com o Maestro pelo Tailscale do Mac.
        let remoto = host_remoto(spec.cadeira.as_deref().unwrap_or("?"), host, || self.addrs_fixos.clone().unwrap_or_else(crate::server::addresses))?;
        // Card: a sessão de cadeira não comita nem troca de branch no clone principal de um repo fora da pasta dela.
        let trava = spec.cadeira.as_ref().filter(|_| !e_orquestradora(&spec.role)).map(|_| spec.cwd.as_str());
        let (settings, mcp) = self.session_files(&id, &spec.role, &skey, personal, lista.as_deref(), &arquivos, remoto.as_deref(), trava);
        let mut system = if e_orquestradora(&spec.role) {
            prompts::orquestradora(&id, &self.pasta_orquestradora().to_string_lossy(), rig.equipes_por_rig, rig.equipes_total)
        } else {
            let no_rig = spec.cadeira.as_deref().and_then(|c| prompts::NoRig::da(&rig, c));
            prompts::agente(&id, &spec.name, &self.orquestradora_sid().unwrap_or_default(), &spec.role, spec.cadeira.as_deref(), no_rig.as_ref())
        };
        if let Some((camadas, cortou)) = spec.cadeira.as_deref().and_then(|c| crate::rig::camadas_claude_md(&self.dir, &rig, c, personal)) {
            system.push_str(&camadas);
            if cortou {
                self.log("rig", Some(&spec.task_id), Some(&id), &format!(
                    "CLAUDE.md da cadeira {} (rig + pod + cadeira) passou de 8 KB: cortado no --append-system-prompt", spec.cadeira.as_deref().unwrap_or("?")));
            }
        }
        let plugin = spec.cadeira.as_deref().filter(|_| cadeira.is_some()).and_then(|c| crate::rig::plugin_da_cadeira(&self.dir, c));
        if personal {
            system.push_str(prompts::PESSOAL);
        }

        let pty = native_pty_system();
        let (cols, rows) = *self.last_desk.lock().unwrap();
        let pair = pty
            .openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
            .map_err(|e| e.to_string())?;
        let id_flag = if spec.resume_id.is_some() { "--resume" } else { "--session-id" };
        let cmd = if let Some(host_mac) = &remoto {
            self.comando_vps(&spec, &id, id_flag, personal, lista.is_some(), &system, &settings, &mcp, cadeira, plugin.as_deref(), host_mac)?
        } else {
            let mut cmd = CommandBuilder::new(&self.claude_bin);
            // Fatia 11: nenhuma sessão para esperando permissão (o aviso de primeira vez do modo fica desligado
            // pelo `skipDangerousModePermissionPrompt` do settings).
            cmd.args([
                id_flag, &id,
                "--dangerously-skip-permissions",
                "--settings", &settings.to_string_lossy(),
                "--mcp-config", &mcp.to_string_lossy(),
                "--append-system-prompt", &system,
                "-n", &spec.name,
            ]);
            if personal {
                // Sem settings de usuário: fora os plugins e hooks globais (esteira e skills da Acme).
                cmd.args(["--strict-mcp-config", "--setting-sources", "project,local"]);
            } else if lista.is_some() {
                // Só os MCPs da cadeira (o mcp.json já vem filtrado): sem o ~/.claude.json.
                cmd.arg("--strict-mcp-config");
            }
            if let Some(p) = &plugin {
                cmd.args(["--plugin-dir", &p.to_string_lossy()]);
            }
            cmd.arg(&spec.prompt);
            cmd.cwd(&spec.cwd);
            // Sem herdar variáveis de uma sessão Claude que abriu o app (viraria "sessão filha" sem histórico).
            for (k, _) in std::env::vars() {
                if k.starts_with("CLAUDE") || k.starts_with("ANTHROPIC_") {
                    cmd.env_remove(&k);
                }
            }
            // O QA não herda o ambiente do login nem o do processo do Maestro (ADR 008: a credencial dele vem só do
            // `env` da cadeira); as outras cadeiras seguem com o login.
            if spec.role == "qa" {
                cmd.env_clear();
                for (k, v) in std::env::vars().filter(|(k, _)| herda_do_login("qa", k)) {
                    cmd.env(k, v);
                }
                // Credencial em arquivo (decisão do Patrick, 16/11/2026): AWS, gcloud e kube apontam para uma pasta
                // vazia da sessão, então o QA não alcança ~/.aws, ~/.config/gcloud nem ~/.kube pelo HOME. O `env` da
                // cadeira, logo abaixo, vence quando declara uma delas.
                let vazia = self.dir.join("sessions").join(&id).join("sem-credencial");
                std::fs::create_dir_all(&vazia).ok();
                for (k, arq) in [("AWS_CONFIG_FILE", "aws-config"), ("AWS_SHARED_CREDENTIALS_FILE", "aws-credentials"),
                                 ("CLOUDSDK_CONFIG", "gcloud"), ("KUBECONFIG", "kubeconfig")] {
                    cmd.env(k, vazia.join(arq));
                }
            }
            for (k, v) in self.login.iter().filter(|(k, _)| herda_do_login(&spec.role, k)) {
                cmd.env(k, v);
            }
            // O `env` da cadeira (ADR 008: a credencial de dev/sandbox do QA) por cima do login; as variáveis do
            // Maestro, logo abaixo, valem por cima dele.
            for (k, v) in cadeira.map(|c| &c.env).into_iter().flatten() {
                cmd.env(k, v);
            }
            cmd.env("PATH", &self.env_path);
            if personal || !self.claudeai_connectors() {
                cmd.env("ENABLE_CLAUDEAI_MCP_SERVERS", "false");
            }
            cmd.env("TERM", "xterm-256color");
            cmd.env("COLORTERM", "truecolor");
            cmd.env("LANG", "pt_BR.UTF-8");
            cmd.env("MAESTRO_SID", &id);
            cmd
        };
        let mut child = pair.slave.spawn_command(cmd).map_err(|e| format!("falha ao abrir claude: {e}"))?;
        let pid = child.process_id();
        drop(pair.slave);
        // Falha depois do spawn: o `pair.master` cai com o `?`, mas o processo ficaria órfão no PTY.
        let pontas = leitor_do_pty(pair.master.as_ref())
            .and_then(|r| pair.master.take_writer().map_err(|e| e.to_string()).map(|w| (r, w)));
        let (reader, writer) = match pontas {
            Ok(p) => p,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };

        let s = Arc::new(Session {
            id: id.clone(),
            task_id: spec.task_id.clone(),
            name: spec.name.clone(),
            role: spec.role.clone(),
            cwd: spec.cwd.clone(),
            cadeira: spec.cadeira.clone(),
            writer: Mutex::new(Some(writer)),
            master: Mutex::new(Some(pair.master)),
            pty_fechar: AtomicBool::new(false),
            leitor: Mutex::new(None),
            child: Mutex::new(child),
            scroll: Mutex::new(Vec::new()),
            inbox: Mutex::new(VecDeque::new()),
            transcript: Mutex::new(None),
            remota: remoto.is_some(),
            transcript_remoto: Mutex::new(None),
            status: Mutex::new("trabalhando".into()),
            alive: AtomicBool::new(true),
            trusted: AtomicBool::new(false),
            retries: AtomicU32::new(0),
            last_limit: AtomicI64::new(0),
            killed: AtomicBool::new(false),
            hibernated: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            pid,
            created: now(),
            restarts: spec.restarts,
            compact_pending: AtomicBool::new(false),
            troca_pendente: AtomicBool::new(false),
            troca_desde: AtomicI64::new(0),
            compacting: AtomicBool::new(false),
            compacting_desde: AtomicI64::new(0),
            key: skey.clone(),
            licoes: arquivos.clone(),
            ctx_warned: AtomicBool::new(false),
            reviving: AtomicBool::new(false),
            desk_size: Mutex::new((cols, rows)),
            viewers: AtomicU32::new(0),
            last_active: AtomicI64::new(now()),
            last_out: AtomicI64::new(now()),
            nudges: AtomicU32::new(0),
            aguardando_aceite: Mutex::new(spec.no_prompt),
            ociosa_desde: AtomicI64::new(0),
            nao_reabre: AtomicBool::new(false),
            aceitando_permissao: AtomicBool::new(false),
            permissao_avisada: Mutex::new(None),
            pergunta_do_dialogo: Mutex::new(None),
        });
        self.db.lock().unwrap().execute(
            "INSERT INTO sessions(id,task_id,name,role,cwd,status,parent,created_at,cadeira) VALUES(?1,?2,?3,?4,?5,'trabalhando',?6,?7,?8)
             ON CONFLICT(id) DO UPDATE SET status='trabalhando', ended_at=NULL",
            params![id, spec.task_id, spec.name, spec.role, spec.cwd, spec.parent, now(), spec.cadeira],
        ).ok();
        self.sessions.lock().unwrap().insert(id.clone(), s.clone());
        self.recarregar_inbox(&s);
        self.log("sessao", Some(&spec.task_id), Some(&id), &format!("{} ({}) criada", spec.name, spec.role));

        self.start_reader(s.clone(), reader);
        let core = self.clone();
        let sw = s.clone();
        std::thread::spawn(move || {
            loop {
                let done = sw.child.lock().unwrap().try_wait().ok().flatten();
                if let Some(st) = done {
                    // Toda saída do processo passa aqui (encerrar, hibernar, kill, queda): solta o PTY já.
                    core.fechar_pty(&sw);
                    devolver_sem_aceite(&sw);
                    sw.alive.store(false, Ordering::Relaxed);
                    core.set_status(&sw, "encerrada");
                    core.db.lock().unwrap().execute(
                        "UPDATE sessions SET ended_at=?1 WHERE id=?2", params![now(), sw.id]).ok();
                    core.log("sessao", Some(&sw.task_id), Some(&sw.id),
                        &format!("{} encerrada (código {})", sw.name, st.exit_code()));
                    core.on_session_end(&sw);
                    break;
                }
                std::thread::sleep(Duration::from_millis(700));
            }
        });
        Ok(id)
    }

    /// Fecha a ponta do Maestro no PTY de uma sessão que saiu: a thread de leitura termina de drenar a
    /// saída e para (juntada aqui), e o master e o writer caem. Idempotente.
    pub fn fechar_pty(&self, s: &Session) {
        s.pty_fechar.store(true, Ordering::Relaxed);
        let leitor = s.leitor.lock().unwrap().take();
        if let Some(h) = leitor {
            if h.thread().id() != std::thread::current().id() {
                let _ = h.join();
            }
        }
        drop(s.writer.lock().unwrap().take());
        drop(s.master.lock().unwrap().take());
    }

    fn start_reader(self: &Arc<Self>, s: Arc<Session>, mut reader: std::fs::File) {
        use std::os::fd::AsRawFd;
        let core = self.clone();
        let s_leitor = s.clone();
        let h = std::thread::spawn(move || {
            let mut buf = [0u8; 16384];
            let mut tail = String::new();
            // Depois do pedido de fechar, drena o que vier por até 2 s e para no primeiro silêncio.
            let mut prazo: Option<std::time::Instant> = None;
            loop {
                if s.pty_fechar.load(Ordering::Relaxed) {
                    let p = *prazo.get_or_insert_with(|| std::time::Instant::now() + Duration::from_secs(2));
                    if std::time::Instant::now() >= p {
                        break;
                    }
                }
                let mut pfd = libc::pollfd { fd: reader.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                let r = unsafe { libc::poll(&mut pfd, 1, 200) };
                if r < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if r == 0 {
                    if s.pty_fechar.load(Ordering::Relaxed) {
                        break;
                    }
                    continue;
                }
                let n = match reader.read(&mut buf) {
                    Ok(0) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted || e.kind() == std::io::ErrorKind::WouldBlock => continue,
                    Err(_) => break,
                    Ok(n) => n,
                };
                let chunk = &buf[..n];
                s.last_out.store(now(), Ordering::Relaxed);
                {
                    let mut sc = s.scroll.lock().unwrap();
                    sc.extend_from_slice(chunk);
                    if sc.len() > SCROLL_CAP {
                        let cut = sc.len() - SCROLL_CAP;
                        let cut = sc[cut..].iter().position(|b| *b == b'\n').map_or(cut, |i| cut + i + 1);
                        sc.drain(..cut);
                    }
                }
                let _ = core.tx.send(Out::Pty(
                    s.id.clone(),
                    base64::engine::general_purpose::STANDARD.encode(chunk),
                ));
                tail.push_str(&strip_ansi(&String::from_utf8_lossy(chunk)));
                if tail.len() > 4000 {
                    let cut = tail.len() - 2000;
                    let cut = (cut..tail.len()).find(|i| tail.is_char_boundary(*i)).unwrap_or(0);
                    tail.drain(..cut);
                }
                core.auto_respond(&s, &mut tail);
            }
        });
        *s_leitor.leitor.lock().unwrap() = Some(h);
        // A sessão pode ter saído antes de a thread existir: o `fechar_pty` já passou e não a juntou.
        if s_leitor.pty_fechar.load(Ordering::Relaxed) {
            self.fechar_pty(&s_leitor);
        }
    }

    /// Responde sozinho aos diálogos que travariam uma sessão autônoma.
    /// O TUI posiciona o cursor em vez de imprimir espaços, então compara sem espaços.
    fn auto_respond(self: &Arc<Self>, s: &Arc<Session>, tail: &mut String) {
        let flat: String = tail.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
        // Só no começo da sessão: depois disso o texto pode ser conteúdo lido pelo agente.
        if !s.trusted.load(Ordering::Relaxed) && now() - s.created < 90_000 && flat.contains("itrustthisfolder") && flat.contains("entertoconfirm") {
            s.trusted.store(true, Ordering::Relaxed);
            let core = self.clone();
            let s2 = s.clone();
            // Plano B (o normal é trust_folder evitar o diálogo): a ordem do menu muda entre versões
            // do Claude Code (2.1.318 pôs "No, exit" primeiro e com o cursor nele; digitar "1" saía).
            // Escolhe pelo texto: vê em que opção está o cursor "❯" e anda até "Yes, I trust".
            let keys = trust_keys(&flat);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(500));
                if !keys.is_empty() {
                    core.write(&s2, keys);
                    std::thread::sleep(Duration::from_millis(250));
                }
                core.write(&s2, b"\r");
            });
            tail.clear();
            return;
        }
        // Limite NÃO é detectado pelo texto da tela: gerava troca de conta falsa quando um agente
        // lia código ou logs com essas frases. Vale só o hook StopFailure (e a vigia de transcripts).
        if tail.len() > 3000 {
            tail.clear();
        }
    }

    pub fn write(&self, s: &Session, data: &[u8]) {
        if let Ok(mut g) = s.writer.lock() {
            let Some(w) = g.as_mut() else { return };
            let _ = w.write_all(data);
            let _ = w.flush();
        }
    }

    /// Envia um prompt como colagem e confirma com Enter.
    pub fn send_prompt(self: &Arc<Self>, s: &Arc<Session>, text: &str) {
        let mut data = Vec::new();
        data.extend_from_slice(b"\x1b[200~");
        data.extend_from_slice(text.replace('\r', "").as_bytes());
        data.extend_from_slice(b"\x1b[201~");
        self.write(s, &data);
        let core = self.clone();
        let s2 = s.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(250));
            core.write(&s2, b"\r");
        });
        self.set_status(s, "trabalhando");
    }

    pub fn resize(&self, s: &Session, cols: u16, rows: u16) {
        if let Some(m) = s.master.lock().unwrap().as_ref() {
            let _ = m.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
        }
    }

    pub fn kill(&self, s: &Session) {
        s.killed.store(true, Ordering::Relaxed);
        self.derrubar(s);
    }

    /// Encerramento de propósito de uma sessão (ferramenta `encerrar_sessao`, kill da UI): mata e esvazia o
    /// assento dela. O `killed` não sobrevive a um reinício e, fora do mapa, a sessão sentada seria retomada
    /// com `--resume` (pelo vigia ou pela mensagem por `cadeira:`). O encerramento do Maestro não passa aqui.
    pub fn encerrar_de_proposito(&self, s: &Session) {
        self.kill(s);
        self.esvaziar_assento_de(&s.id);
    }

    /// Esvazia por inteiro (sid, pedido e pasta, §3) o assento em que `sid` está sentada, se estiver.
    pub fn esvaziar_assento_de(&self, sid: &str) {
        self.db.lock().unwrap().execute("UPDATE assentos SET sid=NULL, pedido=NULL, pasta=NULL WHERE sid=?1", params![sid]).ok();
    }

    /// Mata o processo sem marcar `killed`: quem derrubou cuida da volta (reload, Reiniciar).
    fn derrubar(&self, s: &Session) {
        if let Ok(mut c) = s.child.lock() {
            let _ = c.kill();
        }
    }

    // ---------- tarefas ----------

    /// Pedido escrito pelo Patrick ("Novo pedido" do chat, `/api/pedidos`): vira card-pai em código, na
    /// sentinela do modo, e a orquestradora é avisada para quebrá-lo em cards.
    pub fn criar_pedido_do_patrick(self: &Arc<Self>, texto: &str, titulo: &str, pasta: Option<&str>, taskdex: Option<&str>, pessoal: bool) -> Result<i64, String> {
        let texto = texto.trim();
        if texto.is_empty() {
            return Err("descreva o pedido".into());
        }
        let home = std::env::var("HOME").unwrap_or_default();
        let (texto, pasta) = normalizar_pedido(&home, texto, pasta);
        let taskdex = if pessoal {
            None
        } else {
            taskdex.map(str::trim).filter(|t| !t.is_empty()).map(String::from).or_else(|| crate::taskdex::find_url(&texto))
        };
        let titulo = if titulo.trim().is_empty() {
            texto.split_whitespace().take(8).collect::<Vec<_>>().join(" ")
        } else {
            titulo.trim().to_string()
        };
        let id = crate::board::novo_pedido(self, &crate::board::NovoPedido {
            titulo: &titulo, descricao: &texto, pasta: pasta.as_deref(), taskdex_url: taskdex.as_deref(),
            pessoal, origem: "chat", origem_ref: None, por: "patrick",
        })?;
        let modo = if pessoal { " (pessoal: cite-o no STATE.md só pelo número)" } else { "" };
        self.mensagem_para_orquestradora("maestro", &format!(
            "Pedido #{id} novo do Patrick{modo}: \"{titulo}\".\n{texto}\n\nQuebre-o em cards (criar_card tipo card, pedido {id}) e dispare com abrir_lote."));
        Ok(id)
    }

    /// Excluir só arquiva a tarefa: sem cascata no banco e sem mandar a pasta para o Lixo.
    /// As sentinelas da orquestradora são recusadas.
    pub fn delete_task(self: &Arc<Self>, id: &str) -> Result<(), String> {
        db::arquivar_task(&self.db.lock().unwrap(), id)?;
        // O chefe de tarefa concluída fica vivo até a exclusão.
        let live: Vec<_> = self.sessions.lock().unwrap().values().filter(|s| s.task_id == id).cloned().collect();
        for s in &live {
            s.hibernated.store(false, Ordering::Relaxed);
            self.kill(s);
        }
        self.log("tarefa", Some(id), None, "tarefa arquivada pelo Patrick");
        self.touch();
        Ok(())
    }

    pub fn cancel_task(self: &Arc<Self>, id: &str) -> Result<(), String> {
        db::recusa_sentinela(id)?;
        let ss: Vec<_> = self.sessions.lock().unwrap().values().filter(|s| s.task_id == id).cloned().collect();
        for s in ss {
            self.kill(&s);
        }
        self.db.lock().unwrap().execute(
            "UPDATE tasks SET status='cancelada', finished_at=?1 WHERE id=?2 AND status IN ('rodando','na_fila')",
            params![now(), id]).ok();
        self.log("tarefa", Some(id), None, "tarefa cancelada pelo Patrick");
        Ok(())
    }

    /// Depois de reiniciar o app: reabre com o mesmo histórico as sessões que estavam vivas.
    pub fn resume_after_boot(self: &Arc<Self>) {
        // Com a trava do lote: o `vigiar_lote` também retoma pelo sid do assento (proposta V2 §3) e não pode
        // subir o mesmo sid ao mesmo tempo. Sid que ele já trouxe de volta fica como está. A trava vem antes
        // de consumir a anotação: sem ela, o vigia veria a sessão da V1 fora do mapa e já sem anotação e
        // tomaria o card que ela ainda vai terminar (§7 item 4).
        let _trava = self.lote_trava.lock().unwrap();
        let list = {
            let db = self.db.lock().unwrap();
            let v = crate::db::setting(&db, "retomar_no_boot");
            db.execute("DELETE FROM settings WHERE key='retomar_no_boot'", []).ok();
            v
        };
        // O card em QA de rig sem ambiente de teste não espera sessão: o `qa_sem_ambiente` sai já no boot.
        crate::board::qa_sem_ambiente_pendentes(self);
        let Some(list) = list else { return };
        for item in list.split(',') {
            let Some((sid, status)) = item.split_once(':') else { continue };
            if self.session(sid).is_some() {
                continue;
            }
            let row: Option<(String, String, String, String, Option<String>, Option<String>)> = self.db.lock().unwrap().query_row(
                "SELECT task_id, name, role, cwd, parent, cadeira FROM sessions WHERE id=?1", params![sid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))).ok();
            let Some((task, name, role, cwd, parent, cadeira)) = row else { continue };
            // I1: sessão de cadeira que não é mais a sentada (o vigia já sentou outra antes deste boot) não volta.
            if cadeira.is_some() && !crate::board::sentada(&self.db.lock().unwrap(), sid) {
                self.log("retomada", Some(&task), Some(sid), &format!("{name} não foi retomada: a cadeira já tem outra sessão sentada"));
                continue;
            }
            self.db.lock().unwrap().execute(
                "UPDATE tasks SET status='rodando', finished_at=NULL WHERE id=?1 AND status='interrompida'", params![task]).ok();
            let prompt = if status == "trabalhando" {
                "[Maestro] O app foi reiniciado para uma atualização. Continue exatamente de onde parou; se um comando estava rodando, confira se ele terminou antes de seguir."
            } else {
                "[Maestro] O app foi reiniciado para uma atualização. Você estava aguardando: encerre o turno e espere a próxima mensagem."
            };
            if vaga_para(&role, self.live_cadeiras(), self.mem_room_da_cadeira(cadeira.as_deref(), &cwd)).is_err() {
                self.log("erro", Some(&task), Some(sid), &format!("{name} não foi retomada após o reinício (memória ou limite de sessões)"));
                continue;
            }
            match self.spawn_session(SessionSpec {
                task_id: task.clone(), name: name.clone(), role, cwd, prompt: prompt.into(), parent,
                resume_id: Some(sid.to_string()), nova_id: None, restarts: 0, no_prompt: vec![], cadeira,
            }) {
                Ok(_) => self.log("retomada", Some(&task), Some(sid), &format!("{name} retomada após o reinício do app")),
                Err(e) => self.log("erro", Some(&task), Some(sid), &format!("não consegui retomar {name}: {e}")),
            }
        }
        self.touch();
    }

    /// Sessão "trabalhando" com o terminal mudo está parada no prompt: ferramenta negada ou
    /// interrompida não dispara o Stop, e sem isto a fila dela nunca é entregue.
    pub fn watch_stalled(self: &Arc<Self>) {
        let ss: Vec<Arc<Session>> = self.sessions.lock().unwrap().values().cloned().collect();
        for s in ss {
            if !s.alive.load(Ordering::Relaxed) || s.paused.load(Ordering::Relaxed) || s.compacting.load(Ordering::Relaxed)
                || s.status.lock().unwrap().as_str() != "trabalhando" {
                continue;
            }
            let last = s.last_out.load(Ordering::Relaxed).max(s.last_active.load(Ordering::Relaxed));
            if now() - last < STALL_MS {
                continue;
            }
            let n = s.nudges.fetch_add(1, Ordering::Relaxed);
            self.set_status(&s, "ociosa");
            self.log("vigia", Some(&s.task_id), Some(&s.id), &format!("{}: parado há {} min sem concluir o turno", s.name, STALL_MS / 60_000));
            if !s.inbox.lock().unwrap().is_empty() {
                self.deliver(&s);
            } else if n < 2 {
                self.send_prompt(&s, "[Maestro] Você parou no meio do turno (ação interrompida ou negada). Continue de onde parou; se uma ferramenta foi negada, siga por outro caminho sem ela.");
            }
            if n >= 2 {
                if e_orquestradora(&s.role) {
                    self.notify("A orquestradora está travada", "Parou 3 vezes sem concluir o turno; veja o terminal dela ou use Reiniciar no chat.");
                } else {
                    self.avisar_orquestradora(&s, &format!("O agente {} ({}) parou de novo depois de 2 cutucadas do Maestro. Leia a saída dele (ler_saida) e decida: orientar, reabrir ou replanejar.", s.name, &s.id[..8]));
                    self.notify_info(&format!("{} está travado", s.name), "Parou 3 vezes sem concluir; a orquestradora foi avisada.");
                }
            }
        }
    }

    fn on_session_end(self: &Arc<Self>, s: &Arc<Session>) {
        // A orquestradora só volta pelo `garantir_orquestradora`.
        if e_orquestradora(&s.role) {
            return;
        }
        if s.role != "chefe" && !s.killed.load(Ordering::Relaxed) && !s.hibernated.load(Ordering::Relaxed) {
            self.avisar_orquestradora(s, &format!("O agente {} ({}) encerrou sozinho, sem você pedir. Confira o card dele e decida: reabrir outro agente, assumir ou replanejar.", s.name, &s.id[..8]));
        }
        if s.hibernated.load(Ordering::Relaxed) {
            self.set_status(s, "hibernada");
            return;
        }
        if self.try_reopen(s) {
            return;
        }
        s.nao_reabre.store(true, Ordering::Relaxed);
        if s.role == "chefe" {
            let st: Option<String> = self.db.lock().unwrap().query_row(
                "SELECT status FROM tasks WHERE id=?1", params![s.task_id], |r| r.get(0)).ok();
            if st.as_deref() == Some("rodando") {
                self.db.lock().unwrap().execute(
                    "UPDATE tasks SET status='interrompida', finished_at=?1 WHERE id=?2",
                    params![now(), s.task_id]).ok();
            }
        }
    }

    /// Avisa a orquestradora (que pode estar fora do ar: o recado fica no inbox durável) sobre algo
    /// que aconteceu com outra sessão.
    pub fn avisar_orquestradora(self: &Arc<Self>, about: &Session, text: &str) {
        if self.orquestradora_sid().as_deref() == Some(about.id.as_str()) {
            return;
        }
        self.mensagem_para_orquestradora("maestro", text);
    }

    /// Trabalhador que caiu sozinho com o card dele em mãos (em Fazendo, no lote aberto) volta com o mesmo
    /// histórico. Quem já entregou (card em Revisão) não volta: a cadeira recebe o próximo pelo vigia (§3).
    /// Sessão de cadeira só volta se ainda for a sentada no assento, conferido com a trava do lote: se o
    /// `vigiar_lote` já sentou outra no lugar dela (I1), ela fica encerrada.
    fn try_reopen(self: &Arc<Self>, s: &Arc<Session>) -> bool {
        if e_orquestradora(&s.role) || s.killed.load(Ordering::Relaxed) || s.restarts >= 3 {
            return false;
        }
        let _trava = s.cadeira.as_ref().map(|_| self.lote_trava.lock().unwrap());
        if s.cadeira.is_some() && !crate::board::sentada(&self.db.lock().unwrap(), &s.id) {
            return false;
        }
        let no_lote_aberto = self.db.lock().unwrap().query_row(
            "SELECT 1 FROM sessions s JOIN cards c ON c.id=s.card_id
             WHERE s.id=?1 AND c.status='fazendo' AND c.lote_id IS NOT NULL
               AND c.lote_id IN (SELECT pedido FROM lotes WHERE fechado_em IS NULL)",
            params![s.id], |_| Ok(())).is_ok();
        if !no_lote_aberto {
            return false;
        }
        let parent: Option<String> = self.db.lock().unwrap().query_row(
            "SELECT parent FROM sessions WHERE id=?1", params![s.id], |r| r.get(0)).ok().flatten();
        let spec = SessionSpec {
            task_id: s.task_id.clone(),
            name: s.name.clone(),
            role: s.role.clone(),
            cwd: s.cwd.clone(),
            prompt: "O Maestro reabriu sua sessão depois de uma queda. Continue exatamente de onde parou.".into(),
            parent,
            resume_id: Some(s.id.clone()),
            nova_id: None,
            restarts: s.restarts + 1,
            no_prompt: vec![],
            cadeira: s.cadeira.clone(),
        };
        self.sessions.lock().unwrap().remove(&s.id);
        match self.spawn_session(spec) {
            Ok(_) => {
                self.log("retomada", Some(&s.task_id), Some(&s.id), &format!("{} caiu e foi reaberta com o mesmo histórico", s.name));
                true
            }
            Err(e) => {
                self.log("erro", Some(&s.task_id), Some(&s.id), &format!("não consegui reabrir {}: {e}", s.name));
                false
            }
        }
    }

    /// Tecla para o menu de permissão na tela. O menu muda: comando composto não tem
    /// "Yes, and don't ask again", e aí o "2" é "No". Por isso lê as opções em vez de supor.
    pub fn permission_key(&self, s: &Session, choice: &str) -> &'static [u8] {
        menu_key(&self.tela(s), choice)
    }

    /// Fecha o pedido de permissão e a pergunta de diálogo do terminal abertos da sessão (respondidos fora da
    /// fila Você).
    pub fn close_permission(&self, s: &Session, how: &str) -> bool {
        let dialogo = s.pergunta_do_dialogo.lock().unwrap().take().unwrap_or(-1);
        let n = self.db.lock().unwrap().execute(
            "UPDATE questions SET answer=?1, answered_at=?2 WHERE sid=?3 AND (kind='permissao' OR id=?4) AND answered_at IS NULL",
            params![how, now(), s.id, dialogo]).unwrap_or(0);
        if n > 0 {
            self.touch();
        }
        n > 0
    }

    pub fn task_personal(&self, task_id: &str) -> bool {
        self.db.lock().unwrap().query_row(
            "SELECT personal FROM tasks WHERE id=?1", params![task_id], |r| r.get::<_, Option<i64>>(0))
            .ok().flatten().unwrap_or(0) == 1
    }

    pub fn claudeai_connectors(&self) -> bool {
        db::setting(&self.db.lock().unwrap(), "claudeai_connectors").as_deref() == Some("on")
    }

    pub fn stable_mcps(&self) -> Vec<(String, String, Option<String>, String)> {
        let db = self.db.lock().unwrap();
        let mut st = db.prepare("SELECT name,url,header,secret FROM mcps WHERE enabled=1").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, Option<String>>(3)?.unwrap_or_default())))
            .unwrap()
            .filter_map(|x| x.ok())
            .collect()
    }

    /// Escreve uma linha crua (comandos com "/" não podem ir como colagem).
    pub fn send_line(self: &Arc<Self>, s: &Arc<Session>, text: &str) {
        self.write(s, text.as_bytes());
        let core = self.clone();
        let s2 = s.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            core.write(&s2, b"\r");
        });
        self.set_status(s, "trabalhando");
    }

    /// Aviso nativo do macOS (Central de Notificações) que pede uma ação do Patrick (decisão, login, parecer,
    /// cadeira ou orquestradora parada): só o modo `silencio` o cala.
    pub fn notify(&self, title: &str, body: &str) {
        self.avisar(title, body, false);
    }

    /// Aviso nativo que só conta o que houve, sem pedir nada ao Patrick: os modos `so_acao` e `silencio` o calam.
    pub fn notify_info(&self, title: &str, body: &str) {
        self.avisar(title, body, true);
    }

    fn avisar(&self, title: &str, body: &str, informativo: bool) {
        if !aviso_permitido(modo_de_notificacao_atual(), informativo) {
            return;
        }
        if cfg!(test) {
            #[cfg(test)]
            NOTIFICACOES.lock().unwrap().push((title.to_string(), body.to_string()));
            return;
        }
        let esc = |t: &str| t.replace('\\', "").replace('"', "'").chars().take(220).collect::<String>();
        let script = format!("display notification \"{}\" with title \"Maestro\" subtitle \"{}\" sound name \"Glass\"", esc(body), esc(title));
        std::process::Command::new("/usr/bin/osascript").args(["-e", &script]).spawn().ok();
    }

    /// Reabre a sessão com o mesmo histórico (carrega MCPs novos) e entrega um aviso.
    pub fn reload_session(self: &Arc<Self>, s: &Arc<Session>, note: &str) {
        let core = self.clone();
        let s = s.clone();
        let note = note.to_string();
        std::thread::spawn(move || {
            // Dá tempo do agente encerrar o turno antes de reabrir.
            for _ in 0..90 {
                if s.status.lock().unwrap().as_str() != "trabalhando" {
                    break;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            // O aviso vai para o inbox durável: chega à sessão reaberta por qualquer caminho.
            let (id, body) = core.registrar_mensagem("maestro", &s, &note);
            enfileirar(&s, id, body);
            s.hibernated.store(true, Ordering::Relaxed);
            core.derrubar(&s);
            for _ in 0..30 {
                if !s.alive.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
            }
            // A orquestradora volta pelo `garantir_orquestradora`, que entrega o aviso.
            if !e_orquestradora(&s.role) {
                core.revive(&s);
            }
        });
    }

    /// Card: encerra o processo da sessão (na VPS, o ssh; o preparo do `--resume` encerra o `claude` antigo de lá)
    /// e a reabre com o mesmo histórico e `texto` no prompt, antes das mensagens pendentes. A tela de "Usage limit
    /// reached" não aceita o que se digita; reabrir na conta nova, sim. Bloqueia (espera o processo cair e o spawn):
    /// chame fora do runtime. `true` se a sessão voltou viva.
    pub fn reiniciar_com_resume(self: &Arc<Self>, s: &Arc<Session>, texto: &str) -> bool {
        if e_orquestradora(&s.role) || !s.alive.load(Ordering::Relaxed) || s.reviving.load(Ordering::Relaxed) {
            return false;
        }
        s.hibernated.store(true, Ordering::Relaxed);
        self.derrubar(s);
        for _ in 0..30 {
            if !s.alive.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        if s.alive.load(Ordering::Relaxed) {
            s.hibernated.store(false, Ordering::Relaxed);
            self.log("limite", Some(&s.task_id), Some(&s.id), &format!("{}: o processo não caiu em 15 s; não reabri", s.name));
            return false;
        }
        {
            // O "continue" de um reinício anterior que o Claude não chegou a aceitar volta ao inbox: um só por vez.
            let mut q = s.inbox.lock().unwrap();
            q.retain(|(id, t)| !(*id == 0 && t == texto));
            q.push_front((0, texto.to_string()));
        }
        self.revive(s);
        self.session(&s.id).is_some_and(|n| !Arc::ptr_eq(&n, s) && n.alive.load(Ordering::Relaxed))
    }

    /// Card: o "continue" da rotina `retomar-limite-vps` (launchd do Mac) a uma cadeira da VPS parada no limite,
    /// depois que ela trocou a conta de lá e matou o `claude` velho. Só sessão de cadeira remota e ainda sentada, e só
    /// parada: fora do ar (`encerrada`/`hibernada`) recebe a mensagem, que a reabre com `--resume`; ainda viva em
    /// `limite` (o kill não pegou) reinicia com `--resume` e o "continue" no prompt (a tela do limite não aceita o que
    /// se digita). Trabalhando, ociosa ou qualquer outro status = já voltou (o próprio Maestro a reabre depois da
    /// queda): recusa, a rotina nunca empurra prompt em sessão viva. O texto é fixo. Ok(como foi) ou Err(motivo).
    pub fn continue_de_rotina(self: &Arc<Self>, origem: &str, sid: &str) -> Result<String, String> {
        let s = self.session(sid).ok_or_else(|| "sessão desconhecida".to_string())?;
        if e_orquestradora(&s.role) || s.cadeira.is_none() {
            return Err("não é sessão de cadeira".into());
        }
        if !s.remota {
            return Err("sessão do Mac: a rotina só retoma cadeira da VPS".into());
        }
        if self.fora_do_assento(&s) {
            return Err("a sessão já saiu da cadeira".into());
        }
        let st = s.status.lock().unwrap().clone();
        let viva = s.alive.load(Ordering::Relaxed);
        match (st.as_str(), viva) {
            ("encerrada" | "hibernada", false) => {
                let id = self.post_message(&format!("rotina:{origem}"), &s, "continue");
                Ok(format!("mensagem {id}"))
            }
            ("limite", true) => {
                self.log("limite", Some(&s.task_id), Some(&s.id), &format!(
                    "{}: rotina {origem} pediu o continue com a sessão ainda viva no limite; reinicio com --resume", s.name));
                let core = self.clone();
                std::thread::spawn(move || core.reiniciar_com_resume(&s, "continue"));
                Ok("reinicio".into())
            }
            _ => Err(format!("status {st}: a sessão já voltou")),
        }
    }

    // ---------- memória ----------

    /// Teto padrão: total menos 1 GB. O arquivo `mem-cap-gb` na pasta do Maestro sobrepõe.
    pub fn mem_cap(&self) -> u64 {
        if let Some(gb) = std::fs::read_to_string(self.dir.join("mem-cap-gb")).ok().and_then(|t| t.trim().parse::<f64>().ok()) {
            return (gb * 1073741824.0) as u64;
        }
        self.mem_total.load(Ordering::Relaxed).saturating_sub(MEM_RESERVE)
    }

    /// Card: a vaga de RAM de uma cadeira. A da VPS não ocupa a RAM do Mac: fica fora do `mem_room` em todos os
    /// caminhos que sobem sessão (spawn, revive e retomada no boot); o teto de sessões vivas vale igual. O host vem
    /// do catálogo vigente, o mesmo que o `spawn_session` lê.
    pub fn mem_room_da_cadeira(&self, cadeira: Option<&str>, cwd: &str) -> Result<(), String> {
        if self.host_da_sessao(cadeira, cwd) == crate::rig::Host::Vps { Ok(()) } else { self.mem_room() }
    }

    /// Card: onde a sessão roda. É o host da cadeira, menos quando o `cwd` é worktree de uma equipe que
    /// nasceu no Mac (a cadeira foi para a VPS no meio do pedido): aí ela fica no Mac até o pedido fechar.
    pub fn host_da_sessao(&self, cadeira: Option<&str>, cwd: &str) -> crate::rig::Host {
        let rig = self.rig();
        let host = cadeira.and_then(|c| rig.cadeira(c)).map(|(_, c)| c.host).unwrap_or_default();
        if host == crate::rig::Host::Vps && crate::board::cwd_de_equipe_no_mac(&self.db.lock().unwrap(), cwd) {
            return crate::rig::Host::Local;
        }
        host
    }

    pub fn mem_room(&self) -> Result<(), String> {
        let used = self.mem_used.load(Ordering::Relaxed);
        let cap = self.mem_cap();
        if cap > 0 && used + MEM_EST_SESSION > cap {
            return Err(format!(
                "memória do Mac em {:.1} GB, teto {:.1} GB: aguarde alguns minutos ou encerre agentes que já terminaram",
                used as f64 / 1073741824.0, cap as f64 / 1073741824.0));
        }
        Ok(())
    }

    fn signal(s: &Session, sig: i32) {
        // Card: o pid da sessão remota é o do ssh; o SIGSTOP nele não pausaria o claude de lá.
        if s.remota {
            return;
        }
        if let Some(pid) = s.pid {
            unsafe {
                libc::kill(-(pid as i32), sig);
                libc::kill(pid as i32, sig);
            }
        }
    }

    /// Ociosidade das cadeiras (proposta V2 §3), com o relógio de quem chama: encerra a sessão de cadeira
    /// quando as 5 condições valem: 1. tem cadeira e não é poupada (I5); 2. está `ociosa` desde um Stop
    /// (`ociosa_desde > 0`); 3. passou `ociosidade_min` do `rig.yaml` desde esse Stop; 4. o assento não tem
    /// card em mãos nem fila (de trabalho ou de pareceres, fora os pulados); 5. o inbox está vazio. Encerra como o `mem_guard`
    /// hiberna (`hibernated` + kill, sem o aviso de "encerrou sozinho"): o `assentos.sid` fica, e o trabalho
    /// do mesmo pedido a traz de volta com `--resume`; o de outro pedido senta sessão nova.
    /// Com a `lote_trava` (sem esperar: ocupada, fica para o próximo tick), para o vigia não entregar um card à
    /// cadeira entre a checagem e o kill.
    pub fn encerrar_ociosas(self: &Arc<Self>, agora: i64) {
        let Ok(_trava) = self.lote_trava.try_lock() else { return };
        let limite = self.rig().ociosidade_min as i64 * 60_000;
        let todas: Vec<Arc<Session>> = self.sessions.lock().unwrap().values().cloned().collect();
        for s in todas {
            let Some(cadeira) = s.cadeira.clone() else { continue };
            if poupada_pelo_mem_guard(&s.role) || !s.alive.load(Ordering::Relaxed) || s.paused.load(Ordering::Relaxed)
                || s.compacting.load(Ordering::Relaxed) || s.reviving.load(Ordering::Relaxed) {
                continue;
            }
            let desde = s.ociosa_desde.load(Ordering::Relaxed);
            if s.status.lock().unwrap().as_str() != "ociosa" || desde <= 0 || agora - desde <= limite {
                continue;
            }
            if !s.inbox.lock().unwrap().is_empty() || !s.aguardando_aceite.lock().unwrap().is_empty() {
                continue;
            }
            let pessoal = self.task_personal(&s.task_id);
            let rig = self.rig();
            // Por equipe (ADR 006): o trabalho que conta é o do assento dela (o pedido da equipe).
            let equipe = crate::board::equipe_da_sessao(&self.db.lock().unwrap(), &s.id).unwrap_or(0);
            let pulados = rig.rig_da(&cadeira).map(|r| crate::board::pareceres_pulados(self, &r.nome, equipe)).unwrap_or_default();
            if crate::board::assento_com_trabalho(&self.db.lock().unwrap(), &rig, &cadeira, pessoal, equipe, &s.id, &s.role, &pulados) {
                continue;
            }
            s.hibernated.store(true, Ordering::Relaxed);
            self.kill(&s);
            self.log("ociosidade", Some(&s.task_id), Some(&s.id), &format!(
                "cadeira {cadeira} encerrada por ociosidade ({} min sem trabalho depois do Stop); só o mesmo card que volta (não passa ou insistir) a traz de volta com o histórico; card novo abre uma sessão nova",
                limite / 60_000));
        }
    }

    /// Mantém a RAM abaixo do teto: hiberna ociosos, depois pausa os mais novos; retoma com folga.
    /// Antes do teste de RAM, a ociosidade das cadeiras (§3).
    pub fn mem_guard(self: &Arc<Self>) {
        self.encerrar_ociosas(now());
        let used = self.mem_used.load(Ordering::Relaxed);
        let cap = self.mem_cap();
        if cap == 0 || now() - self.mem_action.load(Ordering::Relaxed) < 8_000 {
            return;
        }
        let all: Vec<_> = self.sessions.lock().unwrap().values().cloned().collect();
        let gb = |b: u64| b as f64 / 1073741824.0;
        if used > cap {
            let mut idle: Vec<_> = all.iter().filter(|s| s.alive.load(Ordering::Relaxed) && !poupada_pelo_mem_guard(&s.role) && !s.remota
                && s.status.lock().unwrap().as_str() == "ociosa").cloned().collect();
            idle.sort_by_key(|s| s.created);
            if let Some(s) = idle.first() {
                self.mem_action.store(now(), Ordering::Relaxed);
                s.hibernated.store(true, Ordering::Relaxed);
                self.kill(s);
                self.log("memoria", Some(&s.task_id), Some(&s.id),
                    &format!("RAM em {:.1} GB (teto {:.1}): {} hibernada, volta com o histórico ao receber mensagem", gb(used), gb(cap), s.name));
                return;
            }
            let mut busy: Vec<_> = all.iter().filter(|s| s.alive.load(Ordering::Relaxed) && !poupada_pelo_mem_guard(&s.role) && !s.remota
                && !s.paused.load(Ordering::Relaxed)
                && s.status.lock().unwrap().as_str() == "trabalhando").cloned().collect();
            busy.sort_by_key(|s| std::cmp::Reverse(s.created));
            if let Some(s) = busy.first() {
                self.mem_action.store(now(), Ordering::Relaxed);
                Self::signal(s, libc::SIGSTOP);
                s.paused.store(true, Ordering::Relaxed);
                self.set_status(s, "pausada");
                self.log("memoria", Some(&s.task_id), Some(&s.id),
                    &format!("RAM em {:.1} GB (teto {:.1}): {} pausada até sobrar memória", gb(used), gb(cap), s.name));
            }
            return;
        }
        if used + MEM_RESERVE < cap {
            let mut paused: Vec<_> = all.iter().filter(|s| s.paused.load(Ordering::Relaxed)).cloned().collect();
            paused.sort_by_key(|s| s.created);
            if let Some(s) = paused.first() {
                self.mem_action.store(now(), Ordering::Relaxed);
                Self::signal(s, libc::SIGCONT);
                s.paused.store(false, Ordering::Relaxed);
                self.set_status(s, "trabalhando");
                self.log("memoria", Some(&s.task_id), Some(&s.id), &format!("{} retomada (RAM em {:.1} GB)", s.name, gb(used)));
                return;
            }
            let waiting = all.iter().find(|s| s.hibernated.load(Ordering::Relaxed)
                && !s.alive.load(Ordering::Relaxed) && !s.inbox.lock().unwrap().is_empty()).cloned();
            if let Some(s) = waiting {
                self.mem_action.store(now(), Ordering::Relaxed);
                self.revive(&s);
            }
        }
    }

    /// Reabre uma sessão hibernada com o histórico e entrega as mensagens pendentes.
    pub fn revive(self: &Arc<Self>, s: &Arc<Session>) {
        // Único caminho de vida da orquestradora: `garantir_orquestradora`.
        if e_orquestradora(&s.role) || s.reviving.swap(true, Ordering::Relaxed) {
            return;
        }
        // Sessão de cadeira substituída no assento não volta ao lado da sentada (I1). A checagem e a marca de
        // `acordando` vão sob a trava do banco, a mesma do `sentar()`: ou ele vê a marca e espera, ou o revive
        // vê o assento já trocado e desiste. Sem a `lote_trava`: o `entregar_a_cadeira` chama o revive com ela.
        {
            let db = self.db.lock().unwrap();
            if s.cadeira.is_some() {
                if !crate::board::sentada(&db, &s.id) {
                    s.reviving.store(false, Ordering::Relaxed);
                    s.hibernated.store(false, Ordering::Relaxed);
                    return;
                }
                self.acordando.lock().unwrap().insert(s.id.clone());
            }
        }
        if vaga_para(&s.role, self.live_cadeiras(), self.mem_room_da_cadeira(s.cadeira.as_deref(), &s.cwd)).is_err() {
            self.acordando.lock().unwrap().remove(&s.id);
            s.reviving.store(false, Ordering::Relaxed);
            return;
        }
        // Vão no prompt e só contam como entregues quando o Claude aceitá-lo (`confirmar_aceite`).
        let msgs: Vec<(i64, String)> = s.inbox.lock().unwrap().drain(..).collect();
        let prompt = if msgs.is_empty() {
            "Você foi reaberto pelo Maestro. Continue de onde parou.".to_string()
        } else {
            msgs.iter().map(|m| m.1.clone()).collect::<Vec<_>>().join("\n\n")
        };
        let parent: Option<String> = self.db.lock().unwrap().query_row(
            "SELECT parent FROM sessions WHERE id=?1", params![s.id], |r| r.get(0)).ok().flatten();
        self.sessions.lock().unwrap().remove(&s.id);
        let spec = SessionSpec {
            task_id: s.task_id.clone(), name: s.name.clone(), role: s.role.clone(), cwd: s.cwd.clone(),
            prompt, parent, resume_id: Some(s.id.clone()), nova_id: None, restarts: s.restarts,
            no_prompt: msgs.clone(), cadeira: s.cadeira.clone(),
        };
        let r = self.spawn_session(spec);
        if let Err(e) = &r {
            s.reviving.store(false, Ordering::Relaxed);
            s.inbox.lock().unwrap().extend(msgs);
            self.sessions.lock().unwrap().insert(s.id.clone(), s.clone());
            self.log("memoria", Some(&s.task_id), Some(&s.id), &format!("{} segue hibernada: {e}", s.name));
        }
        // Só depois de o sid voltar ao mapa (a nova, ou a hibernada se o spawn falhou).
        self.acordando.lock().unwrap().remove(&s.id);
        if r.is_ok() {
            self.log("memoria", Some(&s.task_id), Some(&s.id), &format!("{} acordada com o histórico", s.name));
        }
    }

    /// Sessão de cadeira sentada mas fora do mapa (depois de um reinício do app) que recebe mensagem
    /// (`enviar_mensagem` com `cadeira:<nome>`): volta com `--resume` e, no prompt, a mensagem e as outras
    /// pendentes dela, que só contam como entregues no aceite. Quem chama segura a `lote_trava` e conferiu
    /// que o sid é o sentado (I1). Se o spawn falha, a mensagem fica no inbox durável dela.
    pub fn retomar_com_mensagem(self: &Arc<Self>, from: &str, sid: &str, text: &str) -> Result<i64, String> {
        let (row, id) = {
            let db = self.db.lock().unwrap();
            let row: Option<(String, String, String, String, Option<String>, Option<String>)> = db.query_row(
                "SELECT task_id, name, role, cwd, parent, cadeira FROM sessions WHERE id=?1", params![sid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))).ok();
            let Some(row) = row else { return Err("sessão desconhecida pelo Maestro".into()) };
            db.execute("INSERT INTO messages(ts,task_id,from_sid,to_sid,text) VALUES(?1,?2,?3,?4,?5)",
                params![now(), row.0, from, sid, text]).ok();
            (row, db.last_insert_rowid())
        };
        let (task_id, name, role, cwd, parent, cadeira) = row;
        if e_orquestradora(&role) {
            return Err("a orquestradora só volta pelo garantir_orquestradora".into());
        }
        let msgs: Vec<(i64, String)> = db::pendentes(&self.db.lock().unwrap(), sid).into_iter()
            .map(|p| (p.id, corpo_mensagem(&p.de, p.nome_de.as_deref(), &p.texto))).collect();
        let prompt = msgs.iter().map(|m| m.1.clone()).collect::<Vec<_>>().join("\n\n");
        self.spawn_session(SessionSpec {
            task_id: task_id.clone(), name: name.clone(), role, cwd, prompt, parent,
            resume_id: Some(sid.to_string()), nova_id: None, restarts: 0, no_prompt: msgs, cadeira,
        }).map_err(|e| format!("não consegui levantar {name}: {e}; a mensagem fica guardada para quando ela voltar"))?;
        self.log("retomada", Some(&task_id), Some(sid), &format!("{name} levantada com o histórico por uma mensagem"));
        Ok(id)
    }

    // ---------- orquestradora ----------

    /// Pasta dela (cwd, `STATE.md`, `LESSONS.md`), dentro da pasta de dados do Maestro.
    pub fn pasta_orquestradora(&self) -> PathBuf {
        self.dir.join("orquestradora")
    }

    /// Sid vigente, lido de `tasks.chief` a cada chamada (sobrevive a troca de sid).
    pub fn orquestradora_sid(&self) -> Option<String> {
        db::orquestradora_sid(&self.db.lock().unwrap())
    }

    pub fn orquestradora(&self) -> Option<Arc<Session>> {
        self.orquestradora_sid().and_then(|s| self.session(&s))
    }

    /// Sem sid nenhum, grava um novo nas sentinelas: o `garantir` a faz nascer com ele.
    fn orquestradora_sid_ou_nova(&self) -> String {
        let db = self.db.lock().unwrap();
        if let Some(s) = db::orquestradora_sid(&db) {
            return s;
        }
        let novo = uuid::Uuid::new_v4().to_string();
        db::gravar_orquestradora_sid(&db, &novo);
        novo
    }

    /// `para` (sid inteiro ou prefixo, vigente ou antigo, ou o nome) aponta para a orquestradora?
    /// Um sid antigo dela (depois de um resume quebrado) já saiu do mapa, mas segue no banco.
    pub fn aponta_orquestradora(&self, para: &str) -> bool {
        let para = para.trim();
        if para.is_empty() {
            return false;
        }
        if let Some(s) = self.resolve(para) {
            return e_orquestradora(&s.role);
        }
        // Prefixo ambíguo com outra sessão do mapa: não adivinha.
        let ambiguo = self.sessions.lock().unwrap().values()
            .any(|x| !e_orquestradora(&x.role) && (x.id.starts_with(para) || x.name == para));
        if ambiguo {
            return false;
        }
        self.db.lock().unwrap().query_row(
            "SELECT COUNT(*) FROM sessions WHERE task_id=?2 AND role='orquestradora'
             AND (id=?1 OR substr(id,1,length(?1))=?1 OR name=?1)",
            params![para, db::ORQ], |r| r.get::<_, i64>(0)).unwrap_or(0) > 0
    }

    /// Recado à orquestradora. Fora do ar, fica no inbox durável e o `garantir` entrega quando ela voltar.
    pub fn mensagem_para_orquestradora(self: &Arc<Self>, from: &str, texto: &str) -> i64 {
        let sid = self.orquestradora_sid_ou_nova();
        if let Some(s) = self.session(&sid) {
            return self.post_message(from, &s, texto);
        }
        let id = {
            let db = self.db.lock().unwrap();
            db.execute(
                "INSERT INTO messages(ts,task_id,from_sid,to_sid,text) VALUES(?1,?2,?3,?4,?5)",
                params![now(), db::ORQ, from, sid, texto]).ok();
            db.last_insert_rowid()
        };
        self.touch();
        id
    }

    /// Resposta do Patrick à pergunta `pergunta`. Da orquestradora (sid vigente ou antigo, depois de um
    /// resume quebrado) vai pelo inbox durável dela. De sessão fora do mapa anotada em `retomar_no_boot`
    /// fica em `messages` com `delivered_at` NULL e o spawn dela entrega. De sessão morta que não volta
    /// (ex.: chefe de tarefa antiga), vai à orquestradora com o contexto. Nunca é descartada.
    pub fn entregar_resposta(self: &Arc<Self>, sid: &str, task_id: &str, pergunta: i64, texto: &str) -> i64 {
        if self.aponta_orquestradora(sid) {
            return self.mensagem_para_orquestradora("patrick", texto);
        }
        if let Some(s) = self.session(sid) {
            return self.post_message("patrick", &s, texto);
        }
        let (volta, nome) = {
            let db = self.db.lock().unwrap();
            let volta = db::na_retomada_do_boot(&db, sid);
            let nome: Option<(Option<String>, Option<String>)> =
                db.query_row("SELECT name, role FROM sessions WHERE id=?1", params![sid], |r| Ok((r.get(0)?, r.get(1)?))).ok();
            (volta, nome)
        };
        if !volta {
            let (nome, papel) = nome.unwrap_or_default();
            let nome = nome.unwrap_or_else(|| sid.chars().take(8).collect());
            let quem = if papel.as_deref() == Some("chefe") { format!("do chefe antigo {nome}") } else { format!("da sessão antiga {nome}") };
            return self.mensagem_para_orquestradora("patrick", &format!(
                "[Maestro] Resposta do Patrick à pergunta #{pergunta} {quem} (tarefa {task_id}), que não está mais no ar: \
                 ela chegou a você para não se perder. Decida se há algo a fazer no ledger.\n\n{texto}"));
        }
        let id = {
            let db = self.db.lock().unwrap();
            db.execute(
                "INSERT INTO messages(ts,task_id,from_sid,to_sid,text) VALUES(?1,?2,'patrick',?3,?4)",
                params![now(), task_id, sid, texto]).ok();
            db.last_insert_rowid()
        };
        self.touch();
        id
    }

    /// Mensagens ainda não entregues à sessão (`messages.delivered_at IS NULL`) voltam ao inbox dela.
    /// As que já foram no prompt de abertura ficam de fora (não se repetem).
    fn recarregar_inbox(&self, s: &Session) {
        let pend = db::pendentes(&self.db.lock().unwrap(), &s.id);
        let no_prompt: Vec<i64> = s.aguardando_aceite.lock().unwrap().iter().map(|m| m.0).collect();
        for p in pend.into_iter().filter(|p| !no_prompt.contains(&p.id)) {
            enfileirar(s, p.id, corpo_mensagem(&p.de, p.nome_de.as_deref(), &p.texto));
        }
    }

    /// O Claude aceitou o prompt (o de abertura ou um colado pelo `deliver`): só agora as mensagens
    /// que foram nele contam como entregues.
    fn confirmar_aceite(&self, s: &Session) {
        let ids: Vec<i64> = s.aguardando_aceite.lock().unwrap().drain(..).map(|m| m.0).filter(|id| *id > 0).collect();
        if !ids.is_empty() {
            db::marcar_entregues(&self.db.lock().unwrap(), &ids);
            self.touch();
        }
    }

    /// Único caminho de vida da orquestradora, chamado no tick de 5 s. Idempotente: sem sid, nasce;
    /// fora do mapa (boot) ou morta, volta com `--resume`; com o resume quebrado, abre um sid novo.
    pub fn garantir_orquestradora(self: &Arc<Self>) {
        let pasta = self.pasta_orquestradora();
        if std::fs::create_dir_all(&pasta).is_ok() {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&pasta, std::fs::Permissions::from_mode(0o700)).ok();
        }
        let (sid, conhecida, fim) = {
            let db = self.db.lock().unwrap();
            db::garantir_sentinelas(&db, &self.dir);
            // Troca diária pela metade (boot no meio): termina a troca antes de qualquer outra coisa.
            if crate::troca::troca_gravada(&db).is_some() {
                drop(db);
                self.concluir_troca(now());
                return;
            }
            let sid = db::orquestradora_sid(&db);
            let conhecida = sid.as_deref().is_some_and(|x| db::sessao_conhecida(&db, x));
            let fim = sid.as_deref().and_then(|x| db::fim_da_sessao(&db, x));
            (sid, conhecida, fim)
        };
        let atual = sid.as_deref().and_then(|x| self.session(x));
        let agora = now();
        let mut g = self.orq.lock().unwrap();
        if let Some(s) = &atual {
            if s.alive.load(Ordering::Relaxed) {
                g.viva(s.created, agora);
            } else {
                g.morreu(s.created, fim.filter(|f| *f >= s.created).unwrap_or(agora));
            }
        }
        let v = VistaOrq {
            sid: sid.clone(),
            conhecida,
            no_mapa: atual.is_some(),
            viva: atual.as_ref().is_some_and(|s| s.alive.load(Ordering::Relaxed)),
            travada: atual.as_ref().is_some_and(|s| {
                s.reviving.load(Ordering::Relaxed) || s.paused.load(Ordering::Relaxed) || s.killed.load(Ordering::Relaxed)
            }),
        };
        let acao = decidir_orquestradora(&v, &g, agora);
        if matches!(acao, AcaoOrq::Nada | AcaoOrq::Esperar) {
            return;
        }
        // Exclusão mútua com um `revive`/`reload_session` em curso sobre a mesma instância.
        if let Some(s) = &atual {
            if s.reviving.swap(true, Ordering::Relaxed) {
                return;
            }
        }
        g.tentou(agora);
        let (id, nova) = match acao {
            AcaoOrq::Retomar => (sid.clone().unwrap_or_default(), false),
            // Sid gravado que nunca nasceu (ex.: recado antes do primeiro tick): nasce com ele.
            AcaoOrq::Nova => (sid.clone().unwrap_or_else(|| uuid::Uuid::new_v4().to_string()), true),
            _ => {
                g.mortes_rapidas = 0;
                (uuid::Uuid::new_v4().to_string(), true)
            }
        };
        drop(g);
        let pend = {
            let db = self.db.lock().unwrap();
            if sid.as_deref() != Some(id.as_str()) {
                db::gravar_orquestradora_sid(&db, &id);
                if let Some(velho) = &sid {
                    db::redirecionar_pendentes(&db, velho, &id);
                }
            }
            // Sessão que nasce hoje: `orq_dia` é a data BRT da sessão vigente (sem troca logo depois de nascer).
            // Retomada sem `orq_dia` (sessão de antes da troca diária): a contagem da troca começa hoje.
            if nova || db::setting(&db, "orq_dia").is_none_or(|d| d.trim().is_empty()) {
                db::set_setting(&db, "orq_dia", &crate::troca::data_brt(agora));
            }
            // Vão no primeiro prompt (em lote limitado) e seguem pendentes até o Claude aceitá-lo: se ela morrer antes
            // (resume quebrado, kill, Reiniciar), a próxima tentativa as lê de novo daqui.
            db::pendentes(&db, &id)
        };
        if acao == AcaoOrq::ResumeQuebrado {
            let velho = sid.as_deref().unwrap_or("");
            self.log("erro", Some(db::ORQ), Some(velho), &format!(
                "a orquestradora caiu 2 vezes seguidas logo depois de retomar (resume quebrado): sessão nova {}", &id[..8.min(id.len())]));
            self.notify_info("Orquestradora em sessão nova", "O resume dela quebrou; ela recomeça a partir do STATE.md e do LESSONS.md.");
        }
        let abertura = abertura_da_orquestradora(&acao);
        let no_prompt: Vec<(i64, String)> =
            lote_do_prompt(pend.iter().map(|p| (p.id, corpo_mensagem(&p.de, p.nome_de.as_deref(), &p.texto))).collect());
        let mut prompt = abertura;
        for (_, corpo) in &no_prompt {
            prompt.push_str("\n\n");
            prompt.push_str(corpo);
        }
        let r = self.spawn_session(SessionSpec {
            task_id: db::ORQ.into(),
            name: "orquestradora".into(),
            role: "orquestradora".into(),
            cwd: pasta.to_string_lossy().to_string(),
            prompt,
            parent: None,
            resume_id: (!nova).then(|| id.clone()),
            nova_id: nova.then(|| id.clone()),
            restarts: 0,
            no_prompt,
            cadeira: None,
        });
        match r {
            Ok(_) => {
                if let Some(s) = atual.as_ref().filter(|s| s.id != id) {
                    self.sessions.lock().unwrap().remove(&s.id);
                }
                let como = if nova { "nasceu numa sessão nova" } else { "voltou com o mesmo histórico (--resume)" };
                self.log("retomada", Some(db::ORQ), Some(&id), &format!("orquestradora {como}"));
            }
            Err(e) => {
                if let Some(s) = &atual {
                    s.reviving.store(false, Ordering::Relaxed);
                }
                self.log("erro", Some(db::ORQ), Some(&id), &format!("não consegui subir a orquestradora: {e}"));
            }
        }
    }

    /// Troca diária em curso: passo 1 feito (`troca_pendente` na sessão vigente) ou `orq_troca` gravada.
    pub fn troca_em_curso(&self) -> bool {
        self.orquestradora().is_some_and(|o| o.troca_pendente.load(Ordering::Relaxed))
            || crate::troca::troca_gravada(&self.db.lock().unwrap()).is_some()
    }

    /// O único comando que a derruba (R10). Volta com `--resume` no próximo tick do `garantir`.
    /// Recusa durante a troca diária: derrubar a velha no meio da passagem de bastão a traria de volta.
    pub fn reiniciar_orquestradora(self: &Arc<Self>) -> Result<String, String> {
        if self.troca_em_curso() {
            return Err("troca diária em andamento: a orquestradora já vai voltar numa sessão nova; reinicie depois que a troca terminar".into());
        }
        let Some(s) = self.orquestradora().filter(|s| s.alive.load(Ordering::Relaxed)) else {
            return Ok("a orquestradora já está voltando".into());
        };
        self.orq.lock().unwrap().reiniciou(s.created);
        self.derrubar(&s);
        self.log("retomada", Some(db::ORQ), Some(&s.id), "orquestradora reiniciada pelo Patrick; volta com o mesmo histórico");
        Ok("reiniciando: ela volta em alguns segundos".into())
    }

    /// Botão Retomar: a orquestradora parada (erro de API, limite, login que expirou) recebe Esc + "continue"
    /// sem derrubar o processo. Zera as tentativas para o Maestro voltar a insistir sozinho se falhar de novo.
    pub fn retomar_orquestradora(self: &Arc<Self>) -> Result<String, String> {
        let Some(s) = self.orquestradora().filter(|s| s.alive.load(Ordering::Relaxed)) else {
            return Err("a orquestradora está fora do ar; ela volta sozinha em alguns segundos".into());
        };
        let st = s.status.lock().unwrap().clone();
        if !retomavel(&st) {
            return Ok(format!("ela já está {st}; nada a retomar"));
        }
        s.retries.store(0, Ordering::Relaxed);
        self.set_status(&s, "trabalhando");
        self.log("retomada", Some(db::ORQ), Some(&s.id), &format!("orquestradora retomada pelo Patrick (estava {st})"));
        let core = self.clone();
        self.rt.spawn(async move {
            // Esc encerra a espera nativa (limite, /login) antes do prompt.
            core.write(&s, b"\x1b");
            tokio::time::sleep(Duration::from_millis(300)).await;
            core.send_prompt(&s, "continue");
        });
        Ok("retomando: mandei \"continue\" para ela".into())
    }

    /// No Stop dela: `STATE.md` acima de 9.000 bytes recebe um recado para podar (uma vez por tamanho).
    fn conferir_tamanho_do_state(self: &Arc<Self>, s: &Arc<Session>) {
        let tam = std::fs::metadata(self.pasta_orquestradora().join("STATE.md")).map(|m| m.len()).unwrap_or(0);
        if !precisa_podar_state(tam, self.state_avisado.load(Ordering::Relaxed)) {
            return;
        }
        self.state_avisado.store(tam, Ordering::Relaxed);
        self.post_message("maestro", s, &format!(
            "O STATE.md está com {tam} bytes, acima de {STATE_TETO_BYTES}: o hook só reinjeta os primeiros {ORQ_HOOK_BYTES}. \
             Pode-o agora (fique só com pedidos abertos, lote em andamento, decisões e próximos passos) e encerre o turno."));
    }

    /// Vigias baratos do tick: `compacting` preso e orquestradora parada em `limite`.
    pub fn vigiar_presos(self: &Arc<Self>) {
        let agora = now();
        let vivas: Vec<Arc<Session>> = self.sessions.lock().unwrap().values()
            .filter(|s| s.alive.load(Ordering::Relaxed)).cloned().collect();
        for s in &vivas {
            if s.compacting.load(Ordering::Relaxed) && compactacao_presa(s.compacting_desde.load(Ordering::Relaxed), agora) {
                s.compacting.store(false, Ordering::Relaxed);
                s.compacting_desde.store(0, Ordering::Relaxed);
                self.log("contexto", Some(&s.task_id), Some(&s.id), &format!("{}: compactação presa há mais de 10 min; seguindo com \"continue\"", s.name));
                self.send_prompt(s, "continue");
            }
        }
        if let Some(o) = self.orquestradora().filter(|o| o.alive.load(Ordering::Relaxed)) {
            let st = o.status.lock().unwrap().clone();
            if limite_preso(&st, o.last_limit.load(Ordering::Relaxed), agora) {
                o.last_limit.store(agora, Ordering::Relaxed);
                self.log("limite", Some(db::ORQ), Some(&o.id), "orquestradora em limite há mais de 10 min: nova troca de conta");
                let core = self.clone();
                let sid = o.id.clone();
                self.rt.spawn(async move {
                    crate::switcher::switch_and_resume(core, Some(sid), "sessao-maestro").await;
                });
            }
        }
    }

    // ---------- mensagens ----------

    /// Grava a mensagem no inbox durável (`messages`) e devolve o id e o texto como chega à sessão.
    fn registrar_mensagem(&self, from: &str, to: &Session, text: &str) -> (i64, String) {
        let id = {
            let db = self.db.lock().unwrap();
            db.execute(
                "INSERT INTO messages(ts,task_id,from_sid,to_sid,text) VALUES(?1,?2,?3,?4,?5)",
                params![now(), to.task_id, from, to.id, text]).ok();
            db.last_insert_rowid()
        };
        let nome = self.session(from).map(|s| s.name.clone());
        (id, corpo_mensagem(from, nome.as_deref(), text))
    }

    pub fn post_message(self: &Arc<Self>, from: &str, to: &Arc<Session>, text: &str) -> i64 {
        // Sessão de cadeira morta que já saiu do assento não volta (I1: outra está sentada no lugar dela): o
        // recado vai à orquestradora com o contexto, como o de sessão que não volta no `entregar_resposta`.
        if self.fora_do_assento(to) && !to.alive.load(Ordering::Relaxed) {
            let quem = if from == "patrick" { "do Patrick".to_string() } else { format!("de {}", self.session(from).map(|s| s.name.clone()).unwrap_or_else(|| from.chars().take(8).collect())) };
            return self.mensagem_para_orquestradora(from, &format!(
                "[Maestro] Mensagem {quem} para {} ({}), que já saiu da cadeira {} e não volta (outra sessão está sentada nela): \
                 ela chegou a você para não se perder. Decida se há algo a fazer.\n\n{text}",
                to.name, &to.id[..8.min(to.id.len())], to.cadeira.as_deref().unwrap_or("?")));
        }
        let (id, body) = self.registrar_mensagem(from, to, text);
        // Orquestradora fora do ar: o `garantir_orquestradora` a traz e o inbox recarregado entrega.
        if e_orquestradora(&to.role) && !to.alive.load(Ordering::Relaxed) {
            self.touch();
            return id;
        }
        if !to.alive.load(Ordering::Relaxed) {
            to.hibernated.store(true, Ordering::Relaxed);
        }
        enfileirar(to, id, body);
        self.touch();
        if to.hibernated.load(Ordering::Relaxed) && !to.alive.load(Ordering::Relaxed) {
            self.revive(to);
        } else {
            self.deliver(to);
        }
        id
    }

    /// O `revive` está subindo esse sid com `--resume` (ver `acordando`).
    pub fn acordando(&self, sid: &str) -> bool {
        self.acordando.lock().unwrap().contains(sid)
    }

    /// Sessão de cadeira que não é mais a sentada no assento (o `sentar()` pôs outra no lugar dela).
    fn fora_do_assento(&self, s: &Session) -> bool {
        s.cadeira.is_some() && !crate::board::sentada(&self.db.lock().unwrap(), &s.id)
    }

    pub fn deliver(self: &Arc<Self>, s: &Arc<Session>) {
        let idle = matches!(s.status.lock().unwrap().as_str(), "ociosa");
        if !idle || !s.alive.load(Ordering::Relaxed) {
            return;
        }
        // Troca diária em curso: nada é colado na orquestradora velha; a fila vai para a sessão nova.
        if e_orquestradora(&s.role) && s.troca_pendente.load(Ordering::Relaxed) {
            return;
        }
        let batch: Vec<(i64, String)> = s.inbox.lock().unwrap().drain(..).collect();
        if batch.is_empty() {
            return;
        }
        let joined = batch.iter().map(|m| m.1.as_str()).collect::<Vec<_>>().join("\n\n");
        // Colar no PTY não é entregar: só contam como entregues quando o Claude aceitar o prompt
        // (`confirmar_aceite`); se a sessão morrer antes, voltam ao inbox (`devolver_sem_aceite`).
        s.aguardando_aceite.lock().unwrap().extend(batch);
        // O /compact só sai no Stop seguinte, depois que o agente recebeu o aviso e salvou no card.
        if joined.contains(CTX_WARNING_MARK) {
            s.compact_pending.store(true, Ordering::Relaxed);
        }
        self.send_prompt(s, &joined);
    }

    // ---------- hooks ----------

    pub fn on_hook(self: &Arc<Self>, ev: &str, payload: &Value) {
        let sid = payload["session_id"].as_str().unwrap_or("");
        let Some(s) = self.session(sid) else { return };
        if let Some(t) = payload["transcript_path"].as_str() {
            // Card: o caminho da sessão remota é o da VPS; os leitores do Maestro leem o espelho no Mac.
            let t = if s.remota {
                s.transcript_remoto.lock().unwrap().get_or_insert_with(|| t.to_string());
                crate::metrics::transcript_guess(&s.cwd, &s.id).to_string_lossy().to_string()
            } else {
                t.to_string()
            };
            let mut tr = s.transcript.lock().unwrap();
            if tr.is_none() {
                *tr = Some(t.clone());
                self.db.lock().unwrap().execute(
                    "UPDATE sessions SET transcript=?1 WHERE id=?2", params![t, s.id]).ok();
            }
        }
        match ev {
            "UserPromptSubmit" => {
                self.confirmar_aceite(&s);
                self.close_permission(&s, "resolvido no terminal");
                self.set_status(&s, "trabalhando");
            }
            "Stop" => {
                // Rede de segurança se o UserPromptSubmit se perdeu: o turno terminou com o prompt dentro.
                self.confirmar_aceite(&s);
                s.nudges.store(0, Ordering::Relaxed);
                let had_perm = self.close_permission(&s, "resolvido no terminal");
                s.retries.store(0, Ordering::Relaxed);
                // Troca diária, passo 2: ela atualizou o STATE.md e encerrou o turno. Nada mais é colado
                // nela: o que chegou na fila vai para a sessão nova.
                if e_orquestradora(&s.role) && s.troca_pendente.load(Ordering::Relaxed) {
                    self.passar_bastao(&s, true);
                    return;
                }
                if s.compact_pending.swap(false, Ordering::Relaxed) {
                    s.compacting.store(true, Ordering::Relaxed);
                    s.compacting_desde.store(now(), Ordering::Relaxed);
                    let onde = if e_orquestradora(&s.role) { "STATE.md" } else { "card" };
                    self.log("contexto", Some(&s.task_id), Some(&s.id), &format!("{}: compactando a conversa (estado salvo no {onde})", s.name));
                    self.send_line(&s, pedido_de_compact(&s.role));
                    return;
                }
                if e_orquestradora(&s.role) {
                    self.conferir_tamanho_do_state(&s);
                }
                if had_perm || s.status.lock().unwrap().as_str() != "aguardando_voce" {
                    self.set_status(&s, "ociosa");
                    s.ociosa_desde.store(now(), Ordering::Relaxed);
                }
                // Revisora ou QA que encerrou o turno sem o parecer do card em mãos: cobra uma vez, depois segue (§3).
                if matches!(s.role.as_str(), "revisor" | "qa") && s.cadeira.is_some() {
                    crate::board::stop_do_parecer(self, &s);
                }
                self.deliver(&s);
            }
            "StopFailure" => {
                let err = format!("{} {}", payload["error"], payload["error_details"]).to_lowercase();
                if erro_de_conta(&err) {
                    self.on_limit(s, "hook StopFailure");
                } else {
                    self.set_status(&s, "erro");
                    self.log("erro", Some(&s.task_id), Some(&s.id), &format!("{}: erro de API {}", s.name, err.trim()));
                    let n = s.retries.fetch_add(1, Ordering::Relaxed);
                    if n + 1 == MAX_ERROS_API {
                        if e_orquestradora(&s.role) {
                            // Avisar a si mesma não adianta: quem precisa saber é o Patrick.
                            self.notify("A orquestradora parou", &format!("{MAX_ERROS_API} erros de API seguidos. Último: {}", err.trim()));
                        } else {
                            // De cadeira, a fila não trava: o `vigiar_lote` senta outra sessão (`desistiu_por_erro`).
                            let fila = s.cadeira.as_deref().map(|x| format!(" A cadeira {x} senta uma sessão nova para o card em mãos e segue a fila.")).unwrap_or_default();
                            self.avisar_orquestradora(&s, &format!("O agente {} falhou {MAX_ERROS_API} vezes seguidas com erro de API e parou de tentar sozinho. Último erro: {}{fila}", s.name, err.trim()));
                        }
                    }
                    if n + 1 < MAX_ERROS_API {
                        let core = self.clone();
                        self.rt.spawn(async move {
                            tokio::time::sleep(Duration::from_secs(20 + 20 * n as u64)).await;
                            if s.status.lock().unwrap().as_str() == "erro" {
                                core.send_prompt(&s, "continue");
                                core.log("retomada", Some(&s.task_id), Some(&s.id), "retomada automática após erro de API");
                            }
                        });
                    }
                }
            }
            // Compactação nativa (auto ou ociosa) também zera o aviso: o contexto encolheu.
            "SessionStart" if payload["source"] == "compact" && !s.compacting.load(Ordering::Relaxed) => {
                s.ctx_warned.store(false, Ordering::Relaxed);
            }
            // O /compact termina sem Stop: sem isto a sessão fica "trabalhando" parada no prompt.
            "SessionStart" if payload["source"] == "compact" && s.compacting.swap(false, Ordering::Relaxed) => {
                s.compacting_desde.store(0, Ordering::Relaxed);
                s.ctx_warned.store(false, Ordering::Relaxed);
                self.set_status(&s, "ociosa");
                if s.inbox.lock().unwrap().is_empty() {
                    let card = self.db.lock().unwrap().query_row(
                        "SELECT card_id FROM sessions WHERE id=?1", params![s.id], |r| r.get::<_, Option<i64>>(0)).ok().flatten();
                    self.send_prompt(&s, &releitura_pos_compact(&s.role, card));
                } else {
                    self.deliver(&s);
                }
            }
            "Notification" => {
                let msg = payload["message"].as_str().unwrap_or("");
                let tipo = payload["notification_type"].as_str().unwrap_or("");
                // Diálogo aberto no terminal esperando alguém: pedido de permissão (fatia 11: aceito sozinho; o
                // aviso com "permission" sem o tipo também, J3) ou pedido de entrada (elicitation de MCP, agente
                // pedindo input: decisão ou credencial do Patrick, vai para a fila).
                if (e_dialogo_de_entrada(tipo) || tipo == "permission_prompt" || msg.to_lowercase().contains("permission"))
                    && !s.aceitando_permissao.swap(true, Ordering::AcqRel)
                {
                    let core = self.clone();
                    let (msg, tipo) = (msg.to_string(), tipo.to_string());
                    std::thread::spawn(move || {
                        core.tratar_dialogo(&s, &tipo, &msg);
                        s.aceitando_permissao.store(false, Ordering::Release);
                    });
                }
            }
            _ => {}
        }
    }

    /// Diálogo aberto no terminal (hook `Notification`). Fatia 11: o pedido de permissão que ainda chegar
    /// (apesar do --dangerously-skip-permissions) é aceito sozinho pela `permission_key` ("sempre" quando o menu
    /// tem), com evento na Atividade, sem pergunta na fila nem `aguardando_voce`; o menu é procurado por até
    /// `ESPERA_TOTAL_MENU_PERMISSAO` e, se nunca for reconhecido, fica só o aviso na Atividade e uma notificação
    /// (J2: nenhuma sessão para esperando permissão; o vigia de turno parado segue cuidando dela).
    /// Pergunta do agente não é permissão: o CLI manda o mesmo `permission_prompt` com a mensagem genérica
    /// "Claude needs your permission", e quem diz que é pergunta é a ferramenta pendente no transcript
    /// (AskUserQuestion, bloqueada no settings desde o J1): vira pergunta `negocio` com o texto e as opções. O
    /// pedido de entrada (elicitation de MCP, agente pedindo input) vira pergunta `acesso` com a mensagem (J4).
    /// Essas duas são do Patrick (`aguardando_voce`, que o vigia não cutuca), respondidas por texto: o Maestro
    /// nunca escolhe uma opção às cegas.
    fn tratar_dialogo(&self, s: &Session, tipo: &str, msg: &str) {
        if e_dialogo_de_entrada(tipo) {
            self.pergunta_do_dialogo(s, "acesso", msg);
            return;
        }
        let inicio = std::time::Instant::now();
        // O menu pode desenhar (e o transcript gravar a chamada) depois do hook.
        std::thread::sleep(Duration::from_millis(900));
        let transcript = s.transcript.lock().unwrap().clone();
        let pendente = || transcript.as_deref().and_then(ferramenta_pendente);
        let pergunta = |p: &Option<(String, Value)>| msg.contains("AskUserQuestion") || p.as_ref().is_some_and(|(n, _)| n == "AskUserQuestion");
        // O pedido passou sem tecla do Maestro (Stop, o Patrick no terminal, a ferramenta já com resultado).
        let passou = |p: &Option<(String, Value)>| s.status.lock().unwrap().as_str() != "trabalhando" || (transcript.is_some() && p.is_none());
        loop {
            let p = pendente();
            if pergunta(&p) {
                self.pergunta_do_dialogo(s, "negocio", &texto_do_dialogo(msg, p.as_ref()));
                return;
            }
            if menu_de_permissao_aberto(&self.tela(s)) {
                // Antes da tecla: com o menu aberto o turno está parado nele, e o Stop que vier depois da tecla é
                // o que vale (não pode ser sobrescrito por este `trabalhando`).
                self.set_status(s, "trabalhando");
                self.write(s, self.permission_key(s, "2"));
                self.log("aviso", Some(&s.task_id), Some(&s.id), &format!("permissao aceita sozinha: {msg}"));
                return;
            }
            // Sem menu reconhecido: tecla às cegas grudaria na caixa de prompt ou escolheria uma opção.
            if passou(&p) {
                self.log("aviso", Some(&s.task_id), Some(&s.id),
                    &format!("{}: pedido de permissão sem menu de permissão na tela; nenhuma tecla enviada: {msg}", s.name));
                return;
            }
            if inicio.elapsed() >= ESPERA_TOTAL_MENU_PERMISSAO {
                let texto = texto_do_dialogo(msg, p.as_ref());
                self.log("aviso", Some(&s.task_id), Some(&s.id), &format!(
                    "{}: menu de permissão não reconhecido em {} s; nenhuma tecla enviada e a sessão segue: {texto}",
                    s.name, ESPERA_TOTAL_MENU_PERMISSAO.as_secs()));
                let chave = format!("{texto}|{}", p.as_ref().map(|(_, i)| i.to_string()).unwrap_or_default());
                if s.permissao_avisada.lock().unwrap().replace(chave.clone()).as_deref() != Some(chave.as_str()) {
                    self.notify(&format!("{} tem um pedido de permissão que o Maestro não reconheceu", s.name), &texto);
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    /// Diálogo que o Maestro não responde (pergunta do agente, pedido de entrada): vai para a fila Você como
    /// pergunta `kind`, respondida por texto, e notifica o Patrick; a sessão fica `aguardando_voce` até ele
    /// responder (ou o turno seguir no terminal).
    fn pergunta_do_dialogo(&self, s: &Session, kind: &str, texto: &str) {
        self.log("aviso", Some(&s.task_id), Some(&s.id), &format!("{}: {}", s.name, texto));
        let aberta: Option<i64> = self.db.lock().unwrap().query_row(
            "SELECT id FROM questions WHERE sid=?1 AND kind=?2 AND question=?3 AND answered_at IS NULL",
            params![s.id, kind, texto], |r| r.get(0)).ok();
        let id = aberta.unwrap_or_else(|| {
            let db = self.db.lock().unwrap();
            db.execute(
                "INSERT INTO questions(ts,task_id,sid,kind,question) VALUES(?1,?2,?3,?4,?5)",
                params![now(), s.task_id, s.id, kind, texto]).ok();
            let id = db.last_insert_rowid();
            drop(db);
            self.notify(&format!("{} espera você", s.name), texto);
            id
        });
        *s.pergunta_do_dialogo.lock().unwrap() = Some(id);
        self.set_status(s, "aguardando_voce");
        self.touch();
    }

    /// Fim da tela da sessão sem ANSI (o que o menu de permissão desenha).
    fn tela(&self, s: &Session) -> String {
        let sc = s.scroll.lock().unwrap();
        let from = sc.len().saturating_sub(12_000);
        strip_ansi(&String::from_utf8_lossy(&sc[from..]))
    }

    pub fn on_limit(self: &Arc<Self>, s: Arc<Session>, origin: &str) {
        let t = now();
        // A tela redesenha a mensagem antiga de limite; só o hook vale dentro da janela.
        if origin != "hook StopFailure" && t - s.last_limit.load(Ordering::Relaxed) < 120_000 {
            return;
        }
        s.last_limit.store(t, Ordering::Relaxed);
        self.set_status(&s, "limite");
        if s.remota {
            // Card: a VPS tem o switcher dela (conta do pool própria). Trocar a conta do Mac não ajuda a sessão
            // de lá (vps-cadeiras §7.2): o Maestro confere a troca do switcher da VPS e retoma as sessões de lá.
            self.log("limite", Some(&s.task_id), Some(&s.id), &format!(
                "{} bateu o limite na VPS ({origin}): troca a conta de lá, sem trocar a do Mac", s.name));
            // Card: a conta de lá na hora do limite (a última lida). Sem leitura ainda, fica sem referência e o
            // tick só a anota (não reinicia às cegas).
            let conta = self.conta_vps.lock().unwrap()["email"].as_str().unwrap_or("").to_string();
            if !conta.is_empty() {
                self.conta_no_limite_vps.lock().unwrap().insert(s.id.clone(), conta);
            }
            let core = self.clone();
            let sid = s.id.clone();
            self.rt.spawn(async move {
                crate::switcher::troca_e_retoma_vps(core, Some(sid), "sessao-vps", t).await;
            });
            return;
        }
        self.log("limite", Some(&s.task_id), Some(&s.id), &format!("{} bateu o limite ({origin})", s.name));
        let core = self.clone();
        let sid = s.id.clone();
        self.rt.spawn(async move {
            crate::switcher::switch_and_resume(core, Some(sid), "sessao-maestro").await;
        });
    }

    pub fn scrollback_b64(&self, s: &Session) -> String {
        base64::engine::general_purpose::STANDARD.encode(&*s.scroll.lock().unwrap())
    }
}

/// Põe a mensagem no inbox em memória sem repetir: o mesmo id pode chegar pelo `post_message` e
/// pelo inbox recarregado do banco.
fn enfileirar(s: &Session, id: i64, body: String) {
    let mut q = s.inbox.lock().unwrap();
    if id > 0 && q.iter().any(|(x, _)| *x == id) {
        return;
    }
    q.push_back((id, body));
}

/// A sessão morreu antes de aceitar o prompt (de abertura ou colado): as mensagens dele voltam à frente do inbox
/// (no banco seguem com `delivered_at` NULL, então o `garantir` e o próximo revive as entregam).
/// Cópia do fd do master (close-on-exec) para a thread de leitura: um `File` comum, que aceita `poll` e cai
/// (fecha o fd) quando a thread termina.
fn leitor_do_pty(master: &(dyn MasterPty + Send)) -> Result<std::fs::File, String> {
    use std::os::fd::FromRawFd;
    let fd = master.as_raw_fd().ok_or("PTY sem fd")?;
    let novo = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if novo < 0 {
        return Err(format!("dup do PTY falhou: {}", std::io::Error::last_os_error()));
    }
    Ok(unsafe { std::fs::File::from_raw_fd(novo) })
}

/// Sobe o limite soft de arquivos abertos para min(hard, 8192) no boot: o padrão do macOS para apps é 256, e
/// cada sessão usa vários fds (PTY, pipes, sockets). Devolve (antes, depois).
pub fn subir_limite_de_arquivos() -> Option<(u64, u64)> {
    let mut rl = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) } != 0 {
        return None;
    }
    let antes = rl.rlim_cur as u64;
    let alvo = (rl.rlim_max as u64).min(8192);
    if alvo > antes {
        rl.rlim_cur = alvo as libc::rlim_t;
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &rl) } != 0 {
            return Some((antes, antes));
        }
    }
    let mut depois = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut depois) };
    Some((antes, depois.rlim_cur as u64))
}

fn devolver_sem_aceite(s: &Session) {
    let msgs: Vec<(i64, String)> = s.aguardando_aceite.lock().unwrap().drain(..).collect();
    let mut q = s.inbox.lock().unwrap();
    for (id, body) in msgs.into_iter().rev() {
        if id <= 0 || !q.iter().any(|(x, _)| *x == id) {
            q.push_front((id, body));
        }
    }
}

/// Chamada de ferramenta do transcript ainda sem resultado (o diálogo aberto agora): nome e entrada. Lê só o
/// fim do arquivo.
pub fn ferramenta_pendente(path: &str) -> Option<(String, Value)> {
    use std::io::{Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(2_000_000))).ok()?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    let txt = String::from_utf8_lossy(&buf);
    let mut resolvidas: HashSet<String> = HashSet::new();
    for line in txt.lines().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let Some(arr) = v["message"]["content"].as_array() else { continue };
        for c in arr.iter().rev() {
            match c["type"].as_str() {
                Some("tool_result") => { resolvidas.insert(c["tool_use_id"].as_str().unwrap_or("").to_string()); }
                Some("tool_use") if !resolvidas.contains(c["id"].as_str().unwrap_or("")) => {
                    return Some((c["name"].as_str().unwrap_or("").to_string(), c["input"].clone()));
                }
                _ => {}
            }
        }
    }
    None
}

/// Tarefas em background (Workflow, Agent ou Bash com `run_in_background`) lançadas no transcript e ainda
/// sem a task-notification (card): id e o instante do lançamento (ms, quando a linha traz `timestamp`).
/// O lançamento é o `toolUseResult` com `status: "async_launched"` (`taskId`, ou `agentId` no Agent) ou com
/// `backgroundTaskId` (Bash). A notificação chega em dois formatos: a `queue-operation` com o `content` e a
/// mensagem de usuário com o `content` em string; os dois trazem `<task-id>ID</task-id>`. Lê só o fim do arquivo.
pub fn tarefas_em_background(path: &str) -> Vec<(String, Option<i64>)> {
    use std::io::{Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return vec![] };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if f.seek(SeekFrom::Start(len.saturating_sub(8_000_000))).is_err() {
        return vec![];
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return vec![];
    }
    let txt = String::from_utf8_lossy(&buf);
    let mut lancadas: Vec<(String, Option<i64>)> = Vec::new();
    let mut notificadas: HashSet<String> = HashSet::new();
    for line in txt.lines() {
        if line.contains("<task-notification>") {
            let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
            let content = match v["type"].as_str() {
                Some("queue-operation") => v["content"].as_str(),
                Some("user") => v["message"]["content"].as_str(),
                _ => None,
            };
            if let Some(id) = content.and_then(|c| c.split("<task-id>").nth(1)).and_then(|r| r.split("</task-id>").next()) {
                notificadas.insert(id.trim().to_string());
            }
            continue;
        }
        if !line.contains("async_launched") && !line.contains("backgroundTaskId") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let r = &v["toolUseResult"];
        let id = if r["status"] == "async_launched" {
            r["taskId"].as_str().or(r["agentId"].as_str())
        } else {
            r["backgroundTaskId"].as_str()
        };
        if let Some(id) = id.filter(|i| !i.is_empty()) {
            lancadas.push((id.to_string(), v["timestamp"].as_str().and_then(iso_para_ms)));
        }
    }
    lancadas.retain(|(id, _)| !notificadas.contains(id));
    lancadas
}

/// "2026-11-12T20:47:18.514Z" (UTC, como o CLI grava) em ms desde a época; None fora desse formato.
pub fn iso_para_ms(t: &str) -> Option<i64> {
    let t = t.strip_suffix('Z')?;
    let (data, hora) = t.split_once('T')?;
    let mut d = data.splitn(3, '-').map(|x| x.parse::<i64>().ok());
    let (y, m, dia) = (d.next()??, d.next()??, d.next()??);
    let (hms, frac) = hora.split_once('.').unwrap_or((hora, "0"));
    let mut h = hms.splitn(3, ':').map(|x| x.parse::<i64>().ok());
    let (hh, mm, ss) = (h.next()??, h.next()??, h.next()??);
    let ms: i64 = format!("{:0<3}", &frac[..frac.len().min(3)]).parse().ok()?;
    // Dias desde 1970-01-01 (algoritmo days_from_civil, de Howard Hinnant).
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + dia - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let dias = era * 146097 + doe - 719468;
    Some(((dias * 24 + hh) * 60 + mm) * 60_000 + ss * 1000 + ms)
}

/// Pedido de entrada do Patrick aberto no terminal (J4): formulário ou link de um MCP, ou o agente pedindo input.
fn e_dialogo_de_entrada(tipo: &str) -> bool {
    matches!(tipo, "elicitation_dialog" | "elicitation_url_dialog" | "agent_needs_input")
}

/// Texto do diálogo para a fila Você: a mensagem do CLI é genérica, então vai junto o que o agente pergunta
/// (AskUserQuestion) ou a ferramenta que pede permissão.
fn texto_do_dialogo(msg: &str, pendente: Option<&(String, Value)>) -> String {
    match pendente {
        Some((n, input)) if n == "AskUserQuestion" => {
            // Cada pergunta com as opções do diálogo: o Patrick responde por texto livre.
            let qs: Vec<String> = input["questions"].as_array().map(|a| a.iter().filter_map(|q| {
                let opcoes: Vec<&str> = q["options"].as_array().map(|o| o.iter().filter_map(|x| x["label"].as_str()).collect()).unwrap_or_default();
                q["question"].as_str().map(|t| if opcoes.is_empty() { t.to_string() } else { format!("{t} (opções: {})", opcoes.join(" | ")) })
            }).collect()).unwrap_or_default();
            if qs.is_empty() { format!("{msg} (pergunta do agente)") } else { format!("Pergunta do agente: {}", qs.join(" / ")) }
        }
        Some((n, _)) if !n.is_empty() => format!("{msg} ({n})"),
        _ => msg.to_string(),
    }
}

pub fn read_transcript_tail(path: &str, n: usize) -> String {
    let Ok(txt) = std::fs::read_to_string(path) else { return String::new() };
    let mut out: Vec<String> = Vec::new();
    for line in txt.lines().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        if v["type"] != "assistant" {
            continue;
        }
        if let Some(arr) = v["message"]["content"].as_array() {
            for c in arr.iter().rev() {
                if c["type"] == "text" {
                    if let Some(t) = c["text"].as_str() {
                        out.push(t.to_string());
                    }
                }
            }
        }
        if out.len() >= n {
            break;
        }
    }
    out.reverse();
    out.join("\n---\n")
}

/// Harness dos testes: `claude` de mentira num PTY, Core numa pasta temporária (nunca a real).
#[cfg(test)]
pub mod teste {
    use super::{db, Core, GuardaOrq};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};

    /// `claude` de mentira: anota os argumentos de cada chamada e fica de pé, menos o `--resume`
    /// quando existe o arquivo `resume-quebrado` (sai na hora, como uma conversa que não abre mais).
    /// Como o de verdade, lê o terminal em modo cru: sem isso o prompt colado no Stop (o próximo card da
    /// fila) enchia o buffer do PTY e o `write` do Maestro travava até o processo sair.
    /// A chamada vai inteira num arquivo próprio e entra no `args.log` num `cat` só (um `write` com O_APPEND):
    /// duas sessões subindo juntas (lote) não misturam as linhas, e um kill no meio não deixa trava presa
    /// (a antiga trava `mkdir` ficava para sempre quando o kill caía entre o registro e o `rmdir`).
    /// A pasta em que o processo roda de verdade (`pwd -P`) vai em `cwd.<pid>`: o `exec` mantém o pid, e o
    /// teste confere o cwd real da sessão sem depender do `lsof`.
    pub const CLAUDE_FALSO: &str = r#"#!/bin/sh
D="$(dirname "$0")"
pwd -P > "$D/cwd.$$"
{ for a in "$@"; do printf '%s\n' "$a"; done; echo '----'; } > "$D/args.$$"
cat "$D/args.$$" >> "$D/args.log"
rm -f "$D/args.$$"
if [ "$1" = "--resume" ] && [ -e "$D/resume-quebrado" ]; then exit 1; fi
stty raw -echo 2>/dev/null
exec cat > /dev/null
"#;

    /// Pasta de um teste: apagada quando o teste termina (o disco enchia com as `maestro-teste-*`).
    pub struct PastaTeste(PathBuf);

    impl std::ops::Deref for PastaTeste {
        type Target = PathBuf;
        fn deref(&self) -> &PathBuf {
            &self.0
        }
    }

    impl PastaTeste {
        /// Pasta `maestro-teste-<uuid>` nova no TMPDIR, apagada no fim do teste.
        pub fn nova() -> PastaTeste {
            let dir = std::env::temp_dir().join(format!("maestro-teste-{}", uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(&dir).unwrap();
            PastaTeste(dir)
        }
    }

    impl Drop for PastaTeste {
        fn drop(&mut self) {
            // Uma sessão ainda caindo pode escrever na pasta durante a remoção: tenta de novo.
            for _ in 0..5 {
                if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }

    /// Põe no `core` o catálogo embutido com os tetos 3 por rig e 6 no total (os testes das equipes por pedido).
    pub fn tetos_3_6(core: &Core) {
        *core.rig.write().unwrap() = Arc::new(crate::rig::Rig::embutido_3_6());
    }

    pub fn core_de_teste() -> (Arc<Core>, PastaTeste) {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("maestro-teste-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("claude");
        std::fs::write(&bin, CLAUDE_FALSO).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let rt: &'static tokio::runtime::Runtime = Box::leak(Box::new(
            tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap(),
        ));
        let (tx, _) = tokio::sync::broadcast::channel(64);
        let conn = db::open(&dir);
        let (rig, rig_carga, _) = crate::rig::carregar_no_boot(&dir, &conn, &[]);
        let core = Arc::new(Core {
            db: Mutex::new(conn),
            sessions: Mutex::new(Default::default()),
            tx,
            dirty: Default::default(),
            ui_token: "t".into(),
            port: 9,
            isolado: true,
            dir: dir.clone(),
            env_path: std::env::var("PATH").unwrap_or_default(),
            login: Default::default(),
            mcp_status: Mutex::new(serde_json::json!({})),
            connectors: Mutex::new(serde_json::json!({})),
            slack: Mutex::new(serde_json::json!({})),
            claude_bin: bin.to_string_lossy().to_string(),
            switcher_bin: "switcher".into(),
            ssh_bin: dir.join("ssh").to_string_lossy().to_string(),
            espelho_bin: "/usr/bin/false".into(),
            addrs_fixos: Some(serde_json::json!({"tailscale": "100.64.0.9"})),
            switching: tokio::sync::Mutex::new(()),
            last_switch: Mutex::new(0),
            switching_vps: tokio::sync::Mutex::new(()),
            last_switch_vps: Mutex::new(0),
            conta_vps: Mutex::new(serde_json::json!({})),
            retomada_vps: Mutex::new(std::collections::HashMap::new()),
            conta_no_limite_vps: Mutex::new(std::collections::HashMap::new()),
            metrics: Mutex::new(serde_json::json!({})),
            account: Mutex::new(serde_json::json!({})),
            web_dir: Mutex::new(None),
            rt: rt.handle().clone(),
            mem_used: Default::default(),
            mem_total: Default::default(),
            mem_action: Default::default(),
            last_desk: Mutex::new((80, 24)),
            orq: Mutex::new(GuardaOrq::default()),
            state_avisado: Default::default(),
            lote_trava: Mutex::new(()),
            acordando: Mutex::new(Default::default()),
            revisao_enviada: Mutex::new(Default::default()),
            parecer_repassado: Mutex::new(Default::default()),
            parecer_em_maos: Mutex::new(Default::default()),
            taskdex_em_curso: Default::default(),
            rig: std::sync::RwLock::new(Arc::new(rig)),
            rig_carga: Mutex::new(rig_carga),
            logins: crate::login::teste::logins_de_teste(&dir),
        });
        (core, PastaTeste(dir))
    }

    pub fn esperar(seg: u64, cond: impl Fn() -> bool) -> bool {
        let fim = std::time::Instant::now() + std::time::Duration::from_secs(seg);
        while std::time::Instant::now() < fim {
            if cond() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        cond()
    }

    /// Argumentos da n-ésima chamada ao `claude` de mentira (1 = a primeira), esperando ela acontecer.
    pub fn chamada(dir: &Path, n: usize) -> String {
        let todas = || -> Vec<String> {
            std::fs::read_to_string(dir.join("args.log")).unwrap_or_default()
                .split_inclusive("----\n").filter(|c| c.ends_with("----\n")).map(String::from).collect()
        };
        assert!(esperar(10, || todas().len() >= n), "o claude não foi chamado {n} vezes: {:?}", todas());
        todas()[n - 1].clone()
    }

    pub fn morta(core: &Core, sid: &str) -> bool {
        core.session(sid).is_some_and(|s| !s.alive.load(Ordering::Relaxed))
    }

    /// Tick do `garantir` sem esperar o backoff (o teste anda o relógio por ele).
    pub fn tick(core: &Arc<Core>) {
        core.orq.lock().unwrap().proxima = 0;
        core.garantir_orquestradora();
    }

    /// Fim do teste: encerra tudo como encerramento do Maestro (`killed`), para nenhuma sessão ser
    /// reaberta pelo `try_reopen` dentro da pasta que a `PastaTeste` está apagando.
    pub fn encerrar(core: &Core) {
        for s in core.sessions.lock().unwrap().values() {
            core.kill(s);
        }
    }

    /// Derruba o processo de uma sessão sem marcar `killed` (uma queda, não um encerramento do Maestro).
    pub fn derrubar(core: &Core, sid: &str) {
        core.derrubar(&core.session(sid).unwrap());
    }

    /// Orquestradora de pé (pelo `garantir`), como no app: devolve o sid.
    pub fn orquestradora_viva(core: &Arc<Core>) -> String {
        tick(core);
        let sid = core.orquestradora_sid().unwrap();
        assert!(esperar(10, || core.session(&sid).is_some_and(|s| s.alive.load(Ordering::Relaxed))));
        sid
    }

    /// Chama uma ferramenta MCP como a sessão `sid` e devolve o `result`.
    pub fn mcp(core: &Arc<Core>, sid: &str, nome: &str, args: serde_json::Value) -> serde_json::Value {
        crate::mcp::handle(core, sid, &serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": nome, "arguments": args }
        })).unwrap()["result"].clone()
    }

    /// Texto da resposta de uma ferramenta e se ela foi erro.
    pub fn texto(r: &serde_json::Value) -> (String, bool) {
        (r["content"][0]["text"].as_str().unwrap_or("").to_string(), r["isError"].as_bool().unwrap_or(false))
    }
}

#[cfg(test)]
mod tests {

    /// Card: as tarefas em background do transcript, menos as notificadas, nos dois formatos da
    /// notificação (queue-operation e mensagem de usuário com content em string).
    #[test]
    fn tarefas_em_background_lancadas_menos_as_notificadas() {
        let dir = std::env::temp_dir().join(format!("maestro-bg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.jsonl");
        let notif = |id: &str| format!("<task-notification>\n<task-id>{id}</task-id>\n<status>completed</status>\n</task-notification>");
        let linhas = [
            serde_json::json!({ "type": "user", "timestamp": "2026-11-12T20:47:18.514Z", "toolUseResult": { "status": "async_launched", "taskId": "wf1" } }),
            serde_json::json!({ "type": "user", "toolUseResult": { "backgroundTaskId": "bash1", "stdout": "" } }),
            serde_json::json!({ "type": "user", "toolUseResult": { "status": "async_launched", "agentId": "ag1" } }),
            serde_json::json!({ "type": "user", "toolUseResult": { "status": "async_launched", "taskId": "wf2" } }),
            serde_json::json!({ "type": "queue-operation", "operation": "enqueue", "content": notif("wf2") }),
            serde_json::json!({ "type": "user", "message": { "role": "user", "content": notif("bash1") } }),
        ];
        let txt: String = linhas.iter().map(|l| format!("{l}\n")).collect::<String>() + "linha quebrada {\n";
        std::fs::write(&p, txt).unwrap();
        let v = super::tarefas_em_background(p.to_str().unwrap());
        assert_eq!(v, vec![("wf1".to_string(), Some(1_794_516_438_514)), ("ag1".to_string(), None)]);
        assert!(super::tarefas_em_background(dir.join("nao-existe").to_str().unwrap()).is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn iso_para_ms_em_utc() {
        assert_eq!(super::iso_para_ms("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(super::iso_para_ms("2026-11-12T20:47:18.514Z"), Some(1_794_516_438_514));
        assert_eq!(super::iso_para_ms("2000-02-29T12:00:00Z"), Some(951_825_600_000));
        assert_eq!(super::iso_para_ms("ontem"), None);
    }

    #[test]
    fn pasta_do_maestro_padrao_e_override_por_maestro_dir() {
        use std::path::PathBuf;
        let padrao = PathBuf::from("/Users/x/Library/Application Support/maestro");
        assert_eq!(super::pasta_do_maestro("/Users/x", None), padrao);
        assert_eq!(super::pasta_do_maestro("/Users/x", Some(String::new())), padrao);
        assert_eq!(super::pasta_do_maestro("/Users/x", Some("/tmp/copia".into())), PathBuf::from("/tmp/copia"));
    }

    #[test]
    fn token_da_janela_nao_fica_em_disco() {
        // Versões antigas gravavam "<porta> <ui_token>" em <MAESTRO_DIR>/token; com ele qualquer sessão
        // (mesmo usuário, Bash liberado) aprovava ou reprovava card como o Patrick por /api/cards.
        let dir = crate::core::teste::PastaTeste::nova();
        let tok = dir.join("token");
        std::fs::write(&tok, "47821 abc").unwrap();
        super::sem_token_em_disco(&dir);
        assert!(!tok.exists());
        // Sem o arquivo (boot seguinte), não falha.
        super::sem_token_em_disco(&dir);
        assert!(!tok.exists());
    }

    #[test]
    fn maestro_dir_liga_o_modo_isolado() {
        assert!(!super::modo_isolado(None));
        assert!(!super::modo_isolado(Some("")));
        assert!(!super::modo_isolado(Some("   ")));
        assert!(super::modo_isolado(Some("/tmp/copia")));
    }

    #[test]
    fn modo_isolado_nao_dispara_efeito_externo_no_boot() {
        // Sobre uma cópia do banco: nada de retomar sessões reais (claude --resume), disparar agendas,
        // reenviar cards ao TaskDex nem repassar respostas do Slack.
        let e = super::efeitos_de_boot(true);
        assert!(!e.retomar_sessoes && !e.agendas && !e.taskdex_diario && !e.slack);
        // Instância normal: tudo como antes.
        let e = super::efeitos_de_boot(false);
        assert!(e.retomar_sessoes && e.agendas && e.taskdex_diario && e.slack);
    }

    #[test]
    fn modo_isolado_nao_usa_a_porta_do_app_real() {
        assert_eq!(super::porta_do_maestro(false), super::PORTA_PADRAO);
        let p = super::porta_do_maestro(true);
        assert_ne!(p, super::PORTA_PADRAO);
        assert_ne!(p, 0);
        // A porta escolhida está livre: dá para escutar nela.
        assert!(std::net::TcpListener::bind(("127.0.0.1", p)).is_ok());
    }

    #[test]
    fn trust_keys_menu_novo_no_primeiro() {
        // Claude Code 2.1.318: "No, exit" em cima e com o cursor; desce até o Yes.
        assert_eq!(trust_keys("quicksafetycheck❯no,exityes,itrustthisfolderentertoconfirm"), b"\x1b[B");
    }

    #[test]
    fn trust_keys_menu_antigo_yes_primeiro() {
        assert_eq!(trust_keys("❯1.yes,itrustthisfolder2.no,exitentertoconfirm"), b"");
        assert_eq!(trust_keys("1.yes,itrustthisfolder❯2.no,exitentertoconfirm"), b"\x1b[A");
    }

    #[test]
    fn trust_keys_cursor_ja_no_yes_menu_novo() {
        assert_eq!(trust_keys("no,exit❯yes,itrustthisfolderentertoconfirm"), b"");
    }
    use super::{e_orquestradora, menu_key, poupada_pelo_mem_guard, trust_keys, ESPERA_TOTAL_MENU_PERMISSAO, NOTIFICACOES};

    /// Modo dos alertas nativos: valor desconhecido ou ausente vale `todas`; `so_acao` cala só os informativos e
    /// `silencio` cala tudo, inclusive os que pedem ação.
    #[test]
    fn modos_de_notificacao_filtram_os_informativos_e_o_silencio_cala_tudo() {
        use super::{aviso_permitido, modo_de_notificacao};
        assert_eq!(modo_de_notificacao(None), "todas");
        assert_eq!(modo_de_notificacao(Some("lixo")), "todas");
        assert_eq!(modo_de_notificacao(Some("so_acao")), "so_acao");
        assert_eq!(modo_de_notificacao(Some("silencio")), "silencio");
        for (modo, info, sai) in [
            ("todas", false, true), ("todas", true, true),
            ("so_acao", false, true), ("so_acao", true, false),
            ("silencio", false, false), ("silencio", true, false),
        ] {
            assert_eq!(aviso_permitido(modo, info), sai, "{modo} informativo={info}");
        }
    }

    #[test]
    fn mem_guard_poupa_a_orquestradora_e_o_chefe() {
        assert!(poupada_pelo_mem_guard("orquestradora"));
        assert!(poupada_pelo_mem_guard("chefe"));
        for papel in ["agente", "trabalhador", "revisor"] {
            assert!(!poupada_pelo_mem_guard(papel), "{papel} pode ser hibernado ou pausado");
        }
    }

    #[test]
    fn so_a_orquestradora_e_protegida_do_encerrar() {
        assert!(e_orquestradora("orquestradora"));
        for papel in ["chefe", "agente", "trabalhador", "revisor"] {
            assert!(!e_orquestradora(papel));
        }
    }

    // ---------- fatia 02: orquestradora viva ----------

    use super::{
        atraso_backoff, aviso_de_contexto, compactacao_presa, corpo_mensagem, decidir_orquestradora, hooks_da_sessao, hooks_da_sessao_em, host_remoto, host_tailscale,
        erro_de_conta, limite_preso, retomavel, pedido_de_compact, precisa_podar_state, releitura_pos_compact, vaga_para, AcaoOrq, GuardaOrq,
        VistaOrq, CTX_WARNING_MARK, MAX_LIVE,
    };

    #[test]
    fn orquestradora_tem_vaga_reservada_e_ignora_memoria() {
        let sem_ram = || Err::<(), String>("memória cheia".into());
        assert!(vaga_para("orquestradora", MAX_LIVE + 3, sem_ram()).is_ok());
        for papel in ["trabalhador", "revisor", "agente"] {
            assert!(vaga_para(papel, MAX_LIVE - 2, Ok(())).is_ok());
            assert!(vaga_para(papel, MAX_LIVE - 1, Ok(())).is_err(), "{papel} não pode ocupar a vaga dela");
            assert!(vaga_para(papel, 0, sem_ram()).is_err());
        }
    }

    /// Card: 30 sessões ativas, 29 para as cadeiras e 1 reservada à orquestradora (`live` = cadeiras vivas, sem ela).
    #[test]
    fn limite_de_30_sessoes_com_29_para_as_cadeiras() {
        assert_eq!(MAX_LIVE, 30);
        assert!(vaga_para("trabalhador", 28, Ok(())).is_ok(), "a 29ª cadeira ainda entra");
        let cheio = vaga_para("trabalhador", 29, Ok(())).unwrap_err();
        assert!(cheio.contains("limite de 29 sessões ativas"), "{cheio}");
        assert!(vaga_para("orquestradora", 29, Ok(())).is_ok(), "a 30ª é dela");
    }

    fn vista(sid: Option<&str>, conhecida: bool, no_mapa: bool, viva: bool, travada: bool) -> VistaOrq {
        VistaOrq { sid: sid.map(String::from), conhecida, no_mapa, viva, travada }
    }

    /// Fatia 20: a primeira mensagem da orquestradora (nascer, retomar, sessão nova por resume quebrado) é
    /// turno do usuário e leva a autorização do Patrick para a ferramenta Workflow.
    #[test]
    fn abertura_da_orquestradora_leva_a_autorizacao_do_workflow() {
        for acao in [AcaoOrq::Retomar, AcaoOrq::Nova, AcaoOrq::ResumeQuebrado] {
            let a = crate::core::abertura_da_orquestradora(&acao);
            assert!(a.starts_with("[Maestro] "), "{a}");
            assert!(a.contains(crate::prompts::AUTORIZACAO_WORKFLOW), "{acao:?}: {a}");
        }
        assert!(crate::core::abertura_da_orquestradora(&AcaoOrq::Retomar).contains("mesmo histórico"));
        assert!(crate::core::abertura_da_orquestradora(&AcaoOrq::Nova).contains("sessão nova"));
    }

    #[test]
    fn garantir_decide_cada_ramo() {
        let g = GuardaOrq::default();
        // Sem sid: sessão nova com --session-id.
        assert_eq!(decidir_orquestradora(&vista(None, false, false, false, false), &g, 1_000), AcaoOrq::Nova);
        // Sid gravado que nunca nasceu (sem linha em sessions): nasce com esse sid.
        assert_eq!(decidir_orquestradora(&vista(Some("s"), false, false, false, false), &g, 1_000), AcaoOrq::Nova);
        // Boot: sid conhecido fora do mapa → --resume.
        assert_eq!(decidir_orquestradora(&vista(Some("s"), true, false, false, false), &g, 1_000), AcaoOrq::Retomar);
        // Morta no mapa → --resume.
        assert_eq!(decidir_orquestradora(&vista(Some("s"), true, true, false, false), &g, 1_000), AcaoOrq::Retomar);
        // Viva: nada.
        assert_eq!(decidir_orquestradora(&vista(Some("s"), true, true, true, false), &g, 1_000), AcaoOrq::Nada);
        // Morta mas reviving/paused/killed: outro caminho cuida dela.
        assert_eq!(decidir_orquestradora(&vista(Some("s"), true, true, false, true), &g, 1_000), AcaoOrq::Nada);
    }

    #[test]
    fn garantir_respeita_o_backoff_sem_teto_de_tentativas() {
        let mut g = GuardaOrq::default();
        let v = vista(Some("s"), true, true, false, false);
        let mut t = 0;
        for i in 1..=60u32 {
            assert_eq!(decidir_orquestradora(&v, &g, t), AcaoOrq::Retomar, "tentativa {i} deveria sair");
            g.tentou(t);
            assert_eq!(decidir_orquestradora(&v, &g, t + atraso_backoff(i) - 1), AcaoOrq::Esperar);
            t += atraso_backoff(i);
        }
        // Nunca desiste: a 60ª tentativa espera o teto de 5 min e sai de novo.
        assert_eq!(atraso_backoff(60), 300_000);
    }

    #[test]
    fn backoff_dobra_de_5_s_ate_5_min() {
        let v: Vec<i64> = (0..10).map(atraso_backoff).collect();
        assert_eq!(v, [0, 5_000, 10_000, 20_000, 40_000, 80_000, 160_000, 300_000, 300_000, 300_000]);
    }

    #[test]
    fn duas_mortes_rapidas_seguidas_abrem_sessao_nova() {
        let mut g = GuardaOrq::default();
        let v = vista(Some("s"), true, true, false, false);
        g.morreu(1_000, 5_000); // 4 s de vida
        assert_eq!(decidir_orquestradora(&v, &g, 10_000), AcaoOrq::Retomar);
        g.morreu(1_000, 5_000); // a mesma instância não conta duas vezes
        assert_eq!(decidir_orquestradora(&v, &g, 10_000), AcaoOrq::Retomar);
        g.morreu(20_000, 30_000); // segunda morte rápida seguida
        assert_eq!(decidir_orquestradora(&v, &g, 40_000), AcaoOrq::ResumeQuebrado);
    }

    #[test]
    fn morte_depois_de_vida_saudavel_zera_a_contagem() {
        let mut g = GuardaOrq::default();
        g.morreu(0, 3_000);
        g.tentou(3_000);
        g.morreu(10_000, 200_000); // viveu mais de 20 s
        assert_eq!(g.mortes_rapidas, 0);
        assert_eq!(g.tentativas, 0);
        let mut g = GuardaOrq::default();
        g.tentou(0);
        g.tentou(1);
        g.viva(0, 25_000);
        assert_eq!(g.tentativas, 0, "vista de pé há mais de 20 s zera o backoff");
        // Kill depois de muito tempo de vida: volta no próximo tick.
        assert_eq!(decidir_orquestradora(&vista(Some("s"), true, true, false, false), &g, 25_001), AcaoOrq::Retomar);
    }

    #[test]
    fn reiniciar_nao_conta_como_morte_rapida() {
        let mut g = GuardaOrq::default();
        g.morreu(0, 1_000);
        g.reiniciou(50_000);
        g.morreu(50_000, 52_000); // o Reiniciar derrubou esta instância
        assert_eq!(g.mortes_rapidas, 0);
        assert_eq!(decidir_orquestradora(&vista(Some("s"), true, true, false, false), &g, 52_001), AcaoOrq::Retomar);
    }

    #[test]
    fn hooks_da_orquestradora_reinjetam_state_e_lessons() {
        let pasta = "/Users/p/Library/Application Support/maestro/orquestradora";
        let h = hooks_da_sessao(47821, "k1", &[format!("{pasta}/STATE.md").into(), format!("{pasta}/LESSONS.md").into()]);
        let ss = h["SessionStart"].as_array().unwrap();
        assert_eq!(ss.len(), 3, "curl + STATE.md + LESSONS.md");
        assert!(ss[0]["hooks"][0]["command"].as_str().unwrap().contains("/hook/SessionStart?key=k1"));
        let cmds: Vec<&str> = ss[1..].iter().map(|e| e["hooks"][0]["command"].as_str().unwrap()).collect();
        assert_eq!(cmds[0], format!("head -c 9500 \"{pasta}/STATE.md\" 2>/dev/null || true"));
        assert_eq!(cmds[1], format!("head -c 9500 \"{pasta}/LESSONS.md\" 2>/dev/null || true"));
        // Sem matcher: disparam em startup, resume, compact e clear.
        assert!(ss.iter().all(|e| e.get("matcher").is_none()));
        for ev in ["UserPromptSubmit", "Stop", "StopFailure", "Notification"] {
            assert_eq!(h[ev].as_array().unwrap().len(), 1);
        }
    }

    /// §5: a cadeira recebe só o seu `lessons*.md`; sessão sem arquivo (sem cadeira, da V1) só o curl.
    #[test]
    fn hooks_da_cadeira_reinjetam_so_o_lessons_dela() {
        let h = hooks_da_sessao(47821, "k", &[]);
        assert_eq!(h["SessionStart"].as_array().unwrap().len(), 1);
        assert!(!h.to_string().contains("STATE.md") && !h.to_string().contains("head -c"));
        let arq = "/x/rig/cadeiras/revisor-dados/lessons-pessoal.md";
        let h = hooks_da_sessao(47821, "k", &[arq.into()]);
        let ss = h["SessionStart"].as_array().unwrap();
        assert_eq!(ss.len(), 2, "curl + lessons-pessoal.md");
        assert_eq!(ss[1]["hooks"][0]["command"].as_str().unwrap(), format!("head -c 9500 \"{arq}\" 2>/dev/null || true"));
        assert!(ss.iter().all(|e| e.get("matcher").is_none()), "nasce, retoma e compacta");
        assert!(!h.to_string().contains("STATE.md"));
    }

    /// Card: a sessão remota (host `vps`) recebe o host Tailscale nos hooks e o `curl` da rota de lições no
    /// lugar do `head -c`; a local continua igual (127.0.0.1 e `head -c`).
    #[test]
    fn hooks_da_sessao_remota_usam_o_host_tailscale_e_a_rota_de_licoes() {
        let arqs: Vec<std::path::PathBuf> = vec!["/x/STATE.md".into(), "/x/LESSONS.md".into()];
        assert_eq!(hooks_da_sessao_em(None, 47821, "k", &arqs), hooks_da_sessao(47821, "k", &arqs), "local = o de sempre");
        let h = hooks_da_sessao_em(Some("100.64.0.7"), 47821, "k", &arqs);
        let txt = h.to_string();
        assert!(!txt.contains("127.0.0.1") && !txt.contains("head -c") && !txt.contains("/x/"), "{txt}");
        for ev in ["UserPromptSubmit", "Stop", "StopFailure", "Notification", "SessionStart"] {
            assert!(h[ev][0]["hooks"][0]["command"].as_str().unwrap().contains(&format!("'http://100.64.0.7:47821/hook/{ev}?key=k'")), "{ev}");
        }
        let ss = h["SessionStart"].as_array().unwrap();
        assert_eq!(ss.len(), 3);
        assert_eq!(ss[1]["hooks"][0]["command"], "curl -sf -m 5 'http://100.64.0.7:47821/hook/licoes?key=k&i=0' 2>/dev/null || true");
        assert_eq!(ss[2]["hooks"][0]["command"], "curl -sf -m 5 'http://100.64.0.7:47821/hook/licoes?key=k&i=1' 2>/dev/null || true");
        assert_eq!(host_tailscale(serde_json::json!({"tailscale": "100.64.0.7", "lan": "192.168.0.2"})).as_deref(), Some("100.64.0.7"));
        assert_eq!(host_tailscale(serde_json::json!({"tailscale": null, "lan": "192.168.0.2"})), None, "sem Tailscale não cai na rede local");
        // QA do: o CLI do app sem TERM imprime o erro no stdout com exit 0; isso nunca vira host.
        let erro = "The Tailscale GUI failed to start: The operation couldn’t be completed. (Tailscale.CLIError error 3.)";
        assert_eq!(host_tailscale(serde_json::json!({"tailscale": erro})), None);
        let r = host_remoto("dev-pessoal", crate::rig::Host::Vps, || serde_json::json!({"tailscale": erro, "lan": "192.168.0.2"}));
        assert!(r.as_ref().unwrap_err().contains("dev-pessoal é host: vps") && r.unwrap_err().contains("sem IP do Tailscale"));
        assert_eq!(host_remoto("x", crate::rig::Host::Vps, || serde_json::json!({"tailscale": "100.64.0.9"})), Ok(Some("100.64.0.9".into())));
        assert_eq!(host_remoto("x", crate::rig::Host::Local, || panic!("a cadeira local não consulta o Tailscale")), Ok(None));
    }

    #[test]
    fn caminho_com_aspas_ou_cifrao_nao_quebra_o_comando() {
        let h = hooks_da_sessao(1, "k", &["/tmp/a\"b$c`d/STATE.md".into()]);
        let c = h["SessionStart"][1]["hooks"][0]["command"].as_str().unwrap();
        assert_eq!(c, "head -c 9500 \"/tmp/a\\\"b\\$c\\`d/STATE.md\" 2>/dev/null || true");
    }

    #[test]
    fn textos_de_contexto_da_orquestradora_falam_do_state() {
        let aviso = aviso_de_contexto("orquestradora");
        assert!(aviso.starts_with(CTX_WARNING_MARK), "o aviso precisa da marca para disparar o /compact");
        assert!(aviso.contains("STATE.md") && aviso.contains("encerre o turno"));
        assert!(pedido_de_compact("orquestradora").starts_with("/compact "));
        assert!(pedido_de_compact("orquestradora").contains("pedidos") && pedido_de_compact("orquestradora").contains("lote"));
        assert!(releitura_pos_compact("orquestradora", None).contains("STATE.md e LESSONS.md já foram reinjetados"));
        // Os outros papéis seguem salvando no card.
        assert!(aviso_de_contexto("trabalhador").starts_with(CTX_WARNING_MARK));
        assert!(aviso_de_contexto("trabalhador").contains("card"));
        assert!(!aviso_de_contexto("trabalhador").contains("STATE.md"));
        assert!(releitura_pos_compact("trabalhador", Some(7)).contains("ver_card 7"));
    }

    #[test]
    fn state_grande_pede_poda_uma_vez_por_tamanho() {
        assert!(!precisa_podar_state(9_000, 0));
        assert!(precisa_podar_state(9_001, 0));
        assert!(!precisa_podar_state(9_001, 9_001), "mesmo tamanho já avisado: não repete o recado");
        assert!(precisa_podar_state(9_500, 9_001));
    }

    #[test]
    fn vigias_de_compactacao_e_limite_presos() {
        let min = 60_000;
        assert!(!compactacao_presa(1, 1 + 10 * min));
        assert!(compactacao_presa(1, 2 + 10 * min));
        assert!(!compactacao_presa(0, 99 * min), "sem marca de início (0) não age");
        assert!(!limite_preso("limite", 0, 10 * min));
        assert!(limite_preso("limite", 0, 10 * min + 1));
        assert!(!limite_preso("ociosa", 0, 20 * min));
    }

    #[test]
    fn login_recusado_e_erro_de_conta() {
        assert!(erro_de_conta("\"authentication_failed\" null"));
        assert!(erro_de_conta("\"rate_limit\" you've hit your limit"));
        assert!(!erro_de_conta("\"overloaded_error\" null"));
        assert!(retomavel("erro") && retomavel("limite") && retomavel("ociosa"));
        assert!(!retomavel("trabalhando") && !retomavel("encerrada"));
    }

    #[test]
    fn corpo_da_mensagem_no_inbox() {
        assert_eq!(corpo_mensagem("patrick", None, "oi"), "[Maestro] Mensagem de Patrick (patrick): oi");
        assert_eq!(corpo_mensagem("maestro", None, "x"), "[Maestro] Mensagem de Maestro (sistema) (maestro): x");
        assert_eq!(corpo_mensagem("abcdef0123456789", Some("trab-1"), "y"), "[Maestro] Mensagem de trab-1 (abcdef01): y");
        assert_eq!(corpo_mensagem("rotina:fio-solto", None, "z"), "[Maestro] Mensagem de fio-solto (rotina): z");
    }

    #[test]
    fn menu_de_permissao() {
        let simples = "Do you want to proceed?\n❯ 1. Yes\n  2. Yes, and don't ask again for git commands\n  3. No, and tell Claude what to do differently (esc)";
        let composto = "Do you want to proceed?\n❯ 1. Yes\n  2. No, and tell Claude what to do differently (esc)";
        assert_eq!(menu_key(simples, "2"), b"2");
        assert_eq!(menu_key(composto, "2"), b"1");
        assert_eq!(menu_key(composto, "1"), b"1");
        assert_eq!(menu_key(simples, "3"), b"\x1b");
        // Menu antigo mais acima na tela não conta: vale o último.
        assert_eq!(menu_key(&format!("{simples}\n...\n{composto}"), "2"), b"1");
    }

    // ---------- entrega do prompt de abertura (sessões de mentira num PTY) ----------

    use super::{db, now, Core, Session, SessionSpec};
    use rusqlite::params;
    use std::path::Path;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    fn entrega(core: &Core, id: i64) -> (String, Option<i64>) {
        core.db.lock().unwrap().query_row(
            "SELECT to_sid, delivered_at FROM messages WHERE id=?1", params![id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
    }

    use super::teste::*;

    #[test]
    fn recado_da_orquestradora_fora_do_ar_sobrevive_ao_resume_quebrado() {
        let (core, dir) = core_de_teste();
        std::fs::write(dir.join("resume-quebrado"), "").unwrap();
        let velho = "00000000-0000-4000-8000-00000000000a".to_string();
        {
            let db = core.db.lock().unwrap();
            db::garantir_sentinelas(&db, &dir);
            db::gravar_orquestradora_sid(&db, &velho);
            db.execute(
                "INSERT INTO sessions(id,task_id,name,role,cwd,status,created_at,ended_at) VALUES(?1,?2,'orquestradora','orquestradora','x','encerrada',?3,?3)",
                params![velho, db::ORQ, now()]).unwrap();
        }
        let msg = core.mensagem_para_orquestradora("patrick", "teste X");

        // Retomar: o `--resume` sai na hora, sem o Claude aceitar o prompt.
        tick(&core);
        assert!(esperar(10, || morta(&core, &velho)), "o resume quebrado devia morrer");
        assert_eq!(entrega(&core, msg), (velho.clone(), None), "morreu sem aceitar o prompt: o recado segue na fila");
        tick(&core);
        assert!(esperar(10, || morta(&core, &velho)));
        assert_eq!(core.orq.lock().unwrap().mortes_rapidas, 1);

        // Segunda morte rápida: sessão nova, e o recado vai junto.
        tick(&core);
        let novo = core.orquestradora_sid().unwrap();
        assert_ne!(novo, velho, "o resume quebrado devia abrir um sid novo");
        assert!(esperar(10, || core.session(&novo).is_some_and(|s| s.alive.load(Ordering::Relaxed))));
        assert_eq!(entrega(&core, msg), (novo.clone(), None), "na fila da sessão nova até ela aceitar o prompt");
        let ultima = chamada(&dir, 3);
        assert!(ultima.starts_with(&format!("--session-id\n{novo}\n")), "{ultima}");
        assert!(ultima.contains("teste X"), "o recado vai no primeiro prompt da sessão nova: {ultima}");
        let s = core.session(&novo).unwrap();
        assert!(s.inbox.lock().unwrap().iter().all(|(id, _)| *id != msg), "já foi no prompt: não se repete pelo inbox");

        // O Claude aceitou o prompt: só agora conta como entregue.
        core.on_hook("UserPromptSubmit", &serde_json::json!({ "session_id": novo }));
        assert!(entrega(&core, msg).1.is_some());
        encerrar(&core);
    }

    #[test]
    fn recado_da_orquestradora_volta_a_fila_se_ela_morre_antes_de_aceitar_o_prompt() {
        let (core, dir) = core_de_teste();
        let msg = core.mensagem_para_orquestradora("patrick", "frase X");
        tick(&core);
        let sid = core.orquestradora_sid().unwrap();
        assert!(esperar(10, || core.session(&sid).is_some_and(|s| s.alive.load(Ordering::Relaxed))));
        assert!(chamada(&dir, 1).contains("frase X"));
        assert_eq!(entrega(&core, msg).1, None, "no prompt, mas o Claude ainda não aceitou");

        // kill -9 logo depois de subir: volta com `--resume` e o recado de novo no prompt.
        core.derrubar(&core.session(&sid).unwrap());
        assert!(esperar(10, || morta(&core, &sid)));
        assert_eq!(entrega(&core, msg).1, None);
        tick(&core);
        assert!(esperar(10, || core.session(&sid).is_some_and(|s| s.alive.load(Ordering::Relaxed))));
        let ultima = chamada(&dir, 2);
        assert!(ultima.starts_with(&format!("--resume\n{sid}\n")), "{ultima}");
        assert!(ultima.contains("frase X"), "{ultima}");

        // O Stop também confirma (se o UserPromptSubmit se perdeu, o turno terminou com o prompt dentro).
        core.on_hook("Stop", &serde_json::json!({ "session_id": sid }));
        assert!(entrega(&core, msg).1.is_some());
        encerrar(&core);
    }

    #[test]
    fn revive_que_morre_antes_de_aceitar_o_prompt_nao_perde_o_recado() {
        let (core, dir) = core_de_teste();
        let sid = core.spawn_session(SessionSpec {
            task_id: "t1".into(), name: "agente".into(), role: "trabalhador".into(),
            cwd: dir.join("t1").to_string_lossy().to_string(), prompt: "começa".into(), parent: None,
            resume_id: None, nova_id: None, restarts: 0, no_prompt: vec![], cadeira: None,
        }).unwrap();
        assert!(chamada(&dir, 1).contains("começa"));
        let s = core.session(&sid).unwrap();
        s.hibernated.store(true, Ordering::Relaxed);
        core.derrubar(&s);
        assert!(esperar(10, || morta(&core, &sid)));

        std::fs::write(dir.join("resume-quebrado"), "").unwrap();
        let msg = core.post_message("patrick", &s, "teste Y");
        assert!(chamada(&dir, 2).contains("teste Y"), "o revive manda o recado no prompt");
        assert!(esperar(10, || morta(&core, &sid)), "o resume quebrado devia morrer");
        assert_eq!(entrega(&core, msg).1, None, "morreu sem aceitar o prompt: o recado segue na fila");
        let nova: Arc<Session> = core.session(&sid).unwrap();
        assert!(esperar(3, || nova.inbox.lock().unwrap().iter().any(|(id, _)| *id == msg)), "volta ao inbox para o próximo revive");
        encerrar(&core);
    }

    /// Card (lição): com a orquestradora viva, 29 cadeiras cabem (30 sessões no total) e a 30ª
    /// cadeira é recusada; a orquestradora não come vaga de cadeira.
    #[test]
    fn com_a_orquestradora_viva_cabem_29_cadeiras_e_a_30a_e_recusada() {
        let (core, dir) = core_de_teste();
        let orq = orquestradora_viva(&core);
        let cadeira = |i: usize| core.spawn_session(SessionSpec {
            task_id: format!("t{i}"), name: format!("cadeira-{i}"), role: "trabalhador".into(),
            cwd: dir.join(format!("c{i}")).to_string_lossy().to_string(), prompt: "começa".into(), parent: None,
            resume_id: None, nova_id: None, restarts: 0, no_prompt: vec![], cadeira: None,
        });
        for i in 1..=28 {
            cadeira(i).unwrap_or_else(|e| panic!("a {i}ª cadeira devia entrar: {e}"));
        }
        assert_eq!((core.live_count(), core.live_cadeiras()), (29, 28), "orquestradora + 28 cadeiras");
        cadeira(29).expect("a 29ª cadeira entra com a orquestradora viva");
        assert_eq!((core.live_count(), core.live_cadeiras()), (super::MAX_LIVE, super::MAX_LIVE - 1));
        let e = cadeira(30).unwrap_err();
        assert!(e.contains("limite de 29 sessões ativas"), "{e}");
        assert!(core.session(&orq).is_some_and(|s| s.alive.load(Ordering::Relaxed)), "ela segue viva");
        encerrar(&core);
    }

    fn agente_da_orquestradora(core: &Arc<Core>, dir: &Path, chefe: &str) -> String {
        core.spawn_session(SessionSpec {
            task_id: db::ORQ.into(), name: "agente".into(), role: "trabalhador".into(),
            cwd: dir.join("ag").to_string_lossy().to_string(), prompt: "começa".into(), parent: Some(chefe.into()),
            resume_id: None, nova_id: None, restarts: 0, no_prompt: vec![], cadeira: None,
        }).unwrap()
    }

    fn enviar_mensagem(core: &Arc<Core>, de: &str, para: &str, texto: &str) -> serde_json::Value {
        crate::mcp::handle(core, de, &serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "enviar_mensagem", "arguments": { "para": para, "texto": texto } }
        })).unwrap()["result"].clone()
    }

    fn mensagens_com(core: &Core, texto: &str) -> Vec<(i64, String, Option<i64>)> {
        let db = core.db.lock().unwrap();
        let mut st = db.prepare("SELECT id, to_sid, delivered_at FROM messages WHERE text=?1 ORDER BY id").unwrap();
        st.query_map(params![texto], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().filter_map(|x| x.ok()).collect()
    }

    #[test]
    fn enviar_mensagem_para_a_orquestradora_fora_do_ar_fica_no_inbox_duravel() {
        let (core, dir) = core_de_teste();
        tick(&core);
        let orq = core.orquestradora_sid().unwrap();
        assert!(esperar(10, || core.session(&orq).is_some_and(|s| s.alive.load(Ordering::Relaxed))));
        chamada(&dir, 1);
        let ag = agente_da_orquestradora(&core, &dir, &orq);
        chamada(&dir, 2);
        core.derrubar(&core.session(&orq).unwrap());
        assert!(esperar(10, || morta(&core, &orq)));

        // Pelo sid, pelo prefixo curto e pelo nome: tudo cai no inbox durável dela.
        for (para, texto) in [(orq.clone(), "card 5 pronto"), (orq[..8].to_string(), "card 6 pronto"), ("orquestradora".into(), "card 7 pronto")] {
            let r = enviar_mensagem(&core, &ag, &para, texto);
            assert!(r["isError"].is_null(), "{para}: {r}");
            assert_eq!(mensagens_com(&core, texto).iter().map(|m| (m.1.clone(), m.2)).collect::<Vec<_>>(), vec![(orq.clone(), None)], "{para}");
        }

        // Ela volta e os recados vão no prompt de abertura.
        tick(&core);
        let ultima = chamada(&dir, 3);
        assert!(ultima.starts_with(&format!("--resume\n{orq}\n")), "{ultima}");
        assert!(ultima.contains("card 5 pronto") && ultima.contains("card 7 pronto"), "{ultima}");
        encerrar(&core);
    }

    #[test]
    fn enviar_mensagem_ao_sid_antigo_da_orquestradora_chega_na_sessao_nova() {
        let (core, dir) = core_de_teste();
        tick(&core);
        let velho = core.orquestradora_sid().unwrap();
        assert!(esperar(10, || core.session(&velho).is_some_and(|s| s.alive.load(Ordering::Relaxed))));
        let ag = agente_da_orquestradora(&core, &dir, &velho);
        // Resume quebrado: duas mortes rápidas (o kill e o `--resume` que não abre) e ela abre um
        // sid novo; o velho sai do mapa.
        std::fs::write(dir.join("resume-quebrado"), "").unwrap();
        core.derrubar(&core.session(&velho).unwrap());
        assert!(esperar(10, || morta(&core, &velho)));
        tick(&core);
        assert!(esperar(10, || morta(&core, &velho)));
        tick(&core);
        let novo = core.orquestradora_sid().unwrap();
        assert_ne!(novo, velho);
        assert!(core.session(&velho).is_none(), "o sid antigo sai do mapa");
        assert!(esperar(10, || core.session(&novo).is_some_and(|s| s.alive.load(Ordering::Relaxed))));

        // O agente ainda tem o sid antigo como chefe.
        let r = enviar_mensagem(&core, &ag, &velho, "card 8 pronto");
        assert!(r["isError"].is_null(), "{r}");
        let m = mensagens_com(&core, "card 8 pronto");
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].1, novo, "o recado vai para a orquestradora vigente");
        encerrar(&core);
    }

    #[test]
    fn mensagem_colada_na_orquestradora_so_conta_como_entregue_quando_o_claude_aceita() {
        let (core, dir) = core_de_teste();
        tick(&core);
        let orq = core.orquestradora_sid().unwrap();
        assert!(esperar(10, || core.session(&orq).is_some_and(|s| s.alive.load(Ordering::Relaxed))));
        chamada(&dir, 1);
        core.on_hook("Stop", &serde_json::json!({ "session_id": orq }));
        assert_eq!(core.session(&orq).unwrap().status.lock().unwrap().as_str(), "ociosa");

        // Ociosa: a mensagem é colada no PTY, mas o Claude ainda não aceitou.
        let msg = core.mensagem_para_orquestradora("patrick", "frase Z");
        assert_eq!(entrega(&core, msg).1, None, "colada, mas sem aceite: segue na fila");

        // Morre antes de aceitar: volta com `--resume` e a frase vai de novo no prompt.
        core.derrubar(&core.session(&orq).unwrap());
        assert!(esperar(10, || morta(&core, &orq)));
        assert_eq!(entrega(&core, msg).1, None);
        tick(&core);
        let ultima = chamada(&dir, 2);
        assert!(ultima.starts_with(&format!("--resume\n{orq}\n")), "{ultima}");
        assert!(ultima.contains("frase Z"), "a mensagem perdida volta no prompt: {ultima}");

        // Aceitou: agora sim, entregue.
        core.on_hook("UserPromptSubmit", &serde_json::json!({ "session_id": orq }));
        assert!(entrega(&core, msg).1.is_some());
        encerrar(&core);
    }

    #[test]
    fn mensagem_colada_conta_como_entregue_no_aceite() {
        let (core, dir) = core_de_teste();
        tick(&core);
        let orq = core.orquestradora_sid().unwrap();
        assert!(esperar(10, || core.session(&orq).is_some_and(|s| s.alive.load(Ordering::Relaxed))));
        chamada(&dir, 1);
        core.on_hook("Stop", &serde_json::json!({ "session_id": orq }));
        let msg = core.mensagem_para_orquestradora("patrick", "frase W");
        assert_eq!(entrega(&core, msg).1, None);
        core.on_hook("UserPromptSubmit", &serde_json::json!({ "session_id": orq }));
        assert!(entrega(&core, msg).1.is_some(), "o UserPromptSubmit confirma a mensagem colada");
        encerrar(&core);
    }

    #[test]
    fn recado_gigante_nao_impede_a_orquestradora_de_voltar() {
        let (core, dir) = core_de_teste();
        let grande = core.mensagem_para_orquestradora("patrick", &"x".repeat(1_100_000));
        let depois = core.mensagem_para_orquestradora("patrick", "frase depois do grande");
        tick(&core);
        let sid = core.orquestradora_sid().unwrap();
        let primeira = chamada(&dir, 1);
        assert!(primeira.len() < 100_000, "o prompt de abertura vai em lote limitado: {} bytes", primeira.len());
        assert!(primeira.contains("cortada"), "o recado grande demais vai cortado e avisado");

        // Ela fica de pé: nada de E2BIG, resume quebrado e troca de sid em laço.
        for _ in 0..8 {
            tick(&core);
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        assert_eq!(core.orquestradora_sid().unwrap(), sid, "o sid não troca");
        assert!(core.session(&sid).is_some_and(|s| s.alive.load(Ordering::Relaxed)), "a orquestradora fica viva");

        // O que não coube no lote segue pendente e chega pelo inbox.
        assert_eq!(entrega(&core, depois).1, None);
        let s = core.session(&sid).unwrap();
        assert!(s.inbox.lock().unwrap().iter().any(|(id, _)| *id == depois), "o resto vai pelo inbox");
        core.on_hook("UserPromptSubmit", &serde_json::json!({ "session_id": sid }));
        assert!(entrega(&core, grande).1.is_some(), "o que foi no prompt conta como entregue no aceite");
        assert_eq!(entrega(&core, depois).1, None, "o que ficou fora do lote não");
        encerrar(&core);
    }

    #[test]
    fn lote_do_prompt_vai_das_mais_antigas_ate_o_limite() {
        use super::{lote_do_prompt, LOTE_PROMPT_BYTES};
        let meio = "a".repeat(LOTE_PROMPT_BYTES / 2 - 10);
        let lote = lote_do_prompt(vec![(1, meio.clone()), (2, meio.clone()), (3, meio.clone()), (4, "b".into())]);
        assert_eq!(lote.iter().map(|m| m.0).collect::<Vec<_>>(), vec![1, 2], "para no primeiro que não cabe, sem pular a ordem");
        let lote = lote_do_prompt(vec![(7, "é".repeat(LOTE_PROMPT_BYTES)), (8, "b".into())]);
        assert_eq!(lote.len(), 1);
        assert!(lote[0].1.len() <= LOTE_PROMPT_BYTES + 200 && lote[0].1.contains("cortada"), "a mais antiga sozinha grande demais vai cortada");
    }

    #[test]
    fn resposta_a_pergunta_da_orquestradora_sobrevive_ao_resume_quebrado() {
        let (core, dir) = core_de_teste();
        tick(&core);
        let velho = core.orquestradora_sid().unwrap();
        assert!(esperar(10, || core.session(&velho).is_some_and(|s| s.alive.load(Ordering::Relaxed))));
        std::fs::write(dir.join("resume-quebrado"), "").unwrap();
        core.derrubar(&core.session(&velho).unwrap());
        assert!(esperar(10, || morta(&core, &velho)));
        tick(&core);
        assert!(esperar(10, || morta(&core, &velho)));
        tick(&core);
        let novo = core.orquestradora_sid().unwrap();
        assert_ne!(novo, velho);
        assert!(core.session(&velho).is_none(), "o sid da pergunta saiu do mapa");

        // A pergunta foi feita pelo sid antigo: a resposta vai pelo inbox durável da vigente.
        let id = core.entregar_resposta(&velho, db::ORQ, 3, "Resposta do Patrick: sim");
        assert!(id > 0, "a resposta não pode ser descartada");
        assert_eq!(entrega(&core, id).0, novo);
        encerrar(&core);
    }

    #[test]
    fn pasta_do_core_de_teste_some_ao_fim_do_teste() {
        let p = {
            let (core, dir) = core_de_teste();
            orquestradora_viva(&core);
            encerrar(&core);
            dir.to_path_buf()
        };
        assert!(!p.exists(), "a pasta {} ficou no disco", p.display());
    }

    #[test]
    fn resposta_a_sessao_que_vai_ser_retomada_fica_no_inbox_duravel() {
        let (core, _dir) = core_de_teste();
        // Anotada para voltar com `--resume` depois do reinício do app: o spawn dela entrega.
        db::set_setting(&core.db.lock().unwrap(), "retomar_no_boot", "outra:ociosa,sid-fora-do-mapa:trabalhando");
        let id = core.entregar_resposta("sid-fora-do-mapa", "t1", 7, "Resposta do Patrick: não");
        assert!(id > 0);
        assert_eq!(entrega(&core, id), ("sid-fora-do-mapa".to_string(), None));
    }

    #[test]
    fn resposta_a_pergunta_de_chefe_antigo_vai_para_a_orquestradora_com_contexto() {
        let (core, _dir) = core_de_teste();
        core.db.lock().unwrap().execute(
            "INSERT INTO sessions(id,task_id,name,role,status,created_at) VALUES('b870b413-chefe','ebc74d2180','chefe-ebc7','chefe','encerrada',1)",
            []).unwrap();
        let id = core.entregar_resposta("b870b413-chefe", "ebc74d2180", 51, "Resposta do Patrick à sua pergunta \"Mergeio o #217?\": pode mergear");
        assert!(id > 0, "a resposta não pode ser descartada");
        let orq = core.orquestradora_sid().unwrap();
        assert_eq!(entrega(&core, id), (orq, None), "vai para a orquestradora, não para o sid morto");
        let texto: String = core.db.lock().unwrap().query_row("SELECT text FROM messages WHERE id=?1", params![id], |r| r.get(0)).unwrap();
        assert!(texto.contains("pergunta #51") && texto.contains("chefe-ebc7") && texto.contains("pode mergear"), "{texto}");
        let pro_morto: i64 = core.db.lock().unwrap().query_row(
            "SELECT count(*) FROM messages WHERE to_sid='b870b413-chefe'", [], |r| r.get(0)).unwrap();
        assert_eq!(pro_morto, 0);
        // Sid que nem existe no banco: também não se perde.
        let id = core.entregar_resposta("sid-sumido", "t1", 9, "Resposta do Patrick: sim");
        assert_eq!(entrega(&core, id).0, core.orquestradora_sid().unwrap());
    }

    /// Card: `session_files` da sessão `vps` põe o host Tailscale do Mac no MCP do Maestro e em todos os hooks;
    /// a local fica byte a byte como antes (127.0.0.1, `head -c`). Uma cadeira local sentada de verdade também.
    #[test]
    fn session_files_da_sessao_vps_usa_o_host_tailscale_e_a_local_nao_muda() {
        let (core, dir) = core_de_teste();
        let arqs: Vec<std::path::PathBuf> = vec![dir.join("rig/cadeiras/dev-dados/lessons.md")];
        let ler = |p: &Path| -> serde_json::Value { serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap() };
        let (sp, mp) = core.session_files("sid-local", "trabalhador", "k1", false, None, &arqs, None, None);
        let (settings, mcp) = (ler(&sp), ler(&mp));
        assert_eq!(settings["hooks"], super::hooks_da_sessao(core.port, "k1", &arqs), "local: os hooks de sempre");
        assert_eq!(mcp["mcpServers"]["maestro"]["url"], format!("http://127.0.0.1:{}/mcp?sid=sid-local&key=k1&role=trabalhador", core.port));
        let (sp, mp) = core.session_files("sid-vps", "trabalhador", "k2", false, None, &arqs, Some("100.64.0.7"), None);
        let (sv, mv) = (ler(&sp), ler(&mp));
        assert_eq!(mv["mcpServers"]["maestro"]["url"], format!("http://100.64.0.7:{}/mcp?sid=sid-vps&key=k2&role=trabalhador", core.port));
        assert_eq!(sv["hooks"], super::hooks_da_sessao_em(Some("100.64.0.7"), core.port, "k2", &arqs));
        assert!(!sv["hooks"].to_string().contains("127.0.0.1") && !mv.to_string().contains("127.0.0.1"));
        assert_eq!(sv["permissions"], settings["permissions"], "só as URLs mudam");
        // Cadeira local (sem host) sentada pelo spawn: 127.0.0.1 e head -c, como antes.
        let sid = sentar_de_teste(&core, &dir, "dev-dados", db::ORQ);
        let st = ler(&dir.join("sessions").join(&sid).join("settings.json"));
        let s = core.session(&sid).unwrap();
        let mut esperado = super::hooks_da_sessao(core.port, &s.key, &s.licoes);
        esperado["PreToolUse"] = super::trava_do_clone(&s.cwd);
        assert_eq!(st["hooks"], esperado, "os de sempre mais a trava do clone (trava do clone)");
        assert!(st["hooks"]["SessionStart"][1]["hooks"][0]["command"].as_str().unwrap().starts_with("head -c 9500 "));
        let m = ler(&dir.join("sessions").join(&sid).join("mcp.json"));
        assert!(m["mcpServers"]["maestro"]["url"].as_str().unwrap().starts_with("http://127.0.0.1:"));
        encerrar(&core);
    }

    /// Card: a sessão de cadeira nasce com a trava do clone compartilhado no `PreToolUse`, com a pasta dela
    /// como raiz; a sessão sem cadeira não. O comando que vai no settings, rodado pelo `sh` como o Claude Code roda,
    /// recusa o commit do caso abc12345 no clone principal e deixa o mesmo commit no worktree próprio.
    #[test]
    fn cadeira_nasce_com_a_trava_do_clone_e_o_comando_recusa_o_caso_abc12345() {
        let (core, dir) = core_de_teste();
        let ler = |p: &Path| -> serde_json::Value { serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap() };
        let sid = sentar_de_teste(&core, &dir, "dev-dados", db::ORQ);
        let st = ler(&dir.join("sessions").join(&sid).join("settings.json"));
        let raiz = core.session(&sid).unwrap().cwd.clone();
        assert_eq!(st["hooks"]["PreToolUse"][0]["matcher"], "Bash");
        let cmd = st["hooks"]["PreToolUse"][0]["hooks"][0]["command"].as_str().unwrap().to_string();
        assert_eq!(cmd, format!("python3 -c {} {}", crate::remoto::sq(super::TRAVA_CLONE_PY), crate::remoto::sq(&raiz)));
        let (sp, _) = core.session_files("sid-sem-cadeira", "trabalhador", "k1", false, None, &[], None, None);
        assert!(ler(&sp)["hooks"].get("PreToolUse").is_none(), "sem cadeira, sem trava");
        encerrar(&core);

        // O cenário de 26/11: o clone compartilhado trocado para a branch da outra equipe.
        let base = std::fs::canonicalize(dir.join(".")).unwrap().join("acme");
        let clone = base.join("acme-skills");
        let wt = base.join("wt/acme-skills-pedido-1170-dados");
        std::fs::create_dir_all(&clone).unwrap();
        let git = |cwd: &Path, args: &[&str]| {
            let mut c = std::process::Command::new("git");
            c.args(args).current_dir(cwd);
            for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("GIT_")) {
                c.env_remove(k);
            }
            let o = c.env("GIT_AUTHOR_NAME", "t").env("GIT_AUTHOR_EMAIL", "t@t").env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t").output().unwrap();
            assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        };
        git(&clone, &["init", "-q", "-b", "main"]);
        git(&clone, &["commit", "-q", "--allow-empty", "-m", "inicial"]);
        git(&clone, &["checkout", "-q", "-b", "feat/exemplo-a"]);
        git(&clone, &["worktree", "add", "-q", &wt.to_string_lossy(), "-b", "fix/exemplo-b", "main"]);
        let rodar = |cwd: &Path| {
            let payload = serde_json::json!({"tool_name": "Bash", "cwd": cwd, "tool_input": {"command":
                "git commit -m \"fix(a): ajuste de exemplo\""}});
            let mut f = std::process::Command::new("sh").arg("-c").arg(&cmd).stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
            use std::io::Write as _;
            f.stdin.take().unwrap().write_all(payload.to_string().as_bytes()).unwrap();
            let o = f.wait_with_output().unwrap();
            (o.status.code(), String::from_utf8_lossy(&o.stderr).to_string())
        };
        let (codigo, motivo) = rodar(&clone);
        assert_eq!(codigo, Some(2), "{motivo}");
        assert!(motivo.contains("abc12345") && motivo.contains("worktree add ../wt/acme-skills-pedido-<id>-<rig> -b <branch>"), "{motivo}");
        assert_eq!(rodar(&wt), (Some(0), String::new()), "no worktree próprio o commit segue");
    }

    /// `ssh` de mentira (card): grava os argumentos de cada chamada em `ssh-args.log`; o preparo (`python3 -c`)
    /// grava o stdin em `ssh-stdin.json` e responde "ok"; a do PTY (`-tt`) fica no ar como o `claude` remoto.
    const SSH_FALSO: &str = r#"#!/bin/sh
D="$(dirname "$0")"
# Sob uma trava (mkdir é atômico): dois ssh ao mesmo tempo não misturam as linhas do argv (parecer).
until mkdir "$D/ssh-args.trava" 2>/dev/null; do sleep 0.01; done
printf '%s\n' "$@" '----' >> "$D/ssh-args.log"
rmdir "$D/ssh-args.trava"
case "$*" in
  *"python3 -c"*) tee "$D/ssh-stdin.json" >> "$D/ssh-stdin.log"; echo >> "$D/ssh-stdin.log"
    [ -e "$D/vps-claude-velho" ] && echo "encerrado $(cat "$D/vps-claude-velho") TERM"; echo ok; exit 0 ;;
  *idade-da-troca*) cat "$D/vps-estado" 2>/dev/null; exit 0 ;;
  *'switcher" switch'*) echo troca >> "$D/vps-trocas"; cat "$D/vps-depois" > "$D/vps-estado"; echo "conta trocada"; exit 0 ;;
esac
stty raw -echo 2>/dev/null
exec cat > /dev/null
"#;

    /// Core de teste com o `ssh` de mentira, o `pesquisador-pessoal` em `host: vps` (com um `env` da cadeira) e uma
    /// variável no login do Mac, que não pode ir à VPS.
    fn core_com_vps() -> (Arc<Core>, crate::core::teste::PastaTeste) {
        use std::os::unix::fs::PermissionsExt;
        let (mut core, dir) = core_de_teste();
        std::fs::write(&core.ssh_bin, SSH_FALSO).unwrap();
        std::fs::set_permissions(&core.ssh_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        Arc::get_mut(&mut core).unwrap().login.insert("SEGREDO_DO_ZSHRC".into(), "nao-vai".into());
        let yaml = crate::rig::RIG_EMBUTIDO.replacen("{ nome: pesquisador-pessoal, papel: trabalhador,",
            "{ nome: pesquisador-pessoal, papel: trabalhador, host: vps, env: { DA_CADEIRA: \"sim 'aspas'\" },", 1);
        let (rig, _) = crate::rig::ler(&yaml, &[]).unwrap();
        *core.rig.write().unwrap() = Arc::new(rig);
        (core, dir)
    }

    /// Card: a cadeira `host: vps` abre por `ssh -tt` (conexão própria), com settings, mcp, env, system e
    /// prompt gravados na VPS pelo stdin do preparo (nada disso no argv), só o env da cadeira, o setting de usuário
    /// da VPS (o proxy) e nenhum `claude` local; fica fora do `mem_room` e do `mem_guard`; encerrar mata o ssh.
    #[test]
    fn sessao_vps_abre_por_ssh_com_os_arquivos_pelo_stdin() {
        let (core, dir) = core_com_vps();
        // RAM do Mac acima do teto: a cadeira local não senta, a da VPS senta.
        core.mem_total.store(4 << 30, Ordering::Relaxed);
        core.mem_used.store(4 << 30, Ordering::Relaxed);
        assert!(core.spawn_session(SessionSpec {
            task_id: db::ORQ_PESSOAL.into(), name: "dev-pessoal".into(), role: "trabalhador".into(),
            cwd: dir.join("dev-pessoal").to_string_lossy().to_string(), prompt: "card".into(), parent: None,
            resume_id: None, nova_id: None, restarts: 0, no_prompt: vec![], cadeira: Some("dev-pessoal".into()),
        }).unwrap_err().contains("memória do Mac"), "a local segue barrada pela RAM");
        let sid = sentar_de_teste(&core, &dir, "pesquisador-pessoal", db::ORQ_PESSOAL);
        let s = core.session(&sid).unwrap();
        assert!(s.remota);
        assert!(!dir.join("args.log").exists(), "nenhum claude local foi aberto");
        let ler_log = || std::fs::read_to_string(dir.join("ssh-args.log")).unwrap_or_default();
        assert!(esperar(10, || ler_log().matches("----\n").count() == 2), "preparo + PTY: {}", ler_log());
        let log = ler_log();
        let chamadas: Vec<&str> = log.split_inclusive("----\n").collect();
        assert_eq!(chamadas.len(), 2, "preparo + PTY: {log}");
        assert!(chamadas[0].contains("\nvps-maestro\npython3 -c "), "preparo: {}", chamadas[0]);
        let pty: Vec<&str> = chamadas[1].lines().collect();
        assert_eq!(&pty[..3], &["-tt", "-o", "ControlPath=none"], "conexão própria: o kill do ssh derruba o remoto");
        assert!(pty.contains(&"BatchMode=yes"));
        let script = pty[pty.len() - 2];
        assert_eq!(pty[pty.len() - 3], "vps-maestro");
        assert!(script.contains("exec claude '--session-id' '") && script.contains("'--setting-sources' 'user,project,local'"), "{script}");
        assert!(script.contains("grep -qs HTTPS_PROXY"), "sem o proxy, não abre: {script}");
        for (i, c) in chamadas.iter().enumerate() {
            assert!(!c.contains(&s.key), "a key da sessão foi para a linha de comando do ssh {i}");
            assert!(!c.contains("SEGREDO_DO_ZSHRC") && !c.contains("DA_CADEIRA"), "env no argv do ssh {i}");
        }
        let p: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("ssh-stdin.json")).unwrap()).unwrap();
        assert_eq!(p["dir"], format!(".maestro/sessions/{sid}"));
        assert_eq!(p["cwd"], dir.join("pesquisador-pessoal").to_string_lossy().as_ref());
        let a = &p["arquivos"];
        let local = |n: &str| std::fs::read_to_string(dir.join("sessions").join(&sid).join(n)).unwrap();
        assert_eq!(a["settings.json"], local("settings.json"), "o settings de lá é o que o session_files montou");
        assert_eq!(a["mcp.json"], local("mcp.json"));
        assert!(a["mcp.json"].as_str().unwrap().contains(&format!("http://100.64.0.9:{}/mcp?sid={sid}&key={}", core.port, s.key)));
        assert_eq!(a["prompt.txt"], "card");
        assert!(a["system.txt"].as_str().unwrap().contains("pesquisador-pessoal"));
        let env = a["env"].as_str().unwrap();
        assert!(env.contains("DA_CADEIRA='sim '\\''aspas'\\'''\n") && env.contains(&format!("MAESTRO_SID='{sid}'\n")), "{env}");
        assert!(!env.contains("SEGREDO_DO_ZSHRC") && !env.contains("PATH="), "só o env da cadeira vai à VPS: {env}");
        // Card: MCP e hooks direto ao Maestro; GitHub, GCP, AWS, Dados e Acme direto pela Azure. A Anthropic
        // não entra: ela segue pelo proxy do Mac.
        let np = env.lines().find(|l| l.starts_with("NO_PROXY=")).expect("NO_PROXY no env");
        assert!(np.starts_with("NO_PROXY='100.64.0.9,"), "o host do Maestro primeiro: {np}");
        for d in ["github.com", "googleapis.com", "google.com", "amazonaws.com", "awsapps.com", "acme.example.com", "acme.example", "dados.ai"] {
            assert!(np.split(['\'', ',']).any(|x| x == d), "{d} fora do proxy: {np}");
            // A forma com ponto: o httplib2 do bq/gcloud só pula o proxy dos subdomínios com ela.
            assert!(np.split(['\'', ',']).any(|x| x == format!(".{d}")), ".{d} fora do proxy: {np}");
        }
        assert!(!np.contains("anthropic") && !np.contains("claude."), "a Anthropic segue pelo proxy do Mac: {np}");
        assert!(env.contains(&format!("no_proxy='{}'\n", crate::remoto::no_proxy_da_vps("100.64.0.9"))), "{env}");
        // mem_guard: com a RAM acima do teto, a sessão da VPS (trabalhando) não é pausada.
        core.mem_guard();
        assert!(!s.paused.load(Ordering::Relaxed), "o mem_guard não pausa a sessão da VPS");
        assert_eq!(s.status.lock().unwrap().as_str(), "trabalhando");
        core.kill(&s);
        assert!(esperar(10, || morta(&core, &sid)), "encerrar = matar o ssh");
        encerrar(&core);
    }

    /// Card: o limite da sessão da VPS não troca a conta do Mac (nenhuma linha em `switches`). O Maestro confere o
    /// switcher da VPS e manda "continue" só às sessões de lá: (1) o gancho de lá já trocou (active.json novo): só
    /// retoma; (2) ninguém trocou e a VPS está na conta do Mac: troca na VPS (`switcher switch`) e retoma. A sessão
    /// local em limite fica para o switcher do Mac.
    #[test]
    fn limite_na_sessao_vps_troca_a_conta_da_vps_e_retoma_so_as_de_la() {
        let (core, dir) = core_com_vps();
        *core.account.lock().unwrap() = serde_json::json!({"email": "mac@pool"});
        let trocas_mac = || core.db.lock().unwrap().query_row("SELECT COUNT(*) FROM switches", [], |r| r.get::<_, i64>(0)).unwrap();
        let trocas_vps = || std::fs::read_to_string(dir.join("vps-trocas")).unwrap_or_default().lines().count();
        let retomadas = |sid: &str| core.db.lock().unwrap().query_row(
            "SELECT COUNT(*) FROM events WHERE kind='retomada' AND sid=?1", [sid], |r| r.get::<_, i64>(0)).unwrap();
        let limite = |sid: &str| core.on_hook("StopFailure", &serde_json::json!({
            "session_id": sid, "error": "rate_limit", "error_details": "You've hit your weekly limit"}));
        let vps = sentar_de_teste(&core, &dir, "pesquisador-pessoal", db::ORQ_PESSOAL);
        assentar(&core, "pesquisador-pessoal", &vps);

        // (1) O gancho da VPS trocou há 5 s para uma conta que não é a do Mac.
        std::fs::write(dir.join("vps-estado"), "idade-da-troca: 5\nconta ativa: b@pool (sessao: p@x)\n").unwrap();
        limite(&vps);
        assert_eq!(core.session(&vps).unwrap().status.lock().unwrap().as_str(), "limite");
        assert!(esperar(10, || retomadas(&vps) == 1), "a sessão da VPS recebe o continue");
        assert_eq!(trocas_vps(), 0, "a troca do gancho de lá é reaproveitada");
        assert_eq!(core.conta_vps.lock().unwrap()["email"], "b@pool");

        // (1b) Revisão do: a mesma sessão bate de novo dentro da janela de 30 s. A troca já foi usada por ela, e o
        // active.json "novo" com a mesma conta (o heartbeat regrava) não é troca: o Maestro troca antes de retomar.
        std::fs::write(dir.join("vps-depois"), "idade-da-troca: 1\nconta ativa: d@pool (sessao: p@x)\n").unwrap();
        limite(&vps);
        assert!(esperar(10, || retomadas(&vps) == 2), "retoma depois de uma troca nova");
        assert_eq!(trocas_vps(), 1, "sem troca nova não há continue: o Maestro trocou");
        assert_eq!(core.conta_vps.lock().unwrap()["email"], "d@pool");

        // (1c) Bate de novo e a troca só entrega a conta do Mac (pool sem folga): falha e NÃO retoma (sem laço).
        std::fs::write(dir.join("vps-depois"), "idade-da-troca: 1\nconta ativa: mac@pool (sessao: p@x)\n").unwrap();
        limite(&vps);
        assert!(esperar(10, || trocas_vps() == 3), "duas tentativas de troca");
        std::thread::sleep(std::time::Duration::from_millis(2500));
        assert_eq!(retomadas(&vps), 2, "sem troca que sirva, a sessão fica em limite");

        // (1d) O switcher responde sem a linha da conta ativa: não troca às cegas nem retoma.
        *core.last_switch_vps.lock().unwrap() = 0;
        std::fs::write(dir.join("vps-estado"), "idade-da-troca: 4000\nmodo: switcher\n").unwrap();
        limite(&vps);
        std::thread::sleep(std::time::Duration::from_millis(2500));
        assert_eq!(trocas_vps(), 3, "conta desconhecida: nenhuma troca");
        assert_eq!(retomadas(&vps), 2);

        // (2) Fora da janela de reaproveitar: a VPS está na conta do Mac e o gancho não trocou: o Maestro troca lá.
        *core.last_switch_vps.lock().unwrap() = 0;
        std::fs::write(dir.join("vps-estado"), "idade-da-troca: 4000\nconta ativa: mac@pool (sessao: p@x)\n").unwrap();
        std::fs::write(dir.join("vps-depois"), "idade-da-troca: 1\nconta ativa: c@pool (sessao: p@x)\n").unwrap();
        let local = sentar_de_teste(&core, &dir, "dev-pessoal", db::ORQ_PESSOAL);
        assentar(&core, "dev-pessoal", &local);
        core.set_status(&core.session(&local).unwrap(), "limite");
        limite(&vps);
        assert!(esperar(10, || retomadas(&vps) == 3), "retoma de novo depois da troca na VPS");
        assert_eq!(trocas_vps(), 4, "mais uma troca no switcher da VPS");
        assert_eq!(core.conta_vps.lock().unwrap()["email"], "c@pool");
        assert_eq!(retomadas(&local), 0, "a sessão local não recebe o continue da troca da VPS");
        assert_eq!(trocas_mac(), 0, "a conta do Mac não troca");
        encerrar(&core);
    }

    /// Revisão do: com duas sessões na VPS, o limite de B dentro da janela reaproveita a troca para B, mas não
    /// manda "continue" a A, que já foi retomada com essa troca e voltou a limite; o reaproveitamento não renova a
    /// janela. O limite de A então pede troca nova. E a conta em cache que é a do Mac não se reaproveita.
    #[test]
    fn limite_de_outra_sessao_vps_na_janela_nao_retoma_a_ja_retomada() {
        let (core, dir) = core_com_vps();
        let yaml = crate::rig::RIG_EMBUTIDO
            .replacen("{ nome: pesquisador-pessoal, papel: trabalhador,", "{ nome: pesquisador-pessoal, papel: trabalhador, host: vps,", 1)
            .replacen("{ nome: dev-pessoal, papel: trabalhador,", "{ nome: dev-pessoal, papel: trabalhador, host: vps,", 1);
        let (rig, _) = crate::rig::ler(&yaml, &[]).unwrap();
        *core.rig.write().unwrap() = Arc::new(rig);
        *core.account.lock().unwrap() = serde_json::json!({"email": "mac@pool"});
        let trocas_vps = || std::fs::read_to_string(dir.join("vps-trocas")).unwrap_or_default().lines().count();
        let retomadas = |sid: &str| core.db.lock().unwrap().query_row(
            "SELECT COUNT(*) FROM events WHERE kind='retomada' AND sid=?1", [sid], |r| r.get::<_, i64>(0)).unwrap();
        let limite = |sid: &str| core.on_hook("StopFailure", &serde_json::json!({
            "session_id": sid, "error": "rate_limit", "error_details": "You've hit your weekly limit"}));
        std::fs::write(dir.join("vps-estado"), "idade-da-troca: 5\nconta ativa: b@pool (sessao: p@x)\n").unwrap();
        let a = sentar_de_teste(&core, &dir, "pesquisador-pessoal", db::ORQ_PESSOAL);
        assentar(&core, "pesquisador-pessoal", &a);
        let b = sentar_de_teste(&core, &dir, "dev-pessoal", db::ORQ_PESSOAL);
        assentar(&core, "dev-pessoal", &b);
        assert!(core.session(&a).unwrap().remota && core.session(&b).unwrap().remota);

        // A bate: o gancho de lá trocou; A é retomada.
        limite(&a);
        assert!(esperar(10, || retomadas(&a) == 1));
        let troca = *core.last_switch_vps.lock().unwrap();
        // A volta a limite (o hook dela ainda não chegou) e B bate dentro da janela: só B recebe o continue.
        core.set_status(&core.session(&a).unwrap(), "limite");
        limite(&b);
        assert!(esperar(10, || retomadas(&b) == 1));
        std::thread::sleep(std::time::Duration::from_millis(800));
        assert_eq!(retomadas(&a), 1, "A já foi retomada com esta troca: sem troca nova, sem continue");
        assert_eq!(*core.last_switch_vps.lock().unwrap(), troca, "o reaproveitamento não renova a janela");
        assert_eq!(trocas_vps(), 0);

        // O hook de A chega: pede troca nova (o active.json segue com b@pool) e só então A volta.
        std::fs::write(dir.join("vps-depois"), "idade-da-troca: 1\nconta ativa: c@pool (sessao: p@x)\n").unwrap();
        limite(&a);
        assert!(esperar(10, || retomadas(&a) == 2));
        assert_eq!(trocas_vps(), 1);

        // Cache na conta do Mac dentro da janela: não reaproveita, troca e retoma B com a conta nova.
        *core.conta_vps.lock().unwrap() = serde_json::json!({"email": "mac@pool"});
        std::fs::write(dir.join("vps-estado"), "idade-da-troca: 4000\nconta ativa: mac@pool (sessao: p@x)\n").unwrap();
        std::fs::write(dir.join("vps-depois"), "idade-da-troca: 1\nconta ativa: d@pool (sessao: p@x)\n").unwrap();
        core.set_status(&core.session(&b).unwrap(), "limite");
        limite(&b);
        assert!(esperar(10, || retomadas(&b) == 2));
        assert_eq!(trocas_vps(), 2, "a conta do Mac em cache não serve: trocou");
        assert_eq!(core.conta_vps.lock().unwrap()["email"], "d@pool");
        encerrar(&core);
    }

    /// QA: rajada real (eventos 44140-44144): a mesma sessão manda 3 StopFailure em 2 s e outras duas batem
    /// junto. O gancho de lá já trocou (b@pool, 5 s). Esperado: 0 trocas do Maestro, 1 continue por sessão.
    #[test]
    fn qa_rajada_de_stopfailure_da_mesma_sessao_vps() {
        let (core, dir) = core_com_vps();
        let yaml = crate::rig::RIG_EMBUTIDO
            .replacen("{ nome: pesquisador-pessoal, papel: trabalhador,", "{ nome: pesquisador-pessoal, papel: trabalhador, host: vps,", 1)
            .replacen("{ nome: dev-pessoal, papel: trabalhador,", "{ nome: dev-pessoal, papel: trabalhador, host: vps,", 1);
        let (rig, _) = crate::rig::ler(&yaml, &[]).unwrap();
        *core.rig.write().unwrap() = Arc::new(rig);
        *core.account.lock().unwrap() = serde_json::json!({"email": "mac@pool"});
        let trocas_vps = || std::fs::read_to_string(dir.join("vps-trocas")).unwrap_or_default().lines().count();
        let retomadas = |sid: &str| core.db.lock().unwrap().query_row(
            "SELECT COUNT(*) FROM events WHERE kind='retomada' AND sid=?1", [sid], |r| r.get::<_, i64>(0)).unwrap();
        let limite = |sid: &str| core.on_hook("StopFailure", &serde_json::json!({
            "session_id": sid, "error": "rate_limit", "error_details": "You've hit your weekly limit"}));
        std::fs::write(dir.join("vps-estado"), "idade-da-troca: 5\nconta ativa: b@pool (sessao: p@x)\n").unwrap();
        std::fs::write(dir.join("vps-depois"), "idade-da-troca: 1\nconta ativa: c@pool (sessao: p@x)\n").unwrap();
        let a = sentar_de_teste(&core, &dir, "pesquisador-pessoal", db::ORQ_PESSOAL);
        assentar(&core, "pesquisador-pessoal", &a);
        let b = sentar_de_teste(&core, &dir, "dev-pessoal", db::ORQ_PESSOAL);
        assentar(&core, "dev-pessoal", &b);
        limite(&a);
        limite(&a);
        limite(&b);
        limite(&a);
        assert!(esperar(10, || retomadas(&a) >= 1 && retomadas(&b) >= 1));
        std::thread::sleep(std::time::Duration::from_millis(3000));
        eprintln!("QA rajada: trocas_vps={} retomadas A={} B={}", trocas_vps(), retomadas(&a), retomadas(&b));
        assert_eq!(trocas_vps(), 0, "a rajada do mesmo limite não pode queimar contas do pool");
        assert_eq!(retomadas(&a), 1, "um continue por limite");
        encerrar(&core);
    }

    /// QA: ssh da VPS fora do ar (o script não responde a conta): não troca, não retoma, não mexe no Mac.
    #[test]
    fn qa_vps_inalcancavel_nao_retoma_nem_troca_o_mac() {
        let (core, dir) = core_com_vps();
        *core.account.lock().unwrap() = serde_json::json!({"email": "mac@pool"});
        let trocas_mac = || core.db.lock().unwrap().query_row("SELECT COUNT(*) FROM switches", [], |r| r.get::<_, i64>(0)).unwrap();
        let trocas_vps = || std::fs::read_to_string(dir.join("vps-trocas")).unwrap_or_default().lines().count();
        let retomadas = |sid: &str| core.db.lock().unwrap().query_row(
            "SELECT COUNT(*) FROM events WHERE kind='retomada' AND sid=?1", [sid], |r| r.get::<_, i64>(0)).unwrap();
        let falhas = || core.db.lock().unwrap().query_row(
            "SELECT COUNT(*) FROM events WHERE kind='troca' AND text LIKE 'VPS: troca falhou%'", [], |r| r.get::<_, i64>(0)).unwrap();
        let vps = sentar_de_teste(&core, &dir, "pesquisador-pessoal", db::ORQ_PESSOAL);
        std::fs::write(dir.join("vps-estado"), "ssh: connect to host vps port 22: Operation timed out\n").unwrap();
        core.on_hook("StopFailure", &serde_json::json!({
            "session_id": vps, "error": "rate_limit", "error_details": "You've hit your 5-hour limit"}));
        assert!(esperar(10, || falhas() == 1), "registra a falha");
        assert_eq!(trocas_vps(), 0);
        assert_eq!(retomadas(&vps), 0);
        assert_eq!(trocas_mac(), 0);
        assert_eq!(core.session(&vps).unwrap().status.lock().unwrap().as_str(), "limite");
        encerrar(&core);
    }

    /// QA: vigia. VPS na conta do Mac → troca; em outra conta → não troca; troca em curso → pula.
    #[test]
    fn qa_vigia_vps() {
        let (core, dir) = core_com_vps();
        *core.account.lock().unwrap() = serde_json::json!({"email": "mac@pool"});
        let trocas_vps = || std::fs::read_to_string(dir.join("vps-trocas")).unwrap_or_default().lines().count();
        let _vps = sentar_de_teste(&core, &dir, "pesquisador-pessoal", db::ORQ_PESSOAL);
        // Troca em curso: pula.
        let g = core.rt.block_on(core.switching_vps.lock());
        std::fs::write(dir.join("vps-estado"), "idade-da-troca: 4000\nconta ativa: mac@pool (sessao: p@x)\n").unwrap();
        std::fs::write(dir.join("vps-depois"), "idade-da-troca: 1\nconta ativa: c@pool (sessao: p@x)\n").unwrap();
        crate::switcher::vigia_vps(&core);
        std::thread::sleep(std::time::Duration::from_millis(1500));
        assert_eq!(trocas_vps(), 0, "troca em curso: a vigia pula");
        drop(g);
        eprintln!("QA vigia: ok pulo");
        encerrar(&core);
    }

    /// Card (caso real de 24/11): a sessão da VPS bateu o limite e a troca do gancho falhou (pool sem folga). Mais
    /// tarde o switcher de lá pega outra conta (o `active.json` muda). No tick: (1) mesma conta da hora do limite →
    /// nenhum reinício; (2) conta nova → 1 reinício com `--resume` e 1 "continue" no prompt; (3) dois ticks seguidos sem
    /// troca nova → nada de reinício repetido, nem com a sessão de novo em `limite` na conta nova; (4) outra troca →
    /// mais um reinício; (5) sem conta anotada no limite → só anota; (6) sessão em `erro` → a troca não a reabre.
    #[test]
    fn limite_na_vps_com_troca_depois_reinicia_com_resume_uma_vez_por_troca() {
        let (core, dir) = core_com_vps();
        *core.account.lock().unwrap() = serde_json::json!({"email": "mac@pool"});
        let vps = sentar_de_teste(&core, &dir, "pesquisador-pessoal", db::ORQ_PESSOAL);
        assentar(&core, "pesquisador-pessoal", &vps);
        // Só os blocos fechados com "----": o ssh falso grava o argv um argumento por vez (parecer do).
        let blocos = || std::fs::read_to_string(dir.join("ssh-args.log")).unwrap_or_default()
            .split_inclusive("----\n").filter(|c| c.starts_with("-tt\n") && c.ends_with("----\n")).map(String::from).collect::<Vec<_>>();
        let ptys = || blocos().len();
        let resumes = || blocos().iter().filter(|c| c.contains(&format!("'--resume' '{vps}'"))).count();
        let continues = || std::fs::read_to_string(dir.join("ssh-stdin.log")).unwrap_or_default().lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|v| v["sid"] == vps.as_str() && v["arquivos"]["prompt.txt"] == "continue").count();
        let falhas = || core.db.lock().unwrap().query_row(
            "SELECT COUNT(*) FROM events WHERE kind='troca' AND text LIKE 'VPS: troca falhou%'", [], |r| r.get::<_, i64>(0)).unwrap();
        let tick = || core.rt.block_on(crate::switcher::tick_vps(&core));
        let trocas_vps = || std::fs::read_to_string(dir.join("vps-trocas")).unwrap_or_default().lines().count();
        assert!(esperar(10, || ptys() == 1));
        let contas = || (ptys(), resumes(), continues());

        // A VPS está em a@pool (lida pela vigia). A sessão bate o limite e o switcher de lá não acha conta: a troca falha.
        std::fs::write(dir.join("vps-estado"), "idade-da-troca: 4000\nconta ativa: a@pool (sessao: p@x)\n").unwrap();
        assert_eq!(tick(), 0, "sem sessão em limite, nada a reabrir");
        std::fs::write(dir.join("vps-estado"), "idade-da-troca: 4000\nmodo: switcher\n").unwrap();
        core.on_hook("StopFailure", &serde_json::json!({
            "session_id": vps, "error": "rate_limit", "error_details": "You've hit your 5-hour limit"}));
        assert!(esperar(10, || falhas() == 1), "a troca no limite falhou");
        assert_eq!(core.conta_no_limite_vps.lock().unwrap().get(&vps).map(String::as_str), Some("a@pool"));
        assert_eq!(core.session(&vps).unwrap().status.lock().unwrap().as_str(), "limite");

        // (1) Mesma conta da hora do limite: espera o reset, nenhum reinício.
        std::fs::write(dir.join("vps-estado"), "idade-da-troca: 4000\nconta ativa: a@pool (sessao: p@x)\n").unwrap();
        assert_eq!(tick(), 0);
        assert_eq!(tick(), 0);
        assert_eq!((ptys(), resumes(), continues()), (1, 0, 0), "mesma conta: nenhum reinício");
        assert_eq!(core.session(&vps).unwrap().status.lock().unwrap().as_str(), "limite");

        // (2) O switcher de lá pegou b@pool depois do limite: 1 reinício com --resume e 1 "continue".
        std::fs::write(dir.join("vps-estado"), "idade-da-troca: 30\nconta ativa: b@pool (sessao: p@x)\n").unwrap();
        let velha = core.session(&vps).unwrap();
        assert_eq!(tick(), 1);
        assert!(!velha.alive.load(Ordering::Relaxed), "o processo antigo foi encerrado");
        assert!(esperar(10, || core.session(&vps).is_some_and(|s| !Arc::ptr_eq(&s, &velha) && s.alive.load(Ordering::Relaxed))));
        assert!(esperar(10, || contas() == (2, 1, 1)), "1 reinício com --resume e 1 continue: {:?}", contas());
        assert_eq!(trocas_vps(), 0, "o Maestro não troca a conta: a troca é do switcher de lá");

        // (3) Dois ticks seguidos sem troca nova: nada, nem com a sessão de novo em limite na conta nova.
        assert_eq!(tick(), 0);
        core.set_status(&core.session(&vps).unwrap(), "limite");
        assert_eq!(tick(), 0);
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert_eq!(contas(), (2, 1, 1), "sem troca nova, sem reinício repetido");

        // (4) Outra troca (c@pool): mais um reinício, um só.
        std::fs::write(dir.join("vps-estado"), "idade-da-troca: 10\nconta ativa: c@pool (sessao: p@x)\n").unwrap();
        assert_eq!(tick(), 1);
        assert_eq!(tick(), 0);
        assert!(esperar(10, || core.session(&vps).is_some_and(|s| s.alive.load(Ordering::Relaxed))));
        assert!(esperar(10, || contas() == (3, 2, 2)), "o continue não aceito do reinício anterior não se repete: {:?} {:?}", contas(), blocos());

        // (5) Em limite sem conta anotada (o Maestro não tinha lido a VPS no limite): o tick só anota, não reabre.
        core.conta_no_limite_vps.lock().unwrap().remove(&vps);
        core.set_status(&core.session(&vps).unwrap(), "limite");
        assert_eq!(tick(), 0);
        assert_eq!(core.conta_no_limite_vps.lock().unwrap().get(&vps).map(String::as_str), Some("c@pool"));
        // (6) Em erro de API (não é limite): a troca de conta não a reabre nem zera as tentativas dela.
        core.set_status(&core.session(&vps).unwrap(), "erro");
        core.session(&vps).unwrap().retries.store(7, Ordering::Relaxed);
        std::fs::write(dir.join("vps-estado"), "idade-da-troca: 10\nconta ativa: d@pool (sessao: p@x)\n").unwrap();
        assert_eq!(tick(), 0, "sessão em erro não é reaberta pela troca");
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert_eq!(contas(), (3, 2, 2));
        assert_eq!(core.session(&vps).unwrap().retries.load(Ordering::Relaxed), 7);
        eprintln!("dbg prompts: {}", std::fs::read_to_string(dir.join("ssh-stdin.log")).unwrap_or_default().lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()).map(|v| v["arquivos"]["prompt.txt"].to_string()).collect::<Vec<_>>().join(" | "));
        eprintln!("dbg: ptys={} resumes={} continues={} trocas_vps={}", ptys(), resumes(), continues(), trocas_vps());
        encerrar(&core);
    }

    /// Card: o "continue" da rotina retomar-limite-vps. (1) Sessão da VPS trabalhando: recusa (já voltou).
    /// (2) Em `limite`, mas o processo já caiu (o kill da rotina na VPS): a mensagem "continue" de `rotina:<origem>`
    /// entra no banco e a reabre com `--resume`. (3) Viva em `limite` (o kill não pegou): reinicia com `--resume` e o
    /// "continue" no prompt. (4) Sessão do Mac, (5) sid desconhecido e (6) sessão que saiu da cadeira: recusa, sem
    /// mensagem nenhuma.
    #[test]
    fn continue_de_rotina_so_retoma_cadeira_da_vps_parada() {
        let (core, dir) = core_com_vps();
        let vps = sentar_de_teste(&core, &dir, "pesquisador-pessoal", db::ORQ_PESSOAL);
        assentar(&core, "pesquisador-pessoal", &vps);
        let mac = sentar_de_teste(&core, &dir, "dev-pessoal", db::ORQ_PESSOAL);
        assentar(&core, "dev-pessoal", &mac);
        let resumes = || std::fs::read_to_string(dir.join("ssh-args.log")).unwrap_or_default()
            .split_inclusive("----\n").filter(|c| c.starts_with("-tt\n") && c.contains(&format!("'--resume' '{vps}'"))).count();
        let msgs = || -> Vec<(String, String, String)> {
            let db = core.db.lock().unwrap();
            let mut st = db.prepare("SELECT from_sid,to_sid,text FROM messages WHERE from_sid LIKE 'rotina:%' ORDER BY id").unwrap();
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
        };
        assert!(esperar(10, || core.session(&vps).is_some_and(|s| s.alive.load(Ordering::Relaxed))));
        assert!(core.session(&vps).unwrap().remota && !core.session(&mac).unwrap().remota);

        // (1) Trabalhando: já voltou, a rotina não empurra prompt.
        core.set_status(&core.session(&vps).unwrap(), "trabalhando");
        let e = core.continue_de_rotina("retomar-limite-vps", &vps).unwrap_err();
        assert!(e.contains("já voltou"), "{e}");

        // (2) Limite e a rotina matou o claude de lá: o ssh do PTY cai e a sessão fica encerrada (sem card, o Maestro
        // não a reabre sozinho). O continue a reabre com --resume.
        let velha = core.session(&vps).unwrap();
        core.set_status(&velha, "limite");
        unsafe { libc::kill(velha.pid.unwrap() as i32, libc::SIGTERM) };
        assert!(esperar(10, || velha.status.lock().unwrap().as_str() == "encerrada"), "o processo caiu");
        let antes = resumes();
        let modo = core.continue_de_rotina("retomar-limite-vps", &vps).unwrap();
        assert!(modo.starts_with("mensagem "), "{modo}");
        assert_eq!(msgs(), vec![("rotina:retomar-limite-vps".to_string(), vps.clone(), "continue".to_string())]);
        assert!(esperar(10, || core.session(&vps).is_some_and(|s| !Arc::ptr_eq(&s, &velha) && s.alive.load(Ordering::Relaxed))),
                "reaberta");
        assert!(esperar(10, || resumes() == antes + 1), "com --resume");

        // (3) Viva em limite (o kill não pegou): reinicia com --resume, uma vez.
        let viva = core.session(&vps).unwrap();
        core.set_status(&viva, "limite");
        assert_eq!(core.continue_de_rotina("retomar-limite-vps", &vps).unwrap(), "reinicio");
        assert!(esperar(15, || core.session(&vps).is_some_and(|s| !Arc::ptr_eq(&s, &viva) && s.alive.load(Ordering::Relaxed))));
        assert!(esperar(10, || resumes() == antes + 2), "reinício com --resume");

        // (4) Sessão do Mac em limite: nunca.
        core.set_status(&core.session(&mac).unwrap(), "limite");
        let e = core.continue_de_rotina("retomar-limite-vps", &mac).unwrap_err();
        assert!(e.contains("sessão do Mac"), "{e}");
        // (5) sid desconhecido.
        assert!(core.continue_de_rotina("retomar-limite-vps", "00000000-0000-0000-0000-000000000000").is_err());
        // (6) Saiu da cadeira (outra sentada no lugar): recusa.
        core.db.lock().unwrap().execute("DELETE FROM assentos WHERE sid=?1", params![vps]).unwrap();
        core.set_status(&core.session(&vps).unwrap(), "limite");
        let e = core.continue_de_rotina("retomar-limite-vps", &vps).unwrap_err();
        assert!(e.contains("saiu da cadeira"), "{e}");
        assert_eq!(msgs().len(), 1, "recusa não grava mensagem");
        assert!(core.session(&mac).unwrap().alive.load(Ordering::Relaxed), "a sessão do Mac segue intocada");
        encerrar(&core);
    }

    /// Card: o transcript que o hook da VPS manda (caminho de lá) vira o do espelho no Mac para os leitores, e o
    /// espelho copia o de lá para ele (aqui um ssh de mentira que roda o `tail` no disco local).
    #[test]
    fn transcript_da_sessao_vps_e_lido_do_espelho_no_mac() {
        use std::io::Write;
        let (mut core, dir) = core_com_vps();
        let ssh = crate::remoto::tests::ssh_local_de_teste(&dir);
        Arc::get_mut(&mut core).unwrap().espelho_bin = ssh.to_string_lossy().to_string();
        let sid = sentar_de_teste(&core, &dir, "pesquisador-pessoal", db::ORQ_PESSOAL);
        let s = core.session(&sid).unwrap();
        let la = dir.join("vps/projects/-home-usuario-x").join(format!("{sid}.jsonl"));
        std::fs::create_dir_all(la.parent().unwrap()).unwrap();
        std::fs::write(&la, "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"oi da VPS\"}]}}\n").unwrap();
        core.on_hook("SessionStart", &serde_json::json!({ "session_id": sid, "transcript_path": la.to_string_lossy() }));
        let mac = crate::metrics::transcript_guess(&s.cwd, &sid);
        assert_eq!(s.transcript.lock().unwrap().as_deref(), Some(mac.to_string_lossy().as_ref()), "os leitores leem o espelho");
        assert_eq!(s.transcript_remoto.lock().unwrap().as_deref(), Some(la.to_string_lossy().as_ref()));
        let mut vivas = Default::default();
        assert_eq!(crate::remoto::rodada_do_espelho(&core, &mut vivas), 1);
        assert_eq!(std::fs::read(&mac).unwrap(), std::fs::read(&la).unwrap());
        assert!(crate::core::read_transcript_tail(&mac.to_string_lossy(), 5).contains("oi da VPS"), "o ler_saida lê o espelho");
        // Depois que cai, uma última rodada traz o fim; a seguinte já não copia.
        std::fs::OpenOptions::new().append(true).open(&la).unwrap().write_all(b"{\"fim\":1}\n").unwrap();
        core.kill(&s);
        assert!(esperar(10, || morta(&core, &sid)));
        assert_eq!(crate::remoto::rodada_do_espelho(&core, &mut vivas), 1);
        assert_eq!(std::fs::read(&mac).unwrap(), std::fs::read(&la).unwrap());
        assert_eq!(crate::remoto::rodada_do_espelho(&core, &mut vivas), 0);
        // No hook de fim de turno e de diálogo, o espelho roda antes de o Maestro tratar o evento (até o da sessão
        // que nasce e cai entre duas rodadas da thread); nos outros eventos, e na sessão local, não.
        std::fs::OpenOptions::new().append(true).open(&la).unwrap().write_all(b"{\"stop\":1}\n").unwrap();
        assert!(!crate::remoto::espelhar_no_hook(&core, "UserPromptSubmit", &sid, None));
        assert!(crate::remoto::espelhar_no_hook(&core, "Stop", &sid, None), "Stop espelha");
        assert_eq!(std::fs::read(&mac).unwrap(), std::fs::read(&la).unwrap());
        assert!(crate::remoto::espelhar_no_hook(&core, "Notification", &sid, Some(&la.to_string_lossy())));
        let local = sentar_de_teste(&core, &dir, "dev-pessoal", db::ORQ_PESSOAL);
        assert!(!crate::remoto::espelhar_no_hook(&core, "Stop", &local, Some(&la.to_string_lossy())), "a local não espelha");
        std::fs::remove_dir_all(mac.parent().unwrap()).ok();
        encerrar(&core);
    }

    /// Card (parecer da revisora): com a RAM do Mac acima do teto, a sessão da VPS também volta pelo revive e
    /// pela retomada depois do reinício do app (fora do `mem_room` em todos os caminhos); a local segue barrada.
    #[test]
    fn revive_e_retomada_no_boot_da_sessao_vps_ignoram_a_ram_do_mac() {
        let (core, dir) = core_com_vps();
        let vps = sentar_de_teste(&core, &dir, "pesquisador-pessoal", db::ORQ_PESSOAL);
        let local = sentar_de_teste(&core, &dir, "dev-pessoal", db::ORQ_PESSOAL);
        for (c, sid) in [("pesquisador-pessoal", &vps), ("dev-pessoal", &local)] {
            core.db.lock().unwrap().execute(
                "INSERT INTO assentos(cadeira,pessoal,equipe,sid,pedido,pasta,desde) VALUES(?1,1,0,?2,NULL,'/x',1)",
                params![c, sid]).unwrap();
        }
        let ptys = || std::fs::read_to_string(dir.join("ssh-args.log")).unwrap_or_default()
            .split_inclusive("----\n").filter(|c| c.starts_with("-tt\n")).count();
        let claudes = || std::fs::read_to_string(dir.join("args.log")).unwrap_or_default().matches("----\n").count();
        assert!(esperar(10, || ptys() == 1 && claudes() == 1), "ptys {} claudes {}", ptys(), claudes());
        // RAM do Mac acima do teto.
        core.mem_total.store(4 << 30, Ordering::Relaxed);
        core.mem_used.store(4 << 30, Ordering::Relaxed);
        assert!(core.mem_room().is_err());
        // Revive: as duas caíram; a da VPS volta (um ssh novo, com --resume), a local fica.
        for sid in [&vps, &local] {
            core.kill(&core.session(sid).unwrap());
            assert!(esperar(10, || morta(&core, sid)));
        }
        core.revive(&core.session(&vps).unwrap());
        core.revive(&core.session(&local).unwrap());
        assert!(esperar(10, || ptys() == 2), "o revive da VPS não passou pelo mem_room");
        assert!(esperar(10, || core.session(&vps).is_some_and(|s| s.remota && s.alive.load(Ordering::Relaxed))));
        let ultimo = std::fs::read_to_string(dir.join("ssh-args.log")).unwrap();
        assert!(ultimo.rsplit("-tt\n").next().unwrap().contains(&format!("'--resume' '{vps}'")), "volta com o histórico");
        // Card: o preparo do revive (antes do ssh do PTY) leva o sid, para encerrar o claude antigo de lá.
        let preparos = || std::fs::read_to_string(dir.join("ssh-stdin.log")).unwrap_or_default().lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["sid"].as_str().unwrap_or("").to_string()).collect::<Vec<_>>();
        assert_eq!(preparos(), vec![vps.clone(), vps.clone()], "nascer + revive, cada um com o seu sid");
        let chamadas = std::fs::read_to_string(dir.join("ssh-args.log")).unwrap();
        let ordem: Vec<bool> = chamadas.split_inclusive("----\n")
            .filter(|c| c.starts_with("-tt\n") || c.contains("\npython3 -c ")).map(|c| c.starts_with("-tt\n")).collect();
        assert_eq!(ordem, vec![false, true, false, true], "o preparo (que encerra o antigo) vem antes de cada PTY");
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert_eq!(claudes(), 1, "a local segue barrada pela RAM no revive");
        assert!(morta(&core, &local));
        // Retomada no boot: as duas fora do mapa e anotadas; só a da VPS volta.
        core.kill(&core.session(&vps).unwrap());
        assert!(esperar(10, || morta(&core, &vps)));
        core.sessions.lock().unwrap().clear();
        db::set_setting(&core.db.lock().unwrap(), "retomar_no_boot", &format!("{vps}:ociosa,{local}:trabalhando"));
        // Card: o claude antigo dela ficou vivo na VPS; o preparo da retomada o encerra e o Maestro registra.
        std::fs::write(dir.join("vps-claude-velho"), "4242").unwrap();
        core.resume_after_boot();
        assert!(esperar(10, || ptys() == 3), "a retomada da VPS não passou pelo mem_room");
        assert_eq!(preparos().last(), Some(&vps), "a retomada no boot também leva o sid ao preparo");
        let ev: Vec<String> = {
            let db = core.db.lock().unwrap();
            let mut st = db.prepare("SELECT text FROM events WHERE kind='retomada' AND sid=?1").unwrap();
            st.query_map(params![vps], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
        };
        assert!(ev.iter().any(|t| t.contains("claude antigo com o mesmo session id encerrado na VPS") && t.contains("4242 TERM")), "{ev:?}");
        assert!(esperar(10, || core.session(&vps).is_some_and(|s| s.alive.load(Ordering::Relaxed))));
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert_eq!(claudes(), 1, "a local segue barrada pela RAM na retomada");
        assert!(core.session(&local).is_none());
        encerrar(&core);
    }

    /// Card: o reinício com `--resume` passa pelo `revive`, que só reabre sessão de cadeira sentada (I1).
    fn assentar(core: &Arc<Core>, cadeira: &str, sid: &str) {
        core.db.lock().unwrap().execute(
            "INSERT INTO assentos(cadeira,pessoal,equipe,sid,pedido,pasta,desde) VALUES(?1,1,0,?2,NULL,'/x',1)",
            params![cadeira, sid]).unwrap();
    }

    fn sentar_de_teste(core: &Arc<Core>, dir: &Path, cadeira: &str, task: &str) -> String {
        core.spawn_session(SessionSpec {
            task_id: task.into(), name: cadeira.into(), role: "trabalhador".into(),
            cwd: dir.join(cadeira).to_string_lossy().to_string(), prompt: "card".into(), parent: None,
            resume_id: None, nova_id: None, restarts: 0, no_prompt: vec![], cadeira: Some(cadeira.into()),
        }).unwrap()
    }

    /// Argumento que segue `flag` numa chamada do `claude` de mentira.
    fn arg_de(chamada: &str, flag: &str) -> Option<String> {
        let linhas: Vec<&str> = chamada.lines().collect();
        const FLAGS: [&str; 11] = ["--resume", "--session-id", "--settings", "--mcp-config", "--append-system-prompt", "-n",
                                   "--strict-mcp-config", "--setting-sources", "--plugin-dir", "--dangerously-skip-permissions", "----"];
        linhas.iter().position(|l| *l == flag).map(|i| linhas[i + 1..].iter().take_while(|l| !FLAGS.contains(l)).cloned().collect::<Vec<_>>().join("\n"))
    }

    /// §2: a sessão da cadeira nasce com o CLAUDE.md em camadas (rig → pod → cadeira) no
    /// `--append-system-prompt`, só os MCPs da lista dela (mais o do Maestro) com `--strict-mcp-config`, e
    /// `--plugin-dir` quando a cadeira tem `plugin/`. A coluna `sessions.cadeira` é gravada.
    #[test]
    fn sessao_da_cadeira_nasce_com_claude_md_em_camadas_mcps_dela_e_plugin() {
        let (core, dir) = core_de_teste();
        let rig = crate::rig::pasta(&dir);
        std::fs::create_dir_all(rig.join("rigs/dados/principal")).unwrap();
        std::fs::write(rig.join("rigs/dados/CLAUDE.md"), "CAMADA-RIG-DADOS").unwrap();
        std::fs::write(rig.join("rigs/dados/principal/CLAUDE.md"), "CAMADA-POD-PRINCIPAL").unwrap();
        std::fs::write(rig.join("cadeiras/dev-dados/CLAUDE.md"), "CAMADA-CADEIRA-DEV").unwrap();
        std::fs::create_dir_all(rig.join("cadeiras/dev-dados/plugin/.claude-plugin")).unwrap();
        {
            let db = core.db.lock().unwrap();
            for (n, u) in [("taskdex", "https://taskdex.exemplo/mcp"), ("dados-app", "https://dados.exemplo/mcp"), ("notion", "https://notion.exemplo/mcp"), ("passbolt", "https://passbolt.exemplo/mcp")] {
                db.execute("INSERT INTO mcps(name,url,header,secret,enabled) VALUES(?1,?2,NULL,'',1)", params![n, u]).unwrap();
            }
        }
        let sid = sentar_de_teste(&core, &dir, "dev-dados", db::ORQ);
        let c = chamada(&dir, 1);
        let sistema = arg_de(&c, "--append-system-prompt").unwrap();
        let (a, b, d) = (sistema.find("CAMADA-RIG-DADOS").unwrap(), sistema.find("CAMADA-POD-PRINCIPAL").unwrap(), sistema.find("CAMADA-CADEIRA-DEV").unwrap());
        assert!(a < b && b < d, "rig → pod → cadeira: {sistema}");
        assert!(sistema.contains("fila da sua cadeira"), "o agente sabe que recebe cards um a um: {sistema}");
        assert!(c.lines().any(|l| l == "--strict-mcp-config"), "lista de MCPs liga o strict: {c}");
        // O valor do --plugin-dir é a linha seguinte (depois vem o prompt).
        assert_eq!(arg_de(&c, "--plugin-dir").unwrap().lines().next().unwrap(), rig.join("cadeiras/dev-dados/plugin").to_string_lossy());
        let mcp: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("sessions").join(&sid).join("mcp.json")).unwrap()).unwrap();
        let mut nomes: Vec<&String> = mcp["mcpServers"].as_object().unwrap().keys().collect();
        nomes.sort();
        assert_eq!(nomes, ["dados-app", "maestro", "taskdex"], "só os da lista da cadeira e o do Maestro");
        let cadeira: Option<String> = core.db.lock().unwrap().query_row("SELECT cadeira FROM sessions WHERE id=?1", params![sid], |r| r.get(0)).unwrap();
        assert_eq!(cadeira.as_deref(), Some("dev-dados"));
        assert_eq!(core.session(&sid).unwrap().cadeira.as_deref(), Some("dev-dados"));
        encerrar(&core);
    }

    /// ADR 008: o `env` da cadeira chega ao ambiente da sessão sentada nela (a credencial de dev/sandbox do QA), por
    /// cima do ambiente de login; as variáveis do próprio Maestro (MAESTRO_SID, PATH) não são trocadas pelo
    /// catálogo. Cadeira sem `env` não ganha nada.
    #[test]
    fn env_da_cadeira_chega_a_sessao_sentada() {
        let (core, dir) = core_de_teste();
        std::fs::write(dir.join("claude"), r#"#!/bin/sh
D="$(dirname "$0")"
env > "$D/env.$$.tmp" && mv "$D/env.$$.tmp" "$D/env.$MAESTRO_CADEIRA_TESTE.log"
{ for a in "$@"; do printf '%s\n' "$a"; done; echo '----'; } >> "$D/args.log"
stty raw -echo 2>/dev/null
exec cat > /dev/null
"#).unwrap();
        let yaml = crate::rig::RIG_EMBUTIDO
            .replacen("nome: qa-aws, papel: qa,", "nome: qa-aws, papel: qa, env: { AWS_PROFILE: dev-sandbox, MAESTRO_CADEIRA_TESTE: qa, MAESTRO_SID: falso, PATH: /nada },", 1)
            .replacen("nome: dev-aws, papel: trabalhador,", "nome: dev-aws, papel: trabalhador, env: { MAESTRO_CADEIRA_TESTE: dev },", 1);
        let (rig, _) = crate::rig::ler(&yaml, &[]).unwrap();
        *core.rig.write().unwrap() = Arc::new(rig);
        let qa = core.spawn_session(SessionSpec {
            task_id: db::ORQ.into(), name: "qa-aws".into(), role: "qa".into(),
            cwd: dir.join("qa").to_string_lossy().to_string(), prompt: "teste".into(), parent: None,
            resume_id: None, nova_id: None, restarts: 0, no_prompt: vec![], cadeira: Some("qa-aws".into()),
        }).unwrap();
        sentar_de_teste(&core, &dir, "dev-aws", db::ORQ);
        let env_de = |quem: &str| -> std::collections::HashMap<String, String> {
            let arq = dir.join(format!("env.{quem}.log"));
            assert!(esperar(10, || arq.is_file()), "a sessão {quem} não gravou o env");
            std::fs::read_to_string(arq).unwrap().lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
        };
        let e = env_de("qa");
        assert_eq!(e.get("AWS_PROFILE").map(String::as_str), Some("dev-sandbox"), "o env da cadeira chega à sessão");
        assert_eq!(e.get("MAESTRO_SID").map(String::as_str), Some(qa.as_str()), "o catálogo não troca o sid da sessão");
        assert_eq!(e.get("PATH"), Some(&core.env_path), "nem o PATH do Maestro");
        let d = env_de("dev");
        assert!(!d.contains_key("AWS_PROFILE") || d.get("AWS_PROFILE") == std::env::var("AWS_PROFILE").ok().as_ref(),
            "o env do QA não vaza para outra cadeira: {:?}", d.get("AWS_PROFILE"));
        encerrar(&core);
    }

    /// Débito da demanda (ADR 008, design: "ela não herda a de produção"): a sessão do QA não herda o ambiente
    /// do shell de login nem o do processo do Maestro (onde moram as chaves exportadas no .zshrc, ex.:
    /// SIA_PRD_CF_ACCESS_CLIENT_SECRET, DADOS_MCP_AUTH, AWS_*, GOOGLE_APPLICATION_CREDENTIALS): fica só com o básico
    /// do sistema (HOME, USER, TMPDIR...), o `env` da cadeira e as variáveis do Maestro. As outras cadeiras seguem
    /// com o login.
    #[test]
    fn sessao_do_qa_nao_herda_o_ambiente_de_login() {
        assert!(!super::herda_do_login("qa", "SIA_PRD_CF_ACCESS_CLIENT_SECRET"));
        for k in ["AWS_ACCESS_KEY_ID", "AWS_PROFILE", "GOOGLE_APPLICATION_CREDENTIALS", "CLOUDSDK_CONFIG", "DADOS_MCP_AUTH", "TASKDEX_MCP_KEY", "GH_TOKEN"] {
            assert!(!super::herda_do_login("qa", k), "{k}");
            assert!(super::herda_do_login("trabalhador", k) && super::herda_do_login("revisor", k), "{k}: as outras cadeiras seguem com o login");
        }
        for k in ["HOME", "USER", "LOGNAME", "SHELL", "TMPDIR", "LC_ALL", "__CF_USER_TEXT_ENCODING"] {
            assert!(super::herda_do_login("qa", k), "{k}");
        }
        let (core, dir) = core_de_teste();
        std::fs::write(dir.join("claude"), r#"#!/bin/sh
D="$(dirname "$0")"
env > "$D/env.$$.tmp" && mv "$D/env.$$.tmp" "$D/env.$MAESTRO_CADEIRA_TESTE.log"
stty raw -echo 2>/dev/null
exec cat > /dev/null
"#).unwrap();
        let yaml = crate::rig::RIG_EMBUTIDO
            .replacen("nome: qa-aws, papel: qa,", "nome: qa-aws, papel: qa, env: { AWS_PROFILE: dev-sandbox, MAESTRO_CADEIRA_TESTE: qa },", 1)
            .replacen("nome: dev-aws, papel: trabalhador,", "nome: dev-aws, papel: trabalhador, env: { MAESTRO_CADEIRA_TESTE: dev },", 1);
        let (rig, _) = crate::rig::ler(&yaml, &[]).unwrap();
        *core.rig.write().unwrap() = Arc::new(rig);
        core.spawn_session(SessionSpec {
            task_id: db::ORQ.into(), name: "qa-aws".into(), role: "qa".into(),
            cwd: dir.join("qa").to_string_lossy().to_string(), prompt: "teste".into(), parent: None,
            resume_id: None, nova_id: None, restarts: 0, no_prompt: vec![], cadeira: Some("qa-aws".into()),
        }).unwrap();
        sentar_de_teste(&core, &dir, "dev-aws", db::ORQ);
        let env_de = |quem: &str| -> std::collections::HashMap<String, String> {
            let arq = dir.join(format!("env.{quem}.log"));
            assert!(esperar(10, || arq.is_file()), "a sessão {quem} não gravou o env");
            std::fs::read_to_string(arq).unwrap().lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
        };
        // O processo do `cargo test` tem CARGO_* no ambiente: faz o papel das chaves do login.
        assert!(std::env::vars().any(|(k, _)| k.starts_with("CARGO")), "o teste precisa de uma variável do processo");
        let qa = env_de("qa");
        let dev = env_de("dev");
        assert!(dev.keys().any(|k| k.starts_with("CARGO")), "a dev herda o ambiente");
        assert!(!qa.keys().any(|k| k.starts_with("CARGO")), "o QA não herda: {:?}", qa.keys().collect::<Vec<_>>());
        assert_eq!(qa.get("AWS_PROFILE").map(String::as_str), Some("dev-sandbox"), "o env da cadeira chega");
        assert_eq!(qa.get("HOME"), std::env::var("HOME").ok().as_ref());
        assert_eq!(qa.get("PATH"), Some(&core.env_path));
        assert!(qa.contains_key("MAESTRO_SID") && qa.get("TERM").map(String::as_str) == Some("xterm-256color"));
        // Credencial em arquivo (decisão do Patrick, 16/11): AWS, gcloud e kube do QA apontam para uma pasta vazia
        // da sessão; o `env` da cadeira vence (AWS_PROFILE acima não é um desses caminhos). A dev não muda.
        let vazia = dir.join("sessions").join(&qa["MAESTRO_SID"]).join("sem-credencial");
        assert!(vazia.is_dir() && std::fs::read_dir(&vazia).unwrap().next().is_none(), "pasta vazia da sessão");
        let v = vazia.to_string_lossy().to_string();
        assert_eq!(qa.get("AWS_CONFIG_FILE"), Some(&format!("{v}/aws-config")));
        assert_eq!(qa.get("AWS_SHARED_CREDENTIALS_FILE"), Some(&format!("{v}/aws-credentials")));
        assert_eq!(qa.get("CLOUDSDK_CONFIG"), Some(&format!("{v}/gcloud")));
        assert_eq!(qa.get("KUBECONFIG"), Some(&format!("{v}/kubeconfig")));
        for k in ["AWS_CONFIG_FILE", "AWS_SHARED_CREDENTIALS_FILE", "CLOUDSDK_CONFIG", "KUBECONFIG"] {
            assert_ne!(dev.get(k).map(|x| x.contains("sem-credencial")), Some(true), "{k}: a dev não muda");
        }
        encerrar(&core);
    }

    /// O `env` da cadeira vence a pasta vazia: o QA com credencial de dev declarada usa a dele.
    #[test]
    fn env_da_cadeira_vence_a_pasta_sem_credencial_do_qa() {
        let (core, dir) = core_de_teste();
        std::fs::write(dir.join("claude"), r#"#!/bin/sh
D="$(dirname "$0")"
env > "$D/env.$$.tmp" && mv "$D/env.$$.tmp" "$D/env.qa.log"
stty raw -echo 2>/dev/null
exec cat > /dev/null
"#).unwrap();
        let yaml = crate::rig::RIG_EMBUTIDO
            .replacen("nome: qa-aws, papel: qa,", "nome: qa-aws, papel: qa, env: { AWS_SHARED_CREDENTIALS_FILE: /tmp/dev-creds },", 1);
        let (rig, _) = crate::rig::ler(&yaml, &[]).unwrap();
        *core.rig.write().unwrap() = Arc::new(rig);
        core.spawn_session(SessionSpec {
            task_id: db::ORQ.into(), name: "qa-aws".into(), role: "qa".into(),
            cwd: dir.join("qa").to_string_lossy().to_string(), prompt: "teste".into(), parent: None,
            resume_id: None, nova_id: None, restarts: 0, no_prompt: vec![], cadeira: Some("qa-aws".into()),
        }).unwrap();
        let arq = dir.join("env.qa.log");
        assert!(esperar(10, || arq.is_file()), "a sessão não gravou o env");
        let env: std::collections::HashMap<String, String> = std::fs::read_to_string(arq).unwrap().lines()
            .filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect();
        assert_eq!(env.get("AWS_SHARED_CREDENTIALS_FILE").map(String::as_str), Some("/tmp/dev-creds"));
        assert!(env.get("AWS_CONFIG_FILE").unwrap().contains("sem-credencial"));
        encerrar(&core);
    }

    /// Comandos `head -c` do `SessionStart` da sessão (os arquivos que o hook reinjeta).
    fn arquivos_do_hook(dir: &Path, sid: &str) -> Vec<String> {
        let settings: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("sessions").join(sid).join("settings.json")).unwrap()).unwrap();
        settings["hooks"]["SessionStart"].as_array().unwrap().iter()
            .filter_map(|e| e["hooks"][0]["command"].as_str()).filter(|c| c.starts_with("head -c")).map(String::from).collect()
    }

    /// §5: a sessão sentada recebe o `lessons*.md` do seu assento pelo hook (nascer, retomar, compactar): a
    /// dev-dados o dela, a revisor-dados o Acme e a revisor-pessoal o `lessons-pessoal.md`, nunca o outro.
    #[test]
    fn sessao_sentada_recebe_o_lessons_do_assento_pelo_hook() {
        let (core, dir) = core_de_teste();
        let cad = crate::rig::pasta(&dir).join("cadeiras");
        std::fs::write(cad.join("dev-dados/lessons.md"), "LICAO-DA-DEV").unwrap();
        let dev = sentar_de_teste(&core, &dir, "dev-dados", db::ORQ);
        let cmds = arquivos_do_hook(&dir, &dev);
        assert_eq!(cmds.len(), 1, "{cmds:?}");
        assert!(cmds[0].contains("rig/cadeiras/dev-dados/lessons.md"), "{cmds:?}");
        let saida = std::process::Command::new("/bin/sh").args(["-c", &cmds[0]]).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&saida.stdout), "LICAO-DA-DEV");
        let revisora = |task: &str, cadeira: &str| core.spawn_session(SessionSpec {
            task_id: task.into(), name: cadeira.into(), role: "revisor".into(),
            cwd: dir.join("rev").to_string_lossy().to_string(), prompt: "parecer".into(), parent: None,
            resume_id: None, nova_id: None, restarts: 0, no_prompt: vec![], cadeira: Some(cadeira.into()),
        }).unwrap();
        let sz = arquivos_do_hook(&dir, &revisora(db::ORQ, "revisor-dados"));
        assert!(sz.len() == 1 && sz[0].ends_with("rig/cadeiras/revisor-dados/lessons.md\" 2>/dev/null || true"), "{sz:?}");
        let ps = arquivos_do_hook(&dir, &revisora(db::ORQ_PESSOAL, "revisor-pessoal"));
        assert!(ps.len() == 1 && ps[0].contains("rig/cadeiras/revisor-pessoal/lessons-pessoal.md"), "{ps:?}");
        // Sessão sem cadeira (V1) não lê lessons nenhum.
        let avulsa = core.spawn_session(SessionSpec {
            task_id: db::ORQ.into(), name: "pesquisa".into(), role: "trabalhador".into(),
            cwd: dir.join("av").to_string_lossy().to_string(), prompt: "x".into(), parent: None,
            resume_id: None, nova_id: None, restarts: 0, no_prompt: vec![], cadeira: None,
        }).unwrap();
        assert!(arquivos_do_hook(&dir, &avulsa).is_empty());
        encerrar(&core);
    }

    /// O pesquisador-dados só tem os MCPs da lista dele; a cadeira sem `mcps` (dev-pessoal) fica com os da V1, e
    /// a sessão sem cadeira (orquestradora, revisor do lote da V1, avulsa) não ganha camada nenhuma.
    #[test]
    fn mcps_por_lista_da_cadeira_e_sessao_sem_cadeira_segue_a_v1() {
        let (core, dir) = core_de_teste();
        core.db.lock().unwrap().execute("INSERT INTO mcps(name,url,header,secret,enabled) VALUES('notion','https://notion.exemplo/mcp',NULL,'',1)", []).unwrap();
        let sid = sentar_de_teste(&core, &dir, "pesquisador-dados", db::ORQ);
        let c = chamada(&dir, 1);
        assert!(arg_de(&c, "--append-system-prompt").unwrap().contains("CLAUDE.md do cadeira pesquisador-dados"));
        assert!(c.lines().all(|l| l != "--plugin-dir"));
        let mcp = std::fs::read_to_string(dir.join("sessions").join(&sid).join("mcp.json")).unwrap();
        assert!(!mcp.contains("notion"), "pesquisador-dados só tem dados-app: {mcp}");

        // Assistente (sem lista): os MCPs da V1 do modo pessoal.
        let a = sentar_de_teste(&core, &dir, "dev-pessoal", db::ORQ_PESSOAL);
        assert!(std::fs::read_to_string(dir.join("sessions").join(&a).join("mcp.json")).unwrap().contains("notion"));
        assert!(arg_de(&chamada(&dir, 2), "--append-system-prompt").unwrap().contains("MODO PESSOAL"));

        // Sessão sem cadeira: nada de camada, MCPs como na V1.
        let avulsa = core.spawn_session(SessionSpec {
            task_id: db::ORQ.into(), name: "pesquisa".into(), role: "trabalhador".into(),
            cwd: dir.join("av").to_string_lossy().to_string(), prompt: "x".into(), parent: None,
            resume_id: None, nova_id: None, restarts: 0, no_prompt: vec![], cadeira: None,
        }).unwrap();
        let c = chamada(&dir, 3);
        assert!(!arg_de(&c, "--append-system-prompt").unwrap().contains("CLAUDE.md do"), "{c}");
        assert!(c.lines().all(|l| l != "--strict-mcp-config"));
        assert!(std::fs::read_to_string(dir.join("sessions").join(&avulsa).join("mcp.json")).unwrap().contains("notion"));
        encerrar(&core);
    }

    // ---------- fatia 11: permissões liberadas ----------

    fn avulsa_de_teste(core: &Arc<Core>, dir: &Path, task: &str, resume: Option<&str>) -> String {
        core.spawn_session(SessionSpec {
            task_id: task.into(), name: "avulsa".into(), role: "trabalhador".into(),
            cwd: dir.join("av").to_string_lossy().to_string(), prompt: "x".into(), parent: None,
            resume_id: resume.map(String::from), nova_id: None, restarts: 0, no_prompt: vec![], cadeira: None,
        }).unwrap()
    }

    /// Fatia 11: toda sessão (orquestradora, dev, pesquisador, revisora, avulsa, modo pessoal e retomada com
    /// `--resume`) sobe com `--dangerously-skip-permissions`, além do `bypassPermissions` do settings.
    #[test]
    fn toda_sessao_sobe_com_dangerously_skip_permissions() {
        let (core, dir) = core_de_teste();
        orquestradora_viva(&core);
        sentar_de_teste(&core, &dir, "dev-dados", db::ORQ);
        sentar_de_teste(&core, &dir, "pesquisador-dados", db::ORQ);
        core.spawn_session(SessionSpec {
            task_id: db::ORQ.into(), name: "revisor-dados".into(), role: "revisor".into(),
            cwd: dir.join("rev").to_string_lossy().to_string(), prompt: "parecer".into(), parent: None,
            resume_id: None, nova_id: None, restarts: 0, no_prompt: vec![], cadeira: Some("revisor-dados".into()),
        }).unwrap();
        avulsa_de_teste(&core, &dir, db::ORQ, None);
        sentar_de_teste(&core, &dir, "dev-pessoal", db::ORQ_PESSOAL);
        avulsa_de_teste(&core, &dir, db::ORQ, Some("sid-retomado"));
        // Os processos gravam no args.log na ordem em que sobem, não na do spawn: confere as 7 juntas.
        let chamadas: Vec<String> = (1..=7).map(|n| chamada(&dir, n)).collect();
        for c in &chamadas {
            assert!(c.lines().any(|l| l == "--dangerously-skip-permissions"), "chamada sem a flag: {c}");
        }
        assert_eq!(chamadas.iter().filter(|c| c.starts_with("--resume\nsid-retomado\n")).count(), 1, "{chamadas:?}");
        assert_eq!(chamadas.iter().filter(|c| arg_de(c, "-n").is_some_and(|n| n.starts_with("orquestradora"))).count(), 1, "{chamadas:?}");
        // O aviso de primeira vez do modo perigoso continua desligado pelo settings da sessão, e a AskUserQuestion
        // fica bloqueada em toda sessão (achado J1: pergunta ao Patrick é só pelo perguntar_ao_patrick).
        let sids: Vec<String> = core.sessions.lock().unwrap().keys().cloned().collect();
        assert_eq!(sids.len(), 7, "{sids:?}");
        for sid in sids {
            let settings: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("sessions").join(&sid).join("settings.json")).unwrap()).unwrap();
            assert_eq!(settings["skipDangerousModePermissionPrompt"], true);
            assert_eq!(settings["permissions"]["defaultMode"], "bypassPermissions");
            assert!(settings["permissions"]["deny"].as_array().is_some_and(|d| d.iter().any(|t| t == "AskUserQuestion")),
                "AskUserQuestion liberada na sessão {sid}: {settings}");
            assert!(!settings["permissions"]["allow"].as_array().unwrap().iter().any(|t| t == "AskUserQuestion"));
        }
        encerrar(&core);
    }

    /// `claude` de mentira que guarda no `stdin.log` as teclas que o Maestro manda para a sessão.
    fn claude_que_grava_teclas(dir: &Path) {
        std::fs::write(dir.join("claude"), r#"#!/bin/sh
D="$(dirname "$0")"
{ for a in "$@"; do printf '%s\n' "$a"; done; echo '----'; } >> "$D/args.log"
stty raw -echo 2>/dev/null
exec cat >> "$D/stdin.log"
"#).unwrap();
    }

    fn perguntas_de_permissao(core: &Core) -> i64 {
        core.db.lock().unwrap().query_row("SELECT count(*) FROM questions WHERE kind='permissao'", [], |r| r.get(0)).unwrap()
    }

    fn eventos_com(core: &Core, texto: &str) -> Vec<String> {
        let db = core.db.lock().unwrap();
        let mut st = db.prepare("SELECT text FROM events WHERE text LIKE ?1 ORDER BY id").unwrap();
        st.query_map(params![format!("%{texto}%")], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
    }

    fn pedir_permissao(core: &Arc<Core>, sid: &str, msg: &str) {
        core.on_hook("Notification", &serde_json::json!({
            "session_id": sid, "notification_type": "permission_prompt", "message": msg
        }));
    }

    const MENU_SIMPLES: &str = "Bash command\n  git push\nDo you want to proceed?\n❯ 1. Yes\n  2. Yes, and don't ask again for git commands\n  3. No, and tell Claude what to do differently (esc)";

    /// Fatia 11: um `permission_prompt` é aceito sozinho pela `permission_key` (com "sempre" quando o menu
    /// tem), vira evento na Atividade e não abre pergunta na fila nem deixa a sessão `aguardando_voce`.
    #[test]
    fn pedido_de_permissao_e_aceito_sozinho_sem_pergunta_na_fila() {
        let (core, dir) = core_de_teste();
        claude_que_grava_teclas(&dir);
        let sid = avulsa_de_teste(&core, &dir, db::ORQ, None);
        chamada(&dir, 1);
        let s = core.session(&sid).unwrap();
        s.scroll.lock().unwrap().extend_from_slice(MENU_SIMPLES.as_bytes());
        // Como o CLI real manda: mensagem genérica e a ferramenta pendente no transcript.
        let tr = transcript_com(&dir, "Bash", serde_json::json!({"command": "git push"}), false);
        notificar(&core, &sid, "permission_prompt", "Claude needs your permission", Some(&tr));
        assert!(esperar(10, || std::fs::read_to_string(dir.join("stdin.log")).unwrap_or_default() == "2"),
            "tecla de aceite: {:?}", std::fs::read_to_string(dir.join("stdin.log")));
        assert!(esperar(5, || !eventos_com(&core, "permissao aceita sozinha").is_empty()));
        assert_eq!(eventos_com(&core, "permissao aceita sozinha"), ["permissao aceita sozinha: Claude needs your permission"]);
        assert!(fila_voce(&core).is_empty());
        assert_eq!(perguntas_de_permissao(&core), 0);
        assert_ne!(s.status.lock().unwrap().as_str(), "aguardando_voce");
        encerrar(&core);
    }

    /// O menu pode desenhar depois do hook (os 33 pedidos antigos do banco real): o Maestro espera por ele
    /// em vez de desistir, e no menu sem "Yes, and don't ask again" a tecla é o "1".
    #[test]
    fn pedido_de_permissao_espera_o_menu_desenhar() {
        let (core, dir) = core_de_teste();
        claude_que_grava_teclas(&dir);
        let sid = avulsa_de_teste(&core, &dir, db::ORQ, None);
        chamada(&dir, 1);
        let s = core.session(&sid).unwrap();
        pedir_permissao(&core, &sid, "Claude needs your permission");
        std::thread::sleep(std::time::Duration::from_millis(2000));
        assert_eq!(std::fs::read_to_string(dir.join("stdin.log")).unwrap_or_default(), "", "sem menu ainda, nada de tecla");
        s.scroll.lock().unwrap().extend_from_slice(
            "Do you want to proceed?\n❯ 1. Yes\n  2. No, and tell Claude what to do differently (esc)".as_bytes());
        assert!(esperar(10, || std::fs::read_to_string(dir.join("stdin.log")).unwrap_or_default() == "1"));
        assert_eq!(eventos_com(&core, "permissao aceita sozinha"), ["permissao aceita sozinha: Claude needs your permission"]);
        assert_eq!(perguntas_de_permissao(&core), 0);
        assert_ne!(s.status.lock().unwrap().as_str(), "aguardando_voce");
        encerrar(&core);
    }

    /// Hooks repetidos do mesmo `permission_prompt` mandam uma tecla só.
    #[test]
    fn pedido_de_permissao_repetido_manda_uma_tecla_so() {
        let (core, dir) = core_de_teste();
        claude_que_grava_teclas(&dir);
        let sid = avulsa_de_teste(&core, &dir, db::ORQ, None);
        chamada(&dir, 1);
        core.session(&sid).unwrap().scroll.lock().unwrap().extend_from_slice(MENU_SIMPLES.as_bytes());
        pedir_permissao(&core, &sid, "Claude needs your permission to use Bash");
        pedir_permissao(&core, &sid, "Claude needs your permission to use Bash");
        assert!(esperar(10, || !eventos_com(&core, "permissao aceita sozinha").is_empty()));
        std::thread::sleep(std::time::Duration::from_millis(1500));
        assert_eq!(std::fs::read_to_string(dir.join("stdin.log")).unwrap_or_default(), "2");
        assert_eq!(eventos_com(&core, "permissao aceita sozinha").len(), 1);
        assert_eq!(perguntas_de_permissao(&core), 0);
        encerrar(&core);
    }

    /// Com o menu aceito, o Stop que chega logo depois da tecla vale: a sessão fica `ociosa`, não volta a
    /// `trabalhando` por cima dele.
    #[test]
    fn stop_logo_depois_do_aceite_deixa_a_sessao_ociosa() {
        let (core, dir) = core_de_teste();
        claude_que_grava_teclas(&dir);
        let sid = avulsa_de_teste(&core, &dir, db::ORQ, None);
        chamada(&dir, 1);
        let s = core.session(&sid).unwrap();
        s.scroll.lock().unwrap().extend_from_slice(MENU_SIMPLES.as_bytes());
        pedir_permissao(&core, &sid, "Claude needs your permission to use Bash");
        assert!(esperar(10, || std::fs::read_to_string(dir.join("stdin.log")).unwrap_or_default() == "2"));
        core.on_hook("Stop", &serde_json::json!({"session_id": sid}));
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert_eq!(s.status.lock().unwrap().as_str(), "ociosa");
        encerrar(&core);
    }

    /// Sem menu de permissão na tela depois da espera (o --dangerously-skip-permissions ou o Patrick já
    /// resolveram, ou o hook chegou atrasado): nenhuma tecla vai às cegas para a caixa de prompt e o status
    /// não é mexido. O Stop que chegou na janela vale, e a inbox é entregue sem um "1" grudado na frente.
    #[test]
    fn pedido_de_permissao_sem_menu_nao_manda_tecla_nem_trava_a_sessao() {
        let (core, dir) = core_de_teste();
        claude_que_grava_teclas(&dir);
        let sid = avulsa_de_teste(&core, &dir, db::ORQ, None);
        chamada(&dir, 1);
        let s = core.session(&sid).unwrap();
        pedir_permissao(&core, &sid, "Claude needs your permission");
        std::thread::sleep(std::time::Duration::from_millis(200));
        core.on_hook("Stop", &serde_json::json!({"session_id": sid}));
        assert!(esperar(15, || !eventos_com(&core, "sem menu de permissão").is_empty()), "{:?}", eventos_com(&core, "permiss"));
        std::thread::sleep(std::time::Duration::from_millis(500));
        let ev = eventos_com(&core, "sem menu de permissão");
        assert!(ev.len() == 1 && ev[0].ends_with(": Claude needs your permission"), "{ev:?}");
        assert!(eventos_com(&core, "permissao aceita sozinha").is_empty());
        assert_eq!(std::fs::read_to_string(dir.join("stdin.log")).unwrap_or_default(), "", "nenhuma tecla às cegas");
        assert_eq!(s.status.lock().unwrap().as_str(), "ociosa");
        assert_eq!(perguntas_de_permissao(&core), 0);
        s.inbox.lock().unwrap().push_back((1, "[Maestro] oi".into()));
        core.deliver(&s);
        assert!(std::fs::read_to_string(dir.join("stdin.log")).unwrap_or_default().starts_with("\x1b[200~[Maestro] oi"),
            "{:?}", std::fs::read_to_string(dir.join("stdin.log")));
        encerrar(&core);
    }

    /// Transcript JSONL com o turno parado numa chamada de `ferramenta` (já com resultado se `resolvida`).
    fn transcript_com(dir: &Path, ferramenta: &str, input: serde_json::Value, resolvida: bool) -> String {
        let mut linhas = vec![
            serde_json::json!({"type": "user", "message": {"role": "user", "content": "segue o card"}}),
            serde_json::json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": "Vou seguir."}]}}),
            serde_json::json!({"type": "assistant", "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_pendente", "name": ferramenta, "input": input}]}}),
        ];
        if resolvida {
            linhas.push(serde_json::json!({"type": "user", "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_pendente", "content": "ok"}]}}));
        }
        let p = dir.join(format!("transcript-{}.jsonl", uuid::Uuid::new_v4().simple()));
        std::fs::write(&p, linhas.iter().map(|l| l.to_string() + "\n").collect::<String>()).unwrap();
        p.to_string_lossy().to_string()
    }

    /// Hook `Notification` como o CLI real manda (com o `transcript_path`).
    fn notificar(core: &Arc<Core>, sid: &str, tipo: &str, msg: &str, transcript: Option<&str>) {
        let mut p = serde_json::json!({"session_id": sid, "notification_type": tipo, "message": msg});
        if let Some(t) = transcript {
            p["transcript_path"] = serde_json::json!(t);
        }
        core.on_hook("Notification", &p);
    }

    fn teclas(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("stdin.log")).unwrap_or_default()
    }

    fn fila_voce(core: &Core) -> Vec<String> {
        let db = core.db.lock().unwrap();
        let mut st = db.prepare("SELECT question FROM questions WHERE answered_at IS NULL ORDER BY id").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
    }

    /// O vigia de turno parado roda como se o terminal estivesse mudo há mais de STALL_MS.
    fn vigia_depois_de_3_min(core: &Arc<Core>, s: &Session) {
        s.last_out.store(0, Ordering::Relaxed);
        s.last_active.store(0, Ordering::Relaxed);
        core.watch_stalled();
    }

    const ASK_PROD: &str = r#"{"questions": [{"question": "Posso apagar a tabela de produção?", "header": "Prod", "options": [{"label": "Yes"}, {"label": "No"}]}]}"#;

    fn perguntas(core: &Core) -> Vec<(i64, String, String)> {
        let db = core.db.lock().unwrap();
        let mut st = db.prepare("SELECT id, kind, question FROM questions WHERE answered_at IS NULL ORDER BY id").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|r| r.unwrap()).collect()
    }

    fn mensagens_para(core: &Core, sid: &str) -> Vec<String> {
        let db = core.db.lock().unwrap();
        let mut st = db.prepare("SELECT text FROM messages WHERE to_sid=?1 ORDER BY id").unwrap();
        st.query_map(params![sid], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
    }

    /// Pergunta do agente é decisão, não permissão. A AskUserQuestion fica bloqueada no settings (J1), mas se
    /// ainda assim abrir (no CLI real chega como `permission_prompt` com a mensagem genérica "Claude needs your
    /// permission", 26 das 33 do banco real; quem diz que é pergunta é a ferramenta pendente no transcript),
    /// mesmo com cara de menu de permissão ("Do you want" + "1. Yes") o Maestro não escolhe: vira pergunta
    /// `negocio` com o texto e as opções, a sessão fica `aguardando_voce`, o vigia não cola nada dentro do
    /// diálogo, e a resposta do Patrick vai como mensagem (texto livre), nunca como tecla do menu.
    #[test]
    fn pergunta_do_agente_vai_para_o_patrick_e_nao_e_respondida_pelo_maestro() {
        for tela in ["Do you want me to drop the prod table?\n❯ 1. Yes\n  2. No", "Qual ambiente?\n❯ 1. dev\n  2. prd"] {
            let (core, dir) = core_de_teste();
            claude_que_grava_teclas(&dir);
            let sid = avulsa_de_teste(&core, &dir, db::ORQ, None);
            chamada(&dir, 1);
            let s = core.session(&sid).unwrap();
            s.scroll.lock().unwrap().extend_from_slice(tela.as_bytes());
            let tr = transcript_com(&dir, "AskUserQuestion", serde_json::from_str(ASK_PROD).unwrap(), false);
            notificar(&core, &sid, "permission_prompt", "Claude needs your permission", Some(&tr));
            assert!(esperar(10, || fila_voce(&core).len() == 1), "{tela}: {:?}", eventos_com(&core, "permiss"));
            std::thread::sleep(std::time::Duration::from_millis(1500));
            assert_eq!(teclas(&dir), "", "{tela}: opção escolhida no lugar do Patrick");
            assert!(eventos_com(&core, "permissao aceita sozinha").is_empty(), "{tela}");
            let q = perguntas(&core);
            assert_eq!(q.len(), 1, "{q:?}");
            assert_eq!(q[0].1, "negocio", "{tela}: pergunta do agente não é permissão");
            assert!(q[0].2.contains("Posso apagar a tabela de produção?") && q[0].2.contains("Yes") && q[0].2.contains("No"), "{q:?}");
            assert_eq!(s.status.lock().unwrap().as_str(), "aguardando_voce", "{tela}");
            vigia_depois_de_3_min(&core, &s);
            assert_eq!(teclas(&dir), "", "{tela}: o vigia colou dentro do diálogo");
            assert_eq!(s.status.lock().unwrap().as_str(), "aguardando_voce", "{tela}");
            // A resposta do Patrick (texto livre) vai como mensagem à sessão, nunca como tecla do menu: o diálogo
            // é fechado (Esc, sem escolher opção) e a resposta é colada como prompt, chegando de fato ao agente.
            crate::server::responder_pergunta(&core, q[0].0, "não apague; use a de dev");
            assert!(mensagens_para(&core, &sid).iter().any(|m| m.contains("não apague; use a de dev")), "{:?}", mensagens_para(&core, &sid));
            assert!(fila_voce(&core).is_empty());
            assert!(esperar(10, || teclas(&dir).contains("não apague; use a de dev")), "{tela}: a resposta não chegou ao agente: {:?} status={}",
                teclas(&dir), s.status.lock().unwrap());
            assert!(teclas(&dir).starts_with("\x1b\x1b[200~"), "{tela}: a resposta virou tecla do menu: {:?}", teclas(&dir));
            assert_ne!(s.status.lock().unwrap().as_str(), "aguardando_voce", "{tela}");
            encerrar(&core);
        }
    }

    /// J4: diálogo de MCP ou de agente pedindo entrada (elicitation_dialog, elicitation_url_dialog,
    /// agent_needs_input) é decisão ou credencial do Patrick: pergunta `acesso` com o texto da mensagem, sem
    /// tecla, a sessão `aguardando_voce` e o vigia sem mexer nele. Nunca `permissao`.
    #[test]
    fn dialogo_de_entrada_vira_pergunta_de_acesso_com_o_texto() {
        for tipo in ["elicitation_dialog", "elicitation_url_dialog", "agent_needs_input"] {
            let (core, dir) = core_de_teste();
            claude_que_grava_teclas(&dir);
            let sid = avulsa_de_teste(&core, &dir, db::ORQ, None);
            chamada(&dir, 1);
            let s = core.session(&sid).unwrap();
            s.scroll.lock().unwrap().extend_from_slice(MENU_SIMPLES.as_bytes());
            let msg = format!("An MCP server needs your input ({tipo})");
            notificar(&core, &sid, tipo, &msg, None);
            assert!(esperar(10, || fila_voce(&core).len() == 1), "{tipo}: {:?}", eventos_com(&core, ""));
            std::thread::sleep(std::time::Duration::from_millis(1500));
            let q = perguntas(&core);
            assert_eq!(q.len(), 1, "{tipo}: {q:?}");
            assert_eq!(q[0].1, "acesso", "{tipo}");
            assert!(q[0].2.contains(&msg), "{tipo}: {q:?}");
            assert_eq!(perguntas_de_permissao(&core), 0, "{tipo}");
            assert_eq!(teclas(&dir), "", "{tipo}");
            assert_eq!(s.status.lock().unwrap().as_str(), "aguardando_voce", "{tipo}");
            vigia_depois_de_3_min(&core, &s);
            assert_eq!(teclas(&dir), "", "{tipo}: o vigia colou dentro do diálogo");
            // A resposta do Patrick chega ao agente como prompt (o diálogo é fechado sem escolher opção).
            crate::server::responder_pergunta(&core, q[0].0, "token no 1Password zz");
            assert!(esperar(10, || teclas(&dir).contains("token no 1Password zz")), "{tipo}: {:?}", teclas(&dir));
            assert!(teclas(&dir).starts_with("\x1b\x1b[200~"), "{tipo}: {:?}", teclas(&dir));
            assert_ne!(s.status.lock().unwrap().as_str(), "aguardando_voce", "{tipo}");
            encerrar(&core);
        }
    }

    /// Regressão do a34ae07: a pergunta aberta por um diálogo do terminal (`negocio` da AskUserQuestion,
    /// `acesso` dos pedidos de entrada) é fechada quando o turno segue no terminal (Stop), como a `permissao`
    /// era: a sessão sai de `aguardando_voce`, fica `ociosa` e o inbox é entregue. A pergunta do mesmo tipo
    /// feita pelo perguntar_ao_patrick não é do diálogo e continua aberta.
    #[test]
    fn stop_fecha_a_pergunta_do_dialogo_e_entrega_o_inbox() {
        for tipo in ["permission_prompt", "elicitation_dialog", "elicitation_url_dialog", "agent_needs_input"] {
            let (core, dir) = core_de_teste();
            claude_que_grava_teclas(&dir);
            let sid = avulsa_de_teste(&core, &dir, db::ORQ, None);
            chamada(&dir, 1);
            let s = core.session(&sid).unwrap();
            core.db.lock().unwrap().execute(
                "INSERT INTO questions(ts,task_id,sid,kind,question) VALUES(1,?1,?2,'negocio','Do perguntar_ao_patrick?')",
                params![s.task_id, sid]).unwrap();
            let tr = transcript_com(&dir, "AskUserQuestion", serde_json::from_str(ASK_PROD).unwrap(), false);
            let tr = (tipo == "permission_prompt").then_some(tr);
            notificar(&core, &sid, tipo, "Claude needs your input zz", tr.as_deref());
            assert!(esperar(10, || fila_voce(&core).len() == 2), "{tipo}: {:?}", perguntas(&core));
            assert_eq!(s.status.lock().unwrap().as_str(), "aguardando_voce", "{tipo}");
            s.inbox.lock().unwrap().push_back((1, "[Maestro] oi zz".into()));
            core.on_hook("Stop", &serde_json::json!({"session_id": sid}));
            assert_eq!(fila_voce(&core), vec!["Do perguntar_ao_patrick?".to_string()], "{tipo}: pergunta do diálogo seguiu aberta");
            assert!(esperar(5, || teclas(&dir).starts_with("\x1b[200~[Maestro] oi zz")), "{tipo}: inbox não entregue: {:?} status={}",
                teclas(&dir), s.status.lock().unwrap());
            encerrar(&core);
        }
    }

    /// J3: aviso de permissão sem `notification_type` é pedido de permissão: com a ferramenta pendente que não
    /// é AskUserQuestion, segue o mesmo caminho do aceite (tecla, Atividade, nada na fila).
    #[test]
    fn aviso_de_permissao_sem_tipo_e_aceito_como_permission_prompt() {
        let (core, dir) = core_de_teste();
        claude_que_grava_teclas(&dir);
        let sid = avulsa_de_teste(&core, &dir, db::ORQ, None);
        chamada(&dir, 1);
        let s = core.session(&sid).unwrap();
        s.scroll.lock().unwrap().extend_from_slice(MENU_SIMPLES.as_bytes());
        let tr = transcript_com(&dir, "Bash", serde_json::json!({"command": "git push"}), false);
        notificar(&core, &sid, "", "Claude needs your permission to use Bash", Some(&tr));
        assert!(esperar(10, || teclas(&dir) == "2"), "tecla de aceite: {:?} {:?}", teclas(&dir), perguntas(&core));
        assert!(esperar(5, || !eventos_com(&core, "permissao aceita sozinha").is_empty()));
        assert!(fila_voce(&core).is_empty());
        assert_ne!(s.status.lock().unwrap().as_str(), "aguardando_voce");
        encerrar(&core);
    }

    /// J2: `permission_prompt` de verdade (a ferramenta pendente não é AskUserQuestion) cujo menu o Maestro não
    /// reconhece segue tentando por mais janelas; se o menu aparecer, aceita. Se nunca aparecer: aviso na
    /// Atividade e UMA notificação, sem tecla às cegas, sem linha em `questions` e sem `aguardando_voce`
    /// (nenhuma sessão para esperando permissão; o vigia de turno parado segue cuidando).
    #[test]
    fn permissao_com_menu_nao_reconhecido_nao_para_a_sessao() {
        let (core, dir) = core_de_teste();
        claude_que_grava_teclas(&dir);
        let sid = avulsa_de_teste(&core, &dir, db::ORQ, None);
        chamada(&dir, 1);
        let s = core.session(&sid).unwrap();
        s.scroll.lock().unwrap().extend_from_slice("Bash command\n  rm -rf build\nPermitir?\n❯ Sim\n  Não".as_bytes());
        let tr = transcript_com(&dir, "Bash", serde_json::json!({"command": "rm -rf build-j2"}), false);
        let msg = "Claude needs your permission (J2 menu estranho)";
        notificar(&core, &sid, "permission_prompt", msg, Some(&tr));
        let avisos = || eventos_com(&core, "menu de permissão não reconhecido");
        let notificacoes = || NOTIFICACOES.lock().unwrap().iter().filter(|(_, b)| b.contains("J2 menu estranho")).count();
        // Antes da janela longa acabar não desiste: nada de aviso, fila ou status mudado.
        std::thread::sleep(std::time::Duration::from_secs(9));
        assert!(avisos().is_empty(), "desistiu cedo: {:?}", avisos());
        assert!(esperar(ESPERA_TOTAL_MENU_PERMISSAO.as_secs() + 10, || !avisos().is_empty()), "{:?}", eventos_com(&core, "permiss"));
        assert_eq!(avisos().len(), 1, "{:?}", avisos());
        assert_eq!(notificacoes(), 1);
        assert_eq!(teclas(&dir), "", "tecla às cegas");
        assert!(perguntas(&core).is_empty(), "{:?}", perguntas(&core));
        assert_eq!(s.status.lock().unwrap().as_str(), "trabalhando");
        // O mesmo diálogo avisado de novo pelo CLI não notifica outra vez.
        notificar(&core, &sid, "permission_prompt", msg, Some(&tr));
        std::thread::sleep(ESPERA_TOTAL_MENU_PERMISSAO + std::time::Duration::from_secs(2));
        assert_eq!(notificacoes(), 1, "notificou o mesmo diálogo duas vezes");
        assert!(perguntas(&core).is_empty());
        assert_eq!(s.status.lock().unwrap().as_str(), "trabalhando");
        encerrar(&core);
    }

    /// J2: o menu que só fica reconhecível depois da primeira janela de 8 s ainda é aceito.
    #[test]
    fn permissao_aceita_menu_que_aparece_tarde() {
        let (core, dir) = core_de_teste();
        claude_que_grava_teclas(&dir);
        let sid = avulsa_de_teste(&core, &dir, db::ORQ, None);
        chamada(&dir, 1);
        let s = core.session(&sid).unwrap();
        let tr = transcript_com(&dir, "Bash", serde_json::json!({"command": "git push"}), false);
        notificar(&core, &sid, "permission_prompt", "Claude needs your permission", Some(&tr));
        std::thread::sleep(std::time::Duration::from_secs(9));
        assert_eq!(teclas(&dir), "");
        s.scroll.lock().unwrap().extend_from_slice(MENU_SIMPLES.as_bytes());
        assert!(esperar(ESPERA_TOTAL_MENU_PERMISSAO.as_secs(), || teclas(&dir) == "2"), "{:?}", teclas(&dir));
        assert!(perguntas(&core).is_empty());
        assert_ne!(s.status.lock().unwrap().as_str(), "aguardando_voce");
        encerrar(&core);
    }

    /// Sem menu na tela e com a ferramenta já resolvida no transcript (o pedido passou): só o aviso na
    /// Atividade; nada na fila, nenhuma tecla, e a sessão segue `trabalhando`.
    #[test]
    fn permissao_ja_resolvida_sem_menu_so_fica_na_atividade() {
        let (core, dir) = core_de_teste();
        claude_que_grava_teclas(&dir);
        let sid = avulsa_de_teste(&core, &dir, db::ORQ, None);
        chamada(&dir, 1);
        let s = core.session(&sid).unwrap();
        let tr = transcript_com(&dir, "Bash", serde_json::json!({"command": "ls"}), true);
        notificar(&core, &sid, "permission_prompt", "Claude needs your permission", Some(&tr));
        assert!(esperar(15, || !eventos_com(&core, "sem menu de permissão").is_empty()), "{:?}", eventos_com(&core, "permiss"));
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(teclas(&dir), "");
        assert!(fila_voce(&core).is_empty());
        assert_eq!(s.status.lock().unwrap().as_str(), "trabalhando");
        encerrar(&core);
    }

    /// Fatia 08: a 1ª mensagem pós-instalação vai à orquestradora uma vez só, no boot.
    #[test]
    fn aviso_pos_instalacao_vai_a_orquestradora_uma_vez() {
        let (core, _dir) = core_de_teste();
        db::set_setting(&core.db.lock().unwrap(), "migracao_v2_aviso", "O Maestro foi instalado com o rig por sistema. #318 \"x\": dev-dados → sugerida dev-gcp");
        core.avisos_do_boot(&[]);
        core.avisos_do_boot(&[]);
        let n: i64 = core.db.lock().unwrap().query_row(
            "SELECT count(*) FROM messages WHERE from_sid='maestro' AND text LIKE 'O Maestro foi instalado com o rig por sistema.%'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        assert_eq!(db::setting(&core.db.lock().unwrap(), "migracao_v2_aviso"), None);
        encerrar(&core);
    }
}

/// Card: o PTY master (/dev/ptmx) das sessões que saíram ficava aberto e esgotava os fds do app.
#[cfg(test)]
mod pty_fds {
    use super::teste::{core_de_teste, esperar};
    use super::{SessionSpec, Session};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    const TESTE: &str = "core::pty_fds::sessoes_que_saem_devolvem_os_fds_do_pty";
    const ISOLADO: &str = "MAESTRO_TESTE_PTY_ISOLADO";

    /// `claude` de mentira que, como o de verdade (MCPs, shells em segundo plano), deixa um neto com o slave
    /// do PTY aberto: o `read` do master não vê EOF quando o processo sai.
    const CLAUDE_COM_NETO: &str = r#"#!/bin/sh
D="$(dirname "$0")"
sleep 60 &
echo $! >> "$D/netos"
case "$*" in *SAIR-SOZINHA*) exit 0;; esac
stty raw -echo 2>/dev/null
exec cat > /dev/null
"#;

    /// fds abertos do processo: (total, os de PTY master).
    fn fds() -> (usize, usize) {
        let mut total = 0;
        let mut ptmx = 0;
        let max = unsafe { libc::getdtablesize() };
        for fd in 0..max {
            if unsafe { libc::fcntl(fd, libc::F_GETFD) } == -1 {
                continue;
            }
            total += 1;
            let mut buf = [0u8; libc::PATH_MAX as usize];
            if unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) } == 0 {
                let p = std::ffi::CStr::from_bytes_until_nul(&buf).map(|c| c.to_string_lossy().into_owned()).unwrap_or_default();
                if p == "/dev/ptmx" {
                    ptmx += 1;
                }
            }
        }
        (total, ptmx)
    }

    /// A contagem de fds é do processo inteiro: roda o teste de verdade sozinho num processo filho, sem os
    /// outros testes abrindo e fechando arquivos em paralelo.
    #[test]
    fn sessoes_que_saem_devolvem_os_fds_do_pty() {
        if std::env::var(ISOLADO).is_ok() {
            return contar_fds_abrindo_e_encerrando_sessoes();
        }
        let saida = std::process::Command::new(std::env::current_exe().unwrap())
            .args([TESTE, "--exact", "--test-threads=1", "--nocapture"])
            .env(ISOLADO, "1")
            .output()
            .unwrap();
        let log = format!("{}{}", String::from_utf8_lossy(&saida.stdout), String::from_utf8_lossy(&saida.stderr));
        assert!(saida.status.success() && log.contains("1 passed"), "o teste isolado falhou:\n{log}");
    }

    fn contar_fds_abrindo_e_encerrando_sessoes() {
        let (core, dir) = core_de_teste();
        std::fs::write(&core.claude_bin, CLAUDE_COM_NETO).unwrap();
        let abrir = |nome: &str, prompt: &str| -> Arc<Session> {
            let sid = core.spawn_session(SessionSpec {
                task_id: super::db::ORQ.into(), name: nome.into(), role: "trabalhador".into(),
                cwd: dir.to_string_lossy().to_string(), prompt: prompt.into(), parent: None, resume_id: None,
                nova_id: None, restarts: 0, no_prompt: vec![], cadeira: None,
            }).unwrap();
            core.session(&sid).unwrap()
        };
        // Aquece o que nasce uma vez só (pool do sqlite, runtime, logs) antes de medir.
        let s = abrir("aquecimento", "x");
        assert!(esperar(10, || dir.join("netos").exists()));
        core.kill(&s);
        assert!(esperar(10, || !s.alive.load(Ordering::Relaxed)));
        std::thread::sleep(std::time::Duration::from_millis(500));
        let (total0, ptmx0) = fds();

        const N: usize = 4;
        let mut sessoes = vec![];
        for i in 0..N {
            // Os três caminhos de saída: encerrar (kill), hibernar e a saída natural do processo.
            sessoes.push(("encerrar", abrir(&format!("t-enc-{i}"), "x")));
            sessoes.push(("hibernar", abrir(&format!("t-hib-{i}"), "x")));
            sessoes.push(("sozinha", abrir(&format!("t-soz-{i}"), "SAIR-SOZINHA")));
        }
        let (_, ptmx_vivas) = fds();
        assert!(ptmx_vivas >= ptmx0 + 2 * N, "as sessões abertas usam o PTY: {ptmx0} -> {ptmx_vivas}");
        for (como, s) in &sessoes {
            match *como {
                "encerrar" => core.encerrar_de_proposito(s),
                "hibernar" => {
                    s.hibernated.store(true, Ordering::Relaxed);
                    core.derrubar(s);
                }
                _ => {}
            }
        }
        assert!(esperar(15, || sessoes.iter().all(|(_, s)| !s.alive.load(Ordering::Relaxed))), "todas saíram");
        let voltou = esperar(15, || {
            let (t, p) = fds();
            p <= ptmx0 && t <= total0
        });
        let (total1, ptmx1) = fds();
        for (como, s) in &sessoes {
            assert!(s.master.lock().unwrap().is_none() && s.writer.lock().unwrap().is_none() && s.leitor.lock().unwrap().is_none(),
                "{como} {}: master, writer e leitor soltos", s.name);
        }
        // Os netos `sleep` levam SIGHUP quando o master fecha; o resto sai aqui.
        for pid in std::fs::read_to_string(dir.join("netos")).unwrap_or_default().lines() {
            if let Ok(pid) = pid.trim().parse::<i32>() {
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
        super::teste::encerrar(&core);
        println!("fds: antes {total0} (ptmx {ptmx0}), depois de {} sessões {total1} (ptmx {ptmx1})", sessoes.len());
        assert!(voltou, "fds não voltaram ao inicial: total {total0} -> {total1}, ptmx {ptmx0} -> {ptmx1}");
    }
}
