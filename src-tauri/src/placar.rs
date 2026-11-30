//! Fatia 13 (design `metas-uso-ia-por-trabalho-real`): o placar das métricas de uso de IA. O core roda o
//! `faixas.py --meta` da versão mais alta da skill (nenhum agente roda o coletor), guarda o resultado no Snapshot (`placar`,
//! topo do Chat) e, a cada 2h das 8h às 22h de Brasília, todos os dias, manda à orquestradora o placar
//! com a cota de hoje e a instrução de puxar trabalho real. A injeção é idempotente: `settings.placar_injecao`
//! guarda o último horário enviado, então um tick repetido ou um reinício não manda de novo.
//! As horas são de Brasília (UTC-3 o ano todo), contadas em UTC: o fuso do Mac (WET) não entra.
use crate::core::Core;
use crate::db::{self, now};
use crate::troca::{data_brt, BRT_MS, DIA_MS};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// Pasta das skills, a partir do HOME.
pub const PASTA_DAS_SKILLS: &str = ".claude/skills";
/// Prefixo das versões da skill (`minhas-faixas-uso-ia-v2`, `-v3`, ...). A v1, sem sufixo, foi apagada em 11/11
/// e a v2 trocada pela v3 em 16/11: o Maestro usa a versão mais alta que tiver o `faixas.py`.
pub const PREFIXO_DA_SKILL: &str = "minhas-faixas-uso-ia-v";
/// O `faixas.py` dentro da pasta da skill.
pub const FAIXAS_NA_SKILL: &str = "scripts/faixas.py";
/// Versão usada no caminho quando nenhuma pasta tem o script (a mensagem de erro aponta para ela).
const VERSAO_PADRAO: u32 = 3;
/// O script roda o coletor dia a dia sobre as sessões da semana e leva minutos (medido em 30/11/2026: 8 min 16 s,
/// quase tudo espera de disco; 45 s já não bastava). Passou de 15 min com folga, vira aviso.
pub const FAIXAS_TIMEOUT: Duration = Duration::from_secs(900);
/// Horas de Brasília da injeção.
pub const HORAS_BRT: [i64; 8] = [8, 10, 12, 14, 16, 18, 20, 22];
/// O último horário do dia (22h) vale até a meia-noite de Brasília: de madrugada nada sai.
const FIM_DO_HORARIO_BRT: i64 = 24;
/// `settings`: último horário injetado (`AAAA-MM-DD HHh`, data e hora de Brasília).
const INJECAO: &str = "placar_injecao";
/// `settings`: o placar do Snapshot (`{texto, ts, erro, erro_ts}`).
const PLACAR: &str = "placar";
/// `settings`: marcador do ajuste único das agendas (`ajustar_agendas`).
const AJUSTE_AGENDAS: &str = "placar_ajuste_agendas";
/// A linha que fica no lugar do "rode o faixas.py" nas agendas (a 2, "Trabalho do dia", do banco real): o placar é do core, e a triagem da agenda alimenta a fonte (2) da cobrança.
pub const LINHA_DA_AGENDA: &str = "Placar de uso de IA: não rode o faixas.py nem o coletor. O Maestro te manda o placar e a cobrança das métricas a cada 2h, das 8h às 22h de Brasília; as tasks do Taskdex que esta triagem trouxer para o ledger são a fonte (2) dessa cobrança e não viram card de novo quando ela chegar.";

/// Dia da semana em Brasília (0 = domingo) e minutos desde a meia-noite de Brasília do instante `ms`.
pub(crate) fn dia_e_minuto_brt(ms: i64) -> (i64, i64) {
    let local = ms - BRT_MS;
    let dias = local.div_euclid(DIA_MS);
    // 1970-01-01 foi uma quinta (4).
    ((dias + 4).rem_euclid(7), local.rem_euclid(DIA_MS) / 60_000)
}

/// Minutos desde a meia-noite de Brasília do instante `ms`.
pub(crate) fn minuto_brt(ms: i64) -> i64 {
    dia_e_minuto_brt(ms).1
}

/// O horário de injeção que vale em `agora`, como `(chave, hora)`: o último dos `HORAS_BRT` de hoje (todos os
/// dias, meta Marrom), na janela do próprio horário: cada um vale até o próximo, e o das 22h até a meia-noite de
/// Brasília (`FIM_DO_HORARIO_BRT`). Mac que acordou atrasado dentro dela recebe o horário; de madrugada, nenhum.
pub fn horario_devido(agora: i64) -> Option<(String, i64)> {
    let min = minuto_brt(agora);
    let i = HORAS_BRT.iter().rposition(|h| min >= h * 60)?;
    let fim = HORAS_BRT.get(i + 1).copied().unwrap_or(FIM_DO_HORARIO_BRT);
    if min >= fim * 60 {
        return None;
    }
    let hora = HORAS_BRT[i];
    Some((format!("{} {hora:02}h", data_brt(agora)), hora))
}

/// Reserva a injeção devida em `agora`: grava `placar_injecao` e devolve o horário, ou None se não há horário
/// devido ou ele já foi reservado (outro tick, antes de um reinício). Atômica sob a trava do banco.
pub fn reservar_injecao(conn: &Connection, agora: i64) -> Option<(String, i64)> {
    let (chave, hora) = horario_devido(agora)?;
    if db::setting(conn, INJECAO).as_deref() == Some(chave.as_str()) {
        return None;
    }
    db::set_setting(conn, INJECAO, &chave);
    Some((chave, hora))
}

