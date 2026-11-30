use crate::core::Core;
use crate::db::now;
use regex::Regex;
use rusqlite::params;
use serde_json::json;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

async fn run(core: &Core, args: &[&str]) -> (bool, String) {
    // Modo isolado (MAESTRO_DIR): o switcher troca a conta Claude real; não roda sobre a cópia.
    if core.isolado {
        return (false, "modo isolado: o switcher real não é chamado".into());
    }
    let fut = tokio::process::Command::new(&core.switcher_bin)
        .args(args)
        .env("PATH", &core.env_path)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    // Sem resposta em 60 s, desiste: o lock da troca não pode ficar preso.
    let out = match tokio::time::timeout(Duration::from_secs(60), fut).await {
        Ok(o) => o,
        Err(_) => return (false, "o switcher não respondeu em 60 s".into()),
    };
    match out {
        Ok(o) => {
            let mut t = String::from_utf8_lossy(&o.stdout).to_string();
            t.push_str(&String::from_utf8_lossy(&o.stderr));
            (o.status.success(), t.trim().to_string())
        }
        Err(e) => (false, format!("não consegui rodar o switcher: {e}")),
    }
}

/// Lê `switcher current` e guarda conta ativa e carga para o painel.
pub async fn refresh_account(core: &Arc<Core>) {
    let (ok, txt) = run(core, &["current"]).await;
    let acct = Regex::new(r"conta ativa:\s*(\S+)").unwrap();
    let load = Regex::new(r"(\d+)% de carga \(5h (\d+)% / 7d (\d+)%\)").unwrap();
    let mut v = json!({ "ok": ok, "raw": txt, "updated_at": now() });
    if let Some(c) = acct.captures(&txt) {
        v["email"] = json!(c[1].to_string());
    }
    if let Some(c) = load.captures(&txt) {
        v["load"] = json!(c[1].parse::<i64>().unwrap_or(0));
        v["h5"] = json!(c[2].parse::<i64>().unwrap_or(0));
        v["d7"] = json!(c[3].parse::<i64>().unwrap_or(0));
    }
    let before = core.account.lock().unwrap()["email"].as_str().map(|s| s.to_string());
    let after = v["email"].as_str().map(|s| s.to_string());
    *core.account.lock().unwrap() = v;
    // Troca feita fora do Maestro (agendador do switcher): registra com o motivo do log dele.
    if let (Some(b), Some(a)) = (before, after) {
        if a != b && now() - *core.last_switch.lock().unwrap() > 60_000 {
            let home = std::env::var("HOME").unwrap_or_default();
            let log = std::fs::read_to_string(format!("{home}/.claude-switcher/heartbeat.log")).unwrap_or_default();
            let line = log.lines().rev().find(|l| l.contains(&a)).unwrap_or("").to_string();
            let why = if line.contains("entregue a outra pessoa") {
                "o pool entregou a conta anterior a outra pessoa"
            } else if line.contains("auto-switch") || line.contains("estourar") {
                "troca automática do switcher por consumo"
            } else {
                "trocada fora do Maestro"
            };
            core.db.lock().unwrap().execute(
                "INSERT INTO switches(limit_at,switched_at,origin,ok,account,detail) VALUES(?1,?1,'switcher',1,?2,?3)",
                params![now(), a, format!("{why} (antes: {b})")]).ok();
            core.log("troca", None, None, &format!("switcher trocou a conta para {a}: {why}"));
            // Conta nova chegou por fora: quem estava parado por limite pode seguir.
            let c = core.clone();
            core.rt.spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                resume_limited(&c).await;
            });
            core.rt.spawn(crate::mcps::after_switch(core.clone()));
        }
    }
    core.touch();
}

