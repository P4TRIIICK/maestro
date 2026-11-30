//! Troca diária de sessão da orquestradora (ADR 002): uma vez por dia, depois das 07:00 UTC (4h de
//! Brasília), sem lote aberto de antes, ela atualiza o `STATE.md` e uma sessão nova nasce a partir dele, do
//! `LESSONS.md` (pelo hook) e de um resumo do ledger gerado aqui. Cada passo é retomável no boot.
use crate::board;
use crate::core::{corpo_mensagem, lote_do_prompt, Core, GuardaOrq, Session, SessionSpec};
use crate::db;
use rusqlite::{params, Connection};
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// Teto do resumo do ledger no primeiro prompt (o resto ela consulta com `listar_cards`).
pub const RESUMO_TETO_BYTES: usize = 16 * 1024;

/// Passo 1: o recado que pede a passagem de bastão.
pub const TROCA_PEDIDO: &str = "[Maestro] Troca diária: atualize STATE.md com a passagem de bastão e encerre o turno";

/// O que o `troca_diaria` enxerga neste tick.
#[derive(Default)]
pub struct VistaTroca {
    /// `settings.orq_dia`: data BRT da sessão vigente.
    pub orq_dia: Option<String>,
    /// `settings.orq_troca` gravada ('velho:novo'): troca pela metade.
    pub orq_troca: bool,
    /// Algum lote que já estava aberto quando a troca ficou devida e presa (`orq_troca_presa_desde`; sem ela,
    /// agora). Sem o lote único (ADR 006) sempre pode haver um lote aberto: o aberto depois não prende a troca,
    /// senão pedidos que se sobrepõem a adiariam para sempre (decisão 12: espera o lote fechar).
    pub lote_aberto: bool,
    /// Viva, `ociosa` e sem compactar.
    pub ociosa: bool,
    /// Nada no inbox dela (memória e banco).
    pub inbox_vazio: bool,
    /// `troca_pendente` ligado desde (ms).
    pub pendente_desde: Option<i64>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AcaoTroca {
    Nada,
    /// Passo 1: manda o `TROCA_PEDIDO` e liga `troca_pendente`.
    Pedir,
    /// Passo 2 (sem o Stop em 10 min): grava `orq_troca` e mata a velha.
    Trocar,
    /// Passos 3 a 5 (com `orq_troca` gravada).
    Concluir,
}

pub(crate) const DIA_MS: i64 = 86_400_000;
pub(crate) const H_MS: i64 = 3_600_000;
/// Brasília é UTC-3 o ano todo (sem horário de verão desde 2019); não depende do fuso do Mac.
pub(crate) const BRT_MS: i64 = 3 * H_MS;
/// 07:00 UTC = 4h de Brasília.
const TROCA_UTC_MS: i64 = 7 * H_MS;
/// Sem o Stop depois do passo 1, a troca segue mesmo assim.
pub const TROCA_ESPERA_STOP_MS: i64 = 10 * 60_000;
/// Acima disso de atraso o Patrick é notificado (decisão 12).
pub const TROCA_ATRASO_MS: i64 = 24 * H_MS;

/// Dia civil (proleptic gregoriano) de um número de dias desde 1970-01-01.
fn civil(dias: i64) -> (i64, i64, i64) {
    let z = dias + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Data de Brasília (`AAAA-MM-DD`) do instante `ms`.
pub fn data_brt(ms: i64) -> String {
    let (y, m, d) = civil((ms - BRT_MS).div_euclid(DIA_MS));
    format!("{y:04}-{m:02}-{d:02}")
}

/// Devida quando já passaram as 4h BRT (07:00 UTC) do dia BRT de `agora` e `orq_dia` é diferente
/// dessa data. Das 21h à meia-noite BRT a hora UTC já virou, mas o dia BRT (e a troca dele) é o mesmo.
pub fn troca_devida(agora: i64, orq_dia: Option<&str>) -> bool {
    let hoje = (agora - BRT_MS).div_euclid(DIA_MS);
    agora >= hoje * DIA_MS + TROCA_UTC_MS && orq_dia.map(str::trim) != Some(data_brt(agora).as_str())
}

/// Mais de 24 h desde o primeiro tick (com o app rodando) em que a troca estava devida e presa
/// (`presa_desde`): o relógio sozinho não conta, senão o Mac desligado vira atraso falso (decisão 12).
pub fn troca_atrasada(agora: i64, presa_desde: Option<i64>) -> bool {
    presa_desde.is_some_and(|d| agora - d > TROCA_ATRASO_MS)
}

pub fn decidir_troca(v: &VistaTroca, agora: i64) -> AcaoTroca {
    if v.orq_troca {
        return AcaoTroca::Concluir;
    }
    if let Some(desde) = v.pendente_desde {
        return if agora - desde > TROCA_ESPERA_STOP_MS { AcaoTroca::Trocar } else { AcaoTroca::Nada };
    }
    if !troca_devida(agora, v.orq_dia.as_deref()) || v.lote_aberto || !v.ociosa || !v.inbox_vazio {
        return AcaoTroca::Nada;
    }
    AcaoTroca::Pedir
}

/// `settings.orq_troca` ('velho:novo'); vazia fora de uma troca.
pub fn troca_gravada(conn: &Connection) -> Option<(String, String)> {
    let v = db::setting(conn, "orq_troca")?;
    let (velho, novo) = v.trim().split_once(':')?;
    (!novo.is_empty()).then(|| (velho.to_string(), novo.to_string()))
}

fn cortar(t: &str, n: usize) -> String {
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.chars().count() <= n {
        return t;
    }
    format!("{}…", t.chars().take(n).collect::<String>())
}

/// Card no resumo: o pessoal só pelo número (como no `STATE.md`).
fn rotulo(id: i64, titulo: &str, pessoal: bool) -> String {
    if pessoal {
        format!("#{id}")
    } else {
        format!("#{id} \"{}\"", cortar(titulo, 80))
    }
}

/// Resumo do ledger gerado em código para o primeiro prompt da sessão nova: pedidos abertos com os
/// filhos por coluna, o último lote e as perguntas pendentes. Pedido pessoal só pelo número.
pub fn resumo_do_ledger(conn: &Connection) -> String {
    let mut linhas: Vec<String> = Vec::new();
    let pedidos: Vec<(i64, String, bool)> = conn.prepare(
        "SELECT id, COALESCE(title,''), COALESCE(pessoal,0) FROM cards
         WHERE tipo='pedido' AND status='aberto' AND arquivado IS NULL ORDER BY id")
        .and_then(|mut st| st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? == 1))).map(|it| it.filter_map(|x| x.ok()).collect()))
        .unwrap_or_default();
    if pedidos.is_empty() {
        linhas.push("Pedidos abertos: nenhum.".into());
    } else {
        linhas.push(format!("Pedidos abertos ({}):", pedidos.len()));
    }
    for (id, titulo, pessoal) in &pedidos {
        let filhos: Vec<(i64, String, String)> = conn.prepare(
            "SELECT id, COALESCE(title,''), COALESCE(status,'') FROM cards WHERE pai_id=?1 AND arquivado IS NULL ORDER BY id")
            .and_then(|mut st| st.query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map(|it| it.filter_map(|x| x.ok()).collect()))
            .unwrap_or_default();
        let colunas: Vec<String> = board::COLS.iter().filter_map(|col| {
            let cs: Vec<String> = filhos.iter().filter(|f| f.2 == *col).map(|f| rotulo(f.0, &f.1, *pessoal)).collect();
            (!cs.is_empty()).then(|| format!("{}: {}", board::label(col), cs.join(", ")))
        }).collect();
        let cab = if *pessoal { format!("#{id} (pessoal)") } else { rotulo(*id, titulo, false) };
        let corpo = if colunas.is_empty() { "sem cards ainda".to_string() } else { colunas.join("; ") };
        linhas.push(format!("- {cab} — {corpo}"));
    }
    // Fatia 14: um lote por pedido (o id do lote é o do pedido), vários abertos ao mesmo tempo.
    let abertos = db::lotes_abertos(conn);
    if abertos.is_empty() {
        linhas.push("Lotes abertos: nenhum.".into());
    }
    for n in abertos {
        let cards: Vec<String> = board::cards_do_lote(conn, n).iter()
            .map(|c| format!("{} ({})", rotulo(c.id, &c.title, c.pessoal), board::label(&c.status))).collect();
        let cs = if cards.is_empty() { "sem cards".to_string() } else { cards.join(", ") };
        linhas.push(format!("Lote {n} (aberto) — {cs}."));
    }
    let perguntas: Vec<(i64, String, String, String, bool)> = conn.prepare(
        "SELECT q.id, COALESCE(q.kind,''), COALESCE(s.name, substr(COALESCE(q.sid,''),1,8)), COALESCE(q.question,''), q.task_id=?2
         FROM questions q LEFT JOIN sessions s ON s.id=q.sid
         WHERE q.answered_at IS NULL AND q.task_id IN (?1,?2) ORDER BY q.id")
        .and_then(|mut st| st.query_map(params![db::ORQ, db::ORQ_PESSOAL], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .map(|it| it.filter_map(|x| x.ok()).collect()))
        .unwrap_or_default();
    if perguntas.is_empty() {
        linhas.push("Perguntas pendentes: nenhuma.".into());
    } else {
        linhas.push(format!("Perguntas pendentes ao Patrick ({}):", perguntas.len()));
        for (id, kind, quem, q, pessoal) in &perguntas {
            let texto = if *pessoal { "(pessoal)".to_string() } else { format!("\"{}\"", cortar(q, 200)) };
            linhas.push(format!("- pergunta #{id} ({kind}) de {quem}: {texto}"));
        }
    }
    let mut out = String::from("Resumo do ledger (gerado pelo Maestro):\n");
    for (i, l) in linhas.iter().enumerate() {
        if out.len() + l.len() + 1 > RESUMO_TETO_BYTES {
            out.push_str(&format!("(+{} linhas cortadas: consulte o ledger com listar_cards)\n", linhas.len() - i));
            break;
        }
        out.push_str(l);
        out.push('\n');
    }
    out
}

/// Primeiro prompt da sessão nova: abertura, resumo do ledger e a autorização do Workflow (fatia 20; `STATE.md`
/// e `LESSONS.md` vêm pelo hook).
/// `confirmou`: o passo 2 veio pelo Stop; pelo fallback de 10 min, a anterior não confirmou o `STATE.md`.
fn abertura_da_troca(resumo: &str, confirmou: bool) -> String {
    let anterior = if confirmou {
        "A anterior atualizou o STATE.md e foi encerrada; ele e o LESSONS.md chegaram pelo hook."
    } else {
        "A anterior foi encerrada sem encerrar o turno e não confirmou a atualização do STATE.md: confira se ele está \
         atual (o resumo abaixo vem do ledger). Ele e o LESSONS.md chegaram pelo hook."
    };
    format!(
        "[Maestro] Troca diária: esta é a sua sessão nova de hoje. {anterior} Continue a partir deles e do resumo abaixo. \
         Responda ao Patrick sempre com responder_ao_patrick; sem mensagem dele, encerre o turno e espere.\n\n{resumo}\n\n{}",
        crate::prompts::AUTORIZACAO_WORKFLOW)
}

impl Core {
    /// Troca diária, no tick de 5 s, com o relógio injetável (`agora`): passo 1 quando devida, sem lote
    /// aberto, ociosa e com o inbox vazio; passo 2 sem o Stop em 10 min; passos 3 a 5 com `orq_troca` gravada.
    pub fn troca_diaria(self: &Arc<Self>, agora: i64) {
        let (orq_dia, orq_troca, lote) = {
            let db = self.db.lock().unwrap();
            let presa_desde = db::setting(&db, "orq_troca_presa_desde").and_then(|v| v.trim().parse::<i64>().ok());
            (db::setting(&db, "orq_dia").filter(|v| !v.trim().is_empty()), troca_gravada(&db).is_some(),
                db::lotes_abertos_ate(&db, presa_desde.unwrap_or(agora)))
        };
        let o = self.orquestradora().filter(|o| o.alive.load(Ordering::Relaxed));
        if o.is_none() && !orq_troca {
            return;
        }
        let v = match &o {
            Some(o) => VistaTroca {
                orq_dia,
                orq_troca,
                lote_aberto: !lote.is_empty(),
                ociosa: o.status.lock().unwrap().as_str() == "ociosa"
                    && !o.compacting.load(Ordering::Relaxed)
                    && !o.compact_pending.load(Ordering::Relaxed)
                    && !o.reviving.load(Ordering::Relaxed)
                    && !o.paused.load(Ordering::Relaxed)
                    && !o.killed.load(Ordering::Relaxed),
                inbox_vazio: o.inbox.lock().unwrap().is_empty()
                    && o.aguardando_aceite.lock().unwrap().is_empty()
                    && db::pendentes(&self.db.lock().unwrap(), &o.id).is_empty(),
                pendente_desde: o.troca_pendente.load(Ordering::Relaxed).then(|| o.troca_desde.load(Ordering::Relaxed)),
            },
            None => VistaTroca { orq_troca, ..Default::default() },
        };
        // Presa: devida e esperando o lote fechar ou ela ficar ociosa com o inbox vazio (não conta a troca em curso).
        let presa = !v.orq_troca && v.pendente_desde.is_none() && troca_devida(agora, v.orq_dia.as_deref())
            && (v.lote_aberto || !v.ociosa || !v.inbox_vazio);
        self.avisar_atraso_da_troca(agora, v.orq_dia.as_deref(), &lote, presa);
        match (decidir_troca(&v, agora), o) {
            (AcaoTroca::Pedir, Some(o)) => {
                // Passo 1.
                o.troca_desde.store(agora, Ordering::Relaxed);
                o.troca_pendente.store(true, Ordering::Relaxed);
                self.log("troca", Some(db::ORQ), Some(&o.id), "troca diária: pedi à orquestradora para atualizar o STATE.md e encerrar o turno");
                self.send_prompt(&o, TROCA_PEDIDO);
            }
            (AcaoTroca::Trocar, Some(o)) => self.passar_bastao(&o, false),
            (AcaoTroca::Concluir, _) => self.concluir_troca(agora),
            _ => {}
        }
    }

    /// Passo 2: grava `orq_troca='velho:novo'` e mata a velha com `killed` (o `garantir` não a retoma).
    /// `pelo_stop`: ela encerrou o turno (confirmou o `STATE.md`); senão, foi o fallback de 10 min. O motivo fica em
    /// `orq_troca_motivo` para a abertura da sessão nova.
    pub fn passar_bastao(self: &Arc<Self>, o: &Arc<Session>, pelo_stop: bool) {
        o.troca_pendente.store(false, Ordering::Relaxed);
        o.compact_pending.store(false, Ordering::Relaxed);
        let novo = uuid::Uuid::new_v4().to_string();
        let motivo = if pelo_stop { "STATE.md atualizado" } else { "10 min sem encerrar o turno" };
        {
            let db = self.db.lock().unwrap();
            db::set_setting(&db, "orq_troca_motivo", if pelo_stop { "stop" } else { "sem_stop" });
            db::set_setting(&db, "orq_troca", &format!("{}:{novo}", o.id));
        }
        // Começa outra vida: a primeira tentativa dos passos 3 a 5 não espera o backoff da sessão velha.
        *self.orq.lock().unwrap() = GuardaOrq::default();
        self.log("troca", Some(db::ORQ), Some(&o.id), &format!(
            "troca diária ({motivo}): encerrando a sessão {} para abrir a {}", &o.id[..8.min(o.id.len())], &novo[..8]));
        self.kill(o);
    }

    /// Passos 3 a 5, idempotentes e retomáveis no boot: sid novo nas sentinelas e em `orq_dia`, mensagens
    /// pendentes redirecionadas, spawn com o resumo do ledger no primeiro prompt e `orq_troca` apagada.
    pub fn concluir_troca(self: &Arc<Self>, agora: i64) {
        let Some((velho, novo)) = troca_gravada(&self.db.lock().unwrap()) else { return };
        // Passo 2 retomado: a velha ainda de pé.
        if let Some(v) = self.session(&velho).filter(|v| v.alive.load(Ordering::Relaxed)) {
            self.kill(&v);
        }
        // Passo 3.
        let (conhecida, resumo, pend, confirmou) = {
            let db = self.db.lock().unwrap();
            db::gravar_orquestradora_sid(&db, &novo);
            db::set_setting(&db, "orq_dia", &data_brt(agora));
            db::redirecionar_pendentes(&db, &velho, &novo);
            let confirmou = db::setting(&db, "orq_troca_motivo").as_deref() == Some("stop");
            (db::sessao_conhecida(&db, &novo), resumo_do_ledger(&db), db::pendentes(&db, &novo), confirmou)
        };
        // Passo 4 (pulado se a nova já está de pé).
        if !self.session(&novo).is_some_and(|s| s.alive.load(Ordering::Relaxed)) {
            // Backoff do relógio de verdade (o `agora` injetável é só a data da troca): sessão nova que não sobe
            // não vira laço de spawn a cada tick.
            {
                let t = db::now();
                let mut g = self.orq.lock().unwrap();
                if t < g.proxima {
                    return;
                }
                g.tentou(t);
            }
            let no_prompt: Vec<(i64, String)> =
                lote_do_prompt(pend.iter().map(|p| (p.id, corpo_mensagem(&p.de, p.nome_de.as_deref(), &p.texto))).collect());
            let mut prompt = abertura_da_troca(&resumo, confirmou);
            for (_, corpo) in &no_prompt {
                prompt.push_str("\n\n");
                prompt.push_str(corpo);
            }
            // Boot depois do spawn: a nova já nasceu e volta com o histórico dela.
            let r = self.spawn_session(SessionSpec {
                task_id: db::ORQ.into(),
                name: "orquestradora".into(),
                role: "orquestradora".into(),
                cwd: self.pasta_orquestradora().to_string_lossy().to_string(),
                prompt,
                parent: None,
                resume_id: conhecida.then(|| novo.clone()),
                nova_id: (!conhecida).then(|| novo.clone()),
                restarts: 0,
                no_prompt,
                cadeira: None,
            });
            if let Err(e) = r {
                self.log("erro", Some(db::ORQ), Some(&novo), &format!("troca diária: não consegui subir a sessão nova: {e}"));
                return;
            }
        }
        // Passo 5.
        {
            let db = self.db.lock().unwrap();
            db::set_setting(&db, "orq_troca", "");
            db::set_setting(&db, "orq_troca_motivo", "");
        }
        self.sessions.lock().unwrap().remove(&velho);
        *self.orq.lock().unwrap() = GuardaOrq::default();
        self.state_avisado.store(0, Ordering::Relaxed);
        self.log("troca", Some(db::ORQ), Some(&novo), &format!(
            "troca diária concluída: sessão nova {} no lugar da {}", &novo[..8.min(novo.len())], &velho[..8.min(velho.len())]));
    }

    /// Troca presa há mais de 24 h com o app rodando: notifica o Patrick uma vez por `orq_dia` (decisão 12).
    /// `orq_troca_presa_desde` (ms do primeiro tick em que ela estava devida e presa) e `orq_troca_avisada`
    /// (o `orq_dia` já notificado) ficam em `settings`: sobrevivem ao reinício do app.
    fn avisar_atraso_da_troca(&self, agora: i64, orq_dia: Option<&str>, lotes: &[i64], presa: bool) {
        let dia = orq_dia.unwrap_or("").trim().to_string();
        let desde = {
            let db = self.db.lock().unwrap();
            let gravado = db::setting(&db, "orq_troca_presa_desde").and_then(|v| v.trim().parse::<i64>().ok());
            match (presa, gravado) {
                (false, None) => return,
                (false, Some(_)) => {
                    db::set_setting(&db, "orq_troca_presa_desde", "");
                    return;
                }
                (true, None) => {
                    db::set_setting(&db, "orq_troca_presa_desde", &agora.to_string());
                    agora
                }
                (true, Some(d)) => d,
            }
        };
        if !troca_atrasada(agora, Some(desde)) {
            return;
        }
        {
            let db = self.db.lock().unwrap();
            if db::setting(&db, "orq_troca_avisada").is_some_and(|v| v == dia) {
                return;
            }
            db::set_setting(&db, "orq_troca_avisada", &dia);
        }
        let motivo = match lotes {
            [n] => format!("o lote {n} segue aberto e ela espera o lote fechar"),
            [] => "ela ainda não ficou ociosa com o inbox vazio".to_string(),
            v => format!("os lotes {} seguem abertos e ela espera os lotes fecharem", v.iter().map(|n| n.to_string()).collect::<Vec<_>>().join(", ")),
        };
        let sessao = if dia.is_empty() { String::new() } else { format!(" (a sessão é de {dia})") };
        let texto = format!("A troca diária da orquestradora está atrasada há mais de 24 h{sessao}: {motivo}.");
        self.log("aviso", Some(db::ORQ), None, &texto);
        self.notify_info("Troca diária atrasada", &texto);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abertura_da_troca_leva_a_autorizacao_do_workflow() {
        for confirmou in [true, false] {
            let a = abertura_da_troca("Resumo do ledger", confirmou);
            assert!(a.contains(crate::prompts::AUTORIZACAO_WORKFLOW), "fatia 20: a troca diária leva a autorização: {a}");
        }
    }
    use crate::core::teste::*;

    const H: i64 = H_MS;
    /// 2026-11-11T00:00:00Z.
    const DIA_11: i64 = 1_794_355_200_000;
    /// 2026-11-11T08:00:00Z (5h de Brasília): troca de hoje já devida.
    const AGORA: i64 = DIA_11 + 8 * H;

    #[test]
    fn data_brt_e_a_data_de_brasilia_sem_horario_de_verao() {
        assert_eq!(data_brt(DIA_11), "2026-11-10", "00:00 UTC ainda é 21h do dia anterior em Brasília");
        assert_eq!(data_brt(DIA_11 + 3 * H - 1), "2026-11-10");
        assert_eq!(data_brt(DIA_11 + 3 * H), "2026-11-11");
        assert_eq!(data_brt(AGORA), "2026-11-11");
        // 2024-02-29T12:00:00Z: ano bissexto.
        assert_eq!(data_brt(1_709_164_800_000 + 12 * H), "2024-02-29");
        assert_eq!(data_brt(0), "1969-12-31");
    }

    #[test]
    fn troca_fica_devida_depois_das_7_utc_com_orq_dia_de_outro_dia() {
        assert!(troca_devida(AGORA, Some("2026-11-10")));
        assert!(troca_devida(AGORA, None), "sem orq_dia (sessão de antes da fatia): troca");
        assert!(!troca_devida(AGORA, Some("2026-11-11")), "já trocou hoje");
        assert!(!troca_devida(DIA_11 + 7 * H - 1, Some("2026-11-10")), "antes das 07:00 UTC (4h BRT) não");
        assert!(troca_devida(DIA_11 + 7 * H, Some("2026-11-10")), "às 07:00 UTC em ponto, sim");
    }

    #[test]
    fn das_21h_a_meia_noite_brt_a_troca_do_dia_brt_segue_devida() {
        // 2026-11-12T01:00Z = 22h BRT de 11/11: as 4h de 11/11 já passaram, mas a hora UTC é < 07:00.
        let noite = DIA_11 + 25 * H;
        assert_eq!(data_brt(noite), "2026-11-11");
        assert!(troca_devida(noite, Some("2026-11-10")), "orq_dia de ontem: devida desde as 4h BRT de hoje");
        assert!(troca_devida(noite, Some("2026-11-09")));
        assert!(!troca_devida(noite, Some("2026-11-11")), "já trocou hoje");
        // 2026-11-12T02:59:59Z = 23h59 BRT de 11/11, ainda devida; 03:00Z vira 12/11 BRT e espera as 4h.
        assert!(troca_devida(DIA_11 + 27 * H - 1, Some("2026-11-10")));
        assert!(!troca_devida(DIA_11 + 27 * H, Some("2026-11-11")), "0h BRT de 12/11: antes das 4h não");
        assert!(!troca_devida(DIA_11 + 31 * H - 1, Some("2026-11-11")));
        assert!(troca_devida(DIA_11 + 31 * H, Some("2026-11-11")), "4h BRT de 12/11");
    }

    #[test]
    fn lote_fechado_depois_das_21h_brt_troca_na_hora_sem_aviso_de_atraso() {
        // Lote aberto o dia 11/11 todo; fecha às 22h BRT (01:00Z de 12/11) com ela ociosa e o inbox vazio.
        let noite = DIA_11 + 25 * H;
        let v = VistaTroca { orq_dia: Some("2026-11-10".into()), ..vista() };
        assert_eq!(decidir_troca(&v, noite), AcaoTroca::Pedir);
    }

    #[test]
    fn atraso_conta_desde_que_a_troca_ficou_presa() {
        assert!(!troca_atrasada(AGORA, None), "sem tick com a troca presa não há de onde contar");
        assert!(!troca_atrasada(AGORA, Some(AGORA - 24 * H)), "24 h em ponto ainda não");
        assert!(troca_atrasada(AGORA, Some(AGORA - 24 * H - 1)));
    }

    fn vista() -> VistaTroca {
        VistaTroca { orq_dia: Some("2026-11-10".into()), ociosa: true, inbox_vazio: true, ..Default::default() }
    }

    #[test]
    fn maquina_de_estados_da_troca() {
        // Devida e ociosa: passo 1.
        assert_eq!(decidir_troca(&vista(), AGORA), AcaoTroca::Pedir);
        // Lote aberto: espera o lote fechar (decisão 12).
        assert_eq!(decidir_troca(&VistaTroca { lote_aberto: true, ..vista() }, AGORA), AcaoTroca::Nada);
        // Trabalhando, ou com recado na fila: espera.
        assert_eq!(decidir_troca(&VistaTroca { ociosa: false, ..vista() }, AGORA), AcaoTroca::Nada);
        assert_eq!(decidir_troca(&VistaTroca { inbox_vazio: false, ..vista() }, AGORA), AcaoTroca::Nada);
        // Já trocou hoje, ou antes das 4h BRT: nada.
        assert_eq!(decidir_troca(&VistaTroca { orq_dia: Some("2026-11-11".into()), ..vista() }, AGORA), AcaoTroca::Nada);
        assert_eq!(decidir_troca(&vista(), DIA_11 + 6 * H), AcaoTroca::Nada);
        // Passo 1 feito: espera o Stop por até 10 min; depois, passo 2 sem ele.
        let pend = |desde| VistaTroca { pendente_desde: Some(desde), ociosa: false, ..vista() };
        assert_eq!(decidir_troca(&pend(AGORA - 10 * 60_000), AGORA), AcaoTroca::Nada);
        assert_eq!(decidir_troca(&pend(AGORA - 10 * 60_000 - 1), AGORA), AcaoTroca::Trocar);
        // `orq_troca` gravada (boot no meio): termina a troca antes de tudo, mesmo com lote aberto.
        assert_eq!(decidir_troca(&VistaTroca { orq_troca: true, lote_aberto: true, ociosa: false, ..vista() }, AGORA), AcaoTroca::Concluir);
    }

    // ---------- resumo do ledger ----------

    fn pedido(conn: &Connection, titulo: &str, pessoal: bool) -> i64 {
        crate::board::criar_pedido(conn, &crate::board::NovoPedido {
            titulo, descricao: "d", pasta: Some("/tmp/x"), taskdex_url: None, pessoal, origem: "chat", origem_ref: None, por: "patrick",
        }, "/h").unwrap()
    }

    fn filho(conn: &Connection, pedido: i64, titulo: &str, status: &str) -> i64 {
        let c = crate::board::criar_filho(conn, &crate::rig::Rig::embutido(), pedido, titulo, "d", "c", None, None, "orq", "/h").unwrap();
        conn.execute("UPDATE cards SET status=?1 WHERE id=?2", params![status, c.id]).unwrap();
        c.id
    }

    #[test]
    fn resumo_do_ledger_traz_pedidos_abertos_por_coluna_ultimo_lote_e_perguntas() {
        let pasta = PastaTeste::nova();
        let conn = db::open(&pasta);
        let p = pedido(&conn, "Relatório de vendas", false);
        let a = filho(&conn, p, "levantar dados", "a_fazer");
        let f = filho(&conn, p, "montar planilha", "fazendo");
        let r = filho(&conn, p, "revisar números", "revisao");
        let d = filho(&conn, p, "abrir PR", "feito");
        let fechado = pedido(&conn, "Pedido antigo", false);
        conn.execute("UPDATE cards SET status='feito' WHERE id=?1", params![fechado]).unwrap();
        let pp = pedido(&conn, "Consulta médica sigilosa", true);
        let fp = filho(&conn, pp, "marcar exame secreto", "a_fazer");
        // Fatia 14: um lote por pedido (o id do lote é o do pedido), aberto em `lotes`.
        conn.execute("UPDATE cards SET lote_id=?3 WHERE id IN (?1,?2)", params![r, d, p]).unwrap();
        conn.execute("INSERT INTO lotes(pedido, aberto_em) VALUES(?1, 1)", params![p]).unwrap();
        conn.execute("INSERT INTO sessions(id,task_id,name,role) VALUES('s-trab',?1,'trabalhador-7','trabalhador')", params![db::ORQ]).unwrap();
        conn.execute("INSERT INTO questions(ts,task_id,sid,kind,question) VALUES(1,?1,'s-trab','negocio','Qual a meta de março?')", params![db::ORQ]).unwrap();
        conn.execute("INSERT INTO questions(ts,task_id,sid,kind,question,answer,answered_at) VALUES(1,?1,'s-trab','negocio','já respondida','sim',2)", params![db::ORQ]).unwrap();
        conn.execute("INSERT INTO questions(ts,task_id,sid,kind,question) VALUES(1,'tarefa-antiga','x','negocio','pergunta de tarefa antiga')", []).unwrap();
        conn.execute("INSERT INTO questions(ts,task_id,sid,kind,question) VALUES(1,?1,'s-trab','negocio','dúvida pessoal íntima')", params![db::ORQ_PESSOAL]).unwrap();

        let t = resumo_do_ledger(&conn);
        assert!(t.contains(&format!("#{p} \"Relatório de vendas\"")), "{t}");
        assert!(t.contains(&format!("A fazer: #{a} \"levantar dados\"")), "{t}");
        assert!(t.contains(&format!("Fazendo: #{f} \"montar planilha\"")), "{t}");
        assert!(t.contains(&format!("Revisão: #{r} \"revisar números\"")), "{t}");
        assert!(t.contains(&format!("Feito: #{d} \"abrir PR\"")), "{t}");
        assert!(!t.contains("Pedido antigo"), "pedido fechado fica de fora: {t}");
        // Pedido pessoal só pelo número (como no STATE.md).
        assert!(t.contains(&format!("#{pp} (pessoal)")) && t.contains(&format!("#{fp}")), "{t}");
        assert!(!t.contains("sigilosa") && !t.contains("secreto") && !t.contains("íntima"), "{t}");
        assert!(t.contains(&format!("Lote {p} (aberto) — #{r} \"revisar números\" (Revisão), #{d} \"abrir PR\" (Feito).")), "{t}");
        assert!(t.contains("Qual a meta de março?") && t.contains("trabalhador-7"), "{t}");
        assert!(!t.contains("já respondida") && !t.contains("tarefa antiga"), "{t}");
    }

    #[test]
    fn resumo_do_ledger_vazio_diz_que_nao_ha_nada() {
        let pasta = PastaTeste::nova();
        let conn = db::open(&pasta);
        let t = resumo_do_ledger(&conn);
        assert!(t.contains("Pedidos abertos: nenhum"), "{t}");
        assert!(t.contains("Lotes abertos: nenhum"), "{t}");
        assert!(t.contains("Perguntas pendentes: nenhuma"), "{t}");
    }

    #[test]
    fn resumo_do_ledger_grande_e_cortado() {
        let pasta = PastaTeste::nova();
        let conn = db::open(&pasta);
        for i in 0..400 {
            let p = pedido(&conn, &format!("pedido {i} {}", "x".repeat(80)), false);
            filho(&conn, p, &"y".repeat(80), "a_fazer");
        }
        let t = resumo_do_ledger(&conn);
        assert!(t.len() <= RESUMO_TETO_BYTES + 300, "{} bytes", t.len());
        assert!(t.contains("listar_cards"), "o corte manda consultar o ledger");
    }

    // ---------- passos com o `claude` de mentira ----------

    fn setting(core: &Core, k: &str) -> String {
        db::setting(&core.db.lock().unwrap(), k).unwrap_or_default()
    }

    fn set(core: &Core, k: &str, v: &str) {
        db::set_setting(&core.db.lock().unwrap(), k, v);
    }

    fn para(core: &Core, texto: &str) -> (String, Option<i64>) {
        core.db.lock().unwrap().query_row(
            "SELECT to_sid, delivered_at FROM messages WHERE text=?1", params![texto], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
    }

    fn chiefs(core: &Core) -> Vec<String> {
        let db = core.db.lock().unwrap();
        let mut st = db.prepare("SELECT chief FROM tasks WHERE id IN ('orquestradora','orquestradora-pessoal') ORDER BY id").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().filter_map(|x| x.ok()).collect()
    }

    fn eventos(core: &Core, kind: &str) -> Vec<String> {
        let db = core.db.lock().unwrap();
        let mut st = db.prepare("SELECT text FROM events WHERE kind=?1 ORDER BY id").unwrap();
        st.query_map(params![kind], |r| r.get(0)).unwrap().filter_map(|x| x.ok()).collect()
    }

    /// Orquestradora viva e ociosa (Stop), com o `orq_dia` de ontem.
    fn ociosa_de_ontem(core: &Arc<Core>) -> String {
        let sid = orquestradora_viva(core);
        core.on_hook("Stop", &serde_json::json!({ "session_id": sid }));
        set(core, "orq_dia", "2026-11-10");
        sid
    }

    #[test]
    fn troca_devida_e_ociosa_faz_os_passos_1_a_5() {
        let (core, dir) = core_de_teste();
        let velho = ociosa_de_ontem(&core);
        chamada(&dir, 1);

        // Passo 1: o pedido de passagem de bastão, com `troca_pendente`.
        core.troca_diaria(AGORA);
        let s = core.session(&velho).unwrap();
        assert!(s.troca_pendente.load(Ordering::Relaxed));
        assert_eq!(s.status.lock().unwrap().as_str(), "trabalhando");
        assert!(eventos(&core, "troca").iter().any(|e| e.contains("STATE.md")));
        // Um segundo tick antes do Stop não repete o pedido nem troca.
        core.troca_diaria(AGORA + 60_000);
        assert_eq!(setting(&core, "orq_troca"), "");

        // Mensagem durante a troca: fica para a sessão nova (não é colada na velha).
        core.mensagem_para_orquestradora("patrick", "frase durante a troca");
        core.on_hook("Stop", &serde_json::json!({ "session_id": velho }));

        // Passo 2: `orq_troca` gravada e a velha morta com `killed`.
        let troca = setting(&core, "orq_troca");
        let (v, novo) = troca.split_once(':').unwrap();
        assert_eq!(v, velho);
        assert_ne!(novo, velho);
        let novo = novo.to_string();
        assert!(s.killed.load(Ordering::Relaxed));
        assert!(esperar(10, || morta(&core, &velho)));
        assert!(para(&core, "frase durante a troca").1.is_none(), "não foi colada na velha");

        // Passos 3 a 5.
        core.troca_diaria(AGORA + 120_000);
        assert_eq!(chiefs(&core), vec![novo.clone(), novo.clone()], "as sentinelas apontam para o sid novo");
        assert_eq!(setting(&core, "orq_dia"), "2026-11-11");
        assert_eq!(setting(&core, "orq_troca"), "", "passo 5");
        assert!(core.session(&velho).is_none(), "a velha sai do mapa");
        assert!(esperar(10, || core.session(&novo).is_some_and(|s| s.alive.load(Ordering::Relaxed))));
        let ultima = chamada(&dir, 2);
        assert!(ultima.starts_with(&format!("--session-id\n{novo}\n")), "{ultima}");
        assert!(ultima.contains("Resumo do ledger"), "o primeiro prompt traz o resumo: {ultima}");
        assert!(ultima.contains("A anterior atualizou o STATE.md"), "veio pelo Stop: {ultima}");
        assert!(ultima.contains("frase durante a troca"), "a mensagem da troca chega na nova: {ultima}");
        assert_eq!(para(&core, "frase durante a troca"), (novo.clone(), None));
        core.on_hook("UserPromptSubmit", &serde_json::json!({ "session_id": novo }));
        assert!(para(&core, "frase durante a troca").1.is_some());

        // Já trocou hoje: o tick seguinte não faz nada.
        core.on_hook("Stop", &serde_json::json!({ "session_id": novo }));
        core.troca_diaria(AGORA + 180_000);
        assert!(!core.session(&novo).unwrap().troca_pendente.load(Ordering::Relaxed));
        tick(&core);
        assert_eq!(core.orquestradora_sid().unwrap(), novo, "o garantir não mexe na sessão nova");
        encerrar(&core);
    }

    #[test]
    fn aviso_de_contexto_preso_na_troca_nao_vai_para_a_sessao_nova() {
        let (core, dir) = core_de_teste();
        let velho = ociosa_de_ontem(&core);
        chamada(&dir, 1);
        core.troca_diaria(AGORA);
        // O vigia de contexto avisa a velha durante a troca: o aviso fica preso (não é colado nela).
        let s = core.session(&velho).unwrap();
        let aviso = core.post_message("maestro", &s, &crate::core::aviso_de_contexto("orquestradora"));
        core.mensagem_para_orquestradora("patrick", "frase durante a troca");
        core.on_hook("Stop", &serde_json::json!({ "session_id": velho }));
        let novo = setting(&core, "orq_troca").split_once(':').unwrap().1.to_string();
        core.troca_diaria(AGORA + 120_000);
        assert!(esperar(10, || core.session(&novo).is_some_and(|s| s.alive.load(Ordering::Relaxed))));
        let ultima = chamada(&dir, 2);
        assert!(ultima.starts_with(&format!("--session-id\n{novo}\n")), "{ultima}");
        assert!(!ultima.contains(crate::core::CTX_WARNING_MARK), "aviso da sessão velha no 1º prompt da nova: {ultima}");
        assert!(ultima.contains("frase durante a troca"), "o resto segue para a nova: {ultima}");
        // O aviso não é apagado: fica com a velha, marcado como entregue (obsoleto).
        let (para_quem, entregue): (String, Option<i64>) = core.db.lock().unwrap().query_row(
            "SELECT to_sid, delivered_at FROM messages WHERE id=?1", params![aviso], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(para_quem, velho);
        assert!(entregue.is_some());
        assert!(!core.session(&novo).unwrap().compact_pending.load(Ordering::Relaxed), "a recém-nascida não compacta");
        encerrar(&core);
    }

    /// Abre (ou fecha) o lote do pedido `n` (fatia 14: um lote por pedido, em `lotes`).
    fn lote(core: &Core, n: i64, aberto: bool) {
        core.db.lock().unwrap().execute(
            "INSERT INTO lotes(pedido, aberto_em, fechado_em) VALUES(?1, 1, CASE WHEN ?2 THEN NULL ELSE 2 END)
             ON CONFLICT(pedido) DO UPDATE SET fechado_em=excluded.fechado_em", params![n, aberto]).unwrap();
    }

    #[test]
    fn com_lote_aberto_nao_troca() {
        let (core, _dir) = core_de_teste();
        let sid = ociosa_de_ontem(&core);
        lote(&core, 7, true);
        core.troca_diaria(AGORA);
        assert!(!core.session(&sid).unwrap().troca_pendente.load(Ordering::Relaxed));
        assert_eq!(setting(&core, "orq_troca"), "");
        assert_eq!(core.orquestradora_sid().unwrap(), sid);
        // O lote fechou: agora troca.
        lote(&core, 7, false);
        core.troca_diaria(AGORA);
        assert!(core.session(&sid).unwrap().troca_pendente.load(Ordering::Relaxed));
        encerrar(&core);
    }

    /// Abre o lote do pedido `n` no instante `em` (ms).
    fn lote_aberto_em(core: &Core, n: i64, em: i64) {
        core.db.lock().unwrap().execute(
            "INSERT INTO lotes(pedido, aberto_em, fechado_em) VALUES(?1, ?2, NULL)", params![n, em]).unwrap();
    }

    #[test]
    fn lotes_que_se_sobrepoem_nao_prendem_a_troca_para_sempre() {
        // Sem o lote único sempre pode haver algum lote aberto: A (de ontem) e B, aberto com a troca já devida e
        // presa, antes de A fechar. A troca espera só o lote que já estava aberto quando ficou presa (decisão 12).
        let (core, _dir) = core_de_teste();
        let sid = ociosa_de_ontem(&core);
        lote_aberto_em(&core, 7, DIA_11 - 10 * H);
        core.troca_diaria(AGORA);
        assert!(!core.session(&sid).unwrap().troca_pendente.load(Ordering::Relaxed), "o lote 7 já estava aberto: espera");
        lote_aberto_em(&core, 8, AGORA + 1);
        core.troca_diaria(AGORA + 5_000);
        assert!(!core.session(&sid).unwrap().troca_pendente.load(Ordering::Relaxed), "o lote 7 segue aberto");
        lote(&core, 7, false);
        core.troca_diaria(AGORA + 10_000);
        assert!(core.session(&sid).unwrap().troca_pendente.load(Ordering::Relaxed),
            "o lote 8 abriu depois de a troca ficar devida: não prende");
        encerrar(&core);
    }

    #[test]
    fn lote_aberto_quando_a_troca_ficou_presa_segue_prendendo_e_avisa() {
        let (core, _dir) = core_de_teste();
        let sid = ociosa_de_ontem(&core);
        lote_aberto_em(&core, 5, AGORA);
        core.troca_diaria(AGORA);
        lote_aberto_em(&core, 9, AGORA + 1);
        core.troca_diaria(AGORA + 24 * H + 1);
        assert!(!core.session(&sid).unwrap().troca_pendente.load(Ordering::Relaxed), "o lote 5 segue aberto");
        let avisos = avisos_de_atraso(&core);
        assert_eq!(avisos.len(), 1, "{avisos:?}");
        assert!(avisos[0].contains("lote 5") && !avisos[0].contains('9'), "só o lote que prende: {avisos:?}");
        encerrar(&core);
    }

    #[test]
    fn com_recado_na_fila_ou_trabalhando_nao_troca() {
        let (core, _dir) = core_de_teste();
        let sid = orquestradora_viva(&core);
        set(&core, "orq_dia", "2026-11-10");
        core.troca_diaria(AGORA);
        assert!(!core.session(&sid).unwrap().troca_pendente.load(Ordering::Relaxed), "trabalhando: espera");
        encerrar(&core);
    }

    #[test]
    fn sem_o_stop_em_10_min_a_troca_segue() {
        let (core, dir) = core_de_teste();
        let velho = ociosa_de_ontem(&core);
        chamada(&dir, 1);
        core.troca_diaria(AGORA);
        core.troca_diaria(AGORA + 10 * 60_000);
        assert_eq!(setting(&core, "orq_troca"), "", "10 min em ponto ainda espera");
        core.troca_diaria(AGORA + 10 * 60_000 + 1);
        assert!(setting(&core, "orq_troca").starts_with(&format!("{velho}:")));
        assert!(core.session(&velho).unwrap().killed.load(Ordering::Relaxed));
        // A sessão nova não ouve que a anterior atualizou o STATE.md: ela não confirmou.
        core.troca_diaria(AGORA + 10 * 60_000 + 2);
        let primeira = chamada(&dir, 2);
        assert!(!primeira.contains("A anterior atualizou o STATE.md"), "{primeira}");
        assert!(primeira.contains("não confirmou a atualização do STATE.md"), "{primeira}");
        assert_eq!(setting(&core, "orq_troca_motivo"), "", "passo 5 limpa o motivo");
        encerrar(&core);
    }

    #[test]
    fn vigia_de_sessao_parada_nao_cola_o_inbox_na_velha_durante_a_troca() {
        let (core, dir) = core_de_teste();
        let velho = ociosa_de_ontem(&core);
        chamada(&dir, 1);
        core.troca_diaria(AGORA);
        core.mensagem_para_orquestradora("patrick", "frase com ela parada");
        let s = core.session(&velho).unwrap();
        s.last_out.store(0, Ordering::Relaxed);
        s.last_active.store(0, Ordering::Relaxed);
        core.watch_stalled();
        assert!(s.aguardando_aceite.lock().unwrap().is_empty(), "nada é colado na velha durante a troca");
        // Se tivesse sido colada, o Claude da velha aceitaria e ela sairia como entregue.
        core.on_hook("UserPromptSubmit", &serde_json::json!({ "session_id": velho }));
        assert!(para(&core, "frase com ela parada").1.is_none());
        // Passo 2 pelo fallback e passos 3 a 5: a mensagem vai para a nova.
        core.troca_diaria(AGORA + 10 * 60_000 + 1);
        core.troca_diaria(AGORA + 10 * 60_000 + 2);
        let novo = core.orquestradora_sid().unwrap();
        assert_ne!(novo, velho);
        assert_eq!(para(&core, "frase com ela parada"), (novo.clone(), None));
        assert!(chamada(&dir, 2).contains("frase com ela parada"));
        encerrar(&core);
    }

    #[test]
    fn retomar_sem_orq_dia_grava_a_data_de_hoje() {
        // Logo depois do deploy: orquestradora de antes da fatia, sem `orq_dia`.
        let (core, dir) = core_de_teste();
        let sid = orquestradora_viva(&core);
        chamada(&dir, 1);
        core.db.lock().unwrap().execute("DELETE FROM settings WHERE key='orq_dia'", []).unwrap();
        core.reiniciar_orquestradora().unwrap();
        assert!(esperar(10, || morta(&core, &sid)));
        tick(&core);
        assert!(chamada(&dir, 2).starts_with(&format!("--resume\n{sid}\n")));
        assert_eq!(setting(&core, "orq_dia"), data_brt(db::now()));
        encerrar(&core);
    }

    #[test]
    fn boot_no_meio_com_orq_troca_gravada_termina_a_troca() {
        let (core, dir) = core_de_teste();
        let velho = "00000000-0000-4000-8000-0000000000b1";
        let novo = "00000000-0000-4000-8000-0000000000b2";
        {
            let db = core.db.lock().unwrap();
            db::garantir_sentinelas(&db, &dir);
            db::gravar_orquestradora_sid(&db, velho);
            db.execute(
                "INSERT INTO sessions(id,task_id,name,role,cwd,status,created_at,ended_at) VALUES(?1,?2,'orquestradora','orquestradora','x','encerrada',1,2)",
                params![velho, db::ORQ]).unwrap();
            db::set_setting(&db, "orq_dia", "2026-11-10");
            db::set_setting(&db, "orq_troca", &format!("{velho}:{novo}"));
            db.execute("INSERT INTO messages(ts,task_id,from_sid,to_sid,text) VALUES(1,?1,'patrick',?2,'frase do boot')", params![db::ORQ, velho]).unwrap();
        }
        // O tick do boot: o `garantir` termina a troca em vez de retomar a velha.
        tick(&core);
        assert!(esperar(10, || core.session(novo).is_some_and(|s| s.alive.load(Ordering::Relaxed))));
        let primeira = chamada(&dir, 1);
        assert!(primeira.starts_with(&format!("--session-id\n{novo}\n")), "{primeira}");
        assert!(primeira.contains("Resumo do ledger") && primeira.contains("frase do boot"), "{primeira}");
        assert_eq!(chiefs(&core), vec![novo.to_string(), novo.to_string()]);
        assert_eq!(setting(&core, "orq_troca"), "");
        assert_eq!(setting(&core, "orq_dia"), data_brt(db::now()));
        assert_eq!(para(&core, "frase do boot").0, novo);
        tick(&core);
        assert!(std::fs::read_to_string(dir.join("args.log")).unwrap().matches("----").count() == 1, "sem spawn duplo");
        encerrar(&core);
    }

    #[test]
    fn boot_depois_do_spawn_da_nova_retoma_a_nova() {
        let (core, dir) = core_de_teste();
        let velho = "00000000-0000-4000-8000-0000000000c1";
        let novo = "00000000-0000-4000-8000-0000000000c2";
        {
            let db = core.db.lock().unwrap();
            db::garantir_sentinelas(&db, &dir);
            db::gravar_orquestradora_sid(&db, novo);
            for sid in [velho, novo] {
                db.execute(
                    "INSERT INTO sessions(id,task_id,name,role,cwd,status,created_at,ended_at) VALUES(?1,?2,'orquestradora','orquestradora','x','encerrada',1,2)",
                    params![sid, db::ORQ]).unwrap();
            }
            db::set_setting(&db, "orq_troca", &format!("{velho}:{novo}"));
        }
        tick(&core);
        let primeira = chamada(&dir, 1);
        assert!(primeira.starts_with(&format!("--resume\n{novo}\n")), "a nova já nasceu: volta com o histórico dela: {primeira}");
        assert_eq!(setting(&core, "orq_troca"), "");
        encerrar(&core);
    }

    fn avisos_de_atraso(core: &Core) -> Vec<String> {
        eventos(core, "aviso").into_iter().filter(|e| e.contains("atrasada")).collect()
    }

    #[test]
    fn atraso_conta_do_primeiro_tick_com_a_troca_presa_e_avisa_uma_vez() {
        let (core, _dir) = core_de_teste();
        let sid = ociosa_de_ontem(&core);
        lote(&core, 4, true);
        // Mac desligado desde 09/11: pelo relógio a troca está devida há 25 h, mas o app não a viu presa.
        set(&core, "orq_dia", "2026-11-09");
        core.troca_diaria(AGORA);
        assert!(avisos_de_atraso(&core).is_empty(), "o primeiro tick com a troca presa só começa a contar");
        core.troca_diaria(AGORA + 24 * H);
        assert!(avisos_de_atraso(&core).is_empty(), "24 h presa em ponto ainda não");
        core.troca_diaria(AGORA + 24 * H + 1);
        core.troca_diaria(AGORA + 24 * H + 60_000);
        let avisos = avisos_de_atraso(&core);
        assert_eq!(avisos.len(), 1, "{avisos:?}");
        assert!(avisos[0].contains("lote 4"), "{avisos:?}");
        // Reinício do app (nada em memória): o aviso daquele dia já saiu e não repete.
        core.troca_diaria(AGORA + 25 * H);
        assert_eq!(avisos_de_atraso(&core).len(), 1);
        assert!(!core.session(&sid).unwrap().troca_pendente.load(Ordering::Relaxed), "com lote aberto segue sem trocar");
        // O lote fechou: troca e a contagem zera.
        lote(&core, 4, false);
        core.troca_diaria(AGORA + 26 * H);
        assert!(core.session(&sid).unwrap().troca_pendente.load(Ordering::Relaxed));
        assert_eq!(setting(&core, "orq_troca_presa_desde"), "");
        encerrar(&core);
    }

    #[test]
    fn mac_desligado_com_a_troca_livre_nao_avisa() {
        let (core, _dir) = core_de_teste();
        let sid = ociosa_de_ontem(&core);
        set(&core, "orq_dia", "2026-11-08");
        core.troca_diaria(AGORA);
        assert!(avisos_de_atraso(&core).is_empty());
        assert!(core.session(&sid).unwrap().troca_pendente.load(Ordering::Relaxed), "nada a segura: troca");
        encerrar(&core);
    }

    #[test]
    fn sessao_nova_pelo_garantir_ja_nasce_com_orq_dia_de_hoje() {
        let (core, _dir) = core_de_teste();
        orquestradora_viva(&core);
        assert_eq!(setting(&core, "orq_dia"), data_brt(db::now()), "não troca logo depois de nascer");
        encerrar(&core);
    }

    #[test]
    fn reiniciar_continua_sendo_o_resume_e_nao_a_troca() {
        let (core, dir) = core_de_teste();
        let sid = ociosa_de_ontem(&core);
        chamada(&dir, 1);
        core.reiniciar_orquestradora().unwrap();
        assert!(esperar(10, || morta(&core, &sid)));
        tick(&core);
        let ultima = chamada(&dir, 2);
        assert!(ultima.starts_with(&format!("--resume\n{sid}\n")), "{ultima}");
        assert_eq!(core.orquestradora_sid().unwrap(), sid);
        assert_eq!(setting(&core, "orq_dia"), "2026-11-10", "o Reiniciar não conta como troca");
        assert_eq!(setting(&core, "orq_troca"), "");
        encerrar(&core);
    }
}
