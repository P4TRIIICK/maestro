//! Fatia 19 (design `autonomia-da-orquestradora`, seção Daily): às 18h de Brasília, de segunda a sexta, o
//! Maestro manda à orquestradora o pedido da daily do dia, com os fatos do Maestro e os 5 últimos exemplos (a
//! versão editada pelo Patrick quando houver). Ela junta commits e PRs do dia com o `gh`, segue o formato da
//! skill `daily-ontem` e grava com `escrever_daily`; o Patrick lê e edita na aba Daily. O disparo é idempotente
//! (`settings.daily_injecao` guarda o dia já pedido) e só vale das 18h à meia-noite de Brasília do próprio dia:
//! um reinício no dia seguinte não manda a de ontem atrasada.
use crate::core::Core;
use crate::db;
use crate::placar::dia_e_minuto_brt;
use crate::troca::{data_brt, BRT_MS, DIA_MS};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::sync::Arc;

/// Hora de Brasília do pedido da daily.
pub const HORA_BRT: i64 = 18;
/// `settings`: o último dia (`AAAA-MM-DD`, Brasília) em que o pedido das 18h saiu.
const INJECAO: &str = "daily_injecao";
/// Quantos exemplos vão no pedido.
pub const EXEMPLOS: usize = 5;
/// O aviso que vai ao Chat quando a daily é gravada (o texto fica só na aba Daily).
pub const AVISO: &str = "Daily de hoje pronta: está na aba Daily.";
/// Onde fica a skill cujo formato a orquestradora segue (citada, não copiada).
pub const SKILL: &str = "~/.claude/skills/daily-ontem/SKILL.md";

/// Cria a tabela (idempotente; chamada pelo `db::open`).
pub fn esquema(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS dailies(
            dia TEXT PRIMARY KEY, texto TEXT, gerada_em INTEGER, editada TEXT, editada_em INTEGER);",
    )
    .ok();
}

/// O dia (`AAAA-MM-DD`, Brasília) cujo pedido é devido em `agora`: de segunda a sexta, das 18h à meia-noite
/// de Brasília. Fora disso (fim de semana, antes das 18h, ou já no dia seguinte), nenhum.
pub fn devida(agora: i64) -> Option<String> {
    let (dia, min) = dia_e_minuto_brt(agora);
    ((1..=5).contains(&dia) && min >= HORA_BRT * 60).then(|| data_brt(agora))
}

/// Reserva o pedido devido em `agora`: grava `daily_injecao` e devolve o dia, ou None se não há pedido devido ou
/// ele já foi reservado (outro tick, antes de um reinício). Atômica sob a trava do banco.
pub fn reservar(conn: &Connection, agora: i64) -> Option<String> {
    let dia = devida(agora)?;
    if db::setting(conn, INJECAO).as_deref() == Some(dia.as_str()) {
        return None;
    }
    db::set_setting(conn, INJECAO, &dia);
    Some(dia)
}

/// `[início, fim)` do dia de Brasília de `agora`, em ms.
fn janela_do_dia(agora: i64) -> (i64, i64) {
    let ini = (agora - BRT_MS).div_euclid(DIA_MS) * DIA_MS + BRT_MS;
    (ini, ini + DIA_MS)
}

fn linhas<T>(conn: &Connection, sql: &str, p: impl rusqlite::Params, f: impl FnMut(&rusqlite::Row) -> rusqlite::Result<T>) -> Vec<T> {
    conn.prepare(sql).and_then(|mut st| st.query_map(p, f).map(|it| it.filter_map(|x| x.ok()).collect())).unwrap_or_default()
}

fn curto(t: &str, n: usize) -> String {
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= n { t } else { format!("{}…", t.chars().take(n).collect::<String>()) }
}

/// Quem aprovou o card: o Patrick, a revisora (pela cadeira da sessão da nota `aprovado_revisora`, fatia 17,
/// ou da sessão gravada em `reviewer`) ou o que estiver gravado.
fn quem_aprovou(reviewer: &str, cadeira: &str) -> String {
    match (reviewer, cadeira) {
        ("patrick", _) => "aprovado pelo Patrick".into(),
        (_, c) if !c.is_empty() => format!("aprovado pela revisora ({c})"),
        ("revisora", _) => "aprovado pela revisora".into(),
        ("", _) => "aprovado (sem registro de quem)".into(),
        (r, _) => format!("aprovado por {r}"),
    }
}

