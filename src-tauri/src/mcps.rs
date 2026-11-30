//! MCPs fixos do Maestro: autenticados por chave (Keychain/env), não pela conta Claude,
//! então sobrevivem à troca de conta. Também lê o estado dos conectores presos à conta.
use crate::core::Core;
use crate::db::now;
use rusqlite::params;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// `keychain:<serviço>` ou `env:<VAR>`.
pub fn resolve_secret(login: &HashMap<String, String>, secret: &str) -> Option<String> {
    if let Some(var) = secret.strip_prefix("env:") {
        return login.get(var).cloned().or_else(|| std::env::var(var).ok()).filter(|v| !v.is_empty());
    }
    if let Some(svc) = secret.strip_prefix("keychain:") {
        let user = std::env::var("USER").unwrap_or_default();
        return std::process::Command::new("/usr/bin/security")
            .args(["find-generic-password", "-a", &user, "-s", svc, "-w"])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|v| !v.is_empty());
    }
    None
}

pub fn seed(core: &Core) {
    let has = core.db.lock().unwrap().query_row("SELECT COUNT(*) FROM mcps", [], |r| r.get::<_, i64>(0)).unwrap_or(0);
    if has > 0 || crate::taskdex::key().is_none() {
        return;
    }
    core.db.lock().unwrap().execute(
        "INSERT INTO mcps(name,url,header,secret,enabled) VALUES('taskdex','https://taskdex.acme.example/api/mcp','X-MCP-Key','keychain:taskdex-mcp-key',1)",
        []).ok();
}

pub fn upsert(core: &Core, name: &str, url: &str, header: &str, secret: &str) {
    core.db.lock().unwrap().execute(
        "INSERT INTO mcps(name,url,header,secret,enabled) VALUES(?1,?2,?3,?4,1)
         ON CONFLICT(name) DO UPDATE SET url=?2, header=?3, secret=?4",
        params![name, url, header, secret]).ok();
    core.touch();
}

async fn probe_one(core: &Core, url: &str, header: Option<String>, secret: &str) -> Value {
    let body = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"maestro","version":"0.1"}}});
    let mut args: Vec<String> = vec!["-s".into(), "-m".into(), "12".into(), "-o".into(), "/dev/null".into(),
        "-w".into(), "%{http_code}".into(), "-X".into(), "POST".into(), url.into(),
        "-H".into(), "Content-Type: application/json".into(), "-H".into(), "Accept: application/json, text/event-stream".into(),
        "--data-binary".into(), body.to_string()];
    let secret_h: Vec<String> = match (header.filter(|h| !h.is_empty()), resolve_secret(&core.login, secret)) {
        (Some(h), Some(v)) => vec![format!("{h}: {v}")],
        _ => vec![],
    };
    let t = Instant::now();
    let out = crate::taskdex::curl(&args, &secret_h, 15).await;
    let ms = t.elapsed().as_millis() as u64;
    let code = out.ok().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
    let ok = code.starts_with('2');
    json!({ "ok": ok, "code": code, "ms": ms, "at": now(),
        "error": if ok { Value::Null } else if code == "401" || code == "403" { json!("chave recusada") } else if code == "000" { json!("sem resposta") } else { json!(format!("HTTP {code}")) } })
}

pub async fn probe_all(core: &Arc<Core>) -> (usize, usize) {
    let list: Vec<(String, String, Option<String>, String)> = {
        let db = core.db.lock().unwrap();
        let mut st = db.prepare("SELECT name,url,header,secret FROM mcps").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, Option<String>>(3)?.unwrap_or_default())))
            .unwrap().filter_map(|x| x.ok()).collect()
    };
    let mut m = serde_json::Map::new();
    let (mut ok, mut bad) = (0, 0);
    // O MCP do próprio Maestro entra na lista para o painel.
    m.insert("maestro".into(), json!({ "ok": true, "ms": 0, "at": now() }));
    // Modo isolado (MAESTRO_DIR): não sonda os MCPs reais (a chave do TaskDex sai do Keychain real).
    let list = if core.isolado { vec![] } else { list };
    for (name, url, header, secret) in list {
        let v = probe_one(core, &url, header, &secret).await;
        if v["ok"].as_bool() == Some(true) { ok += 1 } else { bad += 1 }
        m.insert(name, v);
    }
    *core.mcp_status.lock().unwrap() = Value::Object(m);
    core.touch();
    (ok, bad)
}