/// O `faixas.py` da versão mais alta de `<skills>/minhas-faixas-uso-ia-v<N>/scripts/faixas.py` que existe
/// (N numérico, comparado como número: v10 > v9). Sem nenhuma, o caminho da `VERSAO_PADRAO` (vira o "não
/// encontrado" do `rodar_faixas`).
pub fn faixas_mais_recente(skills: &Path) -> PathBuf {
    let maior = std::fs::read_dir(skills)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let nome = e.file_name().into_string().ok()?;
            let v: u32 = nome.strip_prefix(PREFIXO_DA_SKILL)?.parse().ok()?;
            let script = e.path().join(FAIXAS_NA_SKILL);
            script.is_file().then_some((v, script))
        })
        .max_by_key(|(v, _)| *v);
    match maior {
        Some((_, script)) => script,
        None => skills.join(format!("{PREFIXO_DA_SKILL}{VERSAO_PADRAO}")).join(FAIXAS_NA_SKILL),
    }
}

/// Caminho do `faixas.py`: o da versão mais alta da skill no HOME, resolvido a cada chamada (uma v4 instalada
/// vale no próximo placar, sem reiniciar). `MAESTRO_FAIXAS` troca o script só no modo isolado (teste).
pub fn caminho_faixas(home: &str, isolado: bool, env: Option<String>) -> PathBuf {
    match env.filter(|e| isolado && !e.trim().is_empty()) {
        Some(e) => PathBuf::from(e.trim()),
        None => faixas_mais_recente(&PathBuf::from(home).join(PASTA_DAS_SKILLS)),
    }
}

fn ultima_linha(t: &str) -> String {
    t.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").chars().take(300).collect()
}

/// Roda `python3 -I <script> --meta` com `timeout`. Ok com a saída (o placar em Markdown); Err curto com o
/// motivo (script ausente, saída com erro, vazia ou lenta demais). Nunca entra em pânico.
pub fn rodar_faixas(script: &Path, path_env: &str, timeout: Duration) -> Result<String, String> {
    if !script.is_file() {
        return Err(format!("faixas.py não encontrado em {}", script.display()));
    }
    let mut cmd = Command::new("python3");
    cmd.arg("-I").arg(script).arg("--meta").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if !path_env.is_empty() {
        cmd.env("PATH", path_env);
    }
    let mut filho = cmd.spawn().map_err(|e| format!("python3 não abriu: {e}"))?;
    let ler = |p: Option<Box<dyn Read + Send>>| std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut p) = p {
            p.read_to_string(&mut s).ok();
        }
        s
    });
    let out = ler(filho.stdout.take().map(|x| Box::new(x) as Box<dyn Read + Send>));
    let err = ler(filho.stderr.take().map(|x| Box::new(x) as Box<dyn Read + Send>));
    let fim = Instant::now() + timeout;
    let status = loop {
        match filho.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) if Instant::now() >= fim => {
                filho.kill().ok();
                filho.wait().ok();
                return Err(format!("faixas.py passou de {} s", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(format!("faixas.py: {e}")),
        }
    };
    let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    if !status.success() {
        let motivo = Some(ultima_linha(&err)).filter(|l| !l.is_empty()).unwrap_or_else(|| ultima_linha(&out));
        return Err(format!("faixas.py saiu com {}: {motivo}", status.code().map_or("sinal".into(), |c| c.to_string())));
    }
    let t = out.trim();
    if t.is_empty() {
        return Err("faixas.py não imprimiu nada".into());
    }
    Ok(t.to_string())
}