/// Os fatos do Maestro no dia de Brasília de `agora`, em texto: cards que foram a Feito (com quem aprovou),
/// cards em Revisão esperando o Patrick, bloqueios comentados e conversas de Slack do dia (com o rótulo). Só o
/// modo Acme: card pessoal fica de fora.
pub fn fatos(conn: &Connection, agora: i64) -> String {
    let (ini, fim) = janela_do_dia(agora);
    let feitos: Vec<String> = linhas(conn,
        "SELECT c.id, COALESCE(c.title,''), COALESCE(p.title,''), COALESCE(c.reviewer,''),
                COALESCE((SELECT s.cadeira FROM sessions s WHERE s.id=c.reviewer),
                         (SELECT s.cadeira FROM card_notes n JOIN sessions s ON s.id=n.sid
                           WHERE n.card_id=c.id AND n.kind='aprovado_revisora' ORDER BY n.id DESC LIMIT 1),'')
         FROM cards c LEFT JOIN cards p ON p.id=c.pai_id
         WHERE c.tipo='card' AND c.status='feito' AND c.arquivado IS NULL AND COALESCE(c.pessoal,0)=0
           AND c.done_at>=?1 AND c.done_at<?2 ORDER BY c.done_at, c.id",
        params![ini, fim], |r| {
            let (id, t, p, rev, cad): (i64, String, String, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
            let ped = if p.is_empty() { String::new() } else { format!(" (pedido \"{p}\")") };
            Ok(format!("#{id} \"{t}\"{ped}: {}", quem_aprovou(&rev, &cad)))
        });
    let esperando: Vec<String> = crate::board::para_aprovacao(conn).into_iter()
        .filter_map(|(id, _, _)| conn.query_row(
            "SELECT title FROM cards WHERE id=?1 AND COALESCE(pessoal,0)=0", params![id], |r| r.get::<_, Option<String>>(0)).ok()
            .map(|t| format!("#{id} \"{}\"", t.unwrap_or_default())))
        .collect();
    let bloqueios: Vec<String> = linhas(conn,
        "SELECT c.id, COALESCE(c.title,''), COALESCE(n.text,'') FROM card_notes n JOIN cards c ON c.id=n.card_id
         WHERE n.kind='bloqueio' AND n.ts>=?1 AND n.ts<?2 AND COALESCE(c.pessoal,0)=0 ORDER BY n.id",
        params![ini, fim], |r| Ok(format!("#{} \"{}\": {}", r.get::<_, i64>(0)?, r.get::<_, String>(1)?, curto(&r.get::<_, String>(2)?, 300))));
    let slack: Vec<String> = linhas(conn,
        "SELECT COALESCE(t.label,''), COALESCE(t.channel,''), COALESCE(t.link,''), count(m.id)
         FROM slack_threads t JOIN slack_msgs m ON m.thread_id=t.id
         WHERE m.ts_ms>=?1 AND m.ts_ms<?2 GROUP BY t.id ORDER BY MIN(m.ts_ms)",
        params![ini, fim], |r| {
            let (rotulo, canal, link, n): (String, String, String, i64) = (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?);
            let rotulo = if rotulo.is_empty() { "(sem rótulo)".to_string() } else { rotulo };
            let link = if link.is_empty() { String::new() } else { format!(" {link}") };
            Ok(format!("{rotulo} ({canal}, {n} mensagem(ns) hoje){link}"))
        });
    let bloco = |titulo: &str, itens: &[String]| {
        if itens.is_empty() { format!("{titulo}: nenhum.") } else { format!("{titulo}:\n{}", itens.iter().map(|i| format!("- {i}")).collect::<Vec<_>>().join("\n")) }
    };
    [
        bloco("Cards que foram a Feito hoje (e quem aprovou)", &feitos),
        bloco("Cards em Revisão esperando o Patrick", &esperando),
        bloco("Bloqueios comentados hoje", &bloqueios),
        bloco("Conversas de Slack de hoje", &slack),
    ].join("\n\n")
}

/// Os `n` exemplos mais recentes como `(dia, texto)`: a versão editada pelo Patrick quando houver, senão o texto
/// da orquestradora (daily não editada conta como aprovada).
/// Mesma regra do `atual` de `listar`: a edição só vale se é mais nova que o texto (depois de um "refazer", o
/// texto novo).
pub fn exemplos(conn: &Connection, n: usize) -> Vec<(String, String)> {
    linhas(conn,
        "SELECT dia, t FROM (SELECT dia,
            CASE WHEN COALESCE(editada,'')!='' AND COALESCE(editada_em,0)>=COALESCE(gerada_em,0) THEN editada ELSE texto END AS t
            FROM dailies) WHERE COALESCE(t,'')!='' ORDER BY dia DESC LIMIT ?1",
        params![n as i64], |r| Ok((r.get(0)?, r.get(1)?)))
}

