//! Comentários no TaskDex feitos pelo próprio Maestro (sem depender do agente).
use serde_json::{json, Value};

const URL: &str = "https://taskdex.acme.example/api/mcp";

pub fn key() -> Option<String> {
    std::env::var("TASKDEX_MCP_KEY").ok().filter(|k| !k.is_empty()).or_else(|| {
        let user = std::env::var("USER").unwrap_or_default();
        std::process::Command::new("/usr/bin/security")
            .args(["find-generic-password", "-a", &user, "-s", "taskdex-mcp-key", "-w"])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|k| !k.is_empty())
    })
}

/// O ID do card é o último segmento da URL (`.../task/<id>`); aceita o ID puro.
pub fn task_id(url_or_id: &str) -> Option<String> {
    let t = url_or_id.trim().trim_end_matches('/');
    let last = t.rsplit('/').next()?.split(['?', '#']).next()?.to_string();
    (!last.is_empty()).then_some(last)
}

pub fn find_url(text: &str) -> Option<String> {
    let re = regex::Regex::new(r"https://taskdex\.acme\.example/\S+/task/[\w-]+").ok()?;
    re.find(text).map(|m| m.as_str().to_string())
}

/// Código curto do card (`DADOS-i2cf`): chave do time + final do ID real.
fn short_code(id: &str) -> Option<(String, String)> {
    let (team, tail) = id.split_once('-')?;
    let ok = !team.is_empty() && team.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        && tail.len() >= 4 && tail.chars().all(|c| c.is_ascii_alphanumeric());
    ok.then(|| (team.to_string(), tail.to_lowercase()))
}

/// Erros de `call` em que o pedido saiu e a resposta não veio ou não se lê: o TaskDex pode ter agido.
const TEMPO_ESGOTADO: &str = "tempo esgotado";
const RESPOSTA_INVALIDA: &str = "resposta inválida do TaskDex";

/// Falha ao comentar no TaskDex. `incerto`: o pedido de criação saiu e a resposta não veio ou não se lê,
/// então o comentário pode ter sido gravado (tentar de novo arrisca duplicar, P9).
#[derive(Debug, Clone)]
pub struct Falha {
    pub msg: String,
    pub incerto: bool,
}

impl Falha {
    /// Falha em que o comentário com certeza não foi gravado.
    pub fn certa(msg: impl Into<String>) -> Self {
        Falha { msg: msg.into(), incerto: false }
    }

    /// Classifica o erro do `create_comment`: só tempo esgotado e resposta ilegível são incertos.
    fn do_create(msg: String) -> Self {
        let incerto = msg == TEMPO_ESGOTADO || msg == RESPOSTA_INVALIDA;
        Falha { msg, incerto }
    }
}

impl From<String> for Falha {
    fn from(msg: String) -> Self {
        Falha::certa(msg)
    }
}

/// curl que falhou antes de enviar o pedido HTTP: DNS (6), conexão (7) ou TLS (35).
fn curl_nao_enviou(codigo: Option<i32>) -> bool {
    matches!(codigo, Some(6 | 7 | 35))
}

async fn call(key: &str, tool: &str, args: Value) -> Result<Value, String> {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } });
    let a: Vec<String> = ["-s", "-m", "20", "-X", "POST", URL,
        "-H", "Content-Type: application/json", "-H", "Accept: application/json, text/event-stream",
        "--data-binary", &body.to_string()].iter().map(|x| x.to_string()).collect();
    let out = curl(&a, &[format!("X-MCP-Key: {key}")], 25).await?;
    if curl_nao_enviou(out.status.code()) {
        return Err(format!("sem conexão com o TaskDex (curl {})", out.status.code().unwrap_or_default()));
    }
    // O TaskDex pode responder em SSE: pega o JSON da linha "data:".
    let raw = String::from_utf8_lossy(&out.stdout).to_string();
    let json_text = raw.lines().find_map(|l| l.strip_prefix("data:")).map(|x| x.trim().to_string()).unwrap_or(raw);
    let v: Value = serde_json::from_str(&json_text).map_err(|_| RESPOSTA_INVALIDA.to_string())?;
    if v.get("error").is_some() || v["result"]["isError"].as_bool() == Some(true) {
        return Err(format!("TaskDex recusou: {}", v.to_string().chars().take(300).collect::<String>()));
    }
    let text = v["result"]["content"][0]["text"].as_str().unwrap_or("");
    Ok(serde_json::from_str(text).unwrap_or(Value::Null))
}

