use crate::core::{Core, Out};
use crate::db::now;
use axum::{
    body::Bytes,
    extract::{ws::Message, Path, Query, State, WebSocketUpgrade},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use futures::{SinkExt, StreamExt};
use rusqlite::params;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tower_http::services::{ServeDir, ServeFile};

type Q = Query<HashMap<String, String>>;
type S = State<Arc<Core>>;

fn token_of(h: &HeaderMap, q: &HashMap<String, String>) -> String {
    h.get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|s| s.to_string())
        .or_else(|| q.get("token").cloned())
        .unwrap_or_default()
}

fn authed(core: &Core, h: &HeaderMap, q: &HashMap<String, String>) -> bool {
    let t = token_of(h, q);
    if t.is_empty() {
        return false;
    }
    t == core.ui_token
}

fn is_desktop(core: &Core, h: &HeaderMap, q: &HashMap<String, String>) -> bool {
    token_of(h, q) == core.ui_token
}

fn deny() -> Response {
    (StatusCode::UNAUTHORIZED, "não autorizado").into_response()
}

fn cmd_out(cmd: &str, args: &[&str]) -> Option<String> {
    std::process::Command::new(cmd)
        .args(args)
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

/// O primeiro IPv4 do Tailscale (100.64.0.0/10, a faixa CGNAT que ele usa) num texto: a saída do `tailscale ip -4`
/// ou do `ifconfig` (`inet 100.x.y.z`). Card (QA): aberto pelo Finder/launchd, sem TERM nem SHLVL, o CLI do
/// app imprime no stdout "The Tailscale GUI failed to start: ..." com exit 0; texto que não é IP nunca vira host.
pub fn ip_tailscale(texto: &str) -> Option<String> {
    texto
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .filter_map(|t| t.parse::<std::net::Ipv4Addr>().ok())
        .find(|ip| ip.octets()[0] == 100 && (ip.octets()[1] & 0xC0) == 64)
        .map(|ip| ip.to_string())
}

pub fn addresses() -> Value {
    let lan = cmd_out("/usr/sbin/ipconfig", &["getifaddr", "en0"]).or_else(|| cmd_out("/usr/sbin/ipconfig", &["getifaddr", "en1"]));
    // O CLI do app só responde com TERM definido (o Maestro.app nasce sem ele); se ainda assim não vier um IP, o
    // `ifconfig` mostra o IP da interface utun do Tailscale.
    let cli = |p: &str| {
        std::process::Command::new(p).args(["ip", "-4"]).env("TERM", std::env::var("TERM").unwrap_or_else(|_| "dumb".into())).output().ok()
            .and_then(|o| ip_tailscale(&String::from_utf8_lossy(&o.stdout)))
    };
    let ts = ["/Applications/Tailscale.app/Contents/MacOS/Tailscale", "/opt/homebrew/bin/tailscale", "/usr/local/bin/tailscale"]
        .iter()
        .find_map(|p| cli(p))
        .or_else(|| cmd_out("/sbin/ifconfig", &[]).and_then(|s| ip_tailscale(&s.lines().filter(|l| l.trim_start().starts_with("inet ")).collect::<Vec<_>>().join("\n"))));
    json!({ "lan": lan, "tailscale": ts })
}

/// A chave da URL precisa ser a da própria sessão.
fn session_key_ok(core: &Core, sid: &str, key: Option<&String>) -> bool {
    match (core.session(sid), key) {
        (Some(s), Some(k)) => !k.is_empty() && *k == s.key,
        _ => false,
    }
}

async fn hook(State(core): S, Path(ev): Path<String>, Query(q): Q, body: Bytes) -> StatusCode {
    let payload: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
    if !session_key_ok(&core, payload["session_id"].as_str().unwrap_or(""), q.get("key")) {
        return StatusCode::UNAUTHORIZED;
    }
    // Card: a sessão da VPS traz o transcript antes de tratar o fim de turno e o diálogo (sem travar o runtime).
    if crate::remoto::EVENTOS_QUE_ESPELHAM.contains(&ev.as_str()) {
        let (c, e, p) = (core.clone(), ev.clone(), payload.clone());
        let _ = tokio::task::spawn_blocking(move || {
            crate::remoto::espelhar_no_hook(&c, &e, p["session_id"].as_str().unwrap_or(""), p["transcript_path"].as_str())
        }).await;
    }
    core.on_hook(&ev, &payload);
    StatusCode::OK
}

/// Card: as lições da sessão remota (`host: vps`), que não lê o disco do Mac. O `SessionStart` dela faz `curl`
/// aqui, um por arquivo (`i`); a chave é a da própria sessão. Mesmo corte do `head -c` da sessão local.
async fn licoes(State(core): S, Query(q): Q) -> Response {
    let i = q.get("i").map(|x| x.parse::<usize>()).unwrap_or(Ok(0));
    let Ok(i) = i else { return StatusCode::BAD_REQUEST.into_response() };
    match crate::core::licoes_por_key(&core, q.get("key").map(String::as_str).unwrap_or(""), i) {
        Ok(b) => ([(axum::http::header::CONTENT_TYPE, "text/plain; charset=utf-8")], b).into_response(),
        Err(c) => StatusCode::from_u16(c).unwrap_or(StatusCode::UNAUTHORIZED).into_response(),
    }
}

async fn mcp(State(core): S, Query(q): Q, body: Bytes) -> Response {
    let sid = q.get("sid").cloned().unwrap_or_default();
    if !session_key_ok(&core, &sid, q.get("key")) {
        return deny();
    }
    let req: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(_) => return (StatusCode::BAD_REQUEST, "json inválido").into_response(),
    };
    if let Some(arr) = req.as_array() {
        let out: Vec<Value> = arr.iter().filter_map(|r| crate::mcp::handle(&core, &sid, r)).collect();
        if out.is_empty() {
            return StatusCode::ACCEPTED.into_response();
        }
        return Json(Value::Array(out)).into_response();
    }
    match crate::mcp::handle(&core, &sid, &req) {
        Some(v) => Json(v).into_response(),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

async fn state(State(core): S, h: HeaderMap, Query(q): Q) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    let mut v = core.snapshot();
    v["desktop"] = json!(is_desktop(&core, &h, &q));
    Json(v).into_response()
}

/// Corpo de `/api/pedidos`. Aceita também os nomes da antiga `/api/tasks` (prompt, title, cwd, personal),
/// que fica como alias para a aba já aberta no celular.
#[derive(Debug, PartialEq)]
pub struct CorpoPedido {
    pub texto: String,
    pub titulo: String,
    pub pasta: Option<String>,
    pub taskdex: Option<String>,
    pub pessoal: bool,
}

pub fn corpo_do_pedido(b: &Value) -> Result<CorpoPedido, (StatusCode, &'static str)> {
    let campo = |novo: &str, velho: &str| b[novo].as_str().or(b[velho].as_str()).unwrap_or("").trim().to_string();
    let texto = campo("texto", "prompt");
    if texto.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "descreva o pedido"));
    }
    let opt = |x: String| Some(x).filter(|x| !x.is_empty());
    Ok(CorpoPedido {
        texto,
        titulo: campo("titulo", "title"),
        pasta: opt(campo("pasta", "cwd")),
        taskdex: opt(campo("taskdex", "taskdex")),
        pessoal: b["pessoal"].as_bool().or(b["personal"].as_bool()).unwrap_or(false),
    })
}

/// "Novo pedido": cria o pedido em código (origem chat) e avisa a orquestradora.
async fn novo_pedido(State(core): S, h: HeaderMap, Query(q): Q, Json(b): Json<Value>) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    let p = match corpo_do_pedido(&b) {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    match core.criar_pedido_do_patrick(&p.texto, &p.titulo, p.pasta.as_deref(), p.taskdex.as_deref(), p.pessoal) {
        Ok(id) => Json(json!({ "id": id })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

/// Texto do chat, sem vazio e sem passar do que cabe no prompt de abertura da orquestradora.
fn texto_do_chat(b: &Value) -> Result<String, (StatusCode, &'static str)> {
    let texto = b["texto"].as_str().unwrap_or("").trim().to_string();
    if texto.is_empty() {
        return Err((StatusCode::BAD_REQUEST, "mensagem vazia"));
    }
    if texto.len() > crate::core::LOTE_PROMPT_BYTES {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "mensagem grande demais (máximo 64 KB); salve num arquivo e mande o caminho"));
    }
    Ok(texto)
}

/// Chat: mensagem do Patrick à orquestradora. Fora do ar, fica no inbox durável e o `garantir` entrega.
async fn orquestradora_mensagem(State(core): S, h: HeaderMap, Query(q): Q, Json(b): Json<Value>) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    let texto = match texto_do_chat(&b) {
        Ok(t) => t,
        Err(e) => return e.into_response(),
    };
    let id = core.mensagem_para_orquestradora("patrick", &texto);
    Json(json!({ "id": id })).into_response()
}

/// Token das rotinas externas (launchd): só serve para `/api/chat/aviso`, `/api/orquestradora/rotina` e `/api/rotina/continue`
/// (card, só o "continue" a cadeira da VPS parada). Fica no Keychain (serviço
/// `maestro-rotinas`), não em arquivo da pasta do Maestro; o Maestro cria no primeiro boot. Instância isolada
/// (teste) não toca o Keychain e deixa a rota desligada.
pub const KEYCHAIN_ROTINAS: &str = "maestro-rotinas";
static TOKEN_ROTINAS: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