/// Troca de conta (uma por vez) e manda "continue" a todas as sessões paradas por limite.
pub async fn switch_and_resume(core: Arc<Core>, trigger: Option<String>, origin: &str) {
    let limit_at = now();
    let _guard = core.switching.lock().await;
    let recent = now() - *core.last_switch.lock().unwrap() < 30_000;
    let (ok, detail, account) = if recent {
        (true, "troca recente reaproveitada".to_string(), None)
    } else {
        let (ok, txt) = run(&core, &["switch"]).await;
        let acct = Regex::new(r"[\w.+-]+@[\w.-]+").unwrap();
        let account = acct.find_iter(&txt).last().map(|m| m.as_str().to_string());
        (ok, txt, account)
    };
    let switched_at = now();
    if ok && !recent {
        *core.last_switch.lock().unwrap() = switched_at;
        core.rt.spawn(crate::mcps::after_switch(core.clone()));
    }
    let row = {
        let db = core.db.lock().unwrap();
        db.execute(
            "INSERT INTO switches(limit_at,switched_at,trigger_sid,origin,ok,account,detail) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![limit_at, switched_at, trigger, origin, ok as i64, account, detail.chars().take(600).collect::<String>()],
        ).ok();
        db.last_insert_rowid()
    };
    core.log(
        "troca",
        None,
        trigger.as_deref(),
        &if ok {
            format!("conta trocada{}", account.as_ref().map(|a| format!(" para {a}")).unwrap_or_default())
        } else {
            format!("troca falhou: {}", detail.lines().last().unwrap_or(""))
        },
    );
    refresh_account(&core).await;
    if !ok {
        // Sem conta com folga: as sessões seguem em "limite" e a próxima detecção tenta de novo.
        return;
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let resumed = resume_limited(&core).await;
    if resumed > 0 {
        core.db.lock().unwrap().execute(
            "UPDATE switches SET resumed_at=?1 WHERE id=?2", params![now(), row]).ok();
    }
    core.touch();
}

/// Manda "continue" a todas as sessões paradas por limite ou por erro de API (login recusado antes da
/// troca, ou que desistiram das tentativas): com a conta nova elas podem seguir. Devolve quantas retomou.
/// A sessão da VPS (card) fica de fora: a conta de lá não é a que o switcher trocou.
pub async fn resume_limited(core: &Arc<Core>) -> usize {
    let limited: Vec<_> = core
        .sessions
        .lock()
        .unwrap()
        .values()
        .filter(|s| s.alive.load(Ordering::Relaxed) && !s.remota && matches!(s.status.lock().unwrap().as_str(), "limite" | "erro"))
        .cloned()
        .collect();
    for s in &limited {
        s.retries.store(0, Ordering::Relaxed);
        // Esc encerra a espera nativa antes do prompt.
        core.write(s, b"\x1b");
        tokio::time::sleep(Duration::from_millis(300)).await;
        core.send_prompt(s, "continue");
        core.log("retomada", Some(&s.task_id), Some(&s.id), &format!("{} retomou com a conta nova", s.name));
    }
    limited.len()
}

// ---- VPS (card) -----------------------------------------------------------------------------------
// A VPS tem o switcher dela (`~/.local/bin/switcher`, daemon no systemd e o gancho `StopFailure` -> `bateu-limite`
// no settings de lá). No limite de uma sessão remota, o gancho de lá já troca a conta; o Maestro espera esse gancho,
// confere a troca pelo `switcher current` de lá (e troca ele mesmo se ninguém trocou) e manda "continue" às sessões
// da VPS em `limite`. A conta do Mac não muda. A posse do pool é por e-mail: o servidor não impede a VPS de cair na
// conta que o Mac usa (o refresh token é de uso único), então a VPS nunca fica na conta do Mac.

/// Quanto esperar o gancho `bateu-limite` da VPS trocar antes de conferir.
#[cfg(not(test))]
const ESPERA_GANCHO_VPS: Duration = Duration::from_secs(20);
#[cfg(test)]
const ESPERA_GANCHO_VPS: Duration = Duration::from_millis(50);
/// Troca na VPS há menos que isto (o `active.json` de lá mudou) é a do gancho deste limite: não troca de novo.
pub const TROCA_RECENTE_VPS_S: i64 = 90;
/// Limite que chega até isto depois da última troca da VPS pelo Maestro reaproveita a troca (as sessões que estavam
/// no ar na conta antiga batem juntas).
const REAPROVEITA_TROCA_VPS_MS: i64 = 30_000;

const ESTADO_VPS: &str = r#"A="$HOME/.claude-switcher/active.json"; m=$(stat -c %Y "$A" 2>/dev/null || echo 0); echo "idade-da-troca: $(( $(date +%s) - m ))"; "$HOME/.local/bin/switcher" current"#;
const TROCA_VPS: &str = r#""$HOME/.local/bin/switcher" switch"#;

/// Roda um comando na VPS por ssh (sem pedir nada, 15 s para conectar, 90 s no total).
async fn run_vps(core: &Core, script: &str) -> (bool, String) {
    // Modo isolado com o ssh de verdade: a cópia não troca a conta real da VPS (nos testes o ssh é de mentira).
    if core.isolado && core.ssh_bin == "/usr/bin/ssh" {
        return (false, "modo isolado: o switcher real da VPS não é chamado".into());
    }
    let fut = tokio::process::Command::new(&core.ssh_bin)
        .args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=15", crate::remoto::VPS_SSH, script])
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = match tokio::time::timeout(Duration::from_secs(90), fut).await {
        Ok(o) => o,
        Err(_) => return (false, "o switcher da VPS não respondeu em 90 s".into()),
    };
    match out {
        Ok(o) => {
            let mut t = String::from_utf8_lossy(&o.stdout).to_string();
            t.push_str(&String::from_utf8_lossy(&o.stderr));
            (o.status.success(), t.trim().to_string())
        }
        Err(e) => (false, format!("não consegui rodar o ssh da VPS: {e}")),
    }
}

/// O que sai do `ESTADO_VPS`: segundos desde a última troca de lá e a conta ativa.
pub fn ler_estado_vps(txt: &str) -> (Option<i64>, Option<String>) {
    let idade = Regex::new(r"idade-da-troca:\s*(-?\d+)").unwrap().captures(txt).and_then(|c| c[1].parse().ok());
    let conta = Regex::new(r"conta ativa:\s*(\S+)").unwrap().captures(txt).map(|c| c[1].to_string());
    (idade, conta)
}

/// `None`: a VPS já trocou de conta para este limite (o gancho de lá). `Some(motivo)`: o Maestro troca.
/// O `active.json` novo só conta como troca do gancho se a conta mudou desde a última leitura (`conta_antes`): o
/// heartbeat de lá também regrava o arquivo (revisão do). Sem leitura anterior, vale só a idade.
pub fn motivo_da_troca_vps(idade: Option<i64>, conta_vps: Option<&str>, conta_mac: Option<&str>,
    conta_antes: Option<&str>) -> Option<&'static str> {
    if conta_vps.is_none() {
        return Some("a VPS está sem conta do pool");
    }
    if conta_vps == conta_mac {
        return Some("a VPS está na conta do Mac");
    }
    let mudou = conta_antes.map_or(true, |a| Some(a) != conta_vps);
    match idade {
        Some(i) if (0..=TROCA_RECENTE_VPS_S).contains(&i) && mudou => None,
        _ => Some("o gancho da VPS não trocou a conta"),
    }
}