/// O pedido da daily do dia de `agora` (às 18h ou no "refazer agora").
pub fn mensagem(conn: &Connection, agora: i64, refazer: bool) -> String {
    let dia = data_brt(agora);
    let origem = if refazer { "o Patrick pediu para refazer agora; reescreva a de hoje" } else { "pedido das 18h de Brasília" };
    let ex = exemplos(conn, EXEMPLOS);
    let ex = if ex.is_empty() {
        "Ainda não há exemplos: esta é a primeira.".to_string()
    } else {
        ex.iter().map(|(d, t)| format!("### {d}\n{t}")).collect::<Vec<_>>().join("\n\n")
    };
    format!(
        "Daily de {dia} ({origem}). Escreva a daily do dia do Patrick e grave com escrever_daily (dia: \"{dia}\", texto), mesmo que termine depois da meia-noite. Não mande o texto no chat: o Maestro avisa o Patrick sozinho.\n\n\
Fatos do Maestro hoje:\n{fatos}\n\n\
Junte também os commits e os PRs do Patrick de hoje na acme-org com o gh (ex.: gh search prs --owner acme-org --author @me --updated {dia}; \
gh search commits --owner acme-org --author @me --committer-date {dia}). Sessões do Claude Code fora do Maestro ficam de fora.\n\
Formato: siga as regras da skill daily-ontem ({SKILL}: de onde veio, problema, resultado; task do Taskdex separada do trabalho paralelo; \
siglas explicadas; estado exato), só o formato: não gere o .txt nem rode o coletor dela. No topo, 3 a 5 linhas prontas para falar na daily. \
Humanizada e curta, no jeito dos exemplos abaixo.\n\n\
Exemplos (as {EXEMPLOS} últimas, na versão editada pelo Patrick quando houver: é o jeito dele):\n{ex}\n\n{autorizacao}",
        fatos = fatos(conn, agora),
        autorizacao = crate::prompts::AUTORIZACAO_WORKFLOW,
    )
}

/// Manda o pedido à orquestradora (fora do ar, fica no inbox dela).
pub fn pedir(core: &Arc<Core>, agora: i64, refazer: bool) {
    let msg = mensagem(&core.db.lock().unwrap(), agora, refazer);
    core.mensagem_para_orquestradora("maestro", &msg);
    let como = if refazer { "refazer pedido pelo Patrick" } else { "18h" };
    core.log("daily", Some(db::ORQ), None, &format!("pedido da daily de {} enviado à orquestradora ({como})", data_brt(agora)));
}

/// Tick (a cada 5 s, no laço da orquestradora): no dia devido ainda não pedido, reserva e pede. Se a daily do dia
/// já existe (um "refazer" mais cedo), não pede de novo: reescreveria por cima do que o Patrick já leu ou editou.
pub fn tick(core: &Arc<Core>, agora: i64) {
    {
        let conn = core.db.lock().unwrap();
        let Some(dia) = reservar(&conn, agora) else { return };
        if conn.query_row("SELECT 1 FROM dailies WHERE dia=?1", params![dia], |_| Ok(())).is_ok() {
            return;
        }
    }
    pedir(core, agora, false);
}

/// `escrever_daily`: grava ou reescreve a daily de `dia`. A edição do Patrick que existir fica guardada (vira
/// exemplo), mas a tela passa a mostrar o texto novo (`atual`).
pub fn escrever(conn: &Connection, dia: &str, texto: &str, agora: i64) {
    conn.execute(
        "INSERT INTO dailies(dia,texto,gerada_em) VALUES(?1,?2,?3) ON CONFLICT(dia) DO UPDATE SET texto=?2, gerada_em=?3",
        params![dia, texto, agora]).ok();
}

