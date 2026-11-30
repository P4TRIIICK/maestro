//! Agenda: prompts que viram pedido para a orquestradora em dias da semana e horário fixos (hora local do Mac).
//! Um pedido aberto da agenda barra o próximo (R9): o índice `pedido_agenda_aberto` decide, no banco.
use crate::board::{self, NovoPedido};
use crate::core::Core;
use crate::db::{self, now};
use rusqlite::{params, Connection};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

/// Execução atrasada além disso (Mac desligado o dia todo) é pulada, não acumulada.
const MAX_LATE: i64 = 12 * 3_600_000;

fn local(ms: i64) -> libc::tm {
    let t = (ms / 1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    tm
}

fn parse_time(t: &str) -> Option<(i32, i32)> {
    let (h, m) = t.trim().split_once(':')?;
    let (h, m) = (h.parse().ok()?, m.parse().ok()?);
    ((0..24).contains(&h) && (0..60).contains(&m)).then_some((h, m))
}

/// Próximo instante depois de `from` que cai num dia marcado (bit 0 = domingo) no horário `time`.
pub fn next_run(days: i64, time: &str, from: i64) -> Option<i64> {
    let (h, m) = parse_time(time)?;
    if days & 0x7f == 0 {
        return None;
    }
    for d in 0..8 {
        let mut tm = local(from);
        tm.tm_mday += d;
        tm.tm_hour = h;
        tm.tm_min = m;
        tm.tm_sec = 0;
        tm.tm_isdst = -1;
        let t = unsafe { libc::mktime(&mut tm) } as i64 * 1000;
        if t > from && days & (1 << tm.tm_wday) != 0 {
            return Some(t);
        }
    }
    None
}

pub fn save(core: &Core, b: &Value) -> Result<i64, String> {
    let g = |k: &str| b[k].as_str().unwrap_or("").trim().to_string();
    let (prompt, time) = (g("prompt"), g("time"));
    let days = b["days"].as_i64().unwrap_or(0) & 0x7f;
    if prompt.is_empty() {
        return Err("escreva o prompt da agenda".into());
    }
    if parse_time(&time).is_none() {
        return Err("horário inválido: use HH:MM".into());
    }
    if days == 0 {
        return Err("marque pelo menos um dia da semana".into());
    }
    let title = if g("title").is_empty() { prompt.split_whitespace().take(6).collect::<Vec<_>>().join(" ") } else { g("title") };
    let next = next_run(days, &time, now());
    let db = core.db.lock().unwrap();
    let id = match b["id"].as_i64() {
        Some(id) => {
            db.execute(
                "UPDATE schedules SET title=?1,prompt=?2,cwd=?3,taskdex=?4,days=?5,time=?6,next_at=?7 WHERE id=?8",
                params![title, prompt, g("cwd"), g("taskdex"), days, time, next, id]).map_err(|e| e.to_string())?;
            id
        }
        None => {
            db.execute(
                "INSERT INTO schedules(title,prompt,cwd,taskdex,days,time,enabled,next_at,created_at) VALUES(?1,?2,?3,?4,?5,?6,1,?7,?8)",
                params![title, prompt, g("cwd"), g("taskdex"), days, time, next, now()]).map_err(|e| e.to_string())?;
            db.last_insert_rowid()
        }
    };
    drop(db);
    core.log("agenda", None, None, &format!("agenda salva: {title}"));
    Ok(id)
}

pub fn toggle(core: &Core, id: i64) {
    let row: Option<(i64, String, i64)> = core.db.lock().unwrap().query_row(
        "SELECT days,time,enabled FROM schedules WHERE id=?1", params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).ok();
    if let Some((days, time, on)) = row {
        // Ao religar, conta a partir de agora: não dispara o que passou enquanto estava pausada.
        let next = if on == 1 { None } else { next_run(days, &time, now()) };
        core.db.lock().unwrap().execute(
            "UPDATE schedules SET enabled=1-enabled, next_at=?1 WHERE id=?2", params![next, id]).ok();
    }
}

pub fn remove(core: &Core, id: i64) {
    core.db.lock().unwrap().execute("DELETE FROM schedules WHERE id=?1", params![id]).ok();
}

/// Começo do erro de `fire` quando a agenda é pulada: o laço não o registra de novo como erro.
pub const PULADA: &str = "agenda pulada";

/// O que a agenda leva para o pedido.
pub struct Agenda {
    pub id: i64,
    pub title: String,
    pub prompt: String,
    pub cwd: String,
    pub taskdex: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Disparo {
    /// Pedido novo #N.
    Criado(i64),
    /// O índice barrou: o pedido anterior desta agenda (#N) ainda está aberto.
    Pulada(Option<i64>),
}

/// Pedido aberto da agenda (o que barra o próximo).
fn pedido_aberto(conn: &Connection, agenda: i64) -> Option<i64> {
    conn.query_row(
        "SELECT id FROM cards WHERE agenda_id=?1 AND tipo='pedido' AND status='aberto' AND arquivado IS NULL ORDER BY id DESC LIMIT 1",
        params![agenda], |r| r.get(0)).ok()
}

/// Pedido da agenda por `INSERT OR IGNORE` (`tipo='pedido'`, `origem='agenda'`, `agenda_id`, pasta e TaskDex
/// da agenda, título "⏰ <title> · dd/mm"). Sem card na agenda, vale o link do TaskDex que estiver no prompt.
pub fn pedido_da_agenda(conn: &Connection, a: &Agenda, dia_mes: &str, home: &str) -> Result<Disparo, String> {
    let (texto, pasta) = crate::core::normalizar_pedido(home, &a.prompt, Some(&a.cwd));
    let taskdex = Some(a.taskdex.trim()).filter(|t| !t.is_empty()).map(String::from)
        .or_else(|| crate::taskdex::find_url(&texto));
    let titulo = format!("⏰ {} · {dia_mes}", a.title.trim());
    let novo = NovoPedido {
        titulo: &titulo, descricao: &texto, pasta: pasta.as_deref(), taskdex_url: taskdex.as_deref(),
        pessoal: false, origem: "agenda", origem_ref: None, por: "agenda",
    };
    Ok(match board::inserir_pedido(conn, &novo, Some(a.id), home)? {
        Some(n) => Disparo::Criado(n),
        None => Disparo::Pulada(pedido_aberto(conn, a.id)),
    })
}

/// Aviso à orquestradora (turno do usuário) de que a agenda disparou e criou o pedido `n`, com a autorização
/// do Workflow (fatia 20).
fn mensagem_do_disparo(title: &str, n: i64, dia_mes: &str, prompt: &str) -> String {
    format!(
        "Agenda \"{title}\" disparou: pedido #{n} \"⏰ {title} · {dia_mes}\".\n{prompt}\n\n\
         Quebre-o em cards (criar_card tipo card, pedido {n}) e dispare com abrir_lote, ou feche-o com concluir_pedido \
         quando o trabalho do dia acabar. Enquanto ele estiver aberto, a próxima execução desta agenda é pulada.\n\n{}",
        crate::prompts::AUTORIZACAO_WORKFLOW)
}

/// Dispara a agenda: cria o pedido e avisa a orquestradora, ou, com o pedido anterior ainda aberto, registra
/// o evento "agenda pulada", avisa a orquestradora e devolve Err. `manual` = botão "Rodar agora" (mesmo
/// caminho; não mexe na próxima execução). `schedules.last_task` guarda o id do pedido.
pub fn fire(core: &Arc<Core>, id: i64, manual: bool) -> Result<i64, String> {
    let row: Option<(String, String, String, String, i64, String)> = core.db.lock().unwrap().query_row(
        "SELECT title,prompt,cwd,taskdex,days,time FROM schedules WHERE id=?1", params![id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            r.get::<_, Option<String>>(3)?.unwrap_or_default(), r.get(4)?, r.get(5)?))).ok();
    let (title, prompt, cwd, taskdex, days, time) = row.ok_or("agenda não encontrada")?;
    if !manual {
        let next = next_run(days, &time, now());
        core.db.lock().unwrap().execute("UPDATE schedules SET next_at=?1 WHERE id=?2", params![next, id]).ok();
    }
    let tm = local(now());
    let dia_mes = format!("{:02}/{:02}", tm.tm_mday, tm.tm_mon + 1);
    let home = std::env::var("HOME").unwrap_or_default();
    let a = Agenda { id, title: title.clone(), prompt: prompt.clone(), cwd, taskdex };
    let disparo = pedido_da_agenda(&core.db.lock().unwrap(), &a, &dia_mes, &home)?;
    match disparo {
        Disparo::Criado(n) => {
            core.db.lock().unwrap().execute(
                "UPDATE schedules SET last_at=?1, last_task=?2 WHERE id=?3", params![now(), n.to_string(), id]).ok();
            core.log("agenda", Some(db::ORQ), None, &format!("agenda \"{title}\" disparou: pedido #{n} criado"));
            core.mensagem_para_orquestradora("maestro", &mensagem_do_disparo(&title, n, &dia_mes, &prompt));
            core.touch();
            Ok(n)
        }
        Disparo::Pulada(aberto) => {
            let p = aberto.map(|n| format!("#{n}")).unwrap_or_else(|| "anterior".into());
            core.log("agenda", Some(db::ORQ), None, &format!("agenda \"{title}\" pulada: pedido {p} ainda aberto"));
            core.mensagem_para_orquestradora("maestro", &format!(
                "agenda \"{title}\" pulada: pedido {p} ainda aberto. Conclua-o com concluir_pedido para a próxima execução rodar."));
            core.touch();
            Err(format!("{PULADA}: o pedido {p} desta agenda ainda está aberto"))
        }
    }
}

pub fn spawn(core: Arc<Core>) {
    let rt = core.rt.clone();
    rt.spawn(async move {
        loop {
            let t = now();
            let due: Vec<(i64, i64)> = {
                let db = core.db.lock().unwrap();
                let mut st = db.prepare("SELECT id,next_at FROM schedules WHERE enabled=1 AND next_at IS NOT NULL AND next_at<=?1").unwrap();
                st.query_map(params![t], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().filter_map(|x| x.ok()).collect()
            };
            for (id, at) in due {
                if t - at > MAX_LATE {
                    let row: Option<(i64, String, String)> = core.db.lock().unwrap().query_row(
                        "SELECT days,time,title FROM schedules WHERE id=?1", params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).ok();
                    if let Some((days, time, title)) = row {
                        core.db.lock().unwrap().execute(
                            "UPDATE schedules SET next_at=?1 WHERE id=?2", params![next_run(days, &time, t), id]).ok();
                        core.log("agenda", None, None, &format!("agenda \"{title}\" perdida (Mac fora do ar no horário); segue para a próxima"));
                    }
                } else if let Err(e) = fire(&core, id, false) {
                    // A pulada já tem o seu evento ("agenda pulada"): não vira erro.
                    if !e.starts_with(PULADA) {
                        core.log("erro", None, None, &format!("agenda #{id}: {e}"));
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(20)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disparo_da_agenda_leva_a_autorizacao_do_workflow() {
        let m = mensagem_do_disparo("Trabalho do dia", 7, "12/11", "faça o trabalho do dia");
        assert!(m.contains("pedido #7") && m.contains("faça o trabalho do dia"), "{m}");
        assert!(m.contains(crate::prompts::AUTORIZACAO_WORKFLOW), "fatia 20: o disparo da agenda leva a autorização: {m}");
    }
    use crate::core::teste::{core_de_teste, PastaTeste};
    use crate::db;

    fn conta(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn agenda(conn: &Connection, title: &str, prompt: &str, taskdex: &str) -> Agenda {
        conn.execute(
            "INSERT INTO schedules(title,prompt,cwd,taskdex,days,time,enabled,created_at) VALUES(?1,?2,'',?3,127,'09:00',1,1)",
            params![title, prompt, taskdex]).unwrap();
        Agenda { id: conn.last_insert_rowid(), title: title.into(), prompt: prompt.into(), cwd: String::new(), taskdex: taskdex.into() }
    }

    #[test]
    fn agenda_cria_pedido_e_nao_duplica_enquanto_ele_esta_aberto() {
        let pasta = PastaTeste::nova();
        let conn = db::open(&pasta);
        let a = agenda(&conn, "Trabalho do dia", "leia o ledger e planeje", "https://taskdex.acme.example/w/task/abc");
        let Disparo::Criado(n) = pedido_da_agenda(&conn, &a, "11/11", "/h").unwrap() else { panic!("devia criar") };
        let (tipo, status, origem, agenda_id, titulo, task, pessoal, desc, tdx): (String, String, String, i64, String, String, i64, String, String) =
            conn.query_row("SELECT tipo,status,origem,agenda_id,title,task_id,pessoal,description,taskdex_url FROM cards WHERE id=?1", params![n],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?))).unwrap();
        assert_eq!((tipo.as_str(), status.as_str(), origem.as_str(), agenda_id), ("pedido", "aberto", "agenda", a.id));
        assert_eq!((titulo.as_str(), task.as_str(), pessoal), ("⏰ Trabalho do dia · 11/11", db::ORQ, 0));
        assert_eq!((desc.as_str(), tdx.as_str()), ("leia o ledger e planeje", "https://taskdex.acme.example/w/task/abc"));

        // Com o pedido aberto, o índice barra: nada é criado e o pedido aberto é apontado.
        assert_eq!(pedido_da_agenda(&conn, &a, "12/11", "/h").unwrap(), Disparo::Pulada(Some(n)));
        assert_eq!(conta(&conn, &format!("SELECT count(*) FROM cards WHERE agenda_id={}", a.id)), 1);

        // Outra agenda não é barrada pela primeira.
        let b = agenda(&conn, "Outra", "faça outra coisa", "");
        assert!(matches!(pedido_da_agenda(&conn, &b, "12/11", "/h").unwrap(), Disparo::Criado(_)));

        // Concluído (ou arquivado), o pedido libera a próxima execução.
        conn.execute("UPDATE cards SET status='feito' WHERE id=?1", params![n]).unwrap();
        let Disparo::Criado(m) = pedido_da_agenda(&conn, &a, "12/11", "/h").unwrap() else { panic!("devia criar") };
        assert_ne!(m, n);
        conn.execute("UPDATE cards SET arquivado='cancelado' WHERE id=?1", params![m]).unwrap();
        assert!(matches!(pedido_da_agenda(&conn, &a, "13/11", "/h").unwrap(), Disparo::Criado(_)));
    }

    #[test]
    fn agenda_sem_card_usa_o_link_do_taskdex_do_prompt() {
        let pasta = PastaTeste::nova();
        let conn = db::open(&pasta);
        let a = agenda(&conn, "Rotina", "confira https://taskdex.acme.example/w/task/xyz e comente", "");
        let Disparo::Criado(n) = pedido_da_agenda(&conn, &a, "11/11", "/h").unwrap() else { panic!() };
        let tdx: Option<String> = conn.query_row("SELECT taskdex_url FROM cards WHERE id=?1", params![n], |r| r.get(0)).unwrap();
        assert_eq!(tdx.as_deref(), Some("https://taskdex.acme.example/w/task/xyz"));
    }

    #[test]
    fn rodar_agora_cria_pedido_avisa_a_orquestradora_e_pula_com_o_pedido_aberto() {
        let (core, _dir) = core_de_teste();
        let id = save(&core, &serde_json::json!({ "title": "Teste", "prompt": "rode o teste", "days": 127, "time": "09:00" })).unwrap();
        let next_antes: Option<i64> = core.db.lock().unwrap().query_row("SELECT next_at FROM schedules WHERE id=?1", params![id], |r| r.get(0)).unwrap();

        // 1. "Rodar agora": surge um pedido ⏰ e a orquestradora é avisada.
        let n = fire(&core, id, true).unwrap();
        let conn = core.db.lock().unwrap();
        let titulo: String = conn.query_row("SELECT title FROM cards WHERE id=?1 AND tipo='pedido' AND origem='agenda'", params![n], |r| r.get(0)).unwrap();
        assert!(titulo.starts_with("⏰ Teste · "), "{titulo}");
        let (last, next): (Option<String>, Option<i64>) = conn.query_row("SELECT last_task,next_at FROM schedules WHERE id=?1", params![id], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(last, Some(n.to_string()));
        assert_eq!(next, next_antes, "Rodar agora não mexe na próxima execução");
        let orq = db::orquestradora_sid(&conn).expect("orquestradora com sid");
        assert_eq!(conta(&conn, &format!("SELECT count(*) FROM messages WHERE to_sid='{orq}' AND text LIKE '%pedido #{n}%' AND text LIKE '%rode o teste%'")), 1);
        drop(conn);

        // 2. De novo, com o pedido aberto: nada criado, evento "agenda pulada" e a orquestradora avisada.
        let e = fire(&core, id, true).unwrap_err();
        assert!(e.contains("pulada") && e.contains(&format!("#{n}")), "{e}");
        let conn = core.db.lock().unwrap();
        assert_eq!(conta(&conn, &format!("SELECT count(*) FROM cards WHERE agenda_id={id}")), 1);
        assert_eq!(conta(&conn, &format!("SELECT count(*) FROM events WHERE kind='agenda' AND text LIKE '%\"Teste\" pulada: pedido #{n} ainda aberto%'")), 1);
        assert_eq!(conta(&conn, &format!("SELECT count(*) FROM messages WHERE to_sid='{orq}' AND text LIKE 'agenda \"Teste\" pulada: pedido #{n} ainda aberto%'")), 1);
        let last: Option<String> = conn.query_row("SELECT last_task FROM schedules WHERE id=?1", params![id], |r| r.get(0)).unwrap();
        assert_eq!(last, Some(n.to_string()));
        // Não sobra tarefa: a agenda não usa mais `tasks`.
        assert_eq!(conta(&conn, "SELECT count(*) FROM tasks WHERE id NOT LIKE 'orquestradora%'"), 0);
    }

    #[test]
    fn proxima_execucao() {
        let t = now();
        let n = next_run(0x7f, "09:30", t).unwrap();
        assert!(n > t && n - t <= 86_400_000);
        let tm = local(n);
        assert_eq!((tm.tm_hour, tm.tm_min), (9, 30));
        // Só segunda a sexta: nunca cai em sábado (6) ou domingo (0).
        let mut from = t;
        for _ in 0..10 {
            from = next_run(0b0111110, "07:00", from).unwrap();
            assert!(!matches!(local(from).tm_wday, 0 | 6));
        }
        assert!(next_run(0, "07:00", t).is_none());
        assert!(next_run(0x7f, "25:00", t).is_none());
    }
}