async fn estado_vps(core: &Arc<Core>) -> (bool, Option<i64>, Option<String>, String) {
    let (ok, txt) = run_vps(core, ESTADO_VPS).await;
    let (idade, conta) = ler_estado_vps(&txt);
    if let Some(c) = &conta {
        *core.conta_vps.lock().unwrap() = json!({ "email": c, "updated_at": now() });
    }
    (ok, idade, conta, txt)
}

fn conta_do_mac(core: &Core) -> Option<String> {
    core.account.lock().unwrap()["email"].as_str().map(|s| s.to_string())
}

/// Garante a VPS numa conta que serve. Depois de um limite: trocada para ele (pelo gancho de lá ou aqui) e fora da
/// conta do Mac. Na vigia: só fora da conta do Mac. `Ok(conta)` ou `Err(motivo)`. Sem a linha "conta ativa" na saída
/// não troca às cegas (cada troca queima uma conta do pool).
async fn garantir_conta_vps(core: &Arc<Core>, depois_de_limite: bool) -> Result<String, String> {
    let antes = core.conta_vps.lock().unwrap()["email"].as_str().map(|s| s.to_string());
    let (ok, idade, conta, txt) = estado_vps(core).await;
    let ultima = txt.lines().last().unwrap_or("").to_string();
    let Some(conta) = conta else {
        return Err(if ok {
            format!("o switcher da VPS respondeu sem a conta ativa; não troco sem saber a conta: {ultima}")
        } else {
            format!("não li o switcher da VPS: {ultima}")
        });
    };
    let mac = conta_do_mac(core);
    let motivo = if depois_de_limite {
        motivo_da_troca_vps(idade, Some(&conta), mac.as_deref(), antes.as_deref())
    } else if Some(&conta) == mac.as_ref() {
        Some("a VPS está na conta do Mac")
    } else {
        None
    };
    let Some(motivo) = motivo else {
        return Ok(conta);
    };
    // Duas tentativas: o `auto` exclui só a conta que a VPS deixa, e pode entregar a do Mac (a mesma pessoa).
    let mut ultimo = String::new();
    for _ in 0..2 {
        let (ok, txt) = run_vps(core, TROCA_VPS).await;
        core.log("troca", None, None, &format!("VPS: {motivo}; switcher switch {}: {}",
            if ok { "ok" } else { "falhou" }, txt.lines().find(|l| !l.trim().is_empty()).unwrap_or("")));
        let (_, _, conta, txt2) = estado_vps(core).await;
        ultimo = txt2;
        match conta {
            Some(c) if ok && Some(&c) != mac.as_ref() => return Ok(c),
            _ if !ok => return Err(format!("a troca na VPS falhou: {}", txt.lines().last().unwrap_or(""))),
            _ => {}
        }
    }
    Err(format!("a VPS segue na conta do Mac depois de duas trocas: {}", ultimo.lines().next().unwrap_or("")))
}