/// Troca a linha `"N. ... faixas.py ..."` de um prompt de agenda pela `LINHA_DA_AGENDA`, mantendo o número.
fn sem_faixas(prompt: &str) -> String {
    prompt
        .split('\n')
        .map(|l| {
            if !l.contains("faixas.py") || l.contains(LINHA_DA_AGENDA) {
                return l.to_string();
            }
            let recuo = &l[..l.len() - l.trim_start().len()];
            let resto = l.trim_start();
            let num = resto.find(". ").filter(|&i| i > 0 && resto[..i].chars().all(|c| c.is_ascii_digit()));
            match num {
                Some(i) => format!("{recuo}{} {LINHA_DA_AGENDA}", &resto[..=i]),
                None => format!("{recuo}{LINHA_DA_AGENDA}"),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Ajuste único das agendas gravadas (boot, `db::open`), guardado por `settings.placar_ajuste_agendas`: a
/// linha que manda um agente rodar o `faixas.py` (na agenda 2 do banco real, com o caminho da skill v1 e "sem
/// virar trabalho") vira a `LINHA_DA_AGENDA`. Horário, dias e o ligado da agenda não mudam: ela segue sendo a
/// triagem do dia, e a cobrança das 9h manda ler o ledger antes de criar card. Cada agenda mudada vira evento.
pub fn ajustar_agendas(conn: &Connection) {
    if db::setting(conn, AJUSTE_AGENDAS).is_some() {
        return;
    }
    let agendas: Vec<(i64, String)> = conn
        .prepare("SELECT id, prompt FROM schedules WHERE prompt LIKE '%faixas.py%'")
        .and_then(|mut st| st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).map(|it| it.filter_map(|x| x.ok()).collect()))
        .unwrap_or_default();
    for (id, prompt) in agendas {
        let novo = sem_faixas(&prompt);
        if novo != prompt && conn.execute("UPDATE schedules SET prompt=?1 WHERE id=?2", rusqlite::params![novo, id]).is_ok() {
            db::event(conn, "placar", Some(db::ORQ), None,
                &format!("agenda #{id}: a linha do faixas.py virou a regra da cobrança do core (o placar é do Maestro)"));
        }
    }
    db::set_setting(conn, AJUSTE_AGENDAS, "1");
}

/// O placar do Snapshot (`settings.placar`), ou null antes da primeira rodada.
pub fn do_snapshot(conn: &Connection) -> Value {
    db::setting(conn, PLACAR).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null)
}

/// Roda o `faixas.py` e grava o resultado no placar do Snapshot. Falha vira aviso na Atividade e fica em
/// `erro` (o último placar bom continua), sem derrubar nada.
pub fn atualizar_placar(core: &Core, script: &Path, timeout: Duration) -> Result<String, String> {
    let r = rodar_faixas(script, &core.env_path, timeout);
    {
        let conn = core.db.lock().unwrap();
        let mut v = do_snapshot(&conn);
        if !v.is_object() {
            v = json!({});
        }
        match &r {
            Ok(t) => {
                v["texto"] = json!(t);
                v["ts"] = json!(now());
                v["erro"] = Value::Null;
                v["erro_ts"] = Value::Null;
            }
            Err(e) => {
                v["erro"] = json!(e);
                v["erro_ts"] = json!(now());
            }
        }
        db::set_setting(&conn, PLACAR, &v.to_string());
    }
    if let Err(e) = &r {
        core.log("aviso", Some(db::ORQ), None, &format!("placar de uso de IA não atualizou: {e}"));
    }
    core.touch();
    r
}

/// A linha `| Trf Int. | agora | meta | falta | cota |` do placar: (falta, cota de hoje) quando falta alguma.
fn falta_de_internas(placar: &str) -> Option<(String, String)> {
    let linha = placar.lines().find(|l| l.trim_start().starts_with("| Trf Int."))?;
    let c: Vec<&str> = linha.split('|').map(str::trim).collect();
    let (falta, cota) = (*c.get(4)?, *c.get(5)?);
    falta.chars().any(|ch| ch.is_ascii_digit()).then(|| (falta.to_string(), cota.to_string()))
}

/// Valor "Agora" (2ª coluna) de uma linha do placar, sem o ponto de milhar ("14.392" → 14392).
fn agora_da_linha(placar: &str, rotulo: &str) -> Option<u64> {
    let linha = placar.lines().find(|l| l.trim_start().starts_with(&format!("| {rotulo} |")))?;
    let digitos: String = linha.split('|').nth(2)?.chars().filter(char::is_ascii_digit).collect();
    digitos.parse().ok()
}

/// Linhas de código da semana no placar: (sistema, agente).
fn proporcao_de_codigo(placar: &str) -> Option<(u64, u64)> {
    Some((agora_da_linha(placar, "Código sist.")?, agora_da_linha(placar, "Código agentes")?))
}

/// Pedido do Patrick (16/11): do código da semana, no mínimo 40% de agente. Abaixo disso, a linha de foco com a
/// proporção e quantas linhas de agente faltam para 40% com o sistema de agora (a/(s+a) >= 0,4 ⇔ a >= 2s/3).
fn foco_60_40(placar: &str) -> Option<String> {
    let (sist, agente) = proporcao_de_codigo(placar)?;
    let total = sist + agente;
    if total == 0 || agente * 10 >= total * 4 {
        return None;
    }
    let pct = (agente as f64 * 100.0 / total as f64).round();
    let falta = (2 * sist).div_ceil(3).saturating_sub(agente);
    Some(format!(
        "FOCO 60/40: o código de agente está em {pct}% ({agente} de {total} linhas); a meta do Patrick é 60% sistema e 40% agente: \
faltam {falta} linhas de agente com o sistema de agora. {}\n\n", crate::prompts::CODIGO_60_40
    ))
}

/// A mensagem de cada horário à orquestradora: o placar (ou por que ele não saiu) e a instrução de puxar
/// trabalho real na ordem do refinamento.
pub fn mensagem(hora: i64, placar: Result<&str, &str>) -> String {
    let corpo = match placar {
        Ok(t) => format!("Placar da semana (faixas.py --meta, rodado pelo Maestro):\n{t}"),
        Err(e) => format!("O placar não saiu agora ({e}). Sem a cota de hoje, não estime números: siga a mesma ordem com o trabalho real que houver."),
    };
    let foco = placar.ok().and_then(falta_de_internas).map(|(falta, cota)| format!(
        "FOCO DO PATRICK: faltam {falta} tarefas internas na semana (cota de hoje: {cota}). {}\n\n", crate::prompts::TAREFAS_INTERNAS
    )).unwrap_or_default() + &placar.ok().and_then(foco_60_40).unwrap_or_default();
    format!(
        "Cobrança das {hora}h de Brasília: métricas de uso de IA da semana, todas (meta Marrom: a faixa exige todos os mínimos).\n\n{corpo}\n\n{foco}\
Feche a cota de hoje com trabalho real, nesta ordem: (1) cards abertos do Maestro; (2) tasks do Patrick no Taskdex, time Dados, \
colunas A fazer e Em progresso, só leitura: viram cards do Maestro (criar card ou comentar no Taskdex só com o OK dele); \
antes de criar card, leia o ledger (listar_cards): item que já tem pedido ou card aberto, inclusive no pedido do dia da agenda \
\"Trabalho do dia\", não vira card de novo (novidade vira nota no card que existe); \
(3) suportes em aberto atribuídos a ele; (4) débitos já registrados nos repos (BACKLOG, PRs, dívidas); \
(5) esgotadas as quatro, melhorias internas reais: proponha e toque pedidos de melhoria no Maestro, skill nova para uma dor que se repete, rotina (cron) de monitoramento que falta, testes e automações nos repos de Dados; cada uma com um valor que caiba numa frase, revisada como qualquer card. \
Workflow por padrão no card que é investigação em paralelo, revisão em várias frentes ou a mesma checagem numa lista. \
Nunca sessão, card ou workflow só para contar; o alto risco (o ✓ do Patrick antes de aplicar), a revisora e a aprovação do Patrick valem acima da cota. \
Mesmo com as cinco fontes sem trabalho real suficiente, avise o Patrick uma vez (responder_ao_patrick) em vez de fabricar; se já avisou e nada mudou, não repita.\n\n\
{}", crate::prompts::AUTORIZACAO_WORKFLOW)
}

/// Injeção de um horário já reservado: atualiza o placar e manda a mensagem à orquestradora (fora do ar, fica
/// no inbox dela).
pub fn injetar(core: &Arc<Core>, chave: &str, hora: i64, script: &Path, timeout: Duration) {
    let placar = atualizar_placar(core, script, timeout);
    core.mensagem_para_orquestradora("maestro", &mensagem(hora, placar.as_deref().map_err(|e| e.as_str())));
    let como = if placar.is_ok() { "com o placar" } else { "sem o placar" };
    core.log("placar", Some(db::ORQ), None, &format!("cobrança das {hora}h ({chave}) enviada à orquestradora {como}"));
}

/// Tick (a cada 5 s, no laço da orquestradora): no horário devido ainda não enviado, reserva e injeta em
/// segundo plano (o script leva segundos; o tick não espera).
pub fn tick(core: &Arc<Core>, agora: i64, script: &Path) {
    let Some((chave, hora)) = reservar_injecao(&core.db.lock().unwrap(), agora) else { return };
    let (c, s) = (core.clone(), script.to_path_buf());
    core.rt.spawn_blocking(move || injetar(&c, &chave, hora, &s, FAIXAS_TIMEOUT));
}

/// No boot, o placar sai uma vez em segundo plano: o topo do Chat não espera o próximo horário.
pub fn no_boot(core: &Arc<Core>, script: &Path) {
    let (c, s) = (core.clone(), script.to_path_buf());
    core.rt.spawn_blocking(move || { atualizar_placar(&c, &s, FAIXAS_TIMEOUT).ok(); });
}

/// Desvio do relógio do placar: só no modo isolado, `MAESTRO_RELOGIO` (ms desde 1970) põe o relógio nesse
/// instante no boot, e ele anda a partir dali (testar as 9h sem esperar as 9h). Fora dele, zero.
pub fn desvio_do_relogio(isolado: bool, env: Option<&str>, agora: i64) -> i64 {
    env.filter(|_| isolado).and_then(|v| v.trim().parse::<i64>().ok()).map_or(0, |t| t - agora)
}

/// Relógio do placar: o real, ou o injetado no modo isolado (`desvio_do_relogio`).
pub fn relogio(isolado: bool) -> i64 {
    static DESVIO: OnceLock<i64> = OnceLock::new();
    let d = *DESVIO.get_or_init(|| desvio_do_relogio(isolado, std::env::var("MAESTRO_RELOGIO").ok().as_deref(), now()));
    now() + d
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::teste::{core_de_teste, PastaTeste};
    use crate::troca::H_MS;
    use std::time::Duration;

    /// 2026-11-09 00:00 UTC, uma segunda.
    const SEG: i64 = 1_794_182_400_000;

    /// Instante `dia` dias depois da segunda 09/11 (UTC), às `h`:`m` UTC.
    fn utc(dia: i64, h: i64, m: i64) -> i64 {
        SEG + dia * DIA_MS + h * H_MS + m * 60_000
    }

    /// Instante às `h`:`m` de Brasília (UTC-3) do dia `dia` contado da segunda 09/11.
    fn brt(dia: i64, h: i64, m: i64) -> i64 {
        utc(dia, h, m) + BRT_MS
    }

    /// Meta Marrom (14/11): a cobrança sai a cada 2h, das 8h às 22h de Brasília, todos os dias.
    #[test]
    fn injecao_sai_a_cada_2h_das_8h_as_22h_de_brasilia_todos_os_dias() {
        assert_eq!(horario_devido(brt(0, 8, 0)), Some(("2026-11-09 08h".into(), 8)), "segunda 8h BRT");
        assert_eq!(horario_devido(brt(0, 9, 59)), Some(("2026-11-09 08h".into(), 8)));
        assert_eq!(horario_devido(brt(0, 10, 0)), Some(("2026-11-09 10h".into(), 10)));
        assert_eq!(horario_devido(brt(2, 15, 30)), Some(("2026-11-11 14h".into(), 14)), "quarta");
        assert_eq!(horario_devido(brt(4, 17, 0)), Some(("2026-11-13 16h".into(), 16)), "sexta depois das 17h também");
        assert_eq!(horario_devido(brt(5, 12, 0)), Some(("2026-11-14 12h".into(), 12)), "sábado");
        assert_eq!(horario_devido(brt(6, 22, 0)), Some(("2026-11-15 22h".into(), 22)), "domingo 22h");
        assert_eq!(horario_devido(brt(6, 23, 59)), Some(("2026-11-15 22h".into(), 22)), "o das 22h vale até a meia-noite");
        // De madrugada, nada: o das 22h de ontem não sai depois da meia-noite.
        assert_eq!(horario_devido(brt(1, 0, 30)), None);
        assert_eq!(horario_devido(brt(1, 7, 59)), None);
    }

    /// Fatia 14: depois de um reinício fora da janela do horário (de madrugada), nada sai; Mac que acordou
    /// atrasado dentro da janela recebe o horário de hoje.
    #[test]
    fn apos_reinicio_fora_da_janela_do_horario_nao_injeta() {
        let pasta = PastaTeste::nova();
        let conn = db::open(&pasta);
        db::set_setting(&conn, INJECAO, "2026-11-12 20h");
        drop(conn);
        let conn = db::open(&pasta);
        assert_eq!(reservar_injecao(&conn, brt(4, 3, 0)), None, "madrugada");
        assert_eq!(db::setting(&conn, INJECAO).as_deref(), Some("2026-11-12 20h"));
        assert_eq!(reservar_injecao(&conn, brt(4, 9, 0)), Some(("2026-11-13 08h".into(), 8)));
        assert_eq!(reservar_injecao(&conn, brt(4, 23, 30)), Some(("2026-11-13 22h".into(), 22)), "pula os perdidos, manda o atual");
    }

    /// O Mac está em WET (Lisboa, UTC+0 em novembro): a conta é em Brasília, não no fuso local.
    #[test]
    fn hora_e_a_de_brasilia_nao_a_do_mac_em_wet() {
        assert_eq!(horario_devido(utc(1, 10, 0)), None, "10h WET = 7h BRT");
        assert_eq!(horario_devido(utc(1, 11, 0)), Some(("2026-11-10 08h".into(), 8)), "11h WET = 8h BRT");
        // Segunda 0h30 UTC ainda é domingo 21h30 em Brasília: o das 20h de domingo.
        assert_eq!(horario_devido(utc(0, 0, 30)), Some(("2026-11-08 20h".into(), 20)));
        // Sábado 04h UTC = sexta 1h BRT: madrugada.
        assert_eq!(horario_devido(utc(5, 4, 0)), None);
    }

    #[test]
    fn reservar_e_idempotente_mesmo_depois_de_reiniciar() {
        let pasta = PastaTeste::nova();
        let conn = db::open(&pasta);
        assert_eq!(reservar_injecao(&conn, brt(0, 7, 0)), None, "antes das 8h");
        assert_eq!(reservar_injecao(&conn, brt(0, 8, 0)), Some(("2026-11-09 08h".into(), 8)));
        assert_eq!(reservar_injecao(&conn, brt(0, 8, 0)), None, "mesmo tick de novo");
        assert_eq!(reservar_injecao(&conn, brt(0, 9, 30)), None, "mais tarde, mesmo horário");
        drop(conn);
        // Reinício: o banco lembra.
        let conn = db::open(&pasta);
        assert_eq!(reservar_injecao(&conn, brt(0, 9, 59)), None);
        assert_eq!(reservar_injecao(&conn, brt(0, 10, 0)), Some(("2026-11-09 10h".into(), 10)));
        assert_eq!(reservar_injecao(&conn, brt(0, 10, 5)), None);
        assert_eq!(reservar_injecao(&conn, brt(1, 8, 1)), Some(("2026-11-10 08h".into(), 8)));
    }

    #[test]
    fn caminho_do_faixas_e_o_da_versao_mais_alta_da_skill() {
        // HOME sem skill nenhuma: o caminho da v3 (o "não encontrado" aponta para ela).
        let p = caminho_faixas("/Users/x", false, None);
        assert_eq!(p, PathBuf::from("/Users/x/.claude/skills/minhas-faixas-uso-ia-v3/scripts/faixas.py"));
        // MAESTRO_FAIXAS só vale no modo isolado.
        assert_eq!(caminho_faixas("/Users/x", false, Some("/tmp/f.py".into())), p);
        assert_eq!(caminho_faixas("/Users/x", true, Some("/tmp/f.py".into())), PathBuf::from("/tmp/f.py"));
        assert_eq!(caminho_faixas("/Users/x", true, Some(" ".into())), p);
    }

    /// Card: a v2 foi trocada pela v3 e o placar quebrou ("faixas.py não encontrado"). O Maestro acha a
    /// versão mais alta que tem o script, comparando como número (v10 > v9), e a próxima troca não quebra.
    #[test]
    fn acha_o_faixas_da_versao_mais_alta_da_skill() {
        let home = PastaTeste::nova();
        let skills = home.join(".claude/skills");
        let com_script = |nome: &str| {
            let d = skills.join(nome).join("scripts");
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("faixas.py"), "print('ok')\n").unwrap();
            d.join("faixas.py")
        };
        let h = home.to_str().unwrap();
        com_script("minhas-faixas-uso-ia-v2");
        let v3 = com_script("minhas-faixas-uso-ia-v3");
        assert_eq!(caminho_faixas(h, false, None), v3);
        // Pasta de versão mais alta sem o script, nome que não é versão e a v1 (sem sufixo) não contam.
        std::fs::create_dir_all(skills.join("minhas-faixas-uso-ia-v4/scripts")).unwrap();
        com_script("minhas-faixas-uso-ia-vx");
        com_script("minhas-faixas-uso-ia-v5-rascunho");
        com_script("minhas-faixas-uso-ia");
        assert_eq!(caminho_faixas(h, false, None), v3);
        // Número, não texto: v10 ganha da v9.
        com_script("minhas-faixas-uso-ia-v9");
        let v10 = com_script("minhas-faixas-uso-ia-v10");
        assert_eq!(caminho_faixas(h, false, None), v10);
        assert_eq!(faixas_mais_recente(&skills), v10);
    }

    #[test]
    fn relogio_injetado_so_no_modo_isolado() {
        assert_eq!(desvio_do_relogio(false, Some("1000"), 5000), 0);
        assert_eq!(desvio_do_relogio(true, Some("1000"), 5000), -4000);
        assert_eq!(desvio_do_relogio(true, Some("x"), 5000), 0);
        assert_eq!(desvio_do_relogio(true, None, 5000), 0);
    }

    const PLACAR_FALSO: &str = "## Meta da semana 2026-W46: 🟣 Roxa — fecha sexta 13/11 17h, restam 2 dia(s) contando hoje\n\n\
| Critério | Agora | Meta da semana | Falta | Cota de HOJE |\n|---|---:|---:|---:|---:|\n\
| Sessões | 45 | 60 | 15 | 8 |\n| Workflows | 4 | 30 | 26 | 13 |\n| Cron jobs | 0 | 5 | 5 | 3 |\n| Mensagens | 900 | 500 | — | ✅ |\n\n\
3 critério(s) abertos. Meta em /x/meta.json.";

    /// `faixas.py` de mentira (Python, como o real: roda com `python3 -I`).
    fn script(pasta: &Path, nome: &str, corpo: &str) -> PathBuf {
        let p = pasta.join(nome);
        std::fs::write(&p, corpo).unwrap();
        p
    }

    fn bom(pasta: &Path) -> PathBuf {
        script(pasta, "faixas_bom.py", &format!("import sys\nassert sys.argv[1:] == ['--meta'], sys.argv\nprint({:?})\n", PLACAR_FALSO))
    }

    #[test]
    fn rodar_faixas_devolve_a_saida_ou_o_motivo() {
        let pasta = PastaTeste::nova();
        let path = std::env::var("PATH").unwrap_or_default();
        assert_eq!(rodar_faixas(&bom(&pasta), &path, Duration::from_secs(20)).unwrap(), PLACAR_FALSO);
        let e = rodar_faixas(&pasta.join("nao-existe.py"), &path, Duration::from_secs(5)).unwrap_err();
        assert!(e.contains("não encontrado"), "{e}");
        let quebrado = script(&pasta, "quebrado.py", "import sys\nsys.exit('Coletor não encontrado em /x')\n");
        let e = rodar_faixas(&quebrado, &path, Duration::from_secs(20)).unwrap_err();
        assert!(e.contains("saiu com 1") && e.contains("Coletor não encontrado"), "{e}");
        let vazio = script(&pasta, "vazio.py", "pass\n");
        assert!(rodar_faixas(&vazio, &path, Duration::from_secs(20)).unwrap_err().contains("não imprimiu"));
        let lento = script(&pasta, "lento.py", "import time\ntime.sleep(30)\n");
        let t0 = Instant::now();
        let e = rodar_faixas(&lento, &path, Duration::from_secs(1)).unwrap_err();
        assert!(e.contains("passou de 1 s"), "{e}");
        assert!(t0.elapsed() < Duration::from_secs(10), "o timeout não segurou");
    }

    fn mensagens_a_orquestradora(core: &Core) -> Vec<String> {
        let conn = core.db.lock().unwrap();
        let orq = db::orquestradora_sid(&conn).unwrap_or_default();
        let mut st = conn.prepare("SELECT text FROM messages WHERE to_sid=?1 AND from_sid='maestro' ORDER BY id").unwrap();
        st.query_map([orq], |r| r.get(0)).unwrap().filter_map(|x| x.ok()).collect()
    }

    /// O tick das 8h roda o script, guarda o placar no Snapshot e manda a cobrança à orquestradora uma vez só.
    #[test]
    fn tick_das_8h_guarda_o_placar_e_avisa_a_orquestradora_uma_vez() {
        let (core, dir) = core_de_teste();
        let s = bom(&dir);
        assert!(core.snapshot()["placar"].is_null(), "sem placar antes da primeira rodada");
        tick(&core, brt(0, 7, 59), &s);
        tick(&core, brt(0, 8, 0), &s);
        assert!(crate::core::teste::esperar(20, || mensagens_a_orquestradora(&core).len() == 1), "a cobrança não chegou");
        let m = &mensagens_a_orquestradora(&core)[0];
        for trecho in ["Cobrança das 8h de Brasília", "meta Marrom", "(5) esgotadas as quatro, melhorias internas reais", "Workflows | 4 | 30 | 26 | 13",
                       "(1) cards abertos do Maestro", "(2) tasks do Patrick no Taskdex", "só leitura", "(3) suportes em aberto",
                       "(4) débitos já registrados", "só para contar", "avise o Patrick uma vez"] {
            assert!(m.contains(trecho), "mensagem sem \"{trecho}\": {m}");
        }
        assert!(m.contains(crate::prompts::AUTORIZACAO_WORKFLOW), "fatia 20: a cobrança leva a autorização do workflow: {m}");
        assert!(mensagem(15, Err("sem python")).contains(crate::prompts::AUTORIZACAO_WORKFLOW), "também quando o placar não sai");
        let p = core.snapshot()["placar"].clone();
        assert_eq!(p["texto"], PLACAR_FALSO);
        assert!(p["ts"].as_i64().unwrap() > 0 && p["erro"].is_null(), "{p}");
        // Ticks seguidos (e o das 9h30) não repetem; o das 10h sai.
        tick(&core, brt(0, 8, 0), &s);
        tick(&core, brt(0, 9, 30), &s);
        tick(&core, brt(0, 10, 0), &s);
        assert!(crate::core::teste::esperar(20, || mensagens_a_orquestradora(&core).len() == 2));
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(mensagens_a_orquestradora(&core).len(), 2);
        assert!(mensagens_a_orquestradora(&core)[1].starts_with("Cobrança das 10h de Brasília"));
        let ev: i64 = core.db.lock().unwrap().query_row("SELECT count(*) FROM events WHERE kind='placar'", [], |r| r.get(0)).unwrap();
        assert_eq!(ev, 2);
        // Madrugada: nada.
        tick(&core, brt(1, 3, 0), &s);
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(mensagens_a_orquestradora(&core).len(), 2);
        crate::core::teste::encerrar(&core);
    }

    /// O prompt da agenda id=2 como a migração dos pausados (fatia 07) o gravou no banco real em 11/11.
    const PROMPT_AGENDA_2_DE_11_11: &str = "Pedido diário da agenda \"Trabalho do dia\": montar e priorizar a fila de hoje do Patrick, só com o que é DELE.\n\n\
0. Antes de tudo, leia o ledger com listar_cards.\n\
4. A pergunta q82 ficou sem resposta na pausa.\n\
5. Opcional, uma vez por dia e sem virar trabalho: python3 -I ~/.claude/skills/minhas-faixas-uso-ia/scripts/faixas.py --meta, só como placar.\n\
6. Ao terminar a triagem, feche este pedido com concluir_pedido.";

    fn agenda(conn: &Connection, id: i64, prompt: &str) {
        conn.execute(
            "INSERT INTO schedules(id,title,prompt,cwd,taskdex,days,time,enabled,next_at,created_at)
             VALUES(?1,'Trabalho do dia (cards atribuídos ao Patrick)',?2,'/h','',62,'12:00',1,1794484800000,1)",
            rusqlite::params![id, prompt],
        )
        .unwrap();
    }

    fn prompt_da_agenda(conn: &Connection, id: i64) -> String {
        conn.query_row("SELECT prompt FROM schedules WHERE id=?1", [id], |r| r.get(0)).unwrap()
    }

    /// A agenda id=2 do banco real manda a orquestradora rodar o faixas.py da skill v1 (apagada) "sem virar
    /// trabalho", no mesmo minuto da cobrança das 9h. O ajuste troca só essa linha pela regra da cobrança do
    /// core, mantém o resto da agenda (horário, dias, ligada) e roda uma vez só.
    #[test]
    fn ajuste_tira_o_faixas_v1_da_agenda_2_uma_vez_so() {
        let pasta = PastaTeste::nova();
        let conn = db::open(&pasta);
        conn.execute("DELETE FROM settings WHERE key=?1", [AJUSTE_AGENDAS]).unwrap();
        agenda(&conn, 2, PROMPT_AGENDA_2_DE_11_11);
        agenda(&conn, 7, "Outra agenda sem placar.");
        ajustar_agendas(&conn);
        let p = prompt_da_agenda(&conn, 2);
        assert!(!p.contains("minhas-faixas-uso-ia/") && !p.contains("sem virar trabalho") && !p.contains("--meta"), "{p}");
        assert!(p.contains(&format!("\n5. {LINHA_DA_AGENDA}\n")), "{p}");
        for fica in ["0. Antes de tudo, leia o ledger com listar_cards.", "4. A pergunta q82", "6. Ao terminar a triagem"] {
            assert!(p.contains(fica), "a agenda perdeu \"{fica}\": {p}");
        }
        assert_eq!(prompt_da_agenda(&conn, 7), "Outra agenda sem placar.");
        let (days, time, enabled): (i64, String, i64) =
            conn.query_row("SELECT days,time,enabled FROM schedules WHERE id=2", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((days, time.as_str(), enabled), (62, "12:00", 1), "a triagem do dia continua");
        let ev = |c: &Connection| -> i64 {
            c.query_row("SELECT count(*) FROM events WHERE kind='placar' AND text LIKE '%agenda #2%'", [], |r| r.get(0)).unwrap()
        };
        assert_eq!(ev(&conn), 1);
        // Segunda vez (ou um reinício): nada muda, nem se o Patrick voltar a escrever a linha à mão.
        conn.execute("UPDATE schedules SET prompt=?1 WHERE id=2", [PROMPT_AGENDA_2_DE_11_11]).unwrap();
        drop(conn);
        let conn = db::open(&pasta);
        assert_eq!(prompt_da_agenda(&conn, 2), PROMPT_AGENDA_2_DE_11_11);
        assert_eq!(ev(&conn), 1);
    }

    /// O `db::open` (boot do app) aplica o ajuste antes de as agendas dispararem: nenhum prompt de agenda gravado
    /// fica com o caminho da skill v1.
    #[test]
    fn boot_deixa_nenhuma_agenda_com_o_caminho_v1() {
        let pasta = PastaTeste::nova();
        let conn = db::open(&pasta);
        conn.execute("DELETE FROM settings WHERE key=?1", [AJUSTE_AGENDAS]).unwrap();
        agenda(&conn, 2, PROMPT_AGENDA_2_DE_11_11);
        agenda(&conn, 9, "1. Rode python3 -I ~/.claude/skills/minhas-faixas-uso-ia/scripts/faixas.py --meta");
        drop(conn);
        let conn = db::open(&pasta);
        let n: i64 = conn
            .query_row("SELECT count(*) FROM schedules WHERE prompt LIKE '%minhas-faixas-uso-ia/%' OR prompt LIKE '%sem virar trabalho%'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        assert_eq!(prompt_da_agenda(&conn, 9), format!("1. {LINHA_DA_AGENDA}"));
        assert_eq!(db::setting(&conn, AJUSTE_AGENDAS).as_deref(), Some("1"));
    }

    /// A cobrança das 9h cai no mesmo minuto da agenda "Trabalho do dia" (12:00 WET = 9h BRT). As duas mensagens
    /// chegam à mesma orquestradora, uma depois da outra: a cobrança manda ler o ledger antes de criar card e
    /// não duplicar o que a triagem da agenda já trouxe.
    #[test]
    fn cobranca_nao_duplica_o_que_a_agenda_do_dia_ja_trouxe() {
        let m = mensagem(9, Ok(PLACAR_FALSO));
        for trecho in ["leia o ledger (listar_cards)", "pedido do dia da agenda \"Trabalho do dia\"", "não vira card de novo"] {
            assert!(m.contains(trecho), "cobrança sem \"{trecho}\": {m}");
        }
        assert!(LINHA_DA_AGENDA.contains("não rode o faixas.py nem o coletor") && LINHA_DA_AGENDA.contains("não viram card de novo"));
    }

    /// Falha do faixas.py vira aviso na Atividade: o último placar bom fica, o erro aparece, a cobrança sai
    /// sem números e nada cai.
    #[test]
    fn falha_do_faixas_vira_aviso_sem_derrubar_nada() {
        let (core, dir) = core_de_teste();
        atualizar_placar(&core, &bom(&dir), Duration::from_secs(20)).unwrap();
        let quebrado = script(&dir, "quebrado.py", "raise SystemExit('Coletor não encontrado em /x')\n");
        injetar(&core, "2026-11-09 15h", 15, &quebrado, Duration::from_secs(20));
        let p = core.snapshot()["placar"].clone();
        assert_eq!(p["texto"], PLACAR_FALSO, "o placar bom de antes continua");
        assert!(p["erro"].as_str().unwrap().contains("Coletor não encontrado"), "{p}");
        let aviso: String = core.db.lock().unwrap().query_row(
            "SELECT text FROM events WHERE kind='aviso' ORDER BY id DESC LIMIT 1", [], |r| r.get(0)).unwrap();
        assert!(aviso.contains("placar de uso de IA não atualizou") && aviso.contains("Coletor não encontrado"), "{aviso}");
        let m = mensagens_a_orquestradora(&core);
        assert_eq!(m.len(), 1);
        assert!(m[0].contains("O placar não saiu agora") && m[0].contains("não estime números") && !m[0].contains("Workflows | 4"), "{}", m[0]);
        // Sem script nenhum (caminho errado), também só aviso.
        assert!(atualizar_placar(&core, &dir.join("nao-existe.py"), Duration::from_secs(5)).is_err());
        crate::core::teste::encerrar(&core);
    }

    #[test]
    fn cobranca_destaca_as_tarefas_internas_quando_faltam() {
        let com = "| Critério | Agora | Meta da semana | Falta | Cota de HOJE |\n|---|---:|---:|---:|---:|\n| Trf Op. | 78 | 38 | — | ✅ |\n| Trf Int. | 49 | 69 | 20 | 10 |";
        let m = mensagem(9, Ok(com));
        assert!(m.contains("FOCO DO PATRICK: faltam 20 tarefas internas na semana (cota de hoje: 10)"), "{m}");
        assert!(m.contains("TAREFAS INTERNAS"));
        let batida = com.replace("| 49 | 69 | 20 | 10 |", "| 70 | 69 | — | ✅ |");
        assert!(!mensagem(15, Ok(&batida)).contains("FOCO DO PATRICK"));
        assert!(!mensagem(15, Err("timeout")).contains("FOCO DO PATRICK"));
        assert!(crate::prompts::orquestradora("orq", "/tmp/o", 5, 15).contains("TAREFAS INTERNAS"));
    }

    /// Pedido do Patrick (16/11): do código da semana, 60% sistema e 40% agente. Com o agente abaixo de 40%, a
    /// cobrança diz a proporção e quantas linhas de agente faltam com o sistema de agora.
    #[test]
    fn cobranca_destaca_o_codigo_de_agente_abaixo_de_40_por_cento() {
        let com = "| Critério | Agora | Meta | Falta | Cota |\n|---|---:|---:|---:|---:|\n| Código sist. | 14.392 | 18.723 | 4.331 | 1.083 |\n| Código agentes | 885 | 7.441 | 6.556 | 1.639 |";
        assert_eq!(proporcao_de_codigo(com), Some((14392, 885)));
        let m = mensagem(9, Ok(com));
        // 885 / 15.277 = 5,8%; para 40% com 14.392 de sistema: 9.595 de agente, faltam 8.710.
        assert!(m.contains("FOCO 60/40: o código de agente está em 6% (885 de 15277 linhas)"), "{m}");
        assert!(m.contains("faltam 8710 linhas de agente"), "{m}");
        assert!(m.contains("CÓDIGO 60/40"));
        let batida = com.replace("| 885 |", "| 9.600 |");
        assert!(!mensagem(9, Ok(&batida)).contains("FOCO 60/40"));
        let sem_codigo = com.replace("| 14.392 |", "| 0 |").replace("| 885 |", "| 0 |");
        assert!(!mensagem(9, Ok(&sem_codigo)).contains("FOCO 60/40"), "sem código na semana, nada a cobrar");
        assert!(!mensagem(9, Err("timeout")).contains("FOCO 60/40"));
        assert!(crate::prompts::orquestradora("orq", "/tmp/o", 5, 15).contains("CÓDIGO 60/40"));
    }
}