fn token_das_rotinas(isolado: bool) -> Option<String> {
    if isolado {
        return None;
    }
    let sec = "/usr/bin/security";
    if let Some(t) = cmd_out(sec, &["find-generic-password", "-s", KEYCHAIN_ROTINAS, "-a", "maestro", "-w"]) {
        return Some(t);
    }
    let novo = uuid::Uuid::new_v4().simple().to_string();
    let ok = std::process::Command::new(sec)
        .args(["add-generic-password", "-s", KEYCHAIN_ROTINAS, "-a", "maestro", "-w", &novo])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    ok.then_some(novo)
}

/// `origem` curta em `[a-z0-9-]` (vira o rótulo da bolha e o `rotina:<origem>` do remetente).
fn origem_da_rotina(b: &Value) -> Result<String, (StatusCode, &'static str)> {
    let origem = b["origem"].as_str().unwrap_or("").trim().to_string();
    if origem.is_empty() || origem.len() > 40 || !origem.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        return Err((StatusCode::BAD_REQUEST, "origem inválida (use [a-z0-9-], até 40)"));
    }
    Ok(origem)
}

/// Corpo do aviso: a `origem` e o texto do chat.
fn corpo_do_aviso(b: &Value) -> Result<(String, String), (StatusCode, &'static str)> {
    Ok((origem_da_rotina(b)?, texto_do_chat(b)?))
}

/// Confere o token das rotinas. Comum às rotas das rotinas.
fn token_da_rotina(esperado: Option<&str>, recebido: &str) -> Result<(), Response> {
    match esperado {
        None => Err((StatusCode::SERVICE_UNAVAILABLE, "rota de rotinas desligada (sem token no Keychain)").into_response()),
        Some(t) if t.is_empty() || t != recebido => Err(deny()),
        _ => Ok(()),
    }
}

/// Confere o token das rotinas e lê o corpo (`origem`, `texto`). Comum às duas rotas de aviso das rotinas.
fn pedido_de_rotina(esperado: Option<&str>, recebido: &str, b: &Value) -> Result<(String, String), Response> {
    token_da_rotina(esperado, recebido)?;
    corpo_do_aviso(b).map_err(|e| e.into_response())
}

/// Card: o "continue" da rotina `retomar-limite-vps` a uma sessão de cadeira da VPS parada no limite, com o
/// token esperado à parte para o teste. Corpo `{origem, sid}`: o texto é sempre "continue" e quem decide se a sessão
/// pode recebê-lo é o `Core::continue_de_rotina` (só cadeira remota sentada e parada); recusa = 409 com o motivo.
fn continue_da_rotina(core: &Arc<Core>, esperado: Option<&str>, recebido: &str, b: &Value) -> Response {
    if let Err(r) = token_da_rotina(esperado, recebido) {
        return r;
    }
    let origem = match origem_da_rotina(b) {
        Ok(o) => o,
        Err(e) => return e.into_response(),
    };
    let sid = b["sid"].as_str().unwrap_or("").trim();
    if sid.len() != 36 || !sid.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        return (StatusCode::BAD_REQUEST, "sid inválido (id completo da sessão)").into_response();
    }
    match core.continue_de_rotina(&origem, sid) {
        Ok(modo) => Json(json!({ "ok": true, "modo": modo })).into_response(),
        Err(motivo) => (StatusCode::CONFLICT, motivo).into_response(),
    }
}

/// Rota do "continue" das rotinas (card). Só o token das rotinas a abre.
async fn rotina_continue(State(core): S, h: HeaderMap, Query(q): Q, Json(b): Json<Value>) -> Response {
    let esperado = TOKEN_ROTINAS.get().cloned().flatten();
    continue_da_rotina(&core, esperado.as_deref(), &token_of(&h, &q), &b)
}

/// O aviso em si, com o token esperado à parte para o teste.
fn aviso_no_chat(core: &Core, esperado: Option<&str>, recebido: &str, b: &Value) -> Response {
    let (origem, texto) = match pedido_de_rotina(esperado, recebido, b) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let id = crate::db::aviso_ao_patrick(&core.db.lock().unwrap(), &origem, &texto);
    core.touch();
    Json(json!({ "id": id })).into_response()
}

/// Chat: aviso de uma rotina externa ao Patrick. Só aparece na tela; não fala com a orquestradora.
async fn chat_aviso(State(core): S, h: HeaderMap, Query(q): Q, Json(b): Json<Value>) -> Response {
    let esperado = TOKEN_ROTINAS.get().cloned().flatten();
    aviso_no_chat(&core, esperado.as_deref(), &token_of(&h, &q), &b)
}

/// Recado de uma rotina à orquestradora, com o token esperado à parte para o teste. Entra no inbox dela
/// como `rotina:<origem>` (chega como "[Maestro] Mensagem de <origem> (rotina): ..."); nunca como o Patrick.
fn recado_de_rotina(core: &Arc<Core>, esperado: Option<&str>, recebido: &str, b: &Value) -> Response {
    let (origem, texto) = match pedido_de_rotina(esperado, recebido, b) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let id = core.mensagem_para_orquestradora(&format!("rotina:{origem}"), &texto);
    Json(json!({ "id": id })).into_response()
}

/// Recado de uma rotina externa (launchd) à orquestradora. Só o token das rotinas abre esta rota, e ele
/// não abre nenhuma outra além de `/api/chat/aviso`.
async fn orquestradora_rotina(State(core): S, h: HeaderMap, Query(q): Q, Json(b): Json<Value>) -> Response {
    let esperado = TOKEN_ROTINAS.get().cloned().flatten();
    recado_de_rotina(&core, esperado.as_deref(), &token_of(&h, &q), &b)
}

/// O único caminho que derruba a orquestradora (R10); ela volta com o mesmo histórico.
async fn orquestradora_retomar(State(core): S, h: HeaderMap, Query(q): Q) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    match core.retomar_orquestradora() {
        Ok(t) => Json(json!({ "ok": t })).into_response(),
        Err(e) => (StatusCode::CONFLICT, e).into_response(),
    }
}

async fn orquestradora_reiniciar(State(core): S, h: HeaderMap, Query(q): Q) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    reiniciar(&core)
}

/// Corpo da rota de reiniciar (separado para teste).
fn reiniciar(core: &Arc<Core>) -> Response {
    match core.reiniciar_orquestradora() {
        Ok(t) => Json(json!({ "ok": t })).into_response(),
        Err(e) => (StatusCode::CONFLICT, e).into_response(),
    }
}