/// Card: uma sessão da VPS bateu o limite. Confere (ou faz) a troca no switcher da VPS e manda "continue" às
/// sessões de lá em `limite`, sem tocar na conta do Mac. A troca de até `REAPROVEITA_TROCA_VPS_MS` atrás vale para
/// as sessões que bateram junto, mas não para a que já foi retomada com ela: essa bateu de novo na conta nova e pede
/// outra troca. A janela só anda numa troca de verdade, nunca no reaproveitamento (sem laço de "continue").
/// `limite_em` é a hora em que o gatilho chegou: se a sessão foi retomada depois dela, o gatilho é do mesmo limite
/// (o Claude Code manda vários StopFailure por limite, um por subagente) e sai sem troca nem continue (QA do).
pub async fn troca_e_retoma_vps(core: Arc<Core>, trigger: Option<String>, origin: &str, limite_em: i64) {
    let _guard = core.switching_vps.lock().await;
    let feita = trigger.as_ref().and_then(|t| core.retomada_vps.lock().unwrap().get(t).copied());
    if feita.is_some_and(|(_, hora)| hora >= limite_em) {
        return;
    }
    let ultima = *core.last_switch_vps.lock().unwrap();
    let ja_retomada = feita.is_some_and(|(m, _)| ultima > 0 && m >= ultima);
    // A conta em cache só se reaproveita se é uma conta conhecida e não a do Mac (uma troca que falhou deixa a do Mac).
    let cache = core.conta_vps.lock().unwrap()["email"].as_str().unwrap_or("").to_string();
    let recente = !ja_retomada && now() - ultima < REAPROVEITA_TROCA_VPS_MS
        && !cache.is_empty() && Some(&cache) != conta_do_mac(&core).as_ref();
    let resultado = if recente {
        Ok(cache)
    } else {
        tokio::time::sleep(ESPERA_GANCHO_VPS).await;
        let r = garantir_conta_vps(&core, true).await;
        if r.is_ok() {
            // Depois de um limite, `Ok` é sempre uma troca: a do gancho (conta nova) ou a do Maestro.
            *core.last_switch_vps.lock().unwrap() = now();
        }
        r
    };
    match resultado {
        Ok(conta) => {
            core.log("troca", None, trigger.as_deref(), &format!("VPS com a conta {conta} ({origin}{})",
                if recente { ", troca recente reaproveitada" } else { "" }));
            tokio::time::sleep(Duration::from_millis(1500)).await;
            resume_limited_vps(&core, &conta).await;
        }
        // Sem conta com folga na VPS: as sessões seguem em `limite`. Só tenta de novo quando chegar outro limite de
        // uma sessão da VPS; sem outra sessão de lá no ar, elas ficam paradas até alguém retomar (como no Mac).
        Err(e) => core.log("troca", None, trigger.as_deref(), &format!("VPS: troca falhou ({origin}): {e}")),
    }
    core.touch();
}