/// `claude mcp list` mostra os conectores da conta ativa (mudam a cada troca).
pub async fn connectors(core: &Arc<Core>) {
    let out = tokio::process::Command::new(&core.claude_bin)
        .args(["mcp", "list"])
        .current_dir(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
        .env("PATH", &core.env_path)
        .output()
        .await;
    let Ok(o) = out else { return };
    let txt = String::from_utf8_lossy(&o.stdout).to_string();
    let mut items = Vec::new();
    for line in txt.lines() {
        let Some((name, rest)) = line.split_once(": ") else { continue };
        if !rest.contains(" - ") {
            continue;
        }
        let state = rest.rsplit(" - ").next().unwrap_or("").trim();
        let ok = state.contains("Connected");
        let auth = state.to_lowercase().contains("auth");
        let url = rest.split(" - ").next().unwrap_or("").split_whitespace().next().unwrap_or("").to_string();
        items.push(json!({
            "url": url,
            "slug": slug(name),
            "blocked": is_blocked(core, name),
            "name": name.trim(),
            "account": name.starts_with("claude.ai "),
            "ok": ok,
            "state": if ok { "conectado" } else if auth { "precisa autenticar nesta conta" } else { "falhou" },
        }));
    }
    let email = core.account.lock().unwrap()["email"].clone();
    *core.connectors.lock().unwrap() = json!({ "items": items, "at": now(), "account": email });
    core.touch();
}

/// Depois de trocar de conta: reconfere tudo e registra o resultado.
pub async fn after_switch(core: Arc<Core>) {
    tokio::time::sleep(Duration::from_secs(3)).await;
    let (ok, bad) = probe_all(&core).await;
    connectors(&core).await;
    let acct = core.connectors.lock().unwrap()["items"].as_array()
        .map(|a| a.iter().filter(|i| i["account"] == true && i["ok"] == true).count()).unwrap_or(0);
    core.log("mcp", None, None, &format!(
        "MCPs reconferidos após a troca: {ok} fixos ok{}; {acct} conectores da conta conectados",
        if bad > 0 { format!(", {bad} com falha") } else { String::new() }));
}

pub fn spawn(core: Arc<Core>) {
    seed(&core);
    let rt = core.rt.clone();
    rt.spawn(async move {
        let mut n = 0u64;
        loop {
            probe_all(&core).await;
            if n % 5 == 0 {
                connectors(&core).await;
            }
            n += 1;
            tokio::time::sleep(Duration::from_secs(180)).await;
        }
    });
}

/// Nomes que os agentes nunca recebem automaticamente (cofre de senhas, cluster de produção).
pub fn blocked(core: &Core) -> Vec<String> {
    crate::db::setting(&core.db.lock().unwrap(), "mcp_blocked")
        .map(|t| t.split(',').map(|x| x.trim().to_lowercase()).filter(|x| !x.is_empty()).collect())
        .unwrap_or_else(|| vec!["passbolt".into(), "acme-eks".into()])
}

pub fn slug(name: &str) -> String {
    let n = name.trim().trim_start_matches("claude.ai ").to_lowercase();
    let s: String = n.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    s.split('-').filter(|x| !x.is_empty()).collect::<Vec<_>>().join("-")
}

/// O nome da lista `mcps` de uma cadeira e o de um servidor são o mesmo MCP? Comparação única do spawn
/// (mcp.json da sessão), do `pedir_mcp` e dos avisos do `rig.yaml`: pelo `slug` dos dois lados.
pub fn mesmo(a: &str, b: &str) -> bool {
    slug(a) == slug(b)
}

pub fn is_blocked(core: &Core, name: &str) -> bool {
    let s = slug(name);
    blocked(core).iter().any(|b| s.contains(b.as_str()))
}

/// Acha um conector/servidor pelo nome aproximado. Devolve (nome exibido, é da conta, conectado, url).
pub fn find(core: &Core, query: &str) -> Option<(String, bool, bool, Option<String>)> {
    let q = slug(query);
    let c = core.connectors.lock().unwrap();
    let items = c["items"].as_array()?;
    // "claude.ai Dados App" e o local "dados-app" têm o mesmo slug: o local vence, porque não depende da conta.
    let by = |exact: bool| {
        let mut v: Vec<&Value> = items.iter().filter(|i| {
            let n = slug(i["name"].as_str().unwrap_or(""));
            if exact { n == q } else { n.contains(&q) }
        }).collect();
        v.sort_by_key(|i| i["account"] == true);
        v.first().copied()
    };
    let hit = by(true).or_else(|| by(false))?;
    Some((hit["name"].as_str().unwrap_or("").to_string(), hit["account"] == true, hit["ok"] == true,
        hit["url"].as_str().map(|s| s.to_string())))
}

async fn claude(core: &Core, args: &[&str], secs: u64) -> (bool, String) {
    // `mcp login` recusa rodar sem terminal; o `script` do macOS dá um pseudo-terminal.
    let mut full = vec!["-q", "/dev/null", core.claude_bin.as_str()];
    full.extend_from_slice(args);
    let fut = tokio::process::Command::new("/usr/bin/script")
        .args(&full)
        .kill_on_drop(true)
        .current_dir(std::env::var("HOME").unwrap_or_else(|_| "/".into()))
        .env("PATH", &core.env_path)
        .stdin(std::process::Stdio::null())
        .output();
    match tokio::time::timeout(Duration::from_secs(secs), fut).await {
        Ok(Ok(o)) => {
            let mut t = String::from_utf8_lossy(&o.stdout).to_string();
            t.push_str(&String::from_utf8_lossy(&o.stderr));
            let t = String::from_utf8_lossy(&strip_ansi(t.as_bytes())).to_string();
            (o.status.success(), t.trim().chars().take(600).collect())
        }
        Ok(Err(e)) => (false, e.to_string()),
        Err(_) => (false, "tempo esgotado esperando o login no navegador".into()),
    }
}

/// Cadastra no Claude Code (escopo de usuário) um conector da conta: o login passa a ser local.
pub async fn bring_local(core: &Arc<Core>, name: &str) -> Result<String, String> {
    if is_blocked(core, name) {
        return Err(format!("{name} está bloqueado para os agentes"));
    }
    let (display, account, _, url) = find(core, name).ok_or("MCP não encontrado na lista")?;
    if !account {
        return Ok(slug(&display));
    }
    let url = url.ok_or("não sei a URL desse conector")?;
    let s = slug(&display);
    let (ok, out) = claude(core, &["mcp", "add", "-s", "user", "--transport", "http", &s, &url], 30).await;
    if !ok && !out.contains("already exists") {
        return Err(format!("não consegui cadastrar {s}: {out}"));
    }
    core.log("mcp", None, None, &format!("{display} trazido para local como {s} (login não depende da conta)"));
    connectors(core).await;
    Ok(s)
}

/// Abre o login no navegador; o token fica no Keychain e sobrevive às trocas de conta.
pub async fn login(core: &Arc<Core>, name: &str) -> Result<(), String> {
    let s = bring_local(core, name).await?;
    core.log("mcp", None, None, &format!("login de {s} aberto no navegador"));
    let (ok, out) = claude(core, &["mcp", "login", &s], 300).await;
    connectors(core).await;
    let connected = find(core, &s).map(|x| x.2).unwrap_or(false);
    if ok || connected {
        core.log("mcp", None, None, &format!("login de {s} concluído"));
        Ok(())
    } else {
        Err(format!("login de {s} não concluído: {out}"))
    }
}

fn strip_ansi(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == 0x1b {
            i += 1;
            match b.get(i) {
                Some(b'[') => { i += 1; while i < b.len() && !(0x40..=0x7e).contains(&b[i]) { i += 1 } i += 1; }
                Some(b']') => { while i < b.len() && b[i] != 0x07 && !(b[i] == 0x1b && b.get(i + 1) == Some(&b'\\')) { i += 1 } i += if b.get(i) == Some(&0x07) { 1 } else { 2 }; }
                _ => i += 1,
            }
        } else if b[i] < 0x20 && b[i] != b'\n' {
            i += 1;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn modo_isolado_nao_sonda_os_mcps_reais() {
        let (core, _dir) = crate::core::teste::core_de_teste();
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let url = format!("http://127.0.0.1:{}/mcp", l.local_addr().unwrap().port());
        super::upsert(&core, "taskdex", &url, "", "");
        let rt = core.rt.clone();
        rt.block_on(super::probe_all(&core));
        assert!(l.accept().is_err(), "o probe chamou o MCP no modo isolado");
    }

    #[test]
    fn tira_ansi_e_hyperlink() {
        let raw = b"\x1b]8;;https://x/a\x1b\\\x1b[94mhttps://x/a\x1b[39m\x1b]8;;\x1b\\\r\nok";
        assert_eq!(String::from_utf8(super::strip_ansi(raw)).unwrap(), "https://x/a\nok");
    }
}