pub fn dia_valido(dia: &str) -> bool {
    let b = dia.as_bytes();
    b.len() == 10 && b[4] == b'-' && b[7] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

/// `PUT /api/dailies/:dia`: a edição do Patrick vai para `editada`. Só de daily que existe; texto vazio não apaga.
pub fn editar(conn: &Connection, dia: &str, texto: &str, agora: i64) -> Result<(), String> {
    if !dia_valido(dia) {
        return Err("dia inválido: use AAAA-MM-DD".into());
    }
    if texto.trim().is_empty() {
        return Err("texto vazio".into());
    }
    let n = conn.execute("UPDATE dailies SET editada=?1, editada_em=?2 WHERE dia=?3", params![texto, agora, dia]).map_err(|e| e.to_string())?;
    if n == 0 {
        return Err(format!("não há daily de {dia}"));
    }
    Ok(())
}

/// As `limite` dailies mais recentes (hoje no topo), com `atual`: a edição do Patrick, se é mais nova que o
/// texto; senão o texto (depois de um "refazer", o texto novo).
pub fn listar(conn: &Connection, limite: usize) -> Vec<Value> {
    linhas(conn,
        "SELECT dia, texto, gerada_em, editada, editada_em FROM dailies ORDER BY dia DESC LIMIT ?1",
        params![limite as i64], |r| {
            let (dia, texto, gerada_em, editada, editada_em): (String, Option<String>, Option<i64>, Option<String>, Option<i64>) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?);
            let vale_edicao = editada.as_deref().is_some_and(|e| !e.is_empty()) && editada_em.unwrap_or(0) >= gerada_em.unwrap_or(0);
            let atual = if vale_edicao { editada.clone() } else { texto.clone() };
            Ok(json!({ "dia": dia, "texto": texto, "gerada_em": gerada_em, "editada": editada, "editada_em": editada_em,
                       "atual": atual.unwrap_or_default() }))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::teste::{core_de_teste, encerrar, PastaTeste};
    use crate::troca::H_MS;

    /// 2026-11-09 00:00 UTC, uma segunda.
    const SEG: i64 = 1_794_182_400_000;

    /// Instante às `h`:`m` de Brasília (UTC-3) do dia `dia` contado da segunda 09/11.
    fn brt(dia: i64, h: i64, m: i64) -> i64 {
        SEG + dia * DIA_MS + h * H_MS + m * 60_000 + BRT_MS
    }

    fn conta(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn pedido_sai_as_18h_de_dia_util_e_vale_ate_a_meia_noite() {
        for d in 0..5 {
            assert_eq!(devida(brt(d, 17, 59)), None, "antes das 18h, dia {d}");
            assert!(devida(brt(d, 18, 0)).is_some(), "18h do dia {d}");
            assert!(devida(brt(d, 23, 59)).is_some(), "23h59 do dia {d}");
        }
        assert_eq!(devida(brt(0, 18, 0)).as_deref(), Some("2026-11-09"));
        assert_eq!(devida(brt(4, 20, 0)).as_deref(), Some("2026-11-13"), "sexta");
        // O Mac em WET: 18h no relógio dele é 15h em Brasília.
        assert_eq!(devida(SEG + 18 * H_MS), None);
        assert_eq!(devida(SEG + 21 * H_MS).as_deref(), Some("2026-11-09"), "21h UTC = 18h BRT");
    }

    #[test]
    fn nunca_no_fim_de_semana() {
        for t in [brt(5, 18, 0), brt(5, 23, 0), brt(6, 18, 0), brt(6, 22, 0), brt(7, 0, 30), brt(7, 17, 59)] {
            assert_eq!(devida(t), None, "fim de semana ou antes das 18h da segunda: {t}");
        }
        assert_eq!(devida(brt(7, 18, 0)).as_deref(), Some("2026-11-16"), "segunda seguinte");
    }

    #[test]
    fn uma_vez_por_dia_mesmo_depois_de_reiniciar_e_nunca_atrasada_de_outro_dia() {
        let pasta = PastaTeste::nova();
        let conn = db::open(&pasta);
        assert_eq!(reservar(&conn, brt(0, 17, 0)), None);
        assert_eq!(reservar(&conn, brt(0, 18, 0)).as_deref(), Some("2026-11-09"));
        assert_eq!(reservar(&conn, brt(0, 18, 0)), None, "mesmo tick de novo");
        assert_eq!(reservar(&conn, brt(0, 22, 0)), None, "mais tarde, mesmo dia");
        drop(conn);
        let conn = db::open(&pasta);
        assert_eq!(reservar(&conn, brt(0, 23, 0)), None, "reinício no mesmo dia: o banco lembra");
        // Terça o Mac ficou desligado às 18h e só volta quarta 10h: a de terça não sai atrasada.
        assert_eq!(reservar(&conn, brt(2, 10, 0)), None);
        assert_eq!(db::setting(&conn, INJECAO).as_deref(), Some("2026-11-09"), "nada reservado fora da janela");
        assert_eq!(reservar(&conn, brt(2, 18, 1)).as_deref(), Some("2026-11-11"));
        // Reinício às 19h de quinta (ainda não pedida): sai, atrasada só dentro do próprio dia.
        assert_eq!(reservar(&conn, brt(3, 19, 0)).as_deref(), Some("2026-11-12"));
    }

    /// Banco com os fatos de quarta 11/11: um card feito hoje aprovado pelo Patrick, um pela revisora, um de ontem,
    /// um pessoal, um em Revisão com "passa" no lote aberto, um bloqueio de hoje e um de ontem, Slack de hoje e de ontem.
    fn banco_com_fatos(conn: &Connection) {
        let hoje = brt(2, 10, 0);
        let ontem = brt(1, 10, 0);
        conn.execute_batch(&format!(
            "INSERT INTO cards(id,task_id,title,tipo,status,created_at) VALUES(1,'orquestradora','Pedido do digest','pedido','aberto',{ontem});
             INSERT INTO cards(id,task_id,title,tipo,status,pai_id,reviewer,done_at,pessoal) VALUES
               (2,'orquestradora','Corrigir o notebook X','card','feito',1,'patrick',{hoje},0),
               (3,'orquestradora','Ajustar a query Y','card','feito',1,'revisora',{h2},0),
               (4,'orquestradora','Card de ontem','card','feito',1,'patrick',{ontem},0),
               (5,'orquestradora','Card pessoal secreto','card','feito',NULL,'patrick',{hoje},1);
             INSERT INTO sessions(id,task_id,role,cadeira) VALUES('s-rev','orquestradora','revisor','revisor-dados');
             INSERT INTO card_notes(card_id,ts,sid,kind,text) VALUES(3,{hoje},'s-rev','aprovado_revisora','Aprovado pela revisora');
             INSERT INTO lotes(pedido,aberto_em) VALUES(1,{ontem});
             INSERT INTO cards(id,task_id,title,tipo,status,pai_id,lote_id,pessoal) VALUES(6,'orquestradora','Esperando o Patrick','card','revisao',1,1,0);
             INSERT INTO card_notes(card_id,ts,sid,kind,text) VALUES(6,{hoje},'s-dev','entrega','fiz');
             INSERT INTO card_notes(card_id,ts,sid,kind,text) VALUES(6,{hoje},'s-rev','parecer_passa','conferi tudo e passa');
             INSERT INTO card_notes(card_id,ts,sid,kind,text) VALUES(2,{hoje},'s-dev','bloqueio','sem acesso ao bucket Z');
             INSERT INTO card_notes(card_id,ts,sid,kind,text) VALUES(2,{ontem},'s-dev','bloqueio','bloqueio velho de ontem');
             INSERT INTO slack_threads(id,task_id,channel,label,link) VALUES(1,'orquestradora','C1','Pergunta ao Carlos sobre a meta','https://slack/x');
             INSERT INTO slack_threads(id,task_id,channel,label) VALUES(2,'orquestradora','C2','Conversa de ontem');
             INSERT INTO slack_msgs(thread_id,ts_ms,user_name,text,direction) VALUES(1,{hoje},'Patrick (IA)','oi','out');
             INSERT INTO slack_msgs(thread_id,ts_ms,user_name,text,direction) VALUES(2,{ontem},'Carlos','oi','in');",
            h2 = hoje + 1000)).unwrap();
    }

    #[test]
    fn mensagem_traz_os_fatos_do_dia_e_nada_de_outro_dia_nem_pessoal() {
        let pasta = PastaTeste::nova();
        let conn = db::open(&pasta);
        banco_com_fatos(&conn);
        let m = mensagem(&conn, brt(2, 18, 0), false);
        for trecho in [
            "Daily de 2026-11-11", "escrever_daily",
            "#2 \"Corrigir o notebook X\" (pedido \"Pedido do digest\"): aprovado pelo Patrick",
            "#3 \"Ajustar a query Y\" (pedido \"Pedido do digest\"): aprovado pela revisora (revisor-dados)",
            "Cards em Revisão esperando o Patrick:\n- #6 \"Esperando o Patrick\"",
            "#2 \"Corrigir o notebook X\": sem acesso ao bucket Z",
            "Pergunta ao Carlos sobre a meta (C1, 1 mensagem(ns) hoje) https://slack/x",
            "gh search prs --owner acme-org --author @me --updated 2026-11-11",
            "acme-org", SKILL, "3 a 5 linhas", "Humanizada e curta",
            "Ainda não há exemplos",
        ] {
            assert!(m.contains(trecho), "sem \"{trecho}\" em:\n{m}");
        }
        assert!(m.contains(crate::prompts::AUTORIZACAO_WORKFLOW), "fatia 20: o pedido da daily leva a autorização do workflow:\n{m}");
        for fora in ["Card de ontem", "Card pessoal secreto", "bloqueio velho", "Conversa de ontem"] {
            assert!(!m.contains(fora), "\"{fora}\" não é de hoje ou é pessoal:\n{m}");
        }
        // Dia sem nada: os blocos dizem "nenhum".
        let vazio = mensagem(&conn, brt(7, 18, 0), false);
        assert!(vazio.contains("Cards que foram a Feito hoje (e quem aprovou): nenhum.") && vazio.contains("Conversas de Slack de hoje: nenhum."), "{vazio}");
    }

    #[test]
    fn mensagem_traz_os_5_ultimos_exemplos_com_a_editada_no_lugar_da_original() {
        let pasta = PastaTeste::nova();
        let conn = db::open(&pasta);
        for d in 1..=7 {
            escrever(&conn, &format!("2026-11-0{d}"), &format!("ORIGINAL-{d}"), d);
        }
        editar(&conn, "2026-11-06", "EDITADA-6 pelo Patrick", 100).unwrap();
        editar(&conn, "2026-11-02", "EDITADA-2 velha demais", 100).unwrap();
        let ex = exemplos(&conn, EXEMPLOS);
        assert_eq!(ex.iter().map(|(d, _)| d.as_str()).collect::<Vec<_>>(), ["2026-11-07", "2026-11-06", "2026-11-05", "2026-11-04", "2026-11-03"]);
        let m = mensagem(&conn, brt(2, 18, 0), false);
        assert!(m.contains("### 2026-11-06\nEDITADA-6 pelo Patrick"), "{m}");
        assert!(!m.contains("ORIGINAL-6"), "a original não vai quando há a editada");
        assert!(m.contains("ORIGINAL-7") && m.contains("ORIGINAL-3"));
        assert!(!m.contains("ORIGINAL-2") && !m.contains("EDITADA-2") && !m.contains("ORIGINAL-1"), "só os 5 últimos");
        assert!(!m.contains("Ainda não há exemplos"));
    }

    #[test]
    fn put_salva_a_edicao_e_refazer_mostra_o_texto_novo_guardando_a_edicao_como_exemplo() {
        let pasta = PastaTeste::nova();
        let conn = db::open(&pasta);
        escrever(&conn, "2026-11-11", "texto dela", 10);
        assert_eq!(listar(&conn, 30)[0]["atual"], "texto dela");
        editar(&conn, "2026-11-11", "texto do Patrick", 20).unwrap();
        let l = listar(&conn, 30);
        assert_eq!((l[0]["atual"].as_str(), l[0]["editada"].as_str(), l[0]["texto"].as_str()), (Some("texto do Patrick"), Some("texto do Patrick"), Some("texto dela")));
        assert!(editar(&conn, "2026-11-12", "x", 30).is_err(), "dia sem daily");
        assert!(editar(&conn, "../x", "x", 30).is_err(), "dia inválido");
        assert!(editar(&conn, "2026-11-11", "  ", 30).is_err(), "texto vazio não apaga");
        // Refazer: ela reescreve; a tela mostra o novo e a edição fica como exemplo.
        escrever(&conn, "2026-11-11", "texto novo dela", 40);
        assert_eq!(listar(&conn, 30)[0]["atual"], "texto novo dela");
        // O exemplo é o que a tela mostra: a edição de um texto já substituído não vale mais.
        assert_eq!(exemplos(&conn, 5), vec![("2026-11-11".to_string(), "texto novo dela".to_string())]);
        assert_eq!(conta(&conn, "SELECT count(*) FROM dailies"), 1, "um por dia");
        // Histórico: mais recentes primeiro.
        escrever(&conn, "2026-11-10", "ontem", 5);
        escrever(&conn, "2026-11-13", "sexta", 50);
        assert_eq!(listar(&conn, 30).iter().map(|d| d["dia"].as_str().unwrap().to_string()).collect::<Vec<_>>(), ["2026-11-13", "2026-11-11", "2026-11-10"]);
    }

    /// A aba Daily anda pelo Snapshot (WebSocket): as dailies mais recentes e o dia de hoje em Brasília.
    #[test]
    fn snapshot_traz_as_dailies_e_o_dia_de_hoje() {
        let (core, _dir) = core_de_teste();
        escrever(&core.db.lock().unwrap(), "2026-11-11", "quarta", 1);
        let v = core.snapshot();
        assert_eq!(v["dailies"][0]["dia"], "2026-11-11");
        assert_eq!(v["dailies"][0]["atual"], "quarta");
        assert_eq!(v["daily_hoje"], data_brt(crate::placar::relogio(true)));
        encerrar(&core);
    }

    /// O tick manda o pedido à orquestradora uma vez, e o "refazer" manda de novo (mesmo fora das 18h).
    #[test]
    fn tick_pede_uma_vez_e_refazer_pede_de_novo() {
        let (core, _dir) = core_de_teste();
        let pedidos = |core: &Core| conta(&core.db.lock().unwrap(), "SELECT count(*) FROM messages WHERE from_sid='maestro' AND text LIKE 'Daily de %'");
        tick(&core, brt(2, 17, 0));
        assert_eq!(pedidos(&core), 0);
        tick(&core, brt(2, 18, 0));
        tick(&core, brt(2, 18, 0));
        tick(&core, brt(2, 21, 0));
        assert_eq!(pedidos(&core), 1, "uma vez no dia");
        tick(&core, brt(5, 18, 0));
        assert_eq!(pedidos(&core), 1, "sábado, nada");
        pedir(&core, brt(5, 10, 0), true);
        assert_eq!(pedidos(&core), 2, "refazer pede de novo, a qualquer hora");
        let t: String = core.db.lock().unwrap().query_row("SELECT text FROM messages WHERE from_sid='maestro' ORDER BY id DESC LIMIT 1", [], |r| r.get(0)).unwrap();
        assert!(t.contains("refazer"), "{t}");
        encerrar(&core);
    }

    /// Achado da revisão: um "refazer" mais cedo já gravou a daily do dia (e o Patrick pode ter editado): o pedido
    /// das 18h não sai de novo para não reescrever por cima.
    #[test]
    fn tick_das_18h_nao_pede_se_a_daily_do_dia_ja_existe() {
        let (core, _dir) = core_de_teste();
        let pedidos = |core: &Core| conta(&core.db.lock().unwrap(), "SELECT count(*) FROM messages WHERE from_sid='maestro' AND text LIKE 'Daily de %'");
        escrever(&core.db.lock().unwrap(), "2026-11-11", "do refazer das 16h", 1);
        editar(&core.db.lock().unwrap(), "2026-11-11", "editada às 17h", 2).unwrap();
        tick(&core, brt(2, 18, 0));
        assert_eq!(pedidos(&core), 0, "a de quarta já existe");
        tick(&core, brt(3, 18, 0));
        assert_eq!(pedidos(&core), 1, "quinta, sem daily, pede");
        encerrar(&core);
    }

    /// Achado da revisão: o pedido diz o dia, e a mensagem manda passá-lo ao escrever_daily.
    #[test]
    fn pedido_manda_gravar_no_dia_do_pedido() {
        let pasta = PastaTeste::nova();
        let conn = db::open(&pasta);
        let m = mensagem(&conn, brt(4, 23, 50), false);
        assert!(m.contains("escrever_daily (dia: \"2026-11-13\", texto)"), "{m}");
    }
}