/// Card: reinicia a sessão da VPS com `--resume` e "continue" (fora do runtime: espera o processo cair e o spawn)
/// e anota a conta com que ela voltou, para o tick não a reiniciar de novo sem outra troca.
async fn reiniciar_vps(core: &Arc<Core>, s: &Arc<crate::core::Session>, conta: &str) -> bool {
    core.conta_no_limite_vps.lock().unwrap().insert(s.id.clone(), conta.to_string());
    s.retries.store(0, Ordering::Relaxed);
    let (c, s2) = (core.clone(), s.clone());
    let ok = tokio::task::spawn_blocking(move || c.reiniciar_com_resume(&s2, "continue")).await.unwrap_or(false);
    if ok {
        core.log("retomada", Some(&s.task_id), Some(&s.id), &format!(
            "{} reaberta na VPS com --resume e \"continue\" na conta {conta}", s.name));
    } else {
        core.log("limite", Some(&s.task_id), Some(&s.id), &format!(
            "{}: não consegui reabrir com --resume na conta {conta}; fica em limite", s.name));
    }
    ok
}

/// Card: sessões da VPS em `limite` (só limite: a sessão em erro de API não é reaberta pela troca) cuja conta na hora do limite não é a ativa de lá (`conta`):
/// o switcher trocou depois do limite. Cada uma é reiniciada uma vez por troca (a conta nova fica anotada); com a mesma
/// conta, segue esperando o reset. Sem conta anotada no limite, só anota a atual (não reinicia às cegas).
pub fn limitadas_com_conta_nova(core: &Core, conta: &str) -> Vec<Arc<crate::core::Session>> {
    let sessoes: Vec<_> = core.sessions.lock().unwrap().values()
        .filter(|s| s.alive.load(Ordering::Relaxed) && s.remota && !s.reviving.load(Ordering::Relaxed)
            && s.status.lock().unwrap().as_str() == "limite")
        .cloned().collect();
    let mut anotadas = core.conta_no_limite_vps.lock().unwrap();
    let mut novas = vec![];
    for s in sessoes {
        match anotadas.get(&s.id) {
            Some(c) if c == conta => {}
            Some(_) => {
                anotadas.insert(s.id.clone(), conta.to_string());
                novas.push(s);
            }
            None => {
                anotadas.insert(s.id.clone(), conta.to_string());
            }
        }
    }
    novas
}

/// Card: o tick da VPS. Lê a conta de lá (e a tira da conta do Mac, como a vigia) e reinicia com `--resume` as
/// sessões paradas no limite de antes da troca. Devolve quantas reiniciou.
pub async fn tick_vps(core: &Arc<Core>) -> usize {
    let conta = match garantir_conta_vps(core, false).await {
        Ok(c) => c,
        Err(e) => {
            core.log("troca", None, None, &format!("VPS: vigia da conta: {e}"));
            return 0;
        }
    };
    let novas = limitadas_com_conta_nova(core, &conta);
    let mut n = 0;
    for s in &novas {
        core.log("troca", None, Some(&s.id), &format!(
            "VPS: {} parada no limite e a conta de lá mudou para {conta}: reabre com --resume", s.name));
        if reiniciar_vps(core, s, &conta).await {
            n += 1;
        }
    }
    if !novas.is_empty() {
        core.touch();
    }
    n
}

/// Reinicia com `--resume` e "continue" (card; antes era Esc + "continue" digitado, que a tela de limite
/// ignora) as sessões da VPS paradas por limite ou erro de API que ainda não foram retomadas com a troca atual
/// (`last_switch_vps`). Devolve quantas retomou.
pub async fn resume_limited_vps(core: &Arc<Core>, conta: &str) -> usize {
    let troca = *core.last_switch_vps.lock().unwrap();
    let limited: Vec<_> = {
        let feitas = core.retomada_vps.lock().unwrap();
        core.sessions.lock().unwrap().values()
            .filter(|s| s.alive.load(Ordering::Relaxed) && s.remota
                && matches!(s.status.lock().unwrap().as_str(), "limite" | "erro")
                && feitas.get(&s.id).map_or(true, |&(m, _)| m < troca))
            .cloned()
            .collect()
    };
    let mut n = 0;
    for s in &limited {
        core.retomada_vps.lock().unwrap().insert(s.id.clone(), (troca, now()));
        if reiniciar_vps(core, s, conta).await {
            n += 1;
        }
    }
    n
}