/// Acha o ID real de um código curto varrendo os cards do time.
async fn resolve(key: &str, team_key: &str, tail: &str) -> Result<String, String> {
    static CACHE: std::sync::Mutex<Option<std::collections::HashMap<String, String>>> = std::sync::Mutex::new(None);
    let code = format!("{team_key}-{tail}");
    if let Some(id) = CACHE.lock().unwrap().as_ref().and_then(|m| m.get(&code).cloned()) {
        return Ok(id);
    }
    let ws = call(key, "list_my_workspaces", json!({})).await?;
    for w in ws["workspaces"].as_array().into_iter().flatten() {
        for t in w["teams"].as_array().into_iter().flatten().filter(|t| t["key"] == team_key) {
            let mut cursor = Value::Null;
            loop {
                let mut args = json!({ "workspaceId": w["id"], "teamId": t["id"], "limit": 500 });
                if !cursor.is_null() { args["cursor"] = cursor.clone(); }
                let page = call(key, "list_tasks_by_team", args).await?;
                if let Some(id) = page["tasks"].as_array().into_iter().flatten()
                    .filter_map(|x| x["id"].as_str()).find(|id| id.ends_with(tail)) {
                    CACHE.lock().unwrap().get_or_insert_with(Default::default).insert(code, id.to_string());
                    return Ok(id.to_string());
                }
                cursor = page["nextCursor"].clone();
                if cursor.is_null() { break; }
            }
        }
    }
    Err(format!("card {code} não encontrado no TaskDex"))
}

/// Comentário no card do TaskDex. Nos testes nunca chega ao TaskDex real: só anota o link.
pub async fn comment(url: &str, content: &str) -> Result<(), Falha> {
    #[cfg(test)]
    return teste::comment(url, content);
    #[cfg(not(test))]
    comment_real(url, content).await
}

/// Chave e ID real do card do link (resolve o código curto).
#[cfg_attr(test, allow(dead_code))]
async fn card_do_link(url: &str) -> Result<(String, String), String> {
    if !url.starts_with("https://taskdex.acme.example/") && url.contains("://") {
        return Err("link do TaskDex inválido".into());
    }
    let key = key().ok_or("chave do TaskDex não encontrada no Keychain (taskdex-mcp-key)")?;
    let mut id = task_id(url).ok_or("link do TaskDex inválido")?;
    if let Some((team, tail)) = short_code(&id) {
        id = resolve(&key, &team, &tail).await?;
    }
    Ok((key, id))
}

#[cfg_attr(test, allow(dead_code))]
async fn comment_real(url: &str, content: &str) -> Result<(), Falha> {
    let (key, id) = card_do_link(url).await?;
    call(&key, "create_comment", json!({ "taskId": id, "content": content.chars().take(4900).collect::<String>() }))
        .await
        .map_err(Falha::do_create)?;
    Ok(())
}

/// Algum comentário do card tem todos os `trechos`? Só leitura (`list_comments`); usado para saber se um
/// `create_comment` de resposta perdida chegou. Nos testes nunca chega ao TaskDex real.
pub async fn tem_comentario(url: &str, trechos: &[String]) -> Result<bool, String> {
    #[cfg(test)]
    return teste::tem_comentario(url, trechos);
    #[cfg(not(test))]
    {
        let (key, id) = card_do_link(url).await?;
        let v = call(&key, "list_comments", json!({ "taskId": id })).await?;
        if v.is_null() {
            return Err(RESPOSTA_INVALIDA.into());
        }
        Ok(contem_trechos(&v, trechos))
    }
}