async fn schedule_admin(State(core): S, h: HeaderMap, Query(q): Q, Path(action): Path<String>, Json(b): Json<Value>) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    let id = b["id"].as_i64().unwrap_or(0);
    let r = match action.as_str() {
        "save" => crate::schedule::save(&core, &b).map(|id| json!({ "id": id })),
        "toggle" => { crate::schedule::toggle(&core, id); Ok(json!({})) }
        "remove" => { crate::schedule::remove(&core, id); Ok(json!({})) }
        "run" => crate::schedule::fire(&core, id, true).map(|n| json!({ "pedido": n })),
        _ => Err("ação desconhecida".into()),
    };
    core.touch();
    match r {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

async fn cancel_task(State(core): S, h: HeaderMap, Query(q): Q, Path(id): Path<String>) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    match core.cancel_task(&id) {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

/// Recado a tarefa antiga não abre mais chefe: a conversa é com a orquestradora.
async fn message_task(State(core): S, h: HeaderMap, Query(q): Q) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    (StatusCode::CONFLICT, "tarefa antiga: fale com a orquestradora").into_response()
}

async fn delete_task(State(core): S, h: HeaderMap, Query(q): Q, Path(id): Path<String>) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    match core.delete_task(&id) {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

/// I6 (§6): sessão com cadeira não recebe `input`, `prompt` nem `resize` de fora (o terminal dela é só
/// leitura, e o trabalho chega pela fila); olhar e encerrar continuam.
pub fn recusa_i6(s: &crate::core::Session, action: &str) -> bool {
    s.cadeira.is_some() && matches!(action, "input" | "prompt" | "resize")
}

pub(crate) async fn session_action(
    State(core): S,
    h: HeaderMap,
    Query(q): Q,
    Path((sid, action)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    let Some(s) = core.session(&sid) else { return StatusCode::NOT_FOUND.into_response() };
    let b: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
    if recusa_i6(&s, &action) {
        return (StatusCode::FORBIDDEN, "terminal de cadeira é só leitura: fale com a orquestradora pelo chat").into_response();
    }
    // Celular: vê, manda recado e encerra; digitar cru no terminal só no Mac (o celular ajusta a largura com
    // `view`/`unview` pelo WebSocket, em `Vistas`).
    if matches!(action.as_str(), "input" | "resize") && !is_desktop(&core, &h, &q) {
        return (StatusCode::FORBIDDEN, "no celular use o recado; digitar no terminal só pelo Mac").into_response();
    }
    match action.as_str() {
        "input" => {
            if core.close_permission(&s, "respondido no terminal") {
                core.set_status(&s, "trabalhando");
            }
            core.write(&s, b["data"].as_str().unwrap_or("").as_bytes())
        }
        "resize" => {
            let size = (b["cols"].as_u64().unwrap_or(120) as u16, b["rows"].as_u64().unwrap_or(36) as u16);
            *s.desk_size.lock().unwrap() = size;
            *core.last_desk.lock().unwrap() = size;
            core.resize(&s, size.0, size.1)
        }
        "kill" if crate::core::e_orquestradora(&s.role) => {
            return (StatusCode::FORBIDDEN, "a orquestradora não se encerra por aqui: use Reiniciar").into_response();
        }
        "kill" => core.encerrar_de_proposito(&s),
        "prompt" => {
            let t = b["text"].as_str().unwrap_or("").to_string();
            core.post_message("patrick", &s, &t);
        }
        "scrollback" => return Json(json!({ "b64": core.scrollback_b64(&s) })).into_response(),
        _ => return StatusCode::NOT_FOUND.into_response(),
    }
    StatusCode::OK.into_response()
}

async fn answer(State(core): S, h: HeaderMap, Query(q): Q, Path(id): Path<i64>, Json(b): Json<Value>) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    let ans = b["answer"].as_str().unwrap_or("").trim().to_string();
    if responder_pergunta(&core, id, &ans) { StatusCode::OK.into_response() } else { StatusCode::NOT_FOUND.into_response() }
}

/// Resposta do Patrick a uma pergunta da fila Você. Só o pedido de permissão vira tecla do menu
/// (`permission_key`); qualquer outra (decisão, acesso, pergunta do agente) vai como mensagem à sessão.
/// `false` = pergunta inexistente.
pub fn responder_pergunta(core: &Arc<Core>, id: i64, ans: &str) -> bool {
    let row: Option<(String, String, String, String)> = core.db.lock().unwrap().query_row(
        "SELECT sid, question, kind, COALESCE(task_id,'') FROM questions WHERE id=?1", params![id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).ok();
    let Some((sid, question, kind, task_id)) = row else { return false };
    if kind == "permissao" {
        // 1 permitir, 2 permitir sempre (só se o menu tiver essa opção), outro valor nega.
        let label = match ans {
            "1" => "permitido",
            "2" => "permitido sempre",
            _ => "negado",
        };
        core.db.lock().unwrap().execute(
            "UPDATE questions SET answer=?1, answered_at=?2 WHERE id=?3 AND answered_at IS NULL", params![label, now(), id]).ok();
        if let Some(s) = core.session(&sid) {
            let key = core.permission_key(&s, ans);
            core.write(&s, key);
            if label == "negado" {
                // Negar interrompe o turno sem Stop: o agente fica esperando no prompt.
                let c = core.clone();
                core.rt.spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                    c.set_status(&s, "ociosa");
                    c.send_prompt(&s, "[Maestro] O Patrick negou essa ação. Não tente de novo do mesmo jeito: siga por outro caminho ou, se não houver, avise a orquestradora.");
                });
            } else {
                core.set_status(&s, "trabalhando");
            }
        }
        core.touch();
        return true;
    }
    core.db.lock().unwrap().execute(
        "UPDATE questions SET answer=?1, answered_at=?2 WHERE id=?3", params![ans, now(), id]).ok();
    // Pelo inbox durável: a da orquestradora chega à vigente mesmo depois de um resume quebrado.
    let txt = format!("Resposta do Patrick à sua pergunta \"{}\": {}", question.chars().take(200).collect::<String>(), ans);
    core.entregar_resposta(&sid, &task_id, id, &txt);
    // Pergunta aberta por um diálogo do terminal (AskUserQuestion, pedido de entrada): o diálogo segura o turno
    // e a resposta ficaria no inbox. Esc fecha o diálogo sem escolher opção e a resposta segue como prompt.
    if let Some(s) = core.session(&sid) {
        let do_dialogo = {
            let mut d = s.pergunta_do_dialogo.lock().unwrap();
            if *d == Some(id) { d.take().is_some() } else { false }
        };
        if do_dialogo {
            core.write(&s, b"\x1b");
            let c = core.clone();
            core.rt.spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                if s.status.lock().unwrap().as_str() == "aguardando_voce" {
                    c.set_status(&s, "ociosa");
                    c.deliver(&s);
                }
            });
        }
    }
    core.touch();
    true
}

/// `lessons*.md` de um assento para a tela Rig (§6): o nome tem de ser uma cadeira do catálogo vigente
/// (comparação exata; o caminho é montado com o nome do catálogo, nunca com o da URL). `pessoal` = "0" ou
/// "1"; sem ele, o modo do rig da cadeira (o único assento dela). O texto é o do arquivo
/// que o hook reinjeta; sem o arquivo no disco, o mesmo texto gerado do banco.
pub fn lessons_da_cadeira(core: &Core, nome: &str, pessoal: Option<&str>) -> Result<Value, (StatusCode, String)> {
    let rig = core.rig();
    let Some((r, c)) = rig.cadeira(nome) else {
        return Err((StatusCode::NOT_FOUND, "cadeira fora do catálogo do rig.yaml".into()));
    };
    if c.papel == "orquestradora" {
        return Err((StatusCode::BAD_REQUEST, "a orquestradora não tem lessons.md: ela lê o LESSONS.md com todas as lições".into()));
    }
    let pessoal = match pessoal {
        None => r.modo == "pessoal",
        Some("0") => false,
        Some("1") => true,
        Some(_) => return Err((StatusCode::BAD_REQUEST, "pessoal deve ser 0 ou 1".into())),
    };
    let (Some((arquivo, filtro)), Some(caminho)) =
        (crate::board::licoes_do_assento(&rig, nome, pessoal), crate::board::caminho_das_licoes(&core.dir, &rig, nome, pessoal)) else {
        return Err((StatusCode::BAD_REQUEST, format!("a cadeira {nome} não tem assento no modo {}", crate::rig::modo(pessoal))));
    };
    let md = std::fs::read_to_string(&caminho).unwrap_or_else(|_| crate::board::licoes_md(&core.db.lock().unwrap(), Some(filtro)));
    Ok(json!({ "cadeira": c.nome, "pessoal": pessoal, "arquivo": arquivo, "md": md }))
}

async fn cadeira_lessons(State(core): S, h: HeaderMap, Query(q): Q, Path(nome): Path<String>) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    match lessons_da_cadeira(&core, &nome, q.get("pessoal").map(String::as_str)) {
        Ok(v) => Json(v).into_response(),
        Err((s, e)) => (s, e).into_response(),
    }
}