/// A cada `VIGIA_VPS_MS`, com sessão da VPS viva: a VPS não pode ficar na conta do Mac (a troca do Mac pode cair na
/// conta de lá). Se ficou, troca a da VPS. E reabre com `--resume` as sessões paradas no limite se o switcher de lá
/// trocou de conta depois dele (`tick_vps`, card). Roda à parte (o ssh pode levar minutos) e pula se uma troca da VPS já está
/// em curso: não segura o laço das métricas nem a troca preventiva do Mac.
const VIGIA_VPS_MS: i64 = 180_000;
pub fn vigia_vps(core: &Arc<Core>) {
    static ULTIMA: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let t = now();
    if t - ULTIMA.load(Ordering::Relaxed) < VIGIA_VPS_MS {
        return;
    }
    let remotas = core.sessions.lock().unwrap().values().any(|s| s.remota && s.alive.load(Ordering::Relaxed));
    if !remotas {
        return;
    }
    ULTIMA.store(t, Ordering::Relaxed);
    let c = core.clone();
    core.rt.spawn(async move {
        let Ok(_guard) = c.switching_vps.try_lock() else { return };
        tick_vps(&c).await;
    });
}

pub const PREVENTIVE_AT: i64 = 90;

/// Troca antes de estourar: o Claude Code adota a conta nova na próxima requisição,
/// então as sessões seguem sem perder o contexto.
pub async fn guard(core: &Arc<Core>) {
    let (h5, d7) = {
        let a = core.account.lock().unwrap();
        (a["h5"].as_i64().unwrap_or(0), a["d7"].as_i64().unwrap_or(0))
    };
    if h5.max(d7) < PREVENTIVE_AT {
        return;
    }
    static LAST_TRY: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    let t = now();
    if t - *core.last_switch.lock().unwrap() < 180_000 || t - LAST_TRY.load(Ordering::Relaxed) < 300_000 {
        return;
    }
    LAST_TRY.store(t, Ordering::Relaxed);
    core.log("protecao", None, None, &format!("conta em {}% (5h {h5}% / 7d {d7}%): troca preventiva", h5.max(d7)));
    switch_and_resume(core.clone(), None, "preventiva").await;
}

#[cfg(test)]
mod tests {
    use crate::core::teste::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    #[test]
    fn estado_da_vps_e_quando_o_maestro_troca_la() {
        use super::{ler_estado_vps, motivo_da_troca_vps};
        let txt = "idade-da-troca: 12\nmodo: switcher\nconta ativa: b@pool (sessao: p@x)\n  token local: ok";
        assert_eq!(ler_estado_vps(txt), (Some(12), Some("b@pool".into())));
        assert_eq!(ler_estado_vps("ssh: connect timed out"), (None, None));
        // O gancho de lá trocou há pouco para outra conta: não troca de novo.
        assert_eq!(motivo_da_troca_vps(Some(12), Some("b@pool"), Some("a@pool"), Some("x@pool")), None);
        assert_eq!(motivo_da_troca_vps(Some(12), Some("b@pool"), Some("a@pool"), None), None);
        // active.json novo com a mesma conta de antes (o heartbeat regravou): não é troca.
        assert!(motivo_da_troca_vps(Some(12), Some("b@pool"), Some("a@pool"), Some("b@pool")).is_some());
        // Troca antiga: o gancho não trocou neste limite.
        assert!(motivo_da_troca_vps(Some(4000), Some("b@pool"), Some("a@pool"), Some("x@pool")).is_some());
        // Na conta do Mac troca sempre, mesmo logo depois de uma troca.
        assert!(motivo_da_troca_vps(Some(3), Some("a@pool"), Some("a@pool"), Some("x@pool")).is_some());
        assert!(motivo_da_troca_vps(Some(3), None, Some("a@pool"), None).is_some());
    }

    #[test]
    fn modo_isolado_nao_chama_o_switcher_real() {
        let (mut core, dir) = core_de_teste();
        let marca = dir.join("switcher-chamado");
        let bin = dir.join("switcher");
        std::fs::write(&bin, format!("#!/bin/sh\necho \"$@\" >> '{}'\necho 'conta ativa: x@y.z'\n", marca.display())).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        Arc::get_mut(&mut core).unwrap().switcher_bin = bin.to_string_lossy().to_string();
        let rt = core.rt.clone();
        rt.block_on(async {
            super::refresh_account(&core).await;
            super::switch_and_resume(core.clone(), None, "teste").await;
        });
        assert!(!marca.exists(), "o switcher rodou no modo isolado: {:?}", std::fs::read_to_string(&marca));
    }
}