/// Algum texto da resposta (em qualquer campo, em qualquer nível) contém todos os `trechos`?
fn contem_trechos(v: &Value, trechos: &[String]) -> bool {
    match v {
        Value::String(s) => trechos.iter().all(|t| s.contains(t.as_str())),
        Value::Array(a) => a.iter().any(|x| contem_trechos(x, trechos)),
        Value::Object(o) => o.values().any(|x| contem_trechos(x, trechos)),
        _ => false,
    }
}

/// curl com cabeçalhos sensíveis passados pela entrada padrão (`-K -`), fora da lista de processos.
pub async fn curl(args: &[String], secret_headers: &[String], secs: u64) -> Result<std::process::Output, String> {
    use tokio::io::AsyncWriteExt;
    let mut cmd = tokio::process::Command::new("/usr/bin/curl");
    cmd.args(["-K", "-"]).args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let cfg: String = secret_headers.iter()
        .map(|h| format!("header = \"{}\"\n", h.replace('\\', "").replace('"', "")))
        .collect();
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(cfg.as_bytes()).await.ok();
    }
    match tokio::time::timeout(std::time::Duration::from_secs(secs), child.wait_with_output()).await {
        Ok(r) => r.map_err(|e| e.to_string()),
        Err(_) => Err(TEMPO_ESGOTADO.into()),
    }
}

#[cfg(test)]
pub mod teste {
    use std::sync::Mutex;

    static CHAMADAS: Mutex<Vec<String>> = Mutex::new(Vec::new());

    pub fn comment(url: &str, _content: &str) -> Result<(), super::Falha> {
        CHAMADAS.lock().unwrap().push(url.to_string());
        Err(super::Falha::certa("teste: o TaskDex real nunca é chamado"))
    }

    pub fn tem_comentario(url: &str, _trechos: &[String]) -> Result<bool, String> {
        CHAMADAS.lock().unwrap().push(url.to_string());
        Err("teste: o TaskDex real nunca é chamado".into())
    }

    /// Links que receberam `comment` ou `tem_comentario` nesta execução dos testes.
    pub fn chamadas() -> Vec<String> {
        CHAMADAS.lock().unwrap().clone()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn codigo_curto() {
        assert_eq!(super::short_code("DADOS-i2cf"), Some(("DADOS".into(), "i2cf".into())));
        assert_eq!(super::short_code("cmvs45a4f0l2w01ksimcfi2cf"), None);
        assert_eq!(super::short_code("dados-i2cf"), None);
    }

    #[test]
    fn conferencia_acha_o_resumo_em_qualquer_campo_da_lista_de_comentarios() {
        let t = vec!["Resumo de 11/11".to_string(), "pedido #7:".to_string()];
        let v = serde_json::json!({ "comments": [
            { "id": "a", "content": "<p>[Maestro] Resumo de 10/11 — pedido #7: X</p>" },
            { "id": "b", "content": "<p>[Maestro] Resumo de 11/11 — pedido #71: Y</p>" },
        ]});
        assert!(!super::contem_trechos(&v, &t), "outro dia ou outro pedido não conta");
        let v = serde_json::json!([{ "author": { "name": "Maestro" }, "body": "[Maestro] Resumo de 11/11 — pedido #7: Z" }]);
        assert!(super::contem_trechos(&v, &t));
        assert!(!super::contem_trechos(&serde_json::Value::Null, &t));
    }

    #[test]
    fn falha_do_create_comment_so_e_incerta_quando_o_pedido_pode_ter_chegado() {
        use super::Falha;
        assert!(Falha::do_create(super::TEMPO_ESGOTADO.into()).incerto);
        assert!(Falha::do_create(super::RESPOSTA_INVALIDA.into()).incerto);
        assert!(!Falha::do_create("TaskDex recusou: {}".into()).incerto);
        assert!(!Falha::do_create("sem conexão com o TaskDex (curl 7)".into()).incerto);
        assert!(super::curl_nao_enviou(Some(6)) && super::curl_nao_enviou(Some(7)) && super::curl_nao_enviou(Some(35)));
        assert!(!super::curl_nao_enviou(Some(28)) && !super::curl_nao_enviou(Some(0)) && !super::curl_nao_enviou(None));
    }
}