pub(crate) async fn card_action(State(core): S, h: HeaderMap, Query(q): Q, Path((id, action)): Path<(i64, String)>, Json(b): Json<Value>) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    let txt = b["text"].as_str().unwrap_or("").to_string();
    let r = match action.as_str() {
        "note" => {
            crate::board::note(&core, id, "patrick", "doc", &txt);
            // A nota do Patrick chega como mensagem a quem toca o card (ou à orquestradora, `tasks.chief` da sentinela).
            // I6: sessão com cadeira não recebe texto livre do Patrick; a nota fica no card e vai à orquestradora.
            if let Some(c) = crate::board::get(&core, id) {
                let msg = format!("Nota do Patrick no card #{id} \"{}\": {txt}", c.title);
                let de_cadeira = c.assignee.as_deref().is_some_and(|a| {
                    core.session(a).map(|s| s.cadeira.is_some()).unwrap_or_else(|| {
                        core.db.lock().unwrap().query_row("SELECT cadeira IS NOT NULL FROM sessions WHERE id=?1", params![a], |r| r.get::<_, bool>(0)).unwrap_or(false)
                    })
                });
                let target = c.assignee.clone().and_then(|a| core.session(&a)).filter(|s| s.alive.load(std::sync::atomic::Ordering::Relaxed) || s.hibernated.load(std::sync::atomic::Ordering::Relaxed))
                    .or_else(|| core.db.lock().unwrap().query_row("SELECT chief FROM tasks WHERE id=?1", params![c.task_id], |r| r.get::<_, Option<String>>(0)).ok().flatten().and_then(|x| core.session(&x)));
                match target {
                    Some(t) if !de_cadeira && t.cadeira.is_none() => { core.post_message("patrick", &t, &msg); }
                    Some(_) => { core.mensagem_para_orquestradora("patrick", &msg); }
                    None if de_cadeira => { core.mensagem_para_orquestradora("patrick", &msg); }
                    None => {}
                }
            }
            Ok("ok".into())
        }
        // aprovar, reprovar, tirar_do_lote, cancelar, arquivar e move: sempre como o Patrick.
        _ => crate::board::acao_do_patrick(&core, id, &action, &b),
    };
    match r {
        Ok(m) => Json(json!({ "ok": m })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

/// Fatia 19: quantas dailies a aba lista (o histórico).
const DAILIES_NA_ABA: usize = 60;

/// Corpo de `GET /api/dailies`: as dailies, mais recentes primeiro, e o dia de hoje em Brasília.
fn dailies_lista(core: &Arc<Core>) -> Value {
    let hoje = crate::troca::data_brt(crate::placar::relogio(core.isolado));
    json!({ "hoje": hoje, "dailies": crate::daily::listar(&core.db.lock().unwrap(), DAILIES_NA_ABA) })
}

/// Corpo de `PUT /api/dailies/:dia` `{texto}`: a edição do Patrick.
fn editar_daily(core: &Arc<Core>, dia: &str, b: &Value) -> Result<Value, (StatusCode, String)> {
    let texto = b["texto"].as_str().unwrap_or("");
    let r = crate::daily::editar(&core.db.lock().unwrap(), dia, texto, now());
    match r {
        Ok(()) => {
            core.touch();
            Ok(json!({ "ok": true }))
        }
        Err(e) if e.starts_with("não há daily") => Err((StatusCode::NOT_FOUND, e)),
        Err(e) => Err((StatusCode::BAD_REQUEST, e)),
    }
}

/// Corpo de `POST /api/dailies/refazer`: manda agora o pedido da daily de hoje à orquestradora.
fn refazer_daily(core: &Arc<Core>) -> Value {
    crate::daily::pedir(core, crate::placar::relogio(core.isolado), true);
    json!({ "ok": true })
}

async fn dailies(State(core): S, h: HeaderMap, Query(q): Q) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    Json(dailies_lista(&core)).into_response()
}

async fn dailies_editar(State(core): S, h: HeaderMap, Query(q): Q, Path(dia): Path<String>, Json(b): Json<Value>) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    match editar_daily(&core, &dia, &b) {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn dailies_refazer(State(core): S, h: HeaderMap, Query(q): Q) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    Json(refazer_daily(&core)).into_response()
}

/// Corpo de `aprovar_passaram`: `{itens: [{id, parecer}]}`, cada card com o id do parecer que estava na tela.
fn itens_da_tela(b: &Value) -> Result<Vec<(i64, i64)>, (StatusCode, &'static str)> {
    b["itens"].as_array()
        .and_then(|a| a.iter().map(|x| Some((x["id"].as_i64()?, x["parecer"].as_i64()?))).collect::<Option<Vec<_>>>())
        .ok_or((StatusCode::BAD_REQUEST, "mande os cards da tela em {itens: [{id, parecer}]}"))
}

/// "Aprovar todos que passaram": card e parecer vêm da tela, para o app nunca aprovar um parecer que o
/// Patrick não viu (entrega ou parecer novo chegado depois do snapshot da tela é pulado).
async fn aprovar_passaram(State(core): S, h: HeaderMap, Query(q): Q, Json(b): Json<Value>) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    let itens = match itens_da_tela(&b) {
        Ok(x) => x,
        Err(e) => return e.into_response(),
    };
    match crate::board::aprovar_passaram(&core, &itens) {
        Ok(r) => Json(r).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

/// Card do Patrick pelo quadro: exige `pai_id`; sem ele, cria antes um pedido 1:1 com o mesmo título.
async fn new_card(State(core): S, h: HeaderMap, Query(q): Q, Json(b): Json<Value>) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    let g = |k: &str| b[k].as_str().unwrap_or("").trim().to_string();
    if g("title").is_empty() {
        return (StatusCode::BAD_REQUEST, "o card precisa de título").into_response();
    }
    let pai = match b["pai_id"].as_i64() {
        Some(p) => p,
        None => match crate::board::novo_pedido(&core, &crate::board::NovoPedido {
            titulo: &g("title"), descricao: &g("description"), pasta: None, taskdex_url: None,
            pessoal: b["pessoal"].as_bool().unwrap_or(false), origem: "chat", origem_ref: None, por: "patrick",
        }) {
            Ok(p) => p,
            Err(e) => return (StatusCode::BAD_REQUEST, e).into_response(),
        },
    };
    match crate::board::novo_card(&core, pai, &g("title"), &g("description"), &g("criteria"), None, None, None, (&g("risco"), &g("risco_motivo")), b["muda_comportamento"].as_bool(), "patrick") {
        Ok(c) => {
            core.mensagem_para_orquestradora("patrick", &format!(
                "Criei o card #{} \"{}\" no pedido #{pai}. Inclua-o num lote quando fizer sentido.", c.id, c.title));
            Json(json!({ "id": c.id, "pai_id": pai })).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
    }
}

async fn mcp_admin(State(core): S, h: HeaderMap, Query(q): Q, Path(action): Path<String>, Json(b): Json<Value>) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    // Mexer em MCP (que pode enviar segredos do Keychain a uma URL) é só pelo Mac.
    if action != "check" && !is_desktop(&core, &h, &q) {
        return (StatusCode::FORBIDDEN, "configuração de MCP só pelo Mac").into_response();
    }
    let g = |k: &str| b[k].as_str().unwrap_or("").trim().to_string();
    match action.as_str() {
        "save" => {
            if g("name").is_empty() || !g("url").starts_with("http") {
                return (StatusCode::BAD_REQUEST, "nome e URL http(s) obrigatórios").into_response();
            }
            crate::mcps::upsert(&core, &g("name"), &g("url"), &g("header"), &g("secret"));
        }
        "toggle" => {
            core.db.lock().unwrap().execute("UPDATE mcps SET enabled=1-enabled WHERE name=?1", params![g("name")]).ok();
        }
        "remove" => {
            core.db.lock().unwrap().execute("DELETE FROM mcps WHERE name=?1", params![g("name")]).ok();
        }
        "connectors" => {
            crate::db::set_setting(&core.db.lock().unwrap(), "claudeai_connectors", if b["on"].as_bool() == Some(true) { "on" } else { "off" });
        }
        "check" => {}
        "local" => {
            return match crate::mcps::bring_local(&core, &g("name")).await {
                Ok(s) => Json(json!({ "ok": s })).into_response(),
                Err(e) => (StatusCode::BAD_REQUEST, e).into_response(),
            };
        }
        "block" => {
            let mut list = crate::mcps::blocked(&core);
            let s = crate::mcps::slug(&g("name"));
            if list.contains(&s) { list.retain(|x| x != &s) } else { list.push(s) }
            crate::db::set_setting(&core.db.lock().unwrap(), "mcp_blocked", &list.join(","));
        }
        "login" => {
            if !is_desktop(&core, &h, &q) {
                return (StatusCode::FORBIDDEN, "o login abre o navegador no Mac: faça pelo Mac").into_response();
            }
            let name = g("name");
            let qid = b["question"].as_i64();
            let c = core.clone();
            tokio::spawn(async move {
                let r = crate::mcps::login(&c, &name).await;
                if let Some(qid) = qid {
                    let sid: Option<String> = c.db.lock().unwrap().query_row(
                        "SELECT sid FROM questions WHERE id=?1", params![qid], |r| r.get(0)).ok();
                    match &r {
                        Ok(()) => {
                            c.db.lock().unwrap().execute(
                                "UPDATE questions SET answer='login feito', answered_at=?1 WHERE id=?2", params![now(), qid]).ok();
                            if let Some(s) = sid.and_then(|x| c.session(&x)) {
                                c.reload_session(&s, &format!("O Patrick fez login no MCP {name}. Ele já está carregado na sua sessão; continue de onde parou."));
                            }
                        }
                        Err(e) => {
                            c.log("erro", None, None, e);
                            c.notify(&format!("Login do {name} não concluído"), e);
                        }
                    }
                }
                c.touch();
            });
            return StatusCode::ACCEPTED.into_response();
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    }
    let c = core.clone();
    tokio::spawn(async move {
        crate::mcps::probe_all(&c).await;
        crate::mcps::connectors(&c).await;
    });
    core.touch();
    StatusCode::OK.into_response()
}

/// Modo dos alertas nativos do macOS (`todas`, `so_acao` ou `silencio`): vale na hora e sobrevive ao reinício.
async fn notificacoes(State(core): S, h: HeaderMap, Query(q): Q, Json(b): Json<Value>) -> Response {
    if !is_desktop(&core, &h, &q) {
        return deny();
    }
    let modo = crate::core::modo_de_notificacao(b["modo"].as_str());
    crate::db::set_setting(&core.db.lock().unwrap(), "notificacoes", modo);
    crate::core::definir_modo_de_notificacao(modo);
    core.touch();
    StatusCode::OK.into_response()
}

async fn save_graph(State(core): S, h: HeaderMap, Query(q): Q, Json(b): Json<Value>) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    crate::db::set_setting(&core.db.lock().unwrap(), "graph_pos", &b["pos"].to_string());
    core.touch();
    StatusCode::OK.into_response()
}

async fn slack_admin(State(core): S, h: HeaderMap, Query(q): Q, Path(action): Path<String>, Json(b): Json<Value>) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    if action == "toggle" && b["on"].as_bool() == Some(true) && !is_desktop(&core, &h, &q) {
        return (StatusCode::FORBIDDEN, "religar o Slack só pelo Mac (desligar pode pelo celular)").into_response();
    }
    match action.as_str() {
        "token" => {
            if !is_desktop(&core, &h, &q) {
                return (StatusCode::FORBIDDEN, "o token só pode ser salvo no Mac").into_response();
            }
            if let Err(e) = crate::slack::save_token(b["token"].as_str().unwrap_or("")) {
                return (StatusCode::BAD_REQUEST, e).into_response();
            }
        }
        "toggle" => {
            let on = b["on"].as_bool() == Some(true);
            crate::db::set_setting(&core.db.lock().unwrap(), "slack_enabled", if on { "on" } else { "off" });
            core.log("slack", None, None, if on { "Slack ligado pelo Patrick" } else { "Slack desligado pelo Patrick" });
        }
        "stop" => {
            core.db.lock().unwrap().execute("UPDATE slack_threads SET waiting=0 WHERE id=?1", params![b["id"].as_i64().unwrap_or(0)]).ok();
        }
        "check" => {}
        _ => return StatusCode::NOT_FOUND.into_response(),
    }
    let v = crate::slack::whoami(&core).await;
    Json(v).into_response()
}

async fn manual_switch(State(core): S, h: HeaderMap, Query(q): Q) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    let c = core.clone();
    tokio::spawn(async move {
        *c.last_switch.lock().unwrap() = 0;
        crate::switcher::switch_and_resume(c, None, "manual").await;
    });
    StatusCode::OK.into_response()
}

/// Terminais que uma conexão do WebSocket está olhando com o tamanho dela (celular, terminal só leitura do Mac).
/// Cada conexão conta um visualizador por sessão em `Session::viewers`; o PTY toma o tamanho de quem abriu por
/// último e só volta ao `desk_size` quando o último sai, por `unview` ou porque a conexão caiu (`Drop`).
pub struct Vistas {
    core: Arc<Core>,
    sids: std::collections::HashSet<String>,
}

impl Vistas {
    pub fn new(core: Arc<Core>) -> Self {
        Self { core, sids: Default::default() }
    }

    pub fn ver(&mut self, sid: &str, cols: u16, rows: u16) {
        let Some(s) = self.core.session(sid) else { return };
        if self.sids.insert(sid.to_string()) {
            s.viewers.fetch_add(1, Ordering::Relaxed);
        }
        self.core.resize(&s, cols, rows)
    }

    pub fn deixar(&mut self, sid: &str) {
        if self.sids.remove(sid) {
            soltar(&self.core, sid)
        }
    }
}

impl Drop for Vistas {
    fn drop(&mut self) {
        for sid in std::mem::take(&mut self.sids) {
            soltar(&self.core, &sid)
        }
    }
}

fn soltar(core: &Core, sid: &str) {
    let Some(s) = core.session(sid) else { return };
    let antes = s.viewers.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| Some(n.saturating_sub(1))).unwrap_or(0);
    if antes <= 1 {
        let (c, r) = *s.desk_size.lock().unwrap();
        core.resize(&s, c, r)
    }
}

async fn ws(State(core): S, h: HeaderMap, Query(q): Q, up: WebSocketUpgrade) -> Response {
    if !authed(&core, &h, &q) {
        return deny();
    }
    up.on_upgrade(move |sock| async move {
        let (mut tx, mut rx) = sock.split();
        let mut sub = core.tx.subscribe();
        let first = json!({ "t": "snapshot", "data": core.snapshot() }).to_string();
        if tx.send(Message::Text(first)).await.is_err() {
            return;
        }
        let mut watching: std::collections::HashSet<String> = std::collections::HashSet::new();
        // Solta as vistas desta conexão quando ela cai (o `Drop` roda ao sair do loop).
        let mut vistas = Vistas::new(core.clone());
        let my_token = token_of(&h, &q);
        let desktop = my_token == core.ui_token;
        loop {
            tokio::select! {
                msg = rx.next() => {
                    let Some(Ok(msg)) = msg else { break };
                    if let Message::Text(t) = msg {
                        let v: Value = serde_json::from_str(&t).unwrap_or(json!({}));
                        match v["t"].as_str() {
                            Some("sub") => {
                                watching = v["sids"].as_array()
                                    .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
                                    .unwrap_or_else(|| v["sid"].as_str().map(|s| [s.to_string()].into_iter().collect()).unwrap_or_default());
                            }
                            Some("view") => {
                                if let Some(sid) = v["sid"].as_str() {
                                    vistas.ver(sid, v["cols"].as_u64().unwrap_or(48).clamp(30, 200) as u16, v["rows"].as_u64().unwrap_or(30).clamp(10, 120) as u16);
                                }
                            }
                            Some("unview") => {
                                if let Some(sid) = v["sid"].as_str() { vistas.deixar(sid) }
                            }
                            Some("input") if desktop => {
                                if let Some(s) = v["sid"].as_str().and_then(|sid| core.session(sid)).filter(|s| !recusa_i6(s, "input")) {
                                    core.write(&s, v["data"].as_str().unwrap_or("").as_bytes());
                                }
                            }
                            _ => {}
                        }
                    }
                }
                ev = sub.recv() => {
                    let out = match ev {
                        Ok(Out::Snapshot(s)) => format!("{{\"t\":\"snapshot\",\"data\":{s}}}"),
                        Ok(Out::Metrics(m)) => format!("{{\"t\":\"metrics\",\"data\":{m}}}"),
                        Ok(Out::Pty(sid, b64)) => {
                            if !watching.contains(&sid) { continue; }
                            json!({ "t": "pty", "sid": sid, "b64": b64 }).to_string()
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => break,
                    };
                    if tx.send(Message::Text(out)).await.is_err() { break; }
                }
            }
        }
    })
}

/// As rotas do Maestro, sem o estado, a pasta da web e o CORS (que o `serve` põe).
fn rotas() -> Router<Arc<Core>> {
    Router::new()
        .route("/hook/licoes", get(licoes))
        .route("/hook/:ev", post(hook))
        .route("/mcp", post(mcp).get(|| async { StatusCode::METHOD_NOT_ALLOWED }).delete(|| async { StatusCode::OK }))
        .route("/api/state", get(state))
        .route("/api/orquestradora/mensagem", post(orquestradora_mensagem))
        .route("/api/orquestradora/reiniciar", post(orquestradora_reiniciar))
        .route("/api/orquestradora/retomar", post(orquestradora_retomar))
        .route("/api/chat/aviso", post(chat_aviso))
        .route("/api/orquestradora/rotina", post(orquestradora_rotina))
        .route("/api/rotina/continue", post(rotina_continue))
        .route("/api/pedidos", post(novo_pedido))
        // Alias da rota antiga, para a aba que já está aberta no celular.
        .route("/api/tasks", post(novo_pedido))
        .route("/api/tasks/:id/cancel", post(cancel_task))
        .route("/api/tasks/:id/delete", post(delete_task))
        .route("/api/tasks/:id/message", post(message_task))
        .route("/api/sessions/:sid/:action", post(session_action))
        .route("/api/questions/:id/answer", post(answer))
        .route("/api/switch", post(manual_switch))
        .route("/api/graph", post(save_graph))
        .route("/api/notificacoes", post(notificacoes))
        .route("/api/slack/:action", post(slack_admin))
        .route("/api/schedules/:action", post(schedule_admin))
        .route("/api/cards", post(new_card))
        .route("/api/cards/aprovar_passaram", post(aprovar_passaram))
        .route("/api/cards/:id/:action", post(card_action))
        .route("/api/cadeiras/:nome/lessons", get(cadeira_lessons))
        .route("/api/dailies", get(dailies))
        .route("/api/dailies/refazer", post(dailies_refazer))
        .route("/api/dailies/:dia", put(dailies_editar))
        .route("/api/mcps/:action", post(mcp_admin))
        .route("/ws", get(ws))
}

pub async fn serve(core: Arc<Core>) {
    let web = core.web_dir.lock().unwrap().clone();
    let isolado = core.isolado;
    let token = tokio::task::spawn_blocking(move || token_das_rotinas(isolado)).await.ok().flatten();
    TOKEN_ROTINAS.set(token).ok();
    let mut app = rotas();
    if let Some(dir) = web {
        let index = dir.join("index.html");
        app = app.fallback_service(ServeDir::new(dir).fallback(ServeFile::new(index)));
    }
    let app = app
        .layer(tower_http::cors::CorsLayer::permissive())
        .with_state(core.clone());
    // Escuta no próprio Mac e no Tailscale. Rede local só se não houver Tailscale.
    let mut bound: std::collections::HashSet<String> = std::collections::HashSet::new();
    // O próprio Mac primeiro: a janela pede /api/state logo ao abrir, antes de addresses() (que roda
    // ipconfig e tailscale) terminar.
    if let Ok(l) = tokio::net::TcpListener::bind(format!("127.0.0.1:{}", core.port)).await {
        bound.insert("127.0.0.1".to_string());
        let app = app.clone();
        tokio::spawn(async move {
            let _ = axum::serve(l, app).await;
        });
    }
    loop {
        let a = addresses();
        let mut ips = vec!["127.0.0.1".to_string()];
        match a["tailscale"].as_str() {
            Some(ts) => ips.push(ts.to_string()),
            None => {
                if let Some(lan) = a["lan"].as_str() {
                    ips.push(lan.to_string());
                }
            }
        }
        for ip in ips {
            if bound.contains(&ip) {
                continue;
            }
            if let Ok(l) = tokio::net::TcpListener::bind(format!("{ip}:{}", core.port)).await {
                bound.insert(ip.clone());
                let app = app.clone();
                tokio::spawn(async move {
                    let _ = axum::serve(l, app).await;
                });
            }
        }
        // O Tailscale pode conectar depois do Maestro (login do Mac): tenta de novo.
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::{authed, aviso_no_chat, continue_da_rotina, corpo_do_aviso, corpo_do_pedido, is_desktop, itens_da_tela, lessons_da_cadeira, recado_de_rotina, reiniciar, texto_do_chat, CorpoPedido};
    use axum::http::HeaderMap;
    use std::collections::HashMap;

    /// QA do: o IP do Tailscale só sai de um IPv4 na faixa 100.64.0.0/10; o erro do CLI (stdout, exit 0), a LAN,
    /// um IP fora da faixa ou texto vazio dão None. A saída do `ifconfig` (utun) também serve.
    #[test]
    fn ip_tailscale_so_aceita_ipv4_da_faixa_cgnat() {
        use super::ip_tailscale;
        assert_eq!(ip_tailscale("100.64.0.9\n"), Some("100.64.0.9".into()));
        assert_eq!(ip_tailscale("The Tailscale GUI failed to start: The operation couldn’t be completed. (Tailscale.CLIError error 3.)"), None);
        assert_eq!(ip_tailscale("192.168.0.2"), None);
        assert_eq!(ip_tailscale("100.128.0.1"), None, "fora de 100.64.0.0/10");
        assert_eq!(ip_tailscale("100.63.255.255"), None);
        assert_eq!(ip_tailscale("100.127.255.254"), Some("100.127.255.254".into()));
        assert_eq!(ip_tailscale(""), None);
        assert_eq!(ip_tailscale("999.95.142.44"), None);
        let ifconfig = "\tinet 127.0.0.1 netmask 0xff000000\n\tinet 192.168.1.5 netmask 0xffffff00 broadcast 192.168.1.255\n\tinet 100.64.0.9 --> 100.64.0.9 netmask 0xffffffff";
        assert_eq!(ip_tailscale(ifconfig), Some("100.64.0.9".into()));
    }

    /// QA do: o que `addresses()` põe em `tailscale` é um IP válido ou null, nunca o texto de erro do CLI, mesmo
    /// rodando sem TERM e SHLVL (o ambiente do Maestro.app): `env -u TERM -u SHLVL cargo test addresses_`.
    #[test]
    fn addresses_so_traz_ip_valido_do_tailscale() {
        let a = super::addresses();
        eprintln!("addresses: {a}");
        match a["tailscale"].as_str() {
            None => assert!(a["tailscale"].is_null()),
            Some(ip) => assert_eq!(super::ip_tailscale(ip).as_deref(), Some(ip), "{a}"),
        }
    }

    /// Card: `GET /hook/licoes` pelo router de verdade e pelo mesmo `curl` do hook da sessão remota: key
    /// errada, vazia ou ausente dá 401 (e o curl -f não imprime nada); com a key da sessão, o corpo é byte a byte
    /// o `head -c 9500` do lessons da cadeira (cortado no meio de um caractere de 2 bytes, como o head); `i` fora
    /// da lista dá 404; arquivo ausente dá vazio, como o `head -c ... 2>/dev/null`.
    #[test]
    fn rota_de_licoes_401_com_key_errada_e_igual_ao_head_c() {
        use crate::core::teste::*;
        let (core, dir) = core_de_teste();
        let sid = core.spawn_session(crate::core::SessionSpec {
            task_id: crate::db::ORQ.into(), name: "dev-dados".into(), role: "trabalhador".into(),
            cwd: dir.join("dev-dados").to_string_lossy().to_string(), prompt: "card".into(), parent: None,
            resume_id: None, nova_id: None, restarts: 0, no_prompt: vec![], cadeira: Some("dev-dados".into()),
        }).unwrap();
        let s = core.session(&sid).unwrap();
        assert_eq!(s.licoes.len(), 1, "a cadeira reinjeta o lessons dela");
        let arq = s.licoes[0].clone();
        std::fs::create_dir_all(arq.parent().unwrap()).unwrap();
        // 9.499 bytes ASCII + "é" (2 bytes): o corte dos 9.500 cai no meio do é.
        let texto = format!("{}é e mais um resto que o corte deixa de fora", "a".repeat(9_499));
        std::fs::write(&arq, &texto).unwrap();
        let rt = core.rt.clone();
        let l = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0")).unwrap();
        let port = l.local_addr().unwrap().port();
        let app = super::rotas().with_state(core.clone());
        rt.spawn(async move { let _ = axum::serve(l, app).await; });
        let curl = |q: &str| {
            let o = std::process::Command::new("curl").args(["-s", "-m", "5", "-o", "-", "-w", "\n%{http_code}", &format!("http://127.0.0.1:{port}/hook/licoes{q}")]).output().unwrap();
            let mut b = o.stdout;
            let fim = b.iter().rposition(|c| *c == b'\n').unwrap();
            let code = String::from_utf8_lossy(&b[fim + 1..]).to_string();
            b.truncate(fim);
            (code, b)
        };
        assert_eq!(curl("?key=errada").0, "401");
        assert_eq!(curl("?key=").0, "401");
        assert_eq!(curl("").0, "401");
        let head = std::process::Command::new("head").args(["-c", "9500"]).arg(&arq).output().unwrap().stdout;
        assert_eq!(head.len(), 9_500);
        let (code, corpo) = curl(&format!("?key={}", s.key));
        assert_eq!(code, "200");
        assert_eq!(corpo, head, "igual ao head -c 9500");
        assert_eq!(curl(&format!("?key={}&i=0", s.key)).1, head);
        assert_eq!(curl(&format!("?key={}&i=1", s.key)).0, "404");
        assert_eq!(curl(&format!("?key={}&i=x", s.key)).0, "400");
        // O comando exato que o SessionStart da sessão remota roda: com a key certa, as lições; com a errada, nada.
        let hooks = crate::core::hooks_da_sessao_em(Some("127.0.0.1"), port, &s.key, &s.licoes);
        let cmd = hooks["SessionStart"][1]["hooks"][0]["command"].as_str().unwrap().to_string();
        let sh = |c: &str| std::process::Command::new("sh").args(["-c", c]).output().unwrap();
        let o = sh(&cmd);
        assert!(o.status.success());
        assert_eq!(o.stdout, head, "{cmd}");
        let o = sh(&cmd.replace(&s.key, "errada"));
        assert!(o.status.success() && o.stdout.is_empty(), "key errada não injeta nada nem quebra o hook");
        std::fs::remove_file(&arq).unwrap();
        assert_eq!(curl(&format!("?key={}", s.key)), ("200".to_string(), vec![]), "sem o arquivo, vazio como o head -c");
        encerrar(&core);
    }

    /// Fatia 19: as rotas da aba Daily. GET lista (mais recentes primeiro), PUT salva a edição do Patrick
    /// (`editada`; dia inexistente é 404, texto vazio ou dia inválido é 400) e o refazer manda o pedido de novo à
    /// orquestradora, mesmo fora das 18h.
    #[test]
    fn rotas_da_daily_listam_editam_e_refazem() {
        use super::{dailies_lista, editar_daily, refazer_daily};
        use crate::core::teste::*;
        let (core, _dir) = core_de_teste();
        {
            let db = core.db.lock().unwrap();
            crate::daily::escrever(&db, "2026-11-10", "terça", 1);
            crate::daily::escrever(&db, "2026-11-11", "quarta", 2);
        }
        let l = dailies_lista(&core);
        let dias: Vec<&str> = l["dailies"].as_array().unwrap().iter().map(|d| d["dia"].as_str().unwrap()).collect();
        assert_eq!(dias, ["2026-11-11", "2026-11-10"]);
        assert_eq!(editar_daily(&core, "2026-11-11", &serde_json::json!({ "texto": "quarta do Patrick" })).unwrap()["ok"], true);
        assert_eq!(dailies_lista(&core)["dailies"][0]["atual"], "quarta do Patrick");
        assert_eq!(dailies_lista(&core)["dailies"][0]["editada"], "quarta do Patrick");
        assert_eq!(editar_daily(&core, "2026-11-12", &serde_json::json!({ "texto": "x" })).unwrap_err().0, StatusCode::NOT_FOUND);
        assert_eq!(editar_daily(&core, "2026-11-11", &serde_json::json!({ "texto": " " })).unwrap_err().0, StatusCode::BAD_REQUEST);
        assert_eq!(editar_daily(&core, "x", &serde_json::json!({ "texto": "x" })).unwrap_err().0, StatusCode::BAD_REQUEST);
        let pedidos = || core.db.lock().unwrap().query_row(
            "SELECT count(*) FROM messages WHERE from_sid='maestro' AND text LIKE 'Daily de %refazer%'", [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(pedidos(), 0);
        refazer_daily(&core);
        refazer_daily(&core);
        assert_eq!(pedidos(), 2, "cada refazer manda o pedido de novo");
        encerrar(&core);
    }

    /// `GET /api/cadeiras/:nome/lessons` (§6): o nome é conferido contra o catálogo (sem path traversal) e o
    /// arquivo é o do assento; nome fora do catálogo é 404 e modo sem assento é 400.
    #[test]
    fn rota_de_lessons_recusa_nome_fora_do_catalogo_e_devolve_o_arquivo_do_assento() {
        use crate::core::teste::*;
        let (core, dir) = core_de_teste();
        let cad = crate::rig::pasta(&dir).join("cadeiras");
        std::fs::write(cad.join("dev-dados/lessons.md"), "LICOES-DEV").unwrap();
        std::fs::write(cad.join("revisor-dados/lessons.md"), "REVISORA-ACME").unwrap();
        std::fs::write(cad.join("revisor-pessoal/lessons-pessoal.md"), "REVISORA-PESSOAL").unwrap();
        std::fs::write(dir.join("segredo.md"), "NAO-PODE-SAIR").unwrap();
        for nome in ["../orquestradora", "dev-dados/../../segredo", "..", "Dev-Dados", "nada", "", "dev-dados/lessons.md", "%2e%2e"] {
            let e = lessons_da_cadeira(&core, nome, None).unwrap_err();
            assert_eq!(e.0, StatusCode::NOT_FOUND, "{nome}: {e:?}");
        }
        let ok = |nome: &str, pessoal: Option<&str>| lessons_da_cadeira(&core, nome, pessoal).unwrap();
        let dev = ok("dev-dados", None);
        assert_eq!((dev["cadeira"].as_str(), dev["pessoal"].as_bool(), dev["arquivo"].as_str(), dev["md"].as_str()),
            (Some("dev-dados"), Some(false), Some("lessons.md"), Some("LICOES-DEV")));
        assert_eq!(ok("dev-dados", Some("0"))["md"], "LICOES-DEV");
        assert_eq!(ok("revisor-dados", Some("0"))["md"], "REVISORA-ACME");
        assert_eq!(ok("revisor-dados", None)["md"], "REVISORA-ACME", "sem pessoal, o assento do modo do rig");
        let rp = ok("revisor-pessoal", None);
        assert_eq!((rp["arquivo"].as_str(), rp["md"].as_str(), rp["pessoal"].as_bool()), (Some("lessons-pessoal.md"), Some("REVISORA-PESSOAL"), Some(true)));
        // A cadeira só do modo pessoal cai nele sem o parâmetro; sem arquivo no disco, o texto vem do banco.
        let a = ok("dev-pessoal", None);
        assert_eq!((a["pessoal"].as_bool(), a["arquivo"].as_str()), (Some(true), Some("lessons-pessoal.md")));
        assert!(a["md"].as_str().unwrap().starts_with("# Lições da cadeira dev-pessoal"), "{a}");
        for (nome, pessoal) in [("dev-dados", Some("1")), ("dev-pessoal", Some("0")), ("revisor-dados", Some("1")), ("dev-dados", Some("x")), ("orquestradora", None)] {
            let e = lessons_da_cadeira(&core, nome, pessoal).unwrap_err();
            assert_eq!(e.0, StatusCode::BAD_REQUEST, "{nome} {pessoal:?}: {e:?}");
        }
        for v in [dev, rp, a] {
            assert!(!v.to_string().contains("NAO-PODE-SAIR"));
        }
        encerrar(&core);
    }

    #[test]
    fn reiniciar_recusa_com_409_durante_a_troca_diaria_e_o_snapshot_mostra_a_troca() {
        use crate::core::teste::*;
        use std::sync::atomic::Ordering;
        let (core, _dir) = core_de_teste();
        let sid = orquestradora_viva(&core);
        assert_eq!(core.snapshot()["troca_pendente"], serde_json::json!(false));
        // Passo 1 feito: troca pendente na sessão viva.
        core.session(&sid).unwrap().troca_pendente.store(true, Ordering::Relaxed);
        assert_eq!(core.snapshot()["troca_pendente"], serde_json::json!(true));
        let r = reiniciar(&core);
        assert_eq!(r.status(), StatusCode::CONFLICT);
        assert!(core.session(&sid).unwrap().alive.load(Ordering::Relaxed), "não derrubou a sessão no meio da troca");
        // Passo 2 gravado (orq_troca) também conta como troca em curso.
        core.session(&sid).unwrap().troca_pendente.store(false, Ordering::Relaxed);
        crate::db::set_setting(&core.db.lock().unwrap(), "orq_troca", &format!("{sid}:outro"));
        assert_eq!(core.snapshot()["troca_pendente"], serde_json::json!(true));
        assert_eq!(reiniciar(&core).status(), StatusCode::CONFLICT);
        // Sem troca: reinicia.
        crate::db::set_setting(&core.db.lock().unwrap(), "orq_troca", "");
        assert_eq!(core.snapshot()["troca_pendente"], serde_json::json!(false));
        assert_eq!(reiniciar(&core).status(), StatusCode::OK);
        encerrar(&core);
    }
    use crate::core::LOTE_PROMPT_BYTES;
    use axum::http::StatusCode;

    #[test]
    fn aviso_de_rotina_exige_token_e_origem_e_aparece_no_chat() {
        let (core, _p) = crate::core::teste::core_de_teste();
        let b = serde_json::json!({ "origem": "depende-de-mim", "texto": "card #9 na mesa" });
        assert_eq!(aviso_no_chat(&core, None, "x", &b).status(), StatusCode::SERVICE_UNAVAILABLE, "sem token, rota desligada");
        assert_eq!(aviso_no_chat(&core, Some("k"), "", &b).status(), StatusCode::UNAUTHORIZED);
        assert_eq!(aviso_no_chat(&core, Some("k"), "t", &b).status(), StatusCode::UNAUTHORIZED, "o ui_token não serve");
        assert_eq!(aviso_no_chat(&core, Some("k"), "k", &serde_json::json!({ "origem": "X Y", "texto": "a" })).status(), StatusCode::BAD_REQUEST);
        core.dirty.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(aviso_no_chat(&core, Some("k"), "k", &b).status(), StatusCode::OK);
        assert!(core.dirty.load(std::sync::atomic::Ordering::Relaxed), "a tela é avisada");
        let de: String = core.db.lock().unwrap().query_row("SELECT from_sid FROM messages WHERE to_sid='patrick'", [], |r| r.get(0)).unwrap();
        assert_eq!(de, "rotina:depende-de-mim");
        assert_eq!(corpo_do_aviso(&serde_json::json!({ "origem": "a".repeat(41), "texto": "x" })).unwrap_err().0, StatusCode::BAD_REQUEST);
        assert_eq!(corpo_do_aviso(&serde_json::json!({ "origem": "ok", "texto": " " })).unwrap_err().0, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn recado_de_rotina_exige_o_token_das_rotinas_e_chega_ao_inbox_da_orquestradora() {
        let (core, _p) = crate::core::teste::core_de_teste();
        let b = serde_json::json!({ "origem": "fio-solto", "texto": "card #7 parado há 2 dias" });
        assert_eq!(recado_de_rotina(&core, None, "k", &b).status(), StatusCode::SERVICE_UNAVAILABLE, "sem token no Keychain, rota desligada");
        assert_eq!(recado_de_rotina(&core, Some("k"), "", &b).status(), StatusCode::UNAUTHORIZED, "sem token");
        assert_eq!(recado_de_rotina(&core, Some("k"), "errado", &b).status(), StatusCode::UNAUTHORIZED, "token errado");
        let ui = core.ui_token.clone();
        assert_eq!(recado_de_rotina(&core, Some("k"), &ui, &b).status(), StatusCode::UNAUTHORIZED, "o ui_token não serve");
        assert_eq!(recado_de_rotina(&core, Some("k"), "k", &serde_json::json!({ "origem": "X Y", "texto": "a" })).status(), StatusCode::BAD_REQUEST);
        let conta = || -> i64 { core.db.lock().unwrap().query_row("SELECT count(*) FROM messages", [], |r| r.get(0)).unwrap() };
        assert_eq!(conta(), 0, "nada recusado entra no banco");
        assert_eq!(recado_de_rotina(&core, Some("k"), "k", &b).status(), StatusCode::OK);
        let orq = core.orquestradora_sid().unwrap();
        let (de, para, texto): (String, String, String) = core.db.lock().unwrap()
            .query_row("SELECT from_sid,to_sid,text FROM messages", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((de.as_str(), para.as_str(), texto.as_str()), ("rotina:fio-solto", orq.as_str(), "card #7 parado há 2 dias"), "no inbox da orquestradora, nunca como o Patrick");
        // O token das rotinas não ganha outro poder: as demais rotas usam `authed`/`is_desktop`, que não o aceitam.
        let mut h = HeaderMap::new();
        h.insert("authorization", "Bearer k".parse().unwrap());
        let q = HashMap::new();
        assert!(!authed(&core, &h, &q) && !is_desktop(&core, &h, &q));
        crate::core::teste::encerrar(&core);
    }

    /// Card: a rota do "continue" só abre com o token das rotinas, exige origem e sid completo, e quem decide é
    /// o `Core::continue_de_rotina` (sid desconhecido = 409). Nada recusado grava mensagem.
    #[test]
    fn continue_da_rotina_exige_o_token_e_sid_completo() {
        let (core, _p) = crate::core::teste::core_de_teste();
        let sid = "0f1e2d3c-0000-4000-8000-000000000001";
        let b = serde_json::json!({ "origem": "retomar-limite-vps", "sid": sid });
        assert_eq!(continue_da_rotina(&core, None, "k", &b).status(), StatusCode::SERVICE_UNAVAILABLE, "sem token, rota desligada");
        assert_eq!(continue_da_rotina(&core, Some("k"), "", &b).status(), StatusCode::UNAUTHORIZED);
        let ui = core.ui_token.clone();
        assert_eq!(continue_da_rotina(&core, Some("k"), &ui, &b).status(), StatusCode::UNAUTHORIZED, "o ui_token não serve");
        assert_eq!(continue_da_rotina(&core, Some("k"), "k", &serde_json::json!({ "origem": "X Y", "sid": sid })).status(), StatusCode::BAD_REQUEST);
        for ruim in ["", "0f1e2d3c", "0f1e2d3c-0000-4000-8000-00000000000'; rm"] {
            assert_eq!(continue_da_rotina(&core, Some("k"), "k", &serde_json::json!({ "origem": "a", "sid": ruim })).status(),
                       StatusCode::BAD_REQUEST, "sid {ruim:?}");
        }
        assert_eq!(continue_da_rotina(&core, Some("k"), "k", &b).status(), StatusCode::CONFLICT, "sessão desconhecida");
        let n: i64 = core.db.lock().unwrap().query_row("SELECT count(*) FROM messages", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "nada recusado entra no banco");
        crate::core::teste::encerrar(&core);
    }

    #[test]
    fn chat_recusa_mensagem_vazia_ou_grande_demais() {
        assert_eq!(texto_do_chat(&serde_json::json!({ "texto": "  oi  " })), Ok("oi".to_string()));
        assert_eq!(texto_do_chat(&serde_json::json!({ "texto": "  " })).unwrap_err().0, StatusCode::BAD_REQUEST);
        let grande = "x".repeat(LOTE_PROMPT_BYTES + 1);
        assert_eq!(texto_do_chat(&serde_json::json!({ "texto": grande })).unwrap_err().0, StatusCode::PAYLOAD_TOO_LARGE);
        assert!(texto_do_chat(&serde_json::json!({ "texto": "x".repeat(LOTE_PROMPT_BYTES - 100) })).is_ok());
    }

    #[test]
    fn aprovar_passaram_so_aceita_pares_de_card_e_parecer_inteiros() {
        let j = |v: serde_json::Value| itens_da_tela(&v);
        assert_eq!(j(serde_json::json!({ "itens": [{ "id": 3, "parecer": 30 }, { "id": 1, "parecer": 10 }] })), Ok(vec![(3, 30), (1, 10)]));
        assert_eq!(j(serde_json::json!({ "itens": [] })), Ok(vec![]));
        for ruim in [
            serde_json::json!({}),
            serde_json::json!({ "ids": [1, 2] }),
            serde_json::json!({ "itens": [{ "id": 1 }] }),
            serde_json::json!({ "itens": [{ "id": 1, "parecer": "10" }] }),
            serde_json::json!({ "itens": [{ "id": 1.5, "parecer": 10 }] }),
            serde_json::json!({ "itens": [1, 2] }),
        ] {
            assert_eq!(itens_da_tela(&ruim).unwrap_err().0, StatusCode::BAD_REQUEST, "{ruim}");
        }
    }

    #[test]
    fn corpo_do_pedido_aceita_os_nomes_novos_e_os_da_rota_antiga() {
        let novo = corpo_do_pedido(&serde_json::json!({ "texto": " crie hello.txt ", "titulo": "Hello", "pasta": "~/x", "taskdex": "", "pessoal": true })).unwrap();
        assert_eq!(novo, CorpoPedido { texto: "crie hello.txt".into(), titulo: "Hello".into(), pasta: Some("~/x".into()), taskdex: None, pessoal: true });
        // Aba antiga do celular: /api/tasks com prompt, title, cwd e personal.
        let velho = corpo_do_pedido(&serde_json::json!({ "prompt": "crie bye.txt", "title": "", "cwd": "/tmp/y", "taskdex": "https://t/x", "personal": false })).unwrap();
        assert_eq!(velho, CorpoPedido { texto: "crie bye.txt".into(), titulo: "".into(), pasta: Some("/tmp/y".into()), taskdex: Some("https://t/x".into()), pessoal: false });
        assert_eq!(corpo_do_pedido(&serde_json::json!({ "texto": "  " })).unwrap_err().0, StatusCode::BAD_REQUEST);
    }

    /// Card, de ponta a ponta na VPS de verdade (ignorado no `cargo test`: precisa do Tailscale, do ssh
    /// `vps-maestro`, do proxy do Mac e de cota na conta da VPS). Rodar com
    /// `cargo test --lib -- --ignored --nocapture sessao_vps_de_verdade`.
    /// Sobe o servidor real no IP do Tailscale, senta o `pesquisador-pessoal` em `host: vps` com um card de teste e
    /// confere: o claude roda na VPS e não no Mac; o terminal chega; o SessionStart traz as lições (pelo HTTP); o MCP
    /// responde o `ver_card`; o Stop chega; o espelho traz o transcript (tokens e `ler_saida`); encerrar mata o remoto.
    #[test]
    #[ignore]
    fn sessao_vps_de_verdade() {
        use crate::core::teste::*;
        use std::sync::atomic::Ordering;
        use std::sync::Arc;
        let ip = crate::core::host_tailscale(super::addresses()).expect("o Mac precisa do IP do Tailscale");
        let (mut core, dir) = core_de_teste();
        let rt = core.rt.clone();
        let l = rt.block_on(tokio::net::TcpListener::bind((ip.as_str(), 0))).unwrap();
        {
            let c = Arc::get_mut(&mut core).unwrap();
            c.port = l.local_addr().unwrap().port();
            c.ssh_bin = "/usr/bin/ssh".into();
            c.espelho_bin = "/usr/bin/ssh".into();
            c.addrs_fixos = Some(serde_json::json!({ "tailscale": ip }));
        }
        let app = super::rotas().with_state(core.clone());
        rt.spawn(async move { let _ = axum::serve(l, app).await; });
        let yaml = crate::rig::RIG_EMBUTIDO.replacen("{ nome: pesquisador-pessoal, papel: trabalhador,", "{ nome: pesquisador-pessoal, papel: trabalhador, host: vps,", 1);
        let (rig, _) = crate::rig::ler(&yaml, &[]).unwrap();
        *core.rig.write().unwrap() = Arc::new(rig.clone());
        let licoes = crate::board::caminho_das_licoes(&dir, &rig, "pesquisador-pessoal", true).unwrap();
        std::fs::create_dir_all(licoes.parent().unwrap()).unwrap();
        std::fs::write(&licoes, "# Lições da cadeira pesquisador-pessoal\n\n- O marcador desta cadeira é LICAO-VPS-916-OK.\n").unwrap();
        let pedido = crate::board::criar_pedido(&core.db.lock().unwrap(), &crate::board::NovoPedido {
            titulo: "Teste do card 916", descricao: "teste", pasta: None, taskdex_url: None, pessoal: true,
            origem: "chat", origem_ref: None, por: "teste" }, "/Users/usuario").unwrap();
        let card = crate::board::novo_card(&core, pedido, "Cartao de teste da VPS 916", "so ler", "nada", None,
            Some("pesquisador-pessoal"), None, ("normal", ""), Some(false), "teste").unwrap();
        // Pasta sob /Users/usuario: na VPS ela é o HOME (link do card).
        let cwd = format!("/Users/usuario/dev/agentes/maestro-teste-vps-916-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        let prompt = format!("Teste de ponta a ponta. Faça só isto e encerre o turno: (1) chame a ferramenta mcp__maestro__ver_card com card {} e copie o título do card; (2) copie a palavra das suas lições que começa com LICAO-. Responda numa linha: TITULO=<título> MARCADOR=<palavra>.", card.id);
        let sid = core.spawn_session(crate::core::SessionSpec {
            task_id: crate::db::ORQ_PESSOAL.into(), name: "pesquisador-pessoal".into(), role: "trabalhador".into(),
            cwd: cwd.clone(), prompt, parent: None, resume_id: None, nova_id: None, restarts: 0, no_prompt: vec![],
            cadeira: Some("pesquisador-pessoal".into()),
        }).unwrap();
        core.db.lock().unwrap().execute("UPDATE sessions SET card_id=?1 WHERE id=?2", rusqlite::params![card.id, sid]).unwrap();
        let s = core.session(&sid).unwrap();
        assert!(s.remota);
        let ssh = |cmd: &str| String::from_utf8_lossy(&std::process::Command::new("/usr/bin/ssh").args(["-o", "BatchMode=yes", "vps-maestro", cmd]).output().unwrap().stdout).to_string();
        // Processo: na VPS sim, no Mac não.
        assert!(esperar(30, || ssh(&format!("pgrep -af -- '--session-id {sid}' | grep -v pgrep || true")).contains("claude")), "o claude não apareceu na VPS");
        let ps_mac = String::from_utf8_lossy(&std::process::Command::new("/bin/ps").args(["-axo", "pid,comm,args"]).output().unwrap().stdout).to_string();
        let no_mac: Vec<&str> = ps_mac.lines().filter(|l| l.contains(&sid)).collect();
        println!("ps do Mac com o sid: {no_mac:#?}");
        let comm = |l: &str| l.split_whitespace().nth(1).unwrap_or("").to_string();
        assert!(!no_mac.is_empty() && no_mac.iter().all(|l| comm(l) == "/usr/bin/ssh"), "no Mac só o ssh carrega o sid, nenhum claude");
        // Stop: a sessão volta ociosa pelo hook que vem da VPS.
        let vivas = std::cell::RefCell::new(std::collections::HashSet::new());
        let ok = esperar(300, || {
            crate::remoto::rodada_do_espelho(&core, &mut vivas.borrow_mut());
            s.status.lock().unwrap().as_str() == "ociosa"
        });
        let tela = String::from_utf8_lossy(&s.scroll.lock().unwrap()).to_string();
        assert!(ok, "o Stop não chegou; status {}, tela: {}", s.status.lock().unwrap(), &tela[tela.len().saturating_sub(3000)..]);
        assert!(tela.len() > 1000, "o terminal chegou ao Maestro ({} bytes)", tela.len());
        crate::remoto::rodada_do_espelho(&core, &mut vivas.borrow_mut());
        let remoto = s.transcript_remoto.lock().unwrap().clone().expect("o hook trouxe o transcript da VPS");
        let mac = s.transcript.lock().unwrap().clone().unwrap();
        println!("transcript na VPS: {remoto}\nespelho no Mac: {mac}");
        let saida = crate::core::read_transcript_tail(&mac, 3);
        println!("ler_saida: {saida}");
        let tokens = crate::metrics::tokens_do_transcript(&std::path::PathBuf::from(&mac));
        println!("tokens (entrada, saída, cache, contexto): {tokens:?}");
        assert!(tokens.1 > 0 && tokens.3 > 0, "tokens no espelho");
        assert!(saida.contains("Cartao de teste da VPS 916"), "o ver_card respondeu pela VPS: {saida}");
        assert!(saida.contains("LICAO-VPS-916-OK"), "a sessão nasceu com as lições: {saida}");
        // Encerrar = matar o ssh, e o claude remoto morre junto.
        core.kill(&s);
        assert!(esperar(10, || !s.alive.load(Ordering::Relaxed)));
        assert!(esperar(20, || !ssh(&format!("pgrep -af -- '--session-id {sid}' | grep -v pgrep || true")).contains("claude")), "o claude remoto sobreviveu ao kill do ssh");
        println!("encerrada: claude remoto morto");
        ssh(&format!("rm -rf {cwd} .maestro/sessions/{sid}"));
        std::fs::remove_dir_all(&cwd).ok();
        std::fs::remove_dir_all(std::path::Path::new(&mac).parent().unwrap()).ok();
        encerrar(&core);
    }
}
