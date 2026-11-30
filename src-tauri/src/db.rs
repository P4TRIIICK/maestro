use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::Path;

pub fn open(dir: &Path) -> Connection {
    std::fs::create_dir_all(dir).ok();
    // Só o Patrick lê a pasta do Maestro (banco, tokens, configurações de sessão).
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).ok();
        for f in ["maestro.db", "maestro.db-wal", "maestro.db-shm", "token"] {
            std::fs::set_permissions(dir.join(f), std::fs::Permissions::from_mode(0o600)).ok();
        }
    }
    let conn = Connection::open(dir.join("maestro.db")).expect("abrir maestro.db");
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS tasks(
            id TEXT PRIMARY KEY, title TEXT, prompt TEXT, cwd TEXT, status TEXT,
            created_at INTEGER, finished_at INTEGER, summary TEXT, chief TEXT);
        CREATE TABLE IF NOT EXISTS sessions(
            id TEXT PRIMARY KEY, task_id TEXT, name TEXT, role TEXT, cwd TEXT, status TEXT,
            parent TEXT, created_at INTEGER, ended_at INTEGER, transcript TEXT,
            tokens_in INTEGER DEFAULT 0, tokens_out INTEGER DEFAULT 0, tokens_cache INTEGER DEFAULT 0);
        CREATE TABLE IF NOT EXISTS messages(
            id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER, task_id TEXT, from_sid TEXT,
            to_sid TEXT, text TEXT, delivered_at INTEGER);
        CREATE TABLE IF NOT EXISTS questions(
            id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER, task_id TEXT, sid TEXT, kind TEXT,
            question TEXT, answer TEXT, answered_at INTEGER);
        CREATE TABLE IF NOT EXISTS switches(
            id INTEGER PRIMARY KEY AUTOINCREMENT, limit_at INTEGER, switched_at INTEGER,
            resumed_at INTEGER, trigger_sid TEXT, origin TEXT, ok INTEGER, account TEXT, detail TEXT);
        DROP TABLE IF EXISTS devices;
        CREATE TABLE IF NOT EXISTS events(
            id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER, kind TEXT, task_id TEXT, sid TEXT, text TEXT);",
    )
    .expect("criar schema");
    // Migrações aditivas (ignoram erro se a coluna já existe).
    for sql in [
        "ALTER TABLE tasks ADD COLUMN taskdex_url TEXT",
        "ALTER TABLE sessions ADD COLUMN ctx INTEGER DEFAULT 0",
        "ALTER TABLE sessions ADD COLUMN card_id INTEGER",
        "ALTER TABLE questions ADD COLUMN meta TEXT",
        "ALTER TABLE tasks ADD COLUMN personal INTEGER DEFAULT 0",
        "ALTER TABLE sessions ADD COLUMN lote_id INTEGER",
    ] {
        conn.execute(sql, []).ok();
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS cards(
            id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT, title TEXT, description TEXT, criteria TEXT,
            status TEXT, assignee TEXT, reviewer TEXT, created_by TEXT, created_at INTEGER, updated_at INTEGER,
            done_at INTEGER, taskdex_synced INTEGER DEFAULT 0);
        CREATE TABLE IF NOT EXISTS card_notes(
            id INTEGER PRIMARY KEY AUTOINCREMENT, card_id INTEGER, ts INTEGER, sid TEXT, kind TEXT, text TEXT);
        CREATE TABLE IF NOT EXISTS mcps(
            name TEXT PRIMARY KEY, url TEXT, header TEXT, secret TEXT, enabled INTEGER DEFAULT 1);
        CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT);
        CREATE TABLE IF NOT EXISTS slack_threads(
            id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT, sid TEXT, channel TEXT, label TEXT, thread_ts TEXT,
            last_seen_ts TEXT, waiting INTEGER, created_at INTEGER, last_reply_at INTEGER, link TEXT);
        CREATE TABLE IF NOT EXISTS slack_msgs(
            id INTEGER PRIMARY KEY AUTOINCREMENT, thread_id INTEGER, ts TEXT, ts_ms INTEGER, user_name TEXT, text TEXT, direction TEXT);
        CREATE TABLE IF NOT EXISTS schedules(
            id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT, prompt TEXT, cwd TEXT, taskdex TEXT, days INTEGER, time TEXT,
            enabled INTEGER DEFAULT 1, next_at INTEGER, last_at INTEGER, last_task TEXT, created_at INTEGER);
        CREATE TABLE IF NOT EXISTS licoes(
            id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER, origem TEXT, peso TEXT, card_id INTEGER,
            pedido_id INTEGER, lote_id INTEGER, pasta TEXT, texto TEXT, origem_ref TEXT UNIQUE, sid TEXT);",
    )
    .ok();
    // Segundo laço: colunas de tabelas criadas logo acima. No primeiro laço o ALTER de `cards`
    // falhava em banco vazio, porque a tabela ainda não existia (buraco B4).
    for sql in [
        "ALTER TABLE cards ADD COLUMN delivered_by TEXT",
        // Pedido e card-filho moram em `cards`: tipo 'pedido' | 'card'.
        "ALTER TABLE cards ADD COLUMN tipo TEXT DEFAULT 'card'",
        "ALTER TABLE cards ADD COLUMN pai_id INTEGER",
        "ALTER TABLE cards ADD COLUMN lote_id INTEGER",
        "ALTER TABLE cards ADD COLUMN pasta TEXT",
        "ALTER TABLE cards ADD COLUMN pessoal INTEGER DEFAULT 0",
        "ALTER TABLE cards ADD COLUMN taskdex_url TEXT",
        "ALTER TABLE cards ADD COLUMN origem TEXT",
        "ALTER TABLE cards ADD COLUMN origem_ref TEXT",
        "ALTER TABLE cards ADD COLUMN agenda_id INTEGER",
        // Excluir só arquiva: NULL | 'cancelado' | 'arquivado' | 'consolidado' (). Nada é apagado.
        "ALTER TABLE cards ADD COLUMN arquivado TEXT",
        "ALTER TABLE cards ADD COLUMN taskdex_dia TEXT",
        //: o resumo leigo do parecer em uma linha (LLM), na própria nota do parecer; NULL = a mesa mostra o veredito.
        "ALTER TABLE card_notes ADD COLUMN resumo TEXT",
    ] {
        conn.execute(sql, []).ok();
    }
    conn.execute_batch(
        "CREATE INDEX IF NOT EXISTS cards_pai_id ON cards(pai_id);
        CREATE INDEX IF NOT EXISTS cards_lote_id ON cards(lote_id);
        CREATE INDEX IF NOT EXISTS card_notes_card_id ON card_notes(card_id);
        CREATE UNIQUE INDEX IF NOT EXISTS pedido_agenda_aberto ON cards(agenda_id)
            WHERE tipo='pedido' AND agenda_id IS NOT NULL AND status='aberto' AND arquivado IS NULL;",
    )
    .ok();
    migracao_v2(&conn, dir);
    // Depois da migração (para o backup dela ser o banco de antes de qualquer ALTER), mas sempre: se o
    // backup falhou, o binário V2 ainda lê `cadeira` no quadro, no lote e no Snapshot (§7.1: só o
    // `abrir_lote` fica recusado). Sem as colunas, o `vigiar_lote` via o lote vazio e o fechava.
    esquema_v2(&conn);
    // Fatia 14 (ADR 006): equipes por pedido. A transição do lote aberto roda uma vez, com backup antes; o
    // esquema (sempre) deixa o binário de pé mesmo se o backup falhou. Aí o `abrir_lote` fica recusado e o lote
    // aberto fica parado (ainda é o lote único) até um boot com backup transicionar; a retomada das sessões
    // dele fica guardada para esse boot (`guardar_retomada_do_lote_parado`).
    migracao_equipes(&conn, dir);
    esquema_equipes(&conn);
    esquema_risco(&conn);
    esquema_muda_comportamento(&conn);
    esquema_bloqueio(&conn);
    esquema_aprendizado(&conn);
    guardar_retomada_do_lote_parado(&conn);
    garantir_sentinelas(&conn, dir);
    // Fatia 19: a daily do dia (aba Daily).
    crate::daily::esquema(&conn);
    // Fatia 13: antes de as agendas dispararem, nenhuma manda agente rodar o faixas.py (o placar é do core).
    crate::placar::ajustar_agendas(&conn);
    // Sessões vivas não sobrevivem a reinício do app: anota quais eram para o Core retomar com o mesmo histórico.
    // Só trabalhador ou revisor de lote ainda aberto; a orquestradora volta pelo `garantir_orquestradora`
    // e chefe de tarefa antiga não é mais retomado. De cadeira, só o assento cuja sessão sentada tem card em
    // Fazendo no lote aberto, mais a revisora sentada com parecer pendente: card do lote aberto, de uma
    // cadeira do rig dela, em Revisão sem parecer depois da última entrega, e o QA sentado com card do rig dele
    // na etapa QA (ADR 008) (proposta V2 §3; o pedido de parecer
    // só mora em memória, e depois do boot o card pendente vai a ela de novo). O rig de cada cadeira vem do
    // catálogo vigente do disco. A vida é sob demanda, e as outras voltam pelo `vigiar_lote` (com o
    // `assentos.sid` como `resume_id`) ou por uma mensagem, quando chegar trabalho.
    let rig = crate::rig::vigente_no_disco(dir);
    // Equipes (fatia 14): o lote de cada pedido aberto (`lotes`), e a revisora de cada equipe (o assento dela
    // tem a equipe = o lote = o pedido) só com parecer pendente de um card do lote dela, do rig dela.
    let candidatas: Vec<(String, bool, Option<String>, Option<i64>, String)> = conn
        .prepare("SELECT s.id || ':' || s.status,
                         s.cadeira IS NULL OR (
                           EXISTS (SELECT 1 FROM assentos a WHERE a.sid=s.id)
                           AND EXISTS (SELECT 1 FROM cards c WHERE c.id=s.card_id AND c.assignee=s.id AND c.status='fazendo'
                                         AND c.arquivado IS NULL AND c.lote_id=s.lote_id)),
                         CASE WHEN s.role IN ('revisor','qa') AND EXISTS (SELECT 1 FROM assentos a WHERE a.sid=s.id AND a.cadeira=s.cadeira AND a.equipe=s.lote_id)
                              THEN s.cadeira END,
                         s.lote_id, s.role
                  FROM sessions s JOIN tasks t ON t.id=s.task_id
                  WHERE s.status!='encerrada' AND t.status='rodando' AND s.role!='orquestradora'
                    AND s.lote_id IS NOT NULL
                    AND s.lote_id IN (SELECT pedido FROM lotes WHERE fechado_em IS NULL)
                    AND NOT EXISTS (SELECT 1 FROM cards c WHERE c.id=s.card_id AND c.status='feito')
                  ORDER BY s.created_at")
        .and_then(|mut st| st.query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? == 1, r.get(2)?, r.get(3)?, r.get(4)?))).map(|it| it.filter_map(|x| x.ok()).collect()))
        .unwrap_or_default();
    // Por papel (ADR 008): a revisora espera o card em Revisão sem parecer depois da última entrega; o QA, o card
    // na etapa QA (o "passa" do revisor é o último parecer depois da entrega, `ETAPA_SQL`).
    let pendentes: Vec<(String, i64, String)> = conn
        .prepare(&format!("SELECT c.cadeira, c.lote_id, CASE WHEN {etapa}='qa' THEN 'qa' ELSE 'revisor' END FROM cards c
                  WHERE c.lote_id IN (SELECT pedido FROM lotes WHERE fechado_em IS NULL)
                    AND c.status='revisao' AND c.arquivado IS NULL AND c.cadeira IS NOT NULL
                    AND ({etapa}='qa' OR NOT EXISTS (SELECT 1 FROM card_notes p WHERE p.card_id=c.id
                          AND p.kind IN ('parecer_passa','parecer_nao_passa')
                          AND p.id>(SELECT COALESCE(MAX(e.id),0) FROM card_notes e WHERE e.card_id=c.id AND e.kind='entrega')))",
            etapa = crate::board::ETAPA_SQL))
        .and_then(|mut st| st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map(|it| it.filter_map(|x| x.ok()).collect()))
        .unwrap_or_default();
    let com_parecer_pendente = |cadeira: &str, lote: Option<i64>, papel: &str| rig.rig_da(cadeira)
        .is_some_and(|r| pendentes.iter().any(|(c, l, p)| Some(*l) == lote && p == papel && rig.rig_da(c).is_some_and(|x| x.nome == r.nome)));
    let vivas: Vec<String> = candidatas.into_iter()
        .filter(|(_, por_card, cadeira, lote, papel)| *por_card || cadeira.as_deref().is_some_and(|r| com_parecer_pendente(r, *lote, papel)))
        .map(|(v, _, _, _, _)| v).collect();
    // Sempre regrava: uma chave antiga (ex.: a da pausa de 10/11, com o chefe) não pode sobreviver ao boot.
    if vivas.is_empty() {
        conn.execute("DELETE FROM settings WHERE key='retomar_no_boot'", []).ok();
    } else {
        set_setting(&conn, "retomar_no_boot", &vivas.join(","));
    }
    conn.execute(
        "UPDATE sessions SET status='encerrada', ended_at=?1 WHERE status NOT IN ('encerrada')",
        params![now()],
    )
    .ok();
    conn.execute(
        "UPDATE tasks SET status='interrompida', finished_at=?1 WHERE status IN ('rodando','na_fila') AND id NOT LIKE 'orquestradora%'",
        params![now()],
    )
    .ok();
    conn
}

/// Migração única da V1 instalada para a V2 (proposta V2 §7), guardada por `settings.migracao_v2`:
/// 1. backup `VACUUM INTO <dir>/backup/maestro-pre-v2-<ts>.db` antes de qualquer ALTER. Se falhar, aborta
///    sem backfill e grava `migracao_v2_erro` (o `abrir_lote` fica recusado com o motivo); o `open` aplica
///    os ALTERs aditivos mesmo assim, para o resto do binário V2 seguir de pé;
/// 2. ALTERs aditivos (`esquema_v2`);
/// 3. backfill numa transação, que grava `migracao_v2=1` no fim: card vai para a cadeira padrão do modo no
///    catálogo vigente do disco (pessoal = `cards.pessoal` ou task pessoal da V1, que passa a `pessoal=1`); a lição herda a cadeira
///    do card; a sessão da V1 fica sem cadeira. Com o rig por sistema (ADR 005), a padrão é a `dev-dados` e a
///    `dev-pessoal`, e o esquema já traz `cards.depende_de`;
/// 4. a 1ª mensagem pós-instalação (`migracao_v2_aviso`, que o Core manda à orquestradora no boot): os cards
///    abertos com uma cadeira sugerida, para ela reendereçar com `reenderecar_card`.
pub fn migracao_v2(conn: &Connection, dir: &Path) {
    if setting(conn, "migracao_v2").as_deref() == Some("1") {
        return;
    }
    let falhou = |m: String| {
        set_setting(conn, "migracao_v2_erro", &m);
        event(conn, "migracao_v2", Some(ORQ), None, &format!("migração para a V2 abortada: {m}"));
    };
    let backup = match backup_pre_v2(conn, dir) {
        Ok(b) => b,
        Err(e) => return falhou(format!("o backup antes da migração falhou: {e}")),
    };
    esquema_v2(conn);
    let rig = crate::rig::vigente_no_disco(dir);
    let padrao = |pessoal: bool| rig.padrao(pessoal).map(|c| c.nome.clone());
    let r = (|| -> rusqlite::Result<()> {
        let tx = conn.unchecked_transaction()?;
        // Card de task pessoal da V1 (antes de `cards.pessoal` existir) também é do modo pessoal: marca o card
        // como pessoal, senão a cadeira pessoal não o serve e a regra dos cards abertos recusa todo rig.yaml.
        tx.execute(
            "UPDATE cards SET pessoal=1
                WHERE COALESCE(tipo,'card')='card' AND cadeira IS NULL AND COALESCE(pessoal,0)=0
                  AND EXISTS(SELECT 1 FROM tasks t WHERE t.id=cards.task_id AND t.personal=1)",
            [],
        )?;
        tx.execute(
            "UPDATE cards SET cadeira = CASE WHEN COALESCE(pessoal,0)=1 THEN ?1 ELSE ?2 END
                WHERE COALESCE(tipo,'card')='card' AND cadeira IS NULL",
            params![padrao(true), padrao(false)],
        )?;
        tx.execute_batch(
            "UPDATE licoes SET cadeira = (SELECT c.cadeira FROM cards c WHERE c.id=licoes.card_id)
                WHERE cadeira IS NULL AND card_id IS NOT NULL;
            DELETE FROM settings WHERE key='migracao_v2_erro';
            INSERT INTO settings(key,value) VALUES('migracao_v2','1') ON CONFLICT(key) DO UPDATE SET value='1';",
        )?;
        if let Some(aviso) = aviso_pos_instalacao(&tx, &rig) {
            set_setting(&tx, "migracao_v2_aviso", &aviso);
        }
        tx.commit()
    })();
    match r {
        Ok(()) => event(conn, "migracao_v2", Some(ORQ), None, &format!("banco migrado para a V2; backup em {}", backup.display())),
        Err(e) => falhou(format!("o backfill da migração falhou: {e}")),
    }
}

/// Termos de cada sistema para sugerir o rig de um card (só uma sugestão: quem decide é a orquestradora, com
/// `reenderecar_card`).
const TERMOS_DOS_RIGS: [(&str, &[&str]); 3] = [
    ("gcp", &["gcp", "bigquery", "cf", "cloud function", "cloud run", "cloud scheduler", "scheduled query", "google cloud"]),
    ("aws", &["aws", "lambda", "athena", "glue", "step function", "s3", "sirius"]),
    ("dados", &["dados", "notebook"]),
];

/// Quantas vezes o termo aparece como palavra inteira (sem letra, número ou "_" colado dos lados: o
/// `dados_client.py` de uma Cloud Function não é citação da plataforma de dados).
fn citacoes(texto: &str, termo: &str) -> usize {
    let cola = |c: char| c.is_alphanumeric() || c == '_';
    texto.match_indices(termo).filter(|(i, _)| {
        let antes = texto[..*i].chars().next_back();
        let depois = texto[i + termo.len()..].chars().next();
        !antes.is_some_and(cola) && !depois.is_some_and(cola)
    }).count()
}

/// Os sistemas (rigs) citados no card, em ordem alfabética.
pub fn sistemas_citados(titulo: &str, descricao: &str) -> Vec<&'static str> {
    let (t, d) = (titulo.to_lowercase(), descricao.to_lowercase());
    let mut v: Vec<&'static str> = TERMOS_DOS_RIGS.iter()
        .filter(|(_, termos)| termos.iter().any(|x| citacoes(&t, x) + citacoes(&d, x) > 0)).map(|(r, _)| *r).collect();
    v.sort();
    v
}

/// Card só de leitura (investigar, conferir, "só leitura"): não entra na fila de escrita do rig (refinamento:
/// só escrita trava), vai ao pesquisador.
fn so_leitura(titulo: &str, descricao: &str) -> bool {
    let (t, d) = (titulo.trim().to_lowercase(), descricao.to_lowercase());
    ["investigar", "conferir", "diagnosticar", "levantar"].iter().any(|v| t.starts_with(v)) || d.contains("só leitura")
}

/// Cadeira sugerida para um card aberto na instalação: a que escreve no rig do sistema mais citado (o título
/// vale 3 vezes a descrição), ou a padrão do modo. Empate com o rig da padrão fica na padrão. Card só de
/// leitura vai ao pesquisador desse rig.
pub fn cadeira_sugerida(rig: &crate::rig::Rig, titulo: &str, descricao: &str, pessoal: bool) -> Option<String> {
    let padrao = rig.padrao(pessoal).map(|c| c.nome.clone());
    if pessoal {
        return padrao;
    }
    let (t, d) = (titulo.to_lowercase(), descricao.to_lowercase());
    let nota = |termos: &[&str]| termos.iter().map(|x| 3 * citacoes(&t, x) + citacoes(&d, x)).sum::<usize>();
    let do_padrao = padrao.as_deref().and_then(|p| rig.rig_da(p)).map(|r| r.nome.clone());
    let escreve_em = |r: &str| rig.cadeiras().find(|(x, c)| x.nome == r && x.modo == "acme" && c.escreve).map(|(_, c)| c.nome.clone());
    let mut melhor: Option<(usize, &str)> = None;
    for (r, termos) in TERMOS_DOS_RIGS.iter() {
        let n = nota(termos);
        let ganha = match melhor {
            None => n > 0,
            Some((m, _)) => n > m || (n == m && do_padrao.as_deref() == Some(*r)),
        };
        if ganha && escreve_em(r).is_some() {
            melhor = Some((n, r));
        }
    }
    let rig_nome = melhor.map(|(_, r)| r.to_string()).or(do_padrao);
    if so_leitura(titulo, descricao) {
        if let Some(l) = rig_nome.as_deref().and_then(|r| rig.leitoras_do_rig(r).first().map(|c| c.nome.clone())) {
            return Some(l);
        }
    }
    melhor.and_then(|(_, r)| escreve_em(r)).or(padrao)
}

/// Texto da 1ª mensagem pós-instalação: os cards abertos (não feitos, não arquivados) com a cadeira em que
/// ficaram e a sugerida. None sem card aberto.
fn aviso_pos_instalacao(conn: &Connection, rig: &crate::rig::Rig) -> Option<String> {
    let abertos: Vec<(i64, String, String, Option<String>, bool, Option<i64>)> = conn
        .prepare("SELECT id, COALESCE(title,''), COALESCE(description,''), cadeira, COALESCE(pessoal,0)=1, lote_id
                  FROM cards WHERE COALESCE(tipo,'card')='card' AND arquivado IS NULL AND COALESCE(status,'')!='feito' ORDER BY id")
        .and_then(|mut st| st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
            .map(|it| it.filter_map(|x| x.ok()).collect()))
        .ok()?;
    if abertos.is_empty() {
        return None;
    }
    let linhas: Vec<String> = abertos.iter().map(|(id, titulo, descricao, cadeira, pessoal, lote)| {
        let agora = cadeira.as_deref().unwrap_or("-");
        let sugerida = cadeira_sugerida(rig, titulo, descricao, *pessoal).unwrap_or_else(|| agora.to_string());
        let lote = lote.map(|n| format!(", no lote {n}")).unwrap_or_default();
        let citados = if *pessoal { vec![] } else { sistemas_citados(titulo, descricao) };
        let titulo = if titulo.chars().count() > 80 { format!("{}…", titulo.chars().take(79).collect::<String>()) } else { titulo.clone() };
        if sugerida == agora && citados.len() > 1 {
            format!("#{id} \"{titulo}\": {agora} (cita {}: confira; se escreve em mais de um, um card por sistema com depende_de){lote}", citados.join(" e "))
        } else if sugerida == agora {
            format!("#{id} \"{titulo}\": {agora} (fica){lote}")
        } else {
            format!("#{id} \"{titulo}\": {agora} → sugerida {sugerida}{lote}")
        }
    }).collect();
    Some(format!(
        "O Maestro foi instalado com o rig por sistema (rigs comando, dados, gcp, aws e pessoal; cada rig com a sua dev, pesquisador e revisora). \
         Os {} cards abertos foram para a cadeira padrão do modo. Sugestão de cadeira de cada um, pelo sistema mais citado no card (confira; \
         reendereçe com reenderecar_card os que escrevem em outro sistema e, quando um pedido toca dois sistemas, ligue o segundo ao \
         primeiro com depende_de):\n{}",
        abertos.len(), linhas.join("\n")))
}

/// Fatia 17 (ADR 007), aditivo e idempotente: `cards.risco` ('normal' | 'alto') e `cards.risco_motivo`. Sem
/// backfill: o card que já existe fica com NULL (legado), segue o fluxo antigo e vai à mesa; nenhum status muda.
fn esquema_risco(conn: &Connection) {
    for sql in ["ALTER TABLE cards ADD COLUMN risco TEXT", "ALTER TABLE cards ADD COLUMN risco_motivo TEXT"] {
        conn.execute(sql, []).ok();
    }
}

/// Revisor e QA separados (fatia 02, ADR 008), aditivo e idempotente: `cards.muda_comportamento` (0/1). Sem
/// backfill: o card que já existe fica com NULL (legado) e segue o fluxo antigo (sem QA); nenhum status muda.
fn esquema_muda_comportamento(conn: &Connection) {
    if !tem_coluna(conn, "cards", "muda_comportamento") {
        conn.execute("ALTER TABLE cards ADD COLUMN muda_comportamento INTEGER", []).ok();
    }
}

///, aditivo e idempotente: `cards.bloqueio`, a nota de quem devolveu o card de Fazendo para A fazer por
/// estar travado (à espera de algo de fora). Card com bloqueio fica fora da fila da cadeira até ser solto.
fn esquema_bloqueio(conn: &Connection) {
    if !tem_coluna(conn, "cards", "bloqueio") {
        conn.execute("ALTER TABLE cards ADD COLUMN bloqueio TEXT", []).ok();
    }
}

/// Fatia 18 (aprendizado sozinho), idempotente: `slack_threads.licao_gerada` (uma lição por conversa) e
/// `licoes.pessoal`, o modo da lição sem card (a do Slack: o modo da sessão que mandou). A de card segue com o
/// modo do card.
fn esquema_aprendizado(conn: &Connection) {
    // Pedido: `slack_msgs.na_raiz` marca a mensagem recebida na raiz da DM (fora da thread da conversa).
    for (tabela, col) in [("slack_threads", "licao_gerada INTEGER DEFAULT 0"), ("licoes", "pessoal INTEGER"), ("slack_msgs", "na_raiz INTEGER DEFAULT 0")] {
        if !tem_coluna(conn, tabela, col.split(' ').next().unwrap_or_default()) {
            conn.execute(&format!("ALTER TABLE {tabela} ADD COLUMN {col}"), []).ok();
        }
    }
}

/// Esquema da V2 (proposta V2 §1), aditivo e idempotente: `cadeira` em `cards`, `sessions` e `licoes`,
/// `cards.depende_de` (rig por sistema) e a tabela `assentos`, vazia.
fn esquema_v2(conn: &Connection) {
    for sql in [
        "ALTER TABLE cards ADD COLUMN cadeira TEXT",
        "ALTER TABLE cards ADD COLUMN depende_de INTEGER",
        "ALTER TABLE sessions ADD COLUMN cadeira TEXT",
        "ALTER TABLE licoes ADD COLUMN cadeira TEXT",
    ] {
        conn.execute(sql, []).ok();
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS assentos(
            cadeira TEXT NOT NULL, pessoal INTEGER NOT NULL, sid TEXT, pedido INTEGER, pasta TEXT, desde INTEGER,
            PRIMARY KEY (cadeira, pessoal));",
    )
    .ok();
}

/// `VACUUM INTO` numa pasta só do Patrick; nunca sobrescreve um backup que já existe.
fn backup_pre_v2(conn: &Connection, dir: &Path) -> Result<std::path::PathBuf, String> {
    backup_antes(conn, dir, "maestro-pre-v2")
}

/// `VACUUM INTO <dir>/backup/<prefixo>-<ts>.db`, só do Patrick; nunca sobrescreve um backup que já existe.
fn backup_antes(conn: &Connection, dir: &Path, prefixo: &str) -> Result<std::path::PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;
    let pasta = dir.join("backup");
    std::fs::create_dir_all(&pasta).map_err(|e| e.to_string())?;
    std::fs::set_permissions(&pasta, std::fs::Permissions::from_mode(0o700)).ok();
    let ts: String = conn.query_row("SELECT strftime('%Y%m%d-%H%M%S','now','localtime')", [], |r| r.get(0)).map_err(|e| e.to_string())?;
    let mut caminho = pasta.join(format!("{prefixo}-{ts}.db"));
    let mut i = 1;
    while caminho.exists() {
        caminho = pasta.join(format!("{prefixo}-{ts}-{i}.db"));
        i += 1;
    }
    conn.execute("VACUUM INTO ?1", params![caminho.to_string_lossy()]).map_err(|e| e.to_string())?;
    std::fs::set_permissions(&caminho, std::fs::Permissions::from_mode(0o600)).ok();
    Ok(caminho)
}

/// Esquema das equipes (fatia 14, ADR 006), idempotente:
/// - `lotes`: um lote por pedido (o id do lote é o do pedido); aberto enquanto `fechado_em` é NULL; reabre na
///   mesma linha, com `corte_nota`/`corte_licao` marcando onde o ciclo atual começou;
/// - `equipes`: a equipe de um rig para um pedido; `numero` (1..`equipes_por_rig`) quando sentou, NULL quando
///   o pedido está "aguardando equipe" (fila por ordem de chegada, `chegou`);
/// - `assentos` ganha `equipe` na chave: (cadeira, pessoal, equipe), com a equipe = o pedido (0 = a avulsa da
///   orquestradora, fora de equipe). Banco sem a transição (backup falhou) refaz a tabela com a equipe = o
///   pedido do assento, para o binário seguir de pé; o `pedido` de cada linha fica o de antes, e a transição
///   do boot seguinte parte dele (a revisora do lote único, sem pedido, não fica presa na equipe 0).
fn esquema_equipes(conn: &Connection) {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS lotes(pedido INTEGER PRIMARY KEY, aberto_em INTEGER, fechado_em INTEGER);
        CREATE TABLE IF NOT EXISTS equipes(rig TEXT NOT NULL, pedido INTEGER NOT NULL, numero INTEGER, chegou INTEGER, subiu INTEGER,
            PRIMARY KEY (rig, pedido));
        CREATE UNIQUE INDEX IF NOT EXISTS equipes_numero ON equipes(rig, numero) WHERE numero IS NOT NULL;",
    )
    .ok();
    // Fatia 15 ligada à 14: o worktree da equipe (pasta do pedido → pasta de trabalho, branch) e a falha do
    // último preparo (a equipe não sentou; o vigia tenta de novo depois de `board::RETENTAR_WORKTREE`).
    // Card: `host` = onde o worktree da equipe nasceu ('vps' ou 'mac'; NULL = de antes, todas no Mac). A
    // sessão e a entrega seguem o host da equipe, não o da cadeira, que pode ter mudado no meio do pedido.
    for col in ["pasta_pedido TEXT", "pasta_trabalho TEXT", "branch TEXT", "erro_worktree TEXT", "erro_em INTEGER", "host TEXT"] {
        if !tem_coluna(conn, "equipes", col.split(' ').next().unwrap_or_default()) {
            conn.execute(&format!("ALTER TABLE equipes ADD COLUMN {col}"), []).ok();
        }
    }
    // Achado A2: o lote do pedido reabre (mesma linha); `corte_nota`/`corte_licao` = os maiores ids de `card_notes`
    // e `licoes` quando o ciclo atual abriu, para o resumo do fechamento trazer só o que é do ciclo. NULL (lote
    // de antes, ou da transição) = tudo conta.
    for col in ["corte_nota INTEGER", "corte_licao INTEGER"] {
        if !tem_coluna(conn, "lotes", col.split(' ').next().unwrap_or_default()) {
            conn.execute(&format!("ALTER TABLE lotes ADD COLUMN {col}"), []).ok();
        }
    }
    if !tem_coluna(conn, "assentos", "equipe") {
        conn.execute_batch(
            "BEGIN;
            CREATE TABLE assentos_equipes(
                cadeira TEXT NOT NULL, pessoal INTEGER NOT NULL, equipe INTEGER NOT NULL DEFAULT 0, sid TEXT, pedido INTEGER,
                pasta TEXT, desde INTEGER, PRIMARY KEY (cadeira, pessoal, equipe));
            INSERT INTO assentos_equipes(cadeira,pessoal,equipe,sid,pedido,pasta,desde)
                SELECT cadeira, pessoal, COALESCE(pedido,0), sid, pedido, pasta, desde FROM assentos;
            DROP TABLE assentos;
            ALTER TABLE assentos_equipes RENAME TO assentos;
            COMMIT;",
        )
        .map_err(|_| conn.execute_batch("ROLLBACK;").ok())
        .ok();
    }
}

fn tem_coluna(conn: &Connection, tabela: &str, coluna: &str) -> bool {
    conn.prepare(&format!("SELECT name FROM pragma_table_info('{tabela}')"))
        .and_then(|mut st| st.query_map([], |r| r.get::<_, String>(0)).map(|it| it.filter_map(|x| x.ok()).any(|c| c == coluna)))
        .unwrap_or(false)
}

/// Boot com a transição para as equipes pendente (o backup falhou): o lote aberto ainda é o lote único e fica
/// parado, e o fim do `open` encerraria as sessões dele, que o boot da transição não retomaria mais. Guarda
/// `sid:status` delas em `retomar_apos_equipes` (somando ao que um boot degradado anterior guardou); a
/// transição devolve o status antes de o `open` calcular o `retomar_no_boot`, como se o boot degradado não
/// tivesse existido.
fn guardar_retomada_do_lote_parado(conn: &Connection) {
    if setting(conn, "migracao_equipes").as_deref() == Some("1") {
        return;
    }
    let Some(lote) = setting(conn, "lote_atual").and_then(|v| v.trim().parse::<i64>().ok()) else { return };
    let mut guardadas: Vec<String> = setting(conn, "retomar_apos_equipes").unwrap_or_default()
        .split(',').filter(|x| !x.is_empty()).map(String::from).collect();
    let vivas: Vec<String> = conn
        .prepare("SELECT id || ':' || status FROM sessions
                  WHERE status!='encerrada' AND role!='orquestradora' AND lote_id=?1 ORDER BY created_at")
        .and_then(|mut st| st.query_map(params![lote], |r| r.get(0)).map(|it| it.filter_map(|x| x.ok()).collect()))
        .unwrap_or_default();
    let sid = |x: &str| x.split_once(':').map_or(x, |y| y.0).to_string();
    for v in vivas {
        if !guardadas.iter().any(|g| sid(g) == sid(&v)) {
            guardadas.push(v);
        }
    }
    if !guardadas.is_empty() {
        set_setting(conn, "retomar_apos_equipes", &guardadas.join(","));
    }
}

/// Transição única para as equipes por pedido (fatia 14), guardada por `settings.migracao_equipes`, no padrão
/// da `migracao_v2`: backup `VACUUM INTO <dir>/backup/maestro-pre-equipes-<ts>.db` antes de mexer; se falhar,
/// aborta (grava `migracao_equipes_erro`, o `abrir_lote` fica recusado) e o `esquema_equipes` deixa o resto de
/// pé. Numa transação:
/// 1. o lote aberto (`settings.lote_atual`) vira um lote por pedido: o `lote_id` dos cards, das lições e das
///    sessões passa a ser o pedido (o id do lote é o do pedido), e cada pedido com card nele ganha o lote aberto;
/// 2. os assentos sentados viram a equipe 1 (2, 3...) do pedido deles em cada rig, aproveitando as sessões
///    (nenhuma é morta: o `sid` fica no assento e volta com `--resume`). A revisora, que era por lote (sem
///    pedido), fica na equipe do pedido da dev do rig dela (senão de outra cadeira do rig, senão do card do rig
///    no lote); a avulsa sem pedido fica na equipe 0. Assento de pedido sem lote aberto não passa. Se um boot
///    com o backup falho já refez `assentos` com a equipe (`esquema_equipes`, equipe = o pedido do assento),
///    a transição parte dessas linhas do mesmo jeito (o `pedido` delas é o de antes) e refaz a equipe;
/// 3. as sessões do lote que um boot degradado encerrou voltam ao status de antes (`retomar_apos_equipes`),
///    para o `open` as retomar como no caminho feliz.
pub fn migracao_equipes(conn: &Connection, dir: &Path) {
    if setting(conn, "migracao_equipes").as_deref() == Some("1") {
        return;
    }
    let falhou = |m: String| {
        set_setting(conn, "migracao_equipes_erro", &m);
        event(conn, "migracao_equipes", Some(ORQ), None, &format!("transição para as equipes por pedido abortada: {m}"));
    };
    let backup = match backup_antes(conn, dir, "maestro-pre-equipes") {
        Ok(b) => b,
        Err(e) => return falhou(format!("o backup antes da transição falhou: {e}")),
    };
    let rig = crate::rig::vigente_no_disco(dir);
    let r = (|| -> rusqlite::Result<String> {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS lotes(pedido INTEGER PRIMARY KEY, aberto_em INTEGER, fechado_em INTEGER);
            CREATE TABLE IF NOT EXISTS equipes(rig TEXT NOT NULL, pedido INTEGER NOT NULL, numero INTEGER, chegou INTEGER, subiu INTEGER,
                PRIMARY KEY (rig, pedido));
            CREATE UNIQUE INDEX IF NOT EXISTS equipes_numero ON equipes(rig, numero) WHERE numero IS NOT NULL;",
        )?;
        let aberto: Option<i64> = setting(&tx, "lote_atual").and_then(|v| v.trim().parse().ok());
        // Cards do lote aberto (antes de o lote_id mudar): (pedido, cadeira, status).
        let do_lote: Vec<(i64, Option<String>, String)> = match aberto {
            Some(n) => tx.prepare("SELECT pai_id, cadeira, COALESCE(status,'') FROM cards WHERE lote_id=?1 AND pai_id IS NOT NULL ORDER BY id")?
                .query_map(params![n], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.filter_map(|x| x.ok()).collect(),
            None => vec![],
        };
        let agora = now();
        // Os lotes dos pedidos nascem com a abertura do lote único (a nota "entrou no lote N"), não com a hora da
        // transição: a troca diária que já esperava por ele segue esperando (decisão 12, `troca.rs`).
        let aberto_em: i64 = match aberto {
            Some(n) => tx.query_row(
                "SELECT MIN(n.ts) FROM card_notes n JOIN cards c ON c.id=n.card_id
                  WHERE c.lote_id=?1 AND n.kind='lote' AND n.text=?2",
                params![n, format!("entrou no lote {n}")], |r| r.get::<_, Option<i64>>(0))?.unwrap_or(agora),
            None => agora,
        };
        let mut pedidos_abertos: Vec<i64> = Vec::new();
        for (p, _, _) in &do_lote {
            if !pedidos_abertos.contains(p) {
                pedidos_abertos.push(*p);
            }
        }
        // Lote = pedido em todo o histórico (o invariante `lote_id == pai_id` do card no lote).
        tx.execute_batch(
            "UPDATE cards SET lote_id=pai_id WHERE lote_id IS NOT NULL AND pai_id IS NOT NULL;
            UPDATE licoes SET lote_id=pedido_id WHERE lote_id IS NOT NULL AND pedido_id IS NOT NULL;
            UPDATE sessions SET lote_id=(SELECT c.pai_id FROM cards c WHERE c.id=sessions.card_id)
                WHERE lote_id IS NOT NULL AND card_id IS NOT NULL;
            UPDATE sessions SET lote_id=NULL WHERE lote_id IS NOT NULL AND card_id IS NULL;",
        )?;
        for p in &pedidos_abertos {
            tx.execute("INSERT INTO lotes(pedido, aberto_em, fechado_em) VALUES(?1, ?2, NULL)
                        ON CONFLICT(pedido) DO UPDATE SET fechado_em=NULL", params![p, aberto_em])?;
        }
        // As sessões que um boot degradado encerrou voltam ao status de antes (só se seguem encerradas).
        for item in setting(&tx, "retomar_apos_equipes").unwrap_or_default().split(',').filter(|x| !x.is_empty()) {
            if let Some((sid, status)) = item.split_once(':') {
                tx.execute("UPDATE sessions SET status=?2, ended_at=NULL WHERE id=?1 AND status='encerrada'", params![sid, status])?;
            }
        }
        // Assentos: de (cadeira, pessoal) para (cadeira, pessoal, equipe). Com a tabela já refeita por um boot
        // degradado (equipe = COALESCE(pedido, 0)), o `pedido` de cada linha segue o de antes: parte dele também.
        let velhos: Vec<(String, i64, Option<String>, Option<i64>, Option<String>, Option<i64>)> =
            tx.prepare("SELECT cadeira, pessoal, sid, pedido, pasta, desde FROM assentos ORDER BY COALESCE(desde,0), cadeira")?
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?.filter_map(|x| x.ok()).collect();
        let rig_de = |c: &str| rig.rig_da(c).map(|r| r.nome.clone());
        let mut novos: Vec<(String, i64, i64, String, Option<i64>, Option<String>, Option<i64>)> = Vec::new();
        for (cadeira, pessoal, sid, pedido, pasta, desde) in &velhos {
            let Some(sid) = sid.clone() else { continue };
            let revisora = rig.cadeira(cadeira).is_some_and(|(_, c)| c.papel == "revisor");
            let equipe = match (pedido, revisora) {
                (Some(p), _) => Some(*p),
                (None, true) => {
                    let meu = rig_de(cadeira);
                    let do_rig = |c: &str| meu.is_some() && rig_de(c) == meu;
                    let dev = velhos.iter().find(|v| v.3.is_some() && do_rig(&v.0) && rig.cadeira(&v.0).is_some_and(|(_, c)| c.escreve)).and_then(|v| v.3);
                    let outra = velhos.iter().find(|v| v.3.is_some() && do_rig(&v.0)).and_then(|v| v.3);
                    let card = do_lote.iter().filter(|(_, c, _)| c.as_deref().is_some_and(do_rig))
                        .min_by_key(|(_, _, st)| st.as_str() != "revisao").map(|(p, _, _)| *p);
                    dev.or(outra).or(card)
                }
                (None, false) => Some(0),
            };
            let Some(equipe) = equipe.filter(|e| *e == 0 || pedidos_abertos.contains(e)) else { continue };
            let pedido = if revisora { Some(equipe) } else { *pedido };
            if novos.iter().any(|n| n.0 == *cadeira && n.1 == *pessoal && n.2 == equipe) {
                continue;
            }
            novos.push((cadeira.clone(), *pessoal, equipe, sid, pedido, pasta.clone(), *desde));
        }
        tx.execute_batch(
            "DROP TABLE IF EXISTS assentos;
            CREATE TABLE assentos(
                cadeira TEXT NOT NULL, pessoal INTEGER NOT NULL, equipe INTEGER NOT NULL DEFAULT 0, sid TEXT, pedido INTEGER,
                pasta TEXT, desde INTEGER, PRIMARY KEY (cadeira, pessoal, equipe));",
        )?;
        let mut equipes: Vec<(String, i64)> = Vec::new();
        for (cadeira, pessoal, equipe, sid, pedido, pasta, desde) in &novos {
            tx.execute("INSERT INTO assentos(cadeira,pessoal,equipe,sid,pedido,pasta,desde) VALUES(?1,?2,?3,?4,?5,?6,?7)",
                params![cadeira, pessoal, equipe, sid, pedido, pasta, desde])?;
            if *equipe > 0 {
                // A sessão sentada é da equipe: o `lote_id` dela é o lote (= pedido) da equipe.
                tx.execute("UPDATE sessions SET lote_id=?1 WHERE id=?2", params![equipe, sid])?;
                if let Some(r) = rig_de(cadeira) {
                    if !equipes.contains(&(r.clone(), *equipe)) {
                        equipes.push((r, *equipe));
                    }
                }
            }
        }
        let mut por_rig: std::collections::HashMap<String, i64> = std::collections::HashMap::new();
        for (r, p) in &equipes {
            let numero = por_rig.entry(r.clone()).or_insert(0);
            *numero += 1;
            tx.execute("INSERT INTO equipes(rig, pedido, numero, chegou, subiu) VALUES(?1,?2,?3,?4,?4)", params![r, p, *numero, agora])?;
        }
        tx.execute_batch(
            "DELETE FROM settings WHERE key IN ('lote_atual','migracao_equipes_erro','retomar_apos_equipes');
            INSERT INTO settings(key,value) VALUES('migracao_equipes','1') ON CONFLICT(key) DO UPDATE SET value='1';",
        )?;
        tx.commit()?;
        let lista = equipes.iter().map(|(r, p)| format!("{r} #{p}")).collect::<Vec<_>>().join(", ");
        Ok(match aberto {
            Some(n) => format!("lote {n} virou {} lote(s) por pedido; equipes: {}", pedidos_abertos.len(), if lista.is_empty() { "nenhuma".into() } else { lista }),
            None => "sem lote aberto".into(),
        })
    })();
    match r {
        Ok(t) => event(conn, "migracao_equipes", Some(ORQ), None, &format!("banco migrado para as equipes por pedido ({t}); backup em {}", backup.display())),
        Err(e) => falhou(format!("a transição falhou: {e}")),
    }
}

/// Linhas fixas de `tasks` que ancoram a orquestradora (ADR 003). Não são "tarefa".
pub const SENTINELAS: [&str; 2] = ["orquestradora", "orquestradora-pessoal"];

/// Cancelar e excluir não alcançam as sentinelas.
pub fn recusa_sentinela(id: &str) -> Result<(), String> {
    if SENTINELAS.contains(&id) {
        return Err("a orquestradora não pode ser cancelada nem excluída".into());
    }
    Ok(())
}

/// Excluir uma tarefa só a arquiva: sem cascata, nada é apagado do banco nem da pasta.
pub fn arquivar_task(conn: &Connection, id: &str) -> Result<(), String> {
    recusa_sentinela(id)?;
    let st: String = conn
        .query_row("SELECT status FROM tasks WHERE id=?1", params![id], |r| r.get(0))
        .map_err(|_| "tarefa não encontrada".to_string())?;
    if st == "rodando" || st == "na_fila" {
        return Err("cancele a tarefa antes de excluir".into());
    }
    conn.execute("UPDATE tasks SET status='arquivada' WHERE id=?1", params![id]).map_err(|e| e.to_string())?;
    Ok(())
}

/// Sentinela Acme: o `chief` dela guarda o sid vigente da orquestradora.
pub const ORQ: &str = "orquestradora";
/// Sentinela dos pedidos pessoais: o trabalhador dela nasce em modo pessoal.
pub const ORQ_PESSOAL: &str = "orquestradora-pessoal";

/// Lotes abertos agora (ADR 006: cada pedido é o próprio lote, e o id do lote é o do pedido), em ordem.
pub fn lotes_abertos(conn: &Connection) -> Vec<i64> {
    conn.prepare("SELECT pedido FROM lotes WHERE fechado_em IS NULL ORDER BY pedido")
        .and_then(|mut st| st.query_map([], |r| r.get(0)).map(|it| it.filter_map(|x| x.ok()).collect()))
        .unwrap_or_default()
}

/// Lotes abertos até o instante `limiar` (ms), inclusive; o sem `aberto_em` conta como aberto desde sempre.
pub fn lotes_abertos_ate(conn: &Connection, limiar: i64) -> Vec<i64> {
    conn.prepare("SELECT pedido FROM lotes WHERE fechado_em IS NULL AND COALESCE(aberto_em, 0) <= ?1 ORDER BY pedido")
        .and_then(|mut st| st.query_map(params![limiar], |r| r.get(0)).map(|it| it.filter_map(|x| x.ok()).collect()))
        .unwrap_or_default()
}

/// O lote `n` (o do pedido `n`) está aberto.
pub fn lote_aberto(conn: &Connection, n: i64) -> bool {
    conn.query_row("SELECT EXISTS(SELECT 1 FROM lotes WHERE pedido=?1 AND fechado_em IS NULL)", params![n], |r| r.get(0)).unwrap_or(false)
}

/// O card está no lote aberto do pedido dele.
pub fn no_lote_aberto(conn: &Connection, lote_id: Option<i64>) -> bool {
    lote_id.is_some_and(|n| lote_aberto(conn, n))
}

/// Cria as sentinelas que faltarem e as reafirma como 'rodando'. Roda no boot e a cada tick do
/// `garantir_orquestradora`: apagar uma sentinela por SQL não deixa a orquestradora sem âncora.
pub fn garantir_sentinelas(conn: &Connection, dir: &Path) {
    let pasta_orq = dir.join("orquestradora").to_string_lossy().to_string();
    conn.execute(
        "INSERT OR IGNORE INTO tasks(id,title,cwd,status,created_at,personal) VALUES
            ('orquestradora','Orquestradora',?1,'rodando',?2,0),
            ('orquestradora-pessoal','Orquestradora · pessoal',?1,'rodando',?2,1)",
        params![pasta_orq, now()],
    )
    .ok();
    // Reafirma 'rodando': um binário anterior (sem esta trava) abrindo o mesmo banco marca as sentinelas
    // como 'interrompida', e o INSERT OR IGNORE sozinho nunca as corrigiria.
    conn.execute(
        "UPDATE tasks SET status='rodando', finished_at=NULL
         WHERE id IN ('orquestradora','orquestradora-pessoal') AND (status!='rodando' OR finished_at IS NOT NULL)",
        [],
    )
    .ok();
    // A sentinela recriada herda o sid vigente da outra.
    conn.execute(
        "UPDATE tasks SET chief=(SELECT chief FROM tasks WHERE id IN ('orquestradora','orquestradora-pessoal') AND chief IS NOT NULL AND chief!='' LIMIT 1)
         WHERE id IN ('orquestradora','orquestradora-pessoal') AND (chief IS NULL OR chief='')",
        [],
    )
    .ok();
}

/// Sid vigente da orquestradora (lido a cada chamada, sem cache).
pub fn orquestradora_sid(conn: &Connection) -> Option<String> {
    conn.query_row("SELECT chief FROM tasks WHERE id=?1", params![ORQ], |r| r.get::<_, Option<String>>(0))
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty())
}

/// As duas sentinelas apontam para o mesmo sid.
pub fn gravar_orquestradora_sid(conn: &Connection, sid: &str) {
    conn.execute("UPDATE tasks SET chief=?1 WHERE id IN ('orquestradora','orquestradora-pessoal')", params![sid]).ok();
}

/// O sid já nasceu alguma vez (tem linha em `sessions`): dá para `--resume`.
pub fn sessao_conhecida(conn: &Connection, sid: &str) -> bool {
    conn.query_row("SELECT 1 FROM sessions WHERE id=?1", params![sid], |_| Ok(())).is_ok()
}

pub fn fim_da_sessao(conn: &Connection, sid: &str) -> Option<i64> {
    conn.query_row("SELECT ended_at FROM sessions WHERE id=?1", params![sid], |r| r.get(0)).ok().flatten()
}

/// Troca de sid (troca diária ou resume quebrado): o que ainda não foi entregue segue para a sessão nova.
/// Menos o aviso de contexto do Maestro, que fala do contexto da velha: na nova ele mandaria atualizar o
/// STATE.md e compactar uma sessão recém-nascida. Fica com a velha, marcado como entregue (obsoleto), sem DELETE.
pub fn redirecionar_pendentes(conn: &Connection, velho: &str, novo: &str) -> usize {
    conn.execute(
        "UPDATE messages SET delivered_at=?2 WHERE to_sid=?1 AND delivered_at IS NULL AND from_sid='maestro'
         AND substr(COALESCE(text,''),1,length(?3))=?3",
        params![velho, now(), crate::core::CTX_WARNING_MARK]).ok();
    conn.execute("UPDATE messages SET to_sid=?2 WHERE to_sid=?1 AND delivered_at IS NULL", params![velho, novo]).unwrap_or(0)
}

/// Mensagem ainda não entregue a uma sessão (o inbox durável).
pub struct Pendente {
    pub id: i64,
    pub de: String,
    pub nome_de: Option<String>,
    pub texto: String,
}

pub fn pendentes(conn: &Connection, sid: &str) -> Vec<Pendente> {
    let Ok(mut st) = conn.prepare(
        "SELECT m.id, m.from_sid, s.name, m.text FROM messages m LEFT JOIN sessions s ON s.id=m.from_sid
         WHERE m.to_sid=?1 AND m.delivered_at IS NULL ORDER BY m.id",
    ) else {
        return vec![];
    };
    st.query_map(params![sid], |r| {
        Ok(Pendente { id: r.get(0)?, de: r.get::<_, Option<String>>(1)?.unwrap_or_default(), nome_de: r.get(2)?, texto: r.get::<_, Option<String>>(3)?.unwrap_or_default() })
    })
    .map(|it| it.filter_map(|x| x.ok()).collect())
    .unwrap_or_default()
}

pub fn marcar_entregues(conn: &Connection, ids: &[i64]) {
    for id in ids {
        conn.execute("UPDATE messages SET delivered_at=?1 WHERE id=?2", params![now(), id]).ok();
    }
}

/// Resposta da orquestradora no chat: já nasce entregue (o Patrick lê na tela).
pub fn responder_ao_patrick(conn: &Connection, orq_sid: &str, texto: &str) -> i64 {
    conn.execute(
        "INSERT INTO messages(ts,task_id,from_sid,to_sid,text,delivered_at) VALUES(?1,?2,?3,'patrick',?4,?1)",
        params![now(), ORQ, orq_sid, texto],
    )
    .ok();
    conn.last_insert_rowid()
}

/// Aviso de uma rotina externa (launchd) no chat do Patrick: `from_sid = "rotina:<origem>"`, já entregue.
/// Não passa pelo inbox da orquestradora: só aparece na tela, não acorda ninguém.
pub fn aviso_ao_patrick(conn: &Connection, origem: &str, texto: &str) -> i64 {
    conn.execute(
        "INSERT INTO messages(ts,task_id,from_sid,to_sid,text,delivered_at) VALUES(?1,?2,?3,'patrick',?4,?1)",
        params![now(), ORQ, format!("rotina:{origem}"), texto],
    )
    .ok();
    conn.last_insert_rowid()
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn event(conn: &Connection, kind: &str, task_id: Option<&str>, sid: Option<&str>, text: &str) {
    conn.execute(
        "INSERT INTO events(ts,kind,task_id,sid,text) VALUES(?1,?2,?3,?4,?5)",
        params![now(), kind, task_id, sid, text],
    )
    .ok();
}

fn rows(conn: &Connection, sql: &str, cols: &[&str]) -> Vec<Value> {
    let mut stmt = match conn.prepare(sql) {
        Ok(s) => s,
        Err(_) => return vec![],
    };
    let n = cols.len();
    let it = stmt.query_map([], |r| {
        let mut m = serde_json::Map::new();
        for i in 0..n {
            let v: rusqlite::types::Value = r.get(i)?;
            let jv = match v {
                rusqlite::types::Value::Null => Value::Null,
                rusqlite::types::Value::Integer(x) => json!(x),
                rusqlite::types::Value::Real(x) => json!(x),
                rusqlite::types::Value::Text(t) => json!(t),
                rusqlite::types::Value::Blob(_) => Value::Null,
            };
            m.insert(cols[i].to_string(), jv);
        }
        Ok(Value::Object(m))
    });
    match it {
        Ok(it) => it.filter_map(|x| x.ok()).collect(),
        Err(_) => vec![],
    }
}

pub fn snapshot(conn: &Connection) -> Value {
    // Fatia 17: a aba "decididos por ela" cobre 7 dias.
    let desde_decididos = now() - 7 * 86_400_000;
    json!({
        "tasks": rows(conn, "SELECT id,title,prompt,cwd,status,created_at,finished_at,summary,chief,taskdex_url,personal FROM tasks WHERE status IN ('rodando','na_fila') OR id IN (SELECT id FROM tasks ORDER BY created_at DESC LIMIT 40) ORDER BY created_at DESC",
            &["id","title","prompt","cwd","status","created_at","finished_at","summary","chief","taskdex_url","personal"]),
        // Fatia 03 (ADR 008): `etapa` derivada do card em Revisão ("revisao" | "qa"), sem coluna.
        "cards": rows(conn, &format!("SELECT c.id,c.task_id,c.title,c.description,c.criteria,c.status,c.assignee,c.reviewer,c.created_by,c.created_at,c.updated_at,c.done_at,c.taskdex_synced,c.tipo,c.pai_id,c.lote_id,c.pasta,c.pessoal,c.taskdex_url,c.origem,c.origem_ref,c.agenda_id,c.arquivado,c.taskdex_dia,c.cadeira,c.depende_de,c.risco,c.risco_motivo,c.bloqueio,c.muda_comportamento,{} FROM cards c WHERE c.arquivado IS NULL AND (c.status!='feito' OR c.id IN (SELECT id FROM cards ORDER BY id DESC LIMIT 300)) ORDER BY c.id DESC", crate::board::ETAPA_SQL),
            &["id","task_id","title","description","criteria","status","assignee","reviewer","created_by","created_at","updated_at","done_at","taskdex_synced","tipo","pai_id","lote_id","pasta","pessoal","taskdex_url","origem","origem_ref","agenda_id","arquivado","taskdex_dia","cadeira","depende_de","risco","risco_motivo","bloqueio","muda_comportamento","etapa"]),
        // As 500 últimas e, dos decididos pela revisora ou pelo QA (7 dias), a última entrega e o último "passa" (o
        // do QA, no aprovado por ele): numa semana
        // movimentada as 500 cobrem uns 2 dias e a aba ficaria sem resumo nem parecer.
        "notes": rows(conn, &format!("SELECT id,card_id,ts,sid,kind,text,resumo FROM card_notes
               WHERE id IN (SELECT id FROM card_notes ORDER BY id DESC LIMIT 500)
                  OR id IN (SELECT MAX(n.id) FROM card_notes n JOIN cards c ON c.id=n.card_id
                             WHERE c.tipo='card' AND c.status='feito' AND c.reviewer IN ('revisora','qa') AND c.arquivado IS NULL
                               AND COALESCE(c.done_at,0)>={desde_decididos} AND n.kind IN ('entrega','parecer_passa','qa_passa')
                             GROUP BY n.card_id, n.kind)
               ORDER BY id DESC"),
            &["id","card_id","ts","sid","kind","text","resumo"]),
        "slack_threads": rows(conn, "SELECT id,task_id,sid,channel,label,thread_ts,waiting,created_at,last_reply_at,link FROM slack_threads ORDER BY id DESC LIMIT 60",
            &["id","task_id","sid","channel","label","thread_ts","waiting","created_at","last_reply_at","link"]),
        "slack_msgs": rows(conn, "SELECT id,thread_id,ts_ms,user_name,text,direction FROM slack_msgs ORDER BY id DESC LIMIT 300",
            &["id","thread_id","ts_ms","user_name","text","direction"]),
        "schedules": rows(conn, "SELECT id,title,prompt,cwd,taskdex,days,time,enabled,next_at,last_at,last_task FROM schedules ORDER BY time, id",
            &["id","title","prompt","cwd","taskdex","days","time","enabled","next_at","last_at","last_task"]),
        "mcps": rows(conn, "SELECT name,url,header,enabled FROM mcps ORDER BY name", &["name","url","header","enabled"]),
        "sessions": rows(conn, "SELECT id,task_id,name,role,cwd,status,parent,created_at,ended_at,tokens_in,tokens_out,tokens_cache,ctx,card_id,lote_id,cadeira FROM sessions WHERE ended_at IS NULL OR id IN (SELECT id FROM sessions ORDER BY created_at DESC LIMIT 120) ORDER BY created_at DESC",
            &["id","task_id","name","role","cwd","status","parent","created_at","ended_at","tokens_in","tokens_out","tokens_cache","ctx","card_id","lote_id","cadeira"]),
        "messages": rows(conn, "SELECT id,ts,task_id,from_sid,to_sid,text,delivered_at FROM messages ORDER BY id DESC LIMIT 80",
            &["id","ts","task_id","from_sid","to_sid","text","delivered_at"]),
        // Chat com a orquestradora: o filtro não usa o sid dela, então sobrevive à troca de sessão.
        "chat": rows(conn, "SELECT * FROM (SELECT id,ts,task_id,from_sid,to_sid,text,delivered_at FROM messages
                            WHERE task_id='orquestradora' AND (from_sid='patrick' OR to_sid='patrick') ORDER BY id DESC LIMIT 200) ORDER BY id",
            &["id","ts","task_id","from_sid","to_sid","text","delivered_at"]),
        // Fatia 14: um lote por pedido (o id do lote é o do pedido), vários abertos ao mesmo tempo.
        "lotes_abertos": lotes_abertos(conn),
        // Fatia 09: só trabalho pronto chega ao Patrick. Os cards do lote em Revisão com "passa" e os travados
        // (I1, marcados), com a entrega e o parecer que valem; o "não passa" de antes do limite volta à dev.
        "para_aprovacao": crate::board::para_aprovacao(conn).into_iter()
            .map(|(card, entrega, parecer)| json!({ "card": card, "entrega": entrega, "parecer": parecer, "travado": crate::board::travado(conn, card) })).collect::<Vec<_>>(),
        // Fatia 17: os cards que a revisora aprovou sozinha nos últimos 7 dias (aba "decididos por ela" da mesa).
        "decididos_por_ela": crate::board::decididos_pela_revisora(conn, desde_decididos),
        // Lições: as 30 últimas e a contagem (o LESSONS.md é o que a orquestradora lê).
        "licoes": rows(conn, "SELECT id,ts,origem,peso,card_id,pedido_id,lote_id,pasta,texto,sid,cadeira FROM licoes ORDER BY id DESC LIMIT 30",
            &["id","ts","origem","peso","card_id","pedido_id","lote_id","pasta","texto","sid","cadeira"]),
        "licoes_total": conn.query_row("SELECT count(*) FROM licoes", [], |r| r.get::<_, i64>(0)).unwrap_or(0),
        "questions": rows(conn, "SELECT id,ts,task_id,sid,kind,question,answer,answered_at,meta FROM questions ORDER BY answered_at IS NOT NULL, id DESC LIMIT 40",
            &["id","ts","task_id","sid","kind","question","answer","answered_at","meta"]),
        "switches": rows(conn, "SELECT id,limit_at,switched_at,resumed_at,trigger_sid,origin,ok,account,detail FROM switches ORDER BY id DESC LIMIT 20",
            &["id","limit_at","switched_at","resumed_at","trigger_sid","origin","ok","account","detail"]),
        "events": rows(conn, "SELECT id,ts,kind,task_id,sid,text FROM events ORDER BY id DESC LIMIT 60",
            &["id","ts","kind","task_id","sid","text"]),
        // Fatia 13: o placar das métricas de uso de IA (topo do Chat), gravado pelo core.
        "placar": crate::placar::do_snapshot(conn),
        // Fatia 19: as dailies mais recentes (aba Daily); o histórico inteiro vem do GET /api/dailies.
        "dailies": crate::daily::listar(conn, 14),
    })
}

pub fn setting(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT value FROM settings WHERE key=?1", params![key], |r| r.get(0)).ok()
}

/// O sid está anotado em `retomar_no_boot` (`sid:status,...`): o boot ainda vai retomá-lo com o histórico.
pub fn na_retomada_do_boot(conn: &Connection, sid: &str) -> bool {
    setting(conn, "retomar_no_boot").is_some_and(|v| v.split(',').any(|i| i.split_once(':').map_or(i, |x| x.0) == sid))
}

pub fn set_setting(conn: &Connection, key: &str, value: &str) {
    conn.execute("INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=?2", params![key, value]).ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::teste::PastaTeste;

    /// Pasta temporária própria do teste (nunca a pasta real do Maestro), apagada no fim do teste.
    fn pasta() -> PastaTeste {
        PastaTeste::nova()
    }

    fn colunas(conn: &Connection, tabela: &str) -> Vec<String> {
        let mut st = conn.prepare(&format!("PRAGMA table_info({tabela})")).unwrap();
        st.query_map([], |r| r.get::<_, String>(1)).unwrap().map(|x| x.unwrap()).collect()
    }

    fn indices(conn: &Connection) -> Vec<String> {
        let mut st = conn.prepare("SELECT name FROM sqlite_master WHERE type='index'").unwrap();
        st.query_map([], |r| r.get::<_, String>(0)).unwrap().map(|x| x.unwrap()).collect()
    }

    fn conta(conn: &Connection, sql: &str) -> i64 {
        conn.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// Esquema do banco antes da orquestradora (copiado do backup de 10/11/2026), com dados de uma tarefa antiga.
    const ESQUEMA_ANTIGO: &str = "
        CREATE TABLE tasks(id TEXT PRIMARY KEY, title TEXT, prompt TEXT, cwd TEXT, status TEXT,
            created_at INTEGER, finished_at INTEGER, summary TEXT, chief TEXT, taskdex_url TEXT, personal INTEGER DEFAULT 0);
        CREATE TABLE sessions(id TEXT PRIMARY KEY, task_id TEXT, name TEXT, role TEXT, cwd TEXT, status TEXT,
            parent TEXT, created_at INTEGER, ended_at INTEGER, transcript TEXT,
            tokens_in INTEGER DEFAULT 0, tokens_out INTEGER DEFAULT 0, tokens_cache INTEGER DEFAULT 0, ctx INTEGER DEFAULT 0, card_id INTEGER);
        CREATE TABLE messages(id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER, task_id TEXT, from_sid TEXT,
            to_sid TEXT, text TEXT, delivered_at INTEGER);
        CREATE TABLE questions(id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER, task_id TEXT, sid TEXT, kind TEXT,
            question TEXT, answer TEXT, answered_at INTEGER, meta TEXT);
        CREATE TABLE events(id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER, kind TEXT, task_id TEXT, sid TEXT, text TEXT);
        CREATE TABLE cards(id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT, title TEXT, description TEXT, criteria TEXT,
            status TEXT, assignee TEXT, reviewer TEXT, created_by TEXT, created_at INTEGER, updated_at INTEGER,
            done_at INTEGER, taskdex_synced INTEGER DEFAULT 0, delivered_by TEXT);
        CREATE TABLE card_notes(id INTEGER PRIMARY KEY AUTOINCREMENT, card_id INTEGER, ts INTEGER, sid TEXT, kind TEXT, text TEXT);
        CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT);
        INSERT INTO tasks(id,title,cwd,status,created_at,chief) VALUES
            ('abc1234567','Antiga concluída','/tmp/x','concluida',1,'chefe-antigo'),
            ('def1234567','Antiga rodando','/tmp/y','rodando',2,'chefe-vivo');
        INSERT INTO sessions(id,task_id,name,role,status,created_at) VALUES
            ('chefe-antigo','abc1234567','chefe-abc1','chefe','encerrada',1),
            ('chefe-vivo','def1234567','chefe-def1','chefe','ociosa',2);
        INSERT INTO cards(task_id,title,status) VALUES ('abc1234567','Card antigo','feito'), ('abc1234567','Card aberto','a_fazer');
        INSERT INTO card_notes(card_id,ts,sid,kind,text) VALUES (1,1,'chefe-antigo','entrega','feito');
        INSERT INTO messages(ts,task_id,from_sid,to_sid,text) VALUES (1,'abc1234567','patrick','chefe-antigo','oi');
        INSERT INTO questions(ts,task_id,sid,kind,question) VALUES (1,'abc1234567','chefe-antigo','pergunta','?');
        INSERT INTO events(ts,kind,task_id,text) VALUES (1,'tarefa','abc1234567','criada');";

    fn banco_antigo() -> PastaTeste {
        let p = pasta();
        Connection::open(p.join("maestro.db")).unwrap().execute_batch(ESQUEMA_ANTIGO).unwrap();
        p
    }

    const COLUNAS_NOVAS_CARDS: [&str; 12] = [
        "delivered_by", "tipo", "pai_id", "lote_id", "pasta", "pessoal", "taskdex_url",
        "origem", "origem_ref", "agenda_id", "arquivado", "taskdex_dia",
    ];

    fn confere_esquema_v1(conn: &Connection, dir: &Path) {
        let cards = colunas(conn, "cards");
        for c in COLUNAS_NOVAS_CARDS {
            assert!(cards.contains(&c.to_string()), "cards sem a coluna {c}: {cards:?}");
        }
        assert!(colunas(conn, "sessions").contains(&"lote_id".to_string()));
        assert_eq!(
            colunas(conn, "licoes"),
            ["id", "ts", "origem", "peso", "card_id", "pedido_id", "lote_id", "pasta", "texto", "origem_ref", "sid", "cadeira", "pessoal"]
        );
        let idx = indices(conn);
        for i in ["cards_pai_id", "cards_lote_id", "card_notes_card_id", "pedido_agenda_aberto"] {
            assert!(idx.contains(&i.to_string()), "falta o índice {i}: {idx:?}");
        }
        let pasta_orq = dir.join("orquestradora").to_string_lossy().to_string();
        let sent: Vec<(String, String, String, i64)> = conn
            .prepare("SELECT id,status,cwd,personal FROM tasks WHERE id IN ('orquestradora','orquestradora-pessoal') ORDER BY id")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .map(|x| x.unwrap())
            .collect();
        assert_eq!(
            sent,
            vec![
                ("orquestradora".into(), "rodando".into(), pasta_orq.clone(), 0),
                ("orquestradora-pessoal".into(), "rodando".into(), pasta_orq, 1),
            ]
        );
    }

    #[test]
    fn pasta_do_teste_some_ao_fim_do_teste() {
        let p = {
            let dir = pasta();
            let _conn = open(&dir);
            dir.to_path_buf()
        };
        assert!(!p.exists(), "a pasta {} ficou no disco", p.display());
    }

    #[test]
    fn banco_vazio_ganha_esquema_v1_e_sentinelas() {
        let dir = pasta();
        let conn = open(&dir);
        confere_esquema_v1(&conn, &dir);
        // Card novo nasce como card comum, fora de pedido e não arquivado.
        conn.execute("INSERT INTO cards(task_id,title,status) VALUES('orquestradora','x','a_fazer')", []).unwrap();
        let (tipo, pessoal, arq): (String, i64, Option<String>) = conn
            .query_row("SELECT tipo,pessoal,arquivado FROM cards", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        assert_eq!((tipo.as_str(), pessoal, arq), ("card", 0, None));
    }

    #[test]
    fn banco_antigo_ganha_esquema_v1_e_mantem_as_tarefas() {
        let dir = banco_antigo();
        let conn = open(&dir);
        confere_esquema_v1(&conn, &dir);
        assert_eq!(conta(&conn, "SELECT count(*) FROM tasks"), 4);
        assert_eq!(conta(&conn, "SELECT count(*) FROM cards"), 2);
        assert_eq!(conta(&conn, "SELECT count(*) FROM cards WHERE tipo='card' AND arquivado IS NULL"), 2);
        // Tarefa antiga que estava rodando continua sendo interrompida no boot.
        assert_eq!(conta(&conn, "SELECT count(*) FROM tasks WHERE id='def1234567' AND status='interrompida'"), 1);
    }

    #[test]
    fn abrir_duas_vezes_nao_quebra_nem_duplica() {
        for dir in [pasta(), banco_antigo()] {
            drop(open(&dir));
            let conn = open(&dir);
            confere_esquema_v1(&conn, &dir);
            assert_eq!(conta(&conn, "SELECT count(*) FROM tasks WHERE id LIKE 'orquestradora%'"), 2);
        }
    }

    #[test]
    fn boot_nao_interrompe_sentinela_nem_retoma_a_orquestradora() {
        let dir = banco_antigo();
        drop(open(&dir));
        {
            // Orquestradora viva quando o app caiu.
            let c = Connection::open(dir.join("maestro.db")).unwrap();
            c.execute_batch(
                "INSERT INTO sessions(id,task_id,name,role,status,created_at) VALUES ('orq-sid','orquestradora','orquestradora','orquestradora','trabalhando',3);
                 UPDATE tasks SET status='rodando' WHERE id='def1234567';
                 UPDATE sessions SET status='ociosa' WHERE id='chefe-vivo';",
            )
            .unwrap();
        }
        let conn = open(&dir);
        assert_eq!(conta(&conn, "SELECT count(*) FROM tasks WHERE id LIKE 'orquestradora%' AND status='rodando'"), 2);
        let retomar = setting(&conn, "retomar_no_boot").unwrap_or_default();
        // Fatia 02: chefe antigo não volta mais no boot (só trabalhador de lote aberto, ver o teste abaixo).
        assert!(!retomar.contains("chefe-vivo"), "chefe antigo não é retomado: {retomar}");
        assert!(!retomar.contains("orq-sid"), "orquestradora não entra em retomar_no_boot: {retomar}");
    }

    #[test]
    fn boot_so_retoma_trabalhador_de_lote_aberto() {
        let dir = banco_antigo();
        drop(open(&dir));
        {
            let c = Connection::open(dir.join("maestro.db")).unwrap();
            c.execute_batch(
                "INSERT INTO lotes(pedido,aberto_em,fechado_em) VALUES(7,1,NULL),(6,1,2);
                 INSERT INTO cards(id,task_id,title,status,lote_id) VALUES (50,'orquestradora','no lote',  'fazendo',7),
                                                                         (51,'orquestradora','lote velho','fazendo',6),
                                                                         (52,'orquestradora','feito',     'feito',  7);
                 INSERT INTO sessions(id,task_id,name,role,status,created_at,card_id,lote_id) VALUES
                    ('trab-lote', 'orquestradora','t1','trabalhador','trabalhando',4,50,7),
                    ('trab-velho','orquestradora','t2','trabalhador','ociosa',     5,51,6),
                    ('trab-feito','orquestradora','t3','trabalhador','ociosa',     6,52,7);
                 UPDATE tasks SET status='rodando' WHERE id='def1234567';
                 UPDATE sessions SET status='ociosa' WHERE id='chefe-vivo';",
            )
            .unwrap();
        }
        let conn = open(&dir);
        let retomar = setting(&conn, "retomar_no_boot").unwrap_or_default();
        assert_eq!(retomar, "trab-lote:trabalhando");
    }

    /// Fatia 03 (§3, boot): de cadeira, só volta o assento cuja sessão sentada tem card em Fazendo no lote
    /// aberto. A que já entregou (card em Revisão), a avulsa e a que saiu do assento ficam paradas: a vida é
    /// sob demanda e o `vigiar_lote` usa o `assentos.sid` como `resume_id` quando chegar trabalho. As sessões
    /// sem cadeira (V1 e o revisor do lote) seguem a regra de antes.
    #[test]
    fn boot_so_retoma_o_assento_com_card_em_fazendo() {
        let dir = banco_antigo();
        drop(open(&dir));
        {
            let c = Connection::open(dir.join("maestro.db")).unwrap();
            c.execute_batch(
                "INSERT INTO lotes(pedido,aberto_em) VALUES(7,1);
                 INSERT INTO cards(id,task_id,title,status,lote_id,assignee,cadeira) VALUES
                    (60,'orquestradora','em mãos',   'fazendo',7,'cad-fazendo','dev-dados'),
                    (61,'orquestradora','entregue',  'revisao',7,'cad-revisao','pesquisador-dados'),
                    (62,'orquestradora','substituída','fazendo',7,'cad-fora',  'dev-dados'),
                    (63,'orquestradora','da V1',     'fazendo',7,'v1-trab',    'dev-dados');
                 INSERT INTO sessions(id,task_id,name,role,status,created_at,card_id,lote_id,cadeira) VALUES
                    ('cad-fazendo','orquestradora','dev-dados',     'trabalhador','trabalhando',4,60,7,'dev-dados'),
                    ('cad-revisao','orquestradora','pesquisador-dados',   'trabalhador','ociosa',     5,61,7,'pesquisador-dados'),
                    ('cad-fora',   'orquestradora','dev-dados',     'trabalhador','ociosa',     6,62,7,'dev-dados'),
                    ('avulsa',     'orquestradora-pessoal','dev-pessoal','trabalhador','ociosa', 7,NULL,NULL,'dev-pessoal'),
                    ('v1-trab',    'orquestradora','trabalhador-1', 'trabalhador','trabalhando',8,63,7,NULL),
                    ('rev-lote',   'orquestradora','revisor-lote-7','revisor',    'ociosa',     9,NULL,7,NULL);
                 INSERT INTO assentos(cadeira,pessoal,equipe,sid,pedido,pasta,desde) VALUES
                    ('dev-dados',0,7,'cad-fazendo',7,'/x',1),
                    ('pesquisador-dados',0,7,'cad-revisao',7,'/x',1),
                    ('dev-pessoal',1,0,'avulsa',NULL,'/x',1);",
            )
            .unwrap();
        }
        let conn = open(&dir);
        let retomar = setting(&conn, "retomar_no_boot").unwrap_or_default();
        assert_eq!(retomar, "cad-fazendo:trabalhando,v1-trab:trabalhando,rev-lote:ociosa");
        assert_eq!(conta(&conn, "SELECT count(*) FROM assentos WHERE sid IS NOT NULL"), 3, "o boot não mexe nos assentos");
    }

    /// §3 (boot), revisora por equipe: a revisora sentada volta quando o rig dela tem card do lote aberto em
    /// Revisão sem parecer da última entrega; a do rig sem parecer pendente fica parada (volta pelo
    /// `vigiar_lote`), mesmo no mesmo modo (a do gcp não volta pelo card da dados).
    #[test]
    fn boot_retoma_a_revisora_com_parecer_pendente() {
        let dir = banco_antigo();
        drop(open(&dir));
        {
            let c = Connection::open(dir.join("maestro.db")).unwrap();
            c.execute_batch(
                "INSERT INTO lotes(pedido,aberto_em) VALUES(7,1);
                 INSERT INTO cards(id,task_id,title,status,lote_id,assignee,cadeira,pessoal) VALUES
                    (70,'orquestradora','sem parecer',        'revisao',7,'t1','dev-dados',0),
                    (71,'orquestradora-pessoal','com parecer','revisao',7,'t2','dev-pessoal',1);
                 INSERT INTO card_notes(card_id,ts,sid,kind,text) VALUES
                    (70,1,'t1','entrega','fiz'),
                    (71,1,'t2','entrega','fiz'),
                    (71,2,'rev-ps','parecer_passa','conferi');
                 INSERT INTO sessions(id,task_id,name,role,status,created_at,card_id,lote_id,cadeira) VALUES
                    ('rev-sz','orquestradora','revisor-dados','revisor','trabalhando',4,NULL,7,'revisor-dados'),
                    ('rev-ps','orquestradora-pessoal','revisor-pessoal','revisor','ociosa',5,NULL,7,'revisor-pessoal'),
                    ('rev-gcp','orquestradora','revisor-gcp','revisor','ociosa',6,NULL,7,'revisor-gcp');
                 INSERT INTO assentos(cadeira,pessoal,equipe,sid,pedido,pasta,desde) VALUES
                    ('revisor-dados',0,7,'rev-sz',7,'/x',1),
                    ('revisor-pessoal',1,7,'rev-ps',7,'/x',1),
                    ('revisor-gcp',0,7,'rev-gcp',7,'/x',1);",
            )
            .unwrap();
        }
        let conn = open(&dir);
        assert_eq!(setting(&conn, "retomar_no_boot").unwrap_or_default(), "rev-sz:trabalhando");
    }

    /// Débito da demanda revisor e QA separados (ADR 008): o QA sentado volta no boot como a revisora, quando o
    /// rig dele tem card do lote aberto em QA (o "passa" do revisor depois da última entrega, sem parecer do QA).
    /// O QA do rig sem card em QA fica parado, e o card que só espera a revisora não traz o QA de volta.
    #[test]
    fn boot_retoma_o_qa_com_card_em_qa() {
        let dir = banco_antigo();
        drop(open(&dir));
        {
            let c = Connection::open(dir.join("maestro.db")).unwrap();
            c.execute_batch(
                "INSERT INTO lotes(pedido,aberto_em) VALUES(7,1);
                 INSERT INTO cards(id,task_id,title,status,lote_id,assignee,cadeira,pessoal,risco,muda_comportamento) VALUES
                    (70,'orquestradora-pessoal','em QA',          'revisao',7,'t1','dev-pessoal',1,'normal',1),
                    (71,'orquestradora','espera a revisora',      'revisao',7,'t2','dev-dados',0,'normal',1),
                    (72,'orquestradora','QA já deu parecer',      'revisao',7,'t3','dev-gcp',0,'alto',1);
                 INSERT INTO card_notes(card_id,ts,sid,kind,text) VALUES
                    (70,1,'t1','entrega','fiz'),
                    (70,2,'rev-ps','parecer_passa','conferi'),
                    (71,1,'t2','entrega','fiz'),
                    (72,1,'t3','entrega','fiz'),
                    (72,2,'rev-g','parecer_passa','conferi'),
                    (72,3,'qa-g','qa_passa','testei');
                 INSERT INTO sessions(id,task_id,name,role,status,created_at,card_id,lote_id,cadeira) VALUES
                    ('qa-ps','orquestradora-pessoal','qa-pessoal','qa','trabalhando',4,NULL,7,'qa-pessoal'),
                    ('qa-n','orquestradora','qa-dados','qa','ociosa',5,NULL,7,'qa-dados'),
                    ('qa-g','orquestradora','qa-gcp','qa','ociosa',6,NULL,7,'qa-gcp');
                 INSERT INTO assentos(cadeira,pessoal,equipe,sid,pedido,pasta,desde) VALUES
                    ('qa-pessoal',1,7,'qa-ps',7,'/x',1),
                    ('qa-dados',0,7,'qa-n',7,'/x',1),
                    ('qa-gcp',0,7,'qa-g',7,'/x',1);",
            )
            .unwrap();
        }
        let conn = open(&dir);
        assert_eq!(setting(&conn, "retomar_no_boot").unwrap_or_default(), "qa-ps:trabalhando");
    }

    /// O banco V2.1 como o real de 12/11: lote único 1 aberto com 6 cards de dois pedidos () e 6
    /// assentos sentados por (cadeira, pessoal), a dev-dados ociosa com o em Fazendo e as outras encerradas.
    fn banco_v21_com_lote_aberto() -> PastaTeste {
        let dir = pasta();
        drop(open(&dir));
        let c = Connection::open(dir.join("maestro.db")).unwrap();
        c.execute_batch(
            "DROP TABLE assentos; DROP TABLE equipes; DROP TABLE lotes;
             CREATE TABLE assentos(cadeira TEXT NOT NULL, pessoal INTEGER NOT NULL, sid TEXT, pedido INTEGER, pasta TEXT, desde INTEGER,
                PRIMARY KEY (cadeira, pessoal));
             DELETE FROM settings WHERE key='migracao_equipes';
             INSERT INTO settings(key,value) VALUES('lote_seq','1'),('lote_atual','1');
             INSERT INTO cards(id,task_id,title,status,tipo,pai_id,lote_id,cadeira,pessoal,assignee) VALUES
                (315,'orquestradora','Migração GCP de Dados','aberto','pedido',NULL,NULL,NULL,0,NULL),
                (316,'orquestradora','Pendências das rotinas','aberto','pedido',NULL,NULL,NULL,0,NULL),
                (318,'orquestradora','Conferir os runs','feito','card',315,1,'pesquisador-dados',0,'s-pq-dados'),
                (321,'orquestradora','Meta','fazendo','card',315,1,'dev-dados',0,'s-dev-dados'),
                (322,'orquestradora','Concorrentes','a_fazer','card',315,1,'dev-dados',0,NULL),
                (324,'orquestradora','Investigar o segfault','revisao','card',316,1,'pesquisador-gcp',0,'s-pq-gcp'),
                (325,'orquestradora','Redeploy','revisao','card',316,1,'dev-gcp',0,'s-dev-gcp'),
                (326,'orquestradora','Investigar o exit -15','a_fazer','card',316,1,'dev-dados',0,NULL);
             INSERT INTO card_notes(card_id,ts,sid,kind,text) VALUES (324,1,'s-pq-gcp','entrega','fiz'), (325,1,'s-dev-gcp','entrega','fiz'),
                (318,1794445522094,'maestro','lote','entrou no lote 1'), (321,1794445522094,'maestro','lote','entrou no lote 1'),
                (324,1794445522094,'maestro','lote','entrou no lote 1');
             INSERT INTO licoes(ts,origem,peso,card_id,pedido_id,lote_id,texto,origem_ref,sid,cadeira) VALUES
                (1,'parecer','normal',318,315,1,'confira o run','nota:t1','s-rev-dados','pesquisador-dados');
             INSERT INTO sessions(id,task_id,name,role,status,created_at,card_id,lote_id,cadeira) VALUES
                ('s-dev-dados','orquestradora','dev-dados','trabalhador','ociosa',1,321,1,'dev-dados'),
                ('s-pq-dados','orquestradora','pesquisador-dados','trabalhador','encerrada',2,318,1,'pesquisador-dados'),
                ('s-dev-gcp','orquestradora','dev-gcp','trabalhador','encerrada',3,325,1,'dev-gcp'),
                ('s-pq-gcp','orquestradora','pesquisador-gcp','trabalhador','encerrada',4,324,1,'pesquisador-gcp'),
                ('s-rev-dados','orquestradora','revisor-dados','revisor','encerrada',5,NULL,1,'revisor-dados'),
                ('s-rev-gcp','orquestradora','revisor-gcp','revisor','encerrada',6,NULL,1,'revisor-gcp');
             INSERT INTO assentos(cadeira,pessoal,sid,pedido,pasta,desde) VALUES
                ('dev-dados',0,'s-dev-dados',315,'/s',1), ('pesquisador-dados',0,'s-pq-dados',315,'/s',2),
                ('dev-gcp',0,'s-dev-gcp',316,'/s',3), ('pesquisador-gcp',0,'s-pq-gcp',316,'/s',4),
                ('revisor-dados',0,'s-rev-dados',NULL,'/s',5), ('revisor-gcp',0,'s-rev-gcp',NULL,'/s',6);",
        )
        .unwrap();
        dir
    }

    fn assentos_e_equipes(conn: &Connection) -> (Vec<(String, i64, String, Option<i64>)>, Vec<(String, i64, Option<i64>)>) {
        let a = conn.prepare("SELECT cadeira, equipe, sid, pedido FROM assentos ORDER BY cadeira").unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).unwrap().map(|x| x.unwrap()).collect();
        let e = conn.prepare("SELECT rig, pedido, numero FROM equipes ORDER BY rig").unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(|x| x.unwrap()).collect();
        (a, e)
    }

    /// Fatia 14: a transição de uma cópia com o lote aberto mantém as sessões sentadas como a equipe 1 do pedido
    /// de cada uma (a revisora, que era por lote, na do pedido da dev do rig dela), sem matar nenhuma: o sid fica
    /// no assento e a que tinha card em Fazendo é retomada no boot. O lote único vira um lote por pedido (o id do
    /// lote é o do pedido) nos cards, nas sessões e nas lições. Backup antes; rodar de novo não mexe em nada.
    #[test]
    fn transicao_do_lote_aberto_mantem_as_sessoes_sentadas_como_equipe_1() {
        let dir = banco_v21_com_lote_aberto();
        let antes = backups_de(&dir, "maestro-pre-equipes-");
        let conn = open(&dir);
        let (assentos, equipes) = assentos_e_equipes(&conn);
        let a = |c: &str, e: i64, s: &str, p: Option<i64>| (c.to_string(), e, s.to_string(), p);
        assert_eq!(assentos, vec![
            a("dev-dados", 315, "s-dev-dados", Some(315)), a("dev-gcp", 316, "s-dev-gcp", Some(316)),
            a("pesquisador-dados", 315, "s-pq-dados", Some(315)), a("pesquisador-gcp", 316, "s-pq-gcp", Some(316)),
            a("revisor-dados", 315, "s-rev-dados", Some(315)), a("revisor-gcp", 316, "s-rev-gcp", Some(316)),
        ], "cada sessão sentada fica no assento da equipe do pedido dela");
        assert_eq!(equipes, vec![("dados".to_string(), 315, Some(1)), ("gcp".to_string(), 316, Some(1))], "equipe 1 de cada rig");
        assert_eq!(lotes_abertos(&conn), vec![315, 316], "um lote por pedido");
        // O lote de cada pedido nasce com a abertura do lote único (a nota "entrou no lote 1"), não com a hora da
        // transição: a troca diária presa desde antes (orq_troca_presa_desde) segue esperando por ele (decisão 12).
        assert_eq!(conta(&conn, "SELECT count(*) FROM lotes WHERE aberto_em=1794445522094"), 2);
        assert_eq!(lotes_abertos_ate(&conn, 1794445522094), vec![315, 316]);
        assert_eq!(lotes_abertos_ate(&conn, 1794445522093), Vec::<i64>::new());
        assert_eq!(conta(&conn, "SELECT count(*) FROM cards WHERE tipo='card' AND lote_id!=pai_id"), 0, "lote_id = pedido");
        let lotes: Vec<(String, Option<i64>)> = conn.prepare("SELECT id, lote_id FROM sessions WHERE id LIKE 's-%' ORDER BY id").unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|x| x.unwrap()).collect();
        assert_eq!(lotes, vec![("s-dev-dados".into(), Some(315)), ("s-dev-gcp".into(), Some(316)), ("s-pq-dados".into(), Some(315)),
                               ("s-pq-gcp".into(), Some(316)), ("s-rev-dados".into(), Some(315)), ("s-rev-gcp".into(), Some(316))]);
        assert_eq!(conta(&conn, "SELECT count(*) FROM licoes WHERE lote_id=315"), 1);
        assert_eq!(setting(&conn, "lote_atual"), None, "o lote único saiu");
        assert_eq!(setting(&conn, "migracao_equipes").as_deref(), Some("1"));
        assert_eq!(setting(&conn, "migracao_equipes_erro"), None);
        assert_eq!(setting(&conn, "retomar_no_boot").as_deref(), Some("s-dev-dados:ociosa"), "a dev-dados com o #321 em Fazendo volta com o histórico");
        let b: Vec<String> = backups_de(&dir, "maestro-pre-equipes-").into_iter().filter(|x| !antes.contains(x)).collect();
        assert_eq!(b.len(), 1, "um backup antes da transição: {b:?}");
        let copia = Connection::open(dir.join("backup").join(&b[0])).unwrap();
        assert_eq!(setting(&copia, "lote_atual").as_deref(), Some("1"), "o backup é o banco de antes");
        assert!(!colunas(&copia, "assentos").contains(&"equipe".to_string()));
        drop((conn, copia));
        let conn = open(&dir);
        assert_eq!(assentos_e_equipes(&conn), (assentos, equipes), "rodar de novo não mexe em nada");
        assert_eq!(backups_de(&dir, "maestro-pre-equipes-").len(), antes.len() + 1);
        assert_eq!(conta(&conn, "SELECT count(*) FROM events WHERE kind='migracao_equipes' AND text LIKE '%lote 1 virou 2 lote(s)%'"), 1);
    }

    /// Sem o backup, a transição não roda (o `abrir_lote` fica recusado com o motivo) e o binário segue de pé com
    /// a equipe = o pedido do assento; resolvido o problema, o boot seguinte transiciona.
    #[test]
    fn transicao_sem_backup_aborta_e_o_quadro_segue_de_pe() {
        let dir = banco_v21_com_lote_aberto();
        std::fs::remove_dir_all(dir.join("backup")).ok();
        std::fs::write(dir.join("backup"), "não é pasta").unwrap();
        let conn = open(&dir);
        assert!(setting(&conn, "migracao_equipes_erro").unwrap().contains("backup"));
        assert_eq!(setting(&conn, "migracao_equipes"), None);
        assert!(colunas(&conn, "assentos").contains(&"equipe".to_string()), "o esquema vale mesmo assim");
        assert_eq!(conta(&conn, "SELECT count(*) FROM assentos WHERE sid IS NOT NULL"), 6, "nenhum assento perdido");
        drop(conn);
        std::fs::remove_file(dir.join("backup")).unwrap();
        let conn = open(&dir);
        assert_eq!(setting(&conn, "migracao_equipes").as_deref(), Some("1"));
        assert_eq!(setting(&conn, "migracao_equipes_erro"), None);
    }

    /// Achado da revisão da fatia 14: o boot com o backup falho não pode estragar a transição do boot seguinte.
    /// Resolvido o backup, o banco fica igual ao do caminho feliz: as revisoras na equipe do pedido da dev do rig
    /// delas (não na 0, a da avulsa), a equipe 1 de cada rig, o `lote_id` das sessões e a retomada da dev-dados
    /// com o em Fazendo, que o boot degradado guardou em vez de perder.
    #[test]
    fn boot_com_backup_falho_nao_estraga_a_transicao_do_boot_seguinte() {
        let feliz = banco_v21_com_lote_aberto();
        let conn = open(&feliz);
        let esperado = assentos_e_equipes(&conn);
        let sessoes = |c: &Connection| -> Vec<(String, Option<i64>)> {
            c.prepare("SELECT id, lote_id FROM sessions WHERE id LIKE 's-%' ORDER BY id").unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|x| x.unwrap()).collect()
        };
        let sessoes_esperadas = sessoes(&conn);
        drop(conn);
        let dir = banco_v21_com_lote_aberto();
        std::fs::remove_dir_all(dir.join("backup")).ok();
        std::fs::write(dir.join("backup"), "não é pasta").unwrap();
        let conn = open(&dir);
        assert!(setting(&conn, "migracao_equipes_erro").is_some());
        assert_eq!(setting(&conn, "retomar_no_boot"), None, "com o lote parado, nada é retomado neste boot");
        drop(conn);
        std::fs::remove_file(dir.join("backup")).unwrap();
        let conn = open(&dir);
        assert_eq!(setting(&conn, "migracao_equipes").as_deref(), Some("1"));
        assert_eq!(assentos_e_equipes(&conn), esperado, "igual à transição sem o boot degradado no meio");
        assert_eq!(sessoes(&conn), sessoes_esperadas);
        assert_eq!(lotes_abertos(&conn), vec![315, 316]);
        assert_eq!(setting(&conn, "retomar_no_boot").as_deref(), Some("s-dev-dados:ociosa"), "a dev-dados com o #321 em Fazendo volta");
        assert_eq!(setting(&conn, "retomar_apos_equipes"), None);
        drop(conn);
        let conn = open(&dir);
        assert_eq!(setting(&conn, "retomar_no_boot"), None, "a retomada guardada vale uma vez só");
    }

    #[test]
    fn chave_antiga_de_retomar_nao_sobrevive_ao_boot_sem_lote_vivo() {
        // Pausa de 10/11: a chave aponta o chefe 65cfee5b, que a V1 não retoma (proposta, seção 8).
        let dir = banco_antigo();
        drop(open(&dir));
        Connection::open(dir.join("maestro.db")).unwrap()
            .execute("INSERT OR REPLACE INTO settings VALUES('retomar_no_boot','chefe-vivo:ociosa')", []).unwrap();
        let conn = open(&dir);
        assert_eq!(setting(&conn, "retomar_no_boot"), None);
    }

    #[test]
    fn sid_da_orquestradora_mora_nas_duas_sentinelas() {
        let dir = pasta();
        let conn = open(&dir);
        assert_eq!(orquestradora_sid(&conn), None);
        gravar_orquestradora_sid(&conn, "sid-1");
        assert_eq!(orquestradora_sid(&conn).as_deref(), Some("sid-1"));
        assert_eq!(conta(&conn, "SELECT count(*) FROM tasks WHERE chief='sid-1' AND id IN ('orquestradora','orquestradora-pessoal')"), 2);
        conn.execute("UPDATE tasks SET chief='' WHERE id='orquestradora'", []).unwrap();
        assert_eq!(orquestradora_sid(&conn), None, "chief vazio é o mesmo que sem sid");
    }

    #[test]
    fn sentinelas_voltam_se_alguem_as_apagar() {
        let dir = pasta();
        let conn = open(&dir);
        conn.execute("DELETE FROM tasks WHERE id LIKE 'orquestradora%'", []).unwrap();
        garantir_sentinelas(&conn, &dir);
        confere_esquema_v1(&conn, &dir);
    }

    #[test]
    fn sessao_conhecida_e_fim_da_sessao() {
        let dir = pasta();
        let conn = open(&dir);
        assert!(!sessao_conhecida(&conn, "x"));
        conn.execute("INSERT INTO sessions(id,task_id,role,status,created_at,ended_at) VALUES('x','orquestradora','orquestradora','encerrada',1,99)", []).unwrap();
        assert!(sessao_conhecida(&conn, "x"));
        assert_eq!(fim_da_sessao(&conn, "x"), Some(99));
    }

    #[test]
    fn pendentes_redirecionar_e_marcar() {
        let dir = pasta();
        let conn = open(&dir);
        conn.execute_batch(
            "INSERT INTO sessions(id,name) VALUES ('trab','trabalhador-1');
             INSERT INTO messages(ts,task_id,from_sid,to_sid,text,delivered_at) VALUES
                (1,'orquestradora','patrick','velho','primeira',NULL),
                (2,'orquestradora','trab',   'velho','segunda', NULL),
                (3,'orquestradora','patrick','velho','já lida', 5),
                (4,'orquestradora','patrick','outro','de outro',NULL);",
        )
        .unwrap();
        assert_eq!(redirecionar_pendentes(&conn, "velho", "novo"), 2);
        let p = pendentes(&conn, "novo");
        assert_eq!(p.iter().map(|m| m.texto.as_str()).collect::<Vec<_>>(), ["primeira", "segunda"]);
        assert_eq!(p[1].nome_de.as_deref(), Some("trabalhador-1"));
        let ids: Vec<i64> = p.iter().map(|m| m.id).collect();
        marcar_entregues(&conn, &ids);
        assert!(pendentes(&conn, "novo").is_empty());
        // A mensagem já entregue não é mexida.
        assert_eq!(conta(&conn, "SELECT count(*) FROM messages WHERE to_sid='velho'"), 1);
    }

    #[test]
    fn redirecionar_deixa_o_aviso_de_contexto_com_a_sessao_velha() {
        let dir = pasta();
        let conn = open(&dir);
        let aviso = crate::core::aviso_de_contexto("orquestradora");
        conn.execute(
            "INSERT INTO messages(ts,task_id,from_sid,to_sid,text) VALUES (1,'orquestradora','maestro','velho',?1),
                (2,'orquestradora','patrick','velho',?1),
                (3,'orquestradora','maestro','velho','outro recado do Maestro')",
            params![aviso]).unwrap();
        assert_eq!(redirecionar_pendentes(&conn, "velho", "novo"), 2);
        let p = pendentes(&conn, "novo");
        assert_eq!(p.iter().map(|m| m.de.as_str()).collect::<Vec<_>>(), ["patrick", "maestro"], "só o aviso do Maestro fica");
        assert!(pendentes(&conn, "velho").is_empty(), "o aviso da velha fica marcado como entregue");
        assert_eq!(conta(&conn, "SELECT count(*) FROM messages"), 3, "nada apagado");
    }

    #[test]
    fn responder_ao_patrick_grava_mensagem_entregue_no_chat() {
        let dir = pasta();
        let conn = open(&dir);
        let id = responder_ao_patrick(&conn, "orq-sid", "oi, Patrick");
        let (task, de, para, texto, entregue): (String, String, String, String, Option<i64>) = conn
            .query_row("SELECT task_id,from_sid,to_sid,text,delivered_at FROM messages WHERE id=?1", params![id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap();
        assert_eq!((task.as_str(), de.as_str(), para.as_str(), texto.as_str()), ("orquestradora", "orq-sid", "patrick", "oi, Patrick"));
        assert!(entregue.is_some());
    }

    #[test]
    fn aviso_ao_patrick_aparece_no_chat_e_nao_entra_no_inbox_da_orquestradora() {
        let dir = pasta();
        let conn = open(&dir);
        let id = aviso_ao_patrick(&conn, "depende-de-mim", "card #9 na mesa");
        let (task, de, para, entregue): (String, String, String, Option<i64>) = conn
            .query_row("SELECT task_id,from_sid,to_sid,delivered_at FROM messages WHERE id=?1", params![id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .unwrap();
        assert_eq!((task.as_str(), de.as_str(), para.as_str()), ("orquestradora", "rotina:depende-de-mim", "patrick"));
        assert!(entregue.is_some(), "nasce entregue: ninguém a consome");
        let snap = snapshot(&conn);
        let chat: Vec<&str> = snap["chat"].as_array().unwrap().iter().map(|m| m["from_sid"].as_str().unwrap()).collect();
        assert_eq!(chat, ["rotina:depende-de-mim"], "aparece no chat do Patrick");
        assert_eq!(conta(&conn, "SELECT count(*) FROM messages WHERE to_sid!='patrick'"), 0, "nada para a orquestradora");
    }

    #[test]
    fn snapshot_traz_o_chat_so_entre_patrick_e_orquestradora_em_ordem() {
        let dir = pasta();
        let conn = open(&dir);
        conn.execute_batch(
            "INSERT INTO messages(ts,task_id,from_sid,to_sid,text) VALUES
                (1,'orquestradora','patrick','orq-1','pergunta'),
                (2,'orquestradora','maestro','orq-1','aviso do sistema'),
                (3,'orquestradora','orq-1','patrick','resposta'),
                (4,'abc1234567','patrick','chefe-antigo','recado antigo'),
                (5,'orquestradora','orq-2','patrick','resposta depois da troca de sid');",
        )
        .unwrap();
        let snap = snapshot(&conn);
        let chat: Vec<&str> = snap["chat"].as_array().unwrap().iter().map(|m| m["text"].as_str().unwrap()).collect();
        assert_eq!(chat, ["pergunta", "resposta", "resposta depois da troca de sid"]);
    }

    #[test]
    fn chat_no_snapshot_guarda_as_200_ultimas() {
        let dir = pasta();
        let conn = open(&dir);
        for i in 0..230 {
            conn.execute("INSERT INTO messages(ts,task_id,from_sid,to_sid,text) VALUES(?1,'orquestradora','patrick','orq',?2)", params![i, i.to_string()]).unwrap();
        }
        let snap = snapshot(&conn);
        let chat = snap["chat"].as_array().unwrap();
        assert_eq!(chat.len(), 200);
        assert_eq!(chat[0]["text"], "30");
        assert_eq!(chat[199]["text"], "229");
    }

    #[test]
    fn boot_volta_sentinela_para_rodando_se_alguem_a_mudou() {
        // Binário anterior (main) abrindo o banco migrado marca as sentinelas como 'interrompida'.
        let dir = banco_antigo();
        drop(open(&dir));
        Connection::open(dir.join("maestro.db"))
            .unwrap()
            .execute("UPDATE tasks SET status='interrompida', finished_at=99 WHERE id LIKE 'orquestradora%'", [])
            .unwrap();
        let conn = open(&dir);
        confere_esquema_v1(&conn, &dir);
        assert_eq!(
            conta(&conn, "SELECT count(*) FROM tasks WHERE id LIKE 'orquestradora%' AND finished_at IS NULL"),
            2
        );
    }

    #[test]
    fn um_so_pedido_de_agenda_aberto_por_agenda() {
        let dir = pasta();
        let conn = open(&dir);
        let ins = "INSERT INTO cards(task_id,title,tipo,status,agenda_id) VALUES('orquestradora','Agenda 2','pedido','aberto',2)";
        conn.execute(ins, []).unwrap();
        assert!(conn.execute(ins, []).is_err(), "segundo pedido aberto da mesma agenda deveria ser recusado");
        conn.execute("UPDATE cards SET status='feito'", []).unwrap();
        conn.execute(ins, []).unwrap();
        conn.execute("UPDATE cards SET arquivado='cancelado' WHERE status='aberto'", []).unwrap();
        conn.execute(ins, []).unwrap();
    }

    #[test]
    fn arquivar_tarefa_nao_apaga_nada() {
        let dir = banco_antigo();
        let conn = open(&dir);
        let antes: Vec<i64> = ["cards", "card_notes", "messages", "questions", "events", "sessions"]
            .iter()
            .map(|t| conta(&conn, &format!("SELECT count(*) FROM {t}")))
            .collect();
        arquivar_task(&conn, "abc1234567").unwrap();
        let depois: Vec<i64> = ["cards", "card_notes", "messages", "questions", "events", "sessions"]
            .iter()
            .map(|t| conta(&conn, &format!("SELECT count(*) FROM {t}")))
            .collect();
        assert_eq!(antes, depois);
        assert_eq!(conta(&conn, "SELECT count(*) FROM tasks WHERE id='abc1234567' AND status='arquivada'"), 1);
        // Arquivar de novo não quebra.
        arquivar_task(&conn, "abc1234567").unwrap();
    }

    #[test]
    fn arquivar_recusa_sentinela_tarefa_rodando_e_inexistente() {
        let dir = banco_antigo();
        let conn = open(&dir);
        for s in SENTINELAS {
            assert!(arquivar_task(&conn, s).is_err(), "{s} não pode ser arquivada");
        }
        conn.execute("UPDATE tasks SET status='rodando' WHERE id='def1234567'", []).unwrap();
        assert!(arquivar_task(&conn, "def1234567").is_err());
        assert!(arquivar_task(&conn, "naoexiste0").is_err());
        assert_eq!(conta(&conn, "SELECT count(*) FROM tasks WHERE status='arquivada'"), 0);
    }

    #[test]
    fn sentinela_e_recusada_e_tarefa_comum_nao() {
        for s in SENTINELAS {
            assert!(recusa_sentinela(s).is_err());
        }
        assert!(recusa_sentinela("abc1234567").is_ok());
    }

    #[test]
    fn snapshot_esconde_card_arquivado_e_traz_colunas_novas() {
        let dir = banco_antigo();
        let conn = open(&dir);
        conn.execute("UPDATE cards SET arquivado='arquivado' WHERE title='Card aberto'", []).unwrap();
        let snap = snapshot(&conn);
        let cards = snap["cards"].as_array().unwrap();
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0]["title"], "Card antigo");
        for c in COLUNAS_NOVAS_CARDS.iter().filter(|c| **c != "delivered_by") {
            assert!(cards[0].get(*c).is_some(), "snapshot sem cards.{c}");
        }
        assert!(snap["sessions"][0].get("lote_id").is_some());
        let orq = snap["tasks"].as_array().unwrap().iter().find(|t| t["id"] == "orquestradora-pessoal").unwrap();
        assert_eq!(orq["personal"], 1);
    }

    /// Esquema da V1 instalada (sem as colunas da V2), com um lote fechado, um pedido pessoal e lições.
    const ESQUEMA_V1: &str = "
        CREATE TABLE tasks(id TEXT PRIMARY KEY, title TEXT, prompt TEXT, cwd TEXT, status TEXT,
            created_at INTEGER, finished_at INTEGER, summary TEXT, chief TEXT, taskdex_url TEXT, personal INTEGER DEFAULT 0);
        CREATE TABLE sessions(id TEXT PRIMARY KEY, task_id TEXT, name TEXT, role TEXT, cwd TEXT, status TEXT,
            parent TEXT, created_at INTEGER, ended_at INTEGER, transcript TEXT,
            tokens_in INTEGER DEFAULT 0, tokens_out INTEGER DEFAULT 0, tokens_cache INTEGER DEFAULT 0, ctx INTEGER DEFAULT 0,
            card_id INTEGER, lote_id INTEGER);
        CREATE TABLE cards(id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT, title TEXT, description TEXT, criteria TEXT,
            status TEXT, assignee TEXT, reviewer TEXT, created_by TEXT, created_at INTEGER, updated_at INTEGER,
            done_at INTEGER, taskdex_synced INTEGER DEFAULT 0, delivered_by TEXT, tipo TEXT DEFAULT 'card', pai_id INTEGER,
            lote_id INTEGER, pasta TEXT, pessoal INTEGER DEFAULT 0, taskdex_url TEXT, origem TEXT, origem_ref TEXT,
            agenda_id INTEGER, arquivado TEXT, taskdex_dia TEXT);
        CREATE TABLE card_notes(id INTEGER PRIMARY KEY AUTOINCREMENT, card_id INTEGER, ts INTEGER, sid TEXT, kind TEXT, text TEXT);
        CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT);
        CREATE TABLE licoes(id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER, origem TEXT, peso TEXT, card_id INTEGER,
            pedido_id INTEGER, lote_id INTEGER, pasta TEXT, texto TEXT, origem_ref TEXT UNIQUE, sid TEXT);
        INSERT INTO settings(key,value) VALUES ('lote_seq','2'), ('lote_atual','');
        INSERT INTO cards(id,task_id,title,status,tipo,pai_id,lote_id,pessoal) VALUES
            (1,'orquestradora','Pedido Acme','aberto','pedido',NULL,NULL,0),
            (2,'orquestradora','Card Acme','feito','card',1,1,0),
            (3,'orquestradora','Card Acme aberto','a_fazer','card',1,NULL,0),
            (4,'orquestradora-pessoal','Pedido pessoal','aberto','pedido',NULL,NULL,1),
            (5,'orquestradora-pessoal','Card pessoal','feito','card',4,2,1),
            (6,'orquestradora','Card arquivado','a_fazer','card',1,NULL,0);
        UPDATE cards SET arquivado='arquivado' WHERE id=6;
        INSERT INTO card_notes(card_id,ts,sid,kind,text) VALUES (2,1,'patrick','reprovado','faltou a prova'), (5,2,'rev','parecer_nao_passa','sem teste');
        INSERT INTO licoes(ts,origem,peso,card_id,pedido_id,lote_id,texto,origem_ref,sid) VALUES
            (1,'reprovacao','alto',2,1,1,'faltou a prova','nota:1','patrick'),
            (2,'parecer','normal',5,4,2,'sem teste','nota:2','rev');
        INSERT INTO sessions(id,task_id,name,role,status,created_at,card_id,lote_id) VALUES
            ('trab-2','orquestradora','trabalhador-2','trabalhador','encerrada',1,2,1);";

    fn banco_v1() -> PastaTeste {
        let p = pasta();
        Connection::open(p.join("maestro.db")).unwrap().execute_batch(ESQUEMA_V1).unwrap();
        p
    }

    fn contagens(conn: &Connection) -> Vec<i64> {
        ["cards WHERE tipo='card'", "cards WHERE tipo='pedido'", "licoes", "card_notes", "sessions"]
            .iter()
            .map(|t| conta(conn, &format!("SELECT count(*) FROM {t}")))
            .chain([conta(conn, "SELECT count(DISTINCT lote_id) FROM cards WHERE lote_id IS NOT NULL")])
            .collect()
    }

    /// Os backups da migração V2 (a transição das equipes, fatia 14, tem os dela: `backups_de`).
    fn backups(dir: &Path) -> Vec<String> {
        backups_de(dir, "maestro-pre-v2-")
    }

    fn backups_de(dir: &Path, prefixo: &str) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir.join("backup")).map(|it| it.filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| n.starts_with(prefixo)).collect()).unwrap_or_default();
        v.sort();
        v
    }

    /// Fatia 17: o banco de antes da V2.3 ganha `risco`/`risco_motivo` sem mudar status nenhum; os cards que já
    /// existiam ficam com risco NULL (legado), e reabrir não quebra nada.
    #[test]
    fn migracao_do_risco_mantem_os_cards_e_deixa_o_legado_null() {
        let dir = banco_antigo();
        let antes: Vec<(i64, String)> = {
            let c = Connection::open(dir.join("maestro.db")).unwrap();
            let v: Vec<(i64, String)> = c.prepare("SELECT id,status FROM cards ORDER BY id").unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|x| x.unwrap()).collect();
            v
        };
        for _ in 0..2 {
            let conn = open(&dir);
            let cols = colunas(&conn, "cards");
            assert!(cols.contains(&"risco".to_string()) && cols.contains(&"risco_motivo".to_string()), "{cols:?}");
            let depois: Vec<(i64, String)> = conn.prepare("SELECT id,status FROM cards WHERE tipo='card' AND id<=2 ORDER BY id").unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|x| x.unwrap()).collect();
            assert_eq!(depois, antes);
            assert_eq!(conta(&conn, "SELECT count(*) FROM cards WHERE risco IS NOT NULL OR risco_motivo IS NOT NULL"), 0);
        }
    }

    /// Revisor e QA separados (fatia 02, ADR 008): o banco de antes ganha `muda_comportamento` sem mudar status
    /// nenhum; os cards que já existiam ficam com NULL (legado), reabrir não quebra nada e o snapshot leva o campo.
    #[test]
    fn migracao_da_marca_mantem_os_cards_e_deixa_o_legado_null() {
        let dir = banco_antigo();
        let antes: Vec<(i64, String)> = {
            let c = Connection::open(dir.join("maestro.db")).unwrap();
            let v: Vec<(i64, String)> = c.prepare("SELECT id,status FROM cards ORDER BY id").unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|x| x.unwrap()).collect();
            v
        };
        for _ in 0..2 {
            let conn = open(&dir);
            assert!(colunas(&conn, "cards").contains(&"muda_comportamento".to_string()));
            let depois: Vec<(i64, String)> = conn.prepare("SELECT id,status FROM cards WHERE tipo='card' AND id<=2 ORDER BY id").unwrap()
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|x| x.unwrap()).collect();
            assert_eq!(depois, antes);
            assert_eq!(conta(&conn, "SELECT count(*) FROM cards WHERE muda_comportamento IS NOT NULL"), 0);
            let snap = snapshot(&conn);
            let c = &snap["cards"].as_array().unwrap()[0];
            assert!(c.get("muda_comportamento").is_some_and(|v| v.is_null()), "snapshot sem cards.muda_comportamento: {c}");
        }
    }

    #[test]
    fn migracao_v2_faz_backup_alters_e_backfill_sem_perder_nada() {
        let dir = banco_v1();
        let antes = contagens(&Connection::open(dir.join("maestro.db")).unwrap());
        let conn = open(&dir);
        assert_eq!(contagens(&conn), antes, "contagens de cards, pedidos, lições, notas, sessões e lotes iguais");
        for t in ["cards", "sessions", "licoes"] {
            assert!(colunas(&conn, t).contains(&"cadeira".to_string()), "{t} sem cadeira");
        }
        // Fatia 14: o mesmo boot já põe a equipe na chave do assento.
        assert_eq!(colunas(&conn, "assentos"), ["cadeira", "pessoal", "equipe", "sid", "pedido", "pasta", "desde"]);
        assert_eq!(conta(&conn, "SELECT count(*) FROM assentos"), 0, "assentos começa vazia");
        let cadeiras: Vec<(i64, Option<String>)> = conn.prepare("SELECT id, cadeira FROM cards ORDER BY id").unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|x| x.unwrap()).collect();
        assert_eq!(cadeiras, vec![
            (1, None), (2, Some("dev-dados".into())), (3, Some("dev-dados".into())),
            (4, None), (5, Some("dev-pessoal".into())), (6, Some("dev-dados".into())),
        ]);
        assert_eq!(conta(&conn, "SELECT count(*) FROM licoes WHERE card_id IS NOT NULL AND cadeira IS NULL"), 0, "nenhuma lição com card fica sem cadeira");
        assert_eq!(conta(&conn, "SELECT count(*) FROM licoes WHERE card_id=5 AND cadeira='dev-pessoal'"), 1);
        assert_eq!(conta(&conn, "SELECT count(*) FROM sessions WHERE cadeira IS NOT NULL"), 0, "sessão da V1 fica sem cadeira");
        assert_eq!(setting(&conn, "migracao_v2").as_deref(), Some("1"));
        assert_eq!(setting(&conn, "migracao_v2_erro"), None);
        // O backup é o banco de antes: sem a coluna nova e com os mesmos dados.
        let b = backups(&dir);
        assert_eq!(b.len(), 1, "{b:?}");
        assert!(b[0].starts_with("maestro-pre-v2-") && b[0].ends_with(".db"), "{b:?}");
        let copia = Connection::open(dir.join("backup").join(&b[0])).unwrap();
        assert!(!colunas(&copia, "cards").contains(&"cadeira".to_string()));
        assert_eq!(contagens(&copia), antes);
        drop((conn, copia));
        // Rodar de novo não refaz backup nem mexe em nada.
        let conn = open(&dir);
        assert_eq!(backups(&dir).len(), 1);
        assert_eq!(contagens(&conn), antes);
        assert_eq!(conta(&conn, "SELECT count(*) FROM events WHERE kind='migracao_v2'"), 1);
    }

    /// Fatia 08: a migração roda já com o rig por sistema. Os cards abertos vão para a `dev-dados` (a padrão
    /// Acme) e a `dev-pessoal`, o esquema traz `cards.depende_de`, e a 1ª mensagem pós-instalação lista os
    /// cards abertos com a cadeira sugerida pelo sistema citado. Rodar de novo não duplica nada.
    #[test]
    fn migracao_v2_com_rig_por_sistema_poe_os_cards_na_dev_dados_e_sugere_a_cadeira() {
        let dir = banco_v1();
        Connection::open(dir.join("maestro.db")).unwrap().execute_batch(
            "INSERT INTO cards(id,task_id,title,description,status,tipo,pai_id,lote_id,pessoal) VALUES
                (7,'orquestradora','Corrigir a scheduled query do BigQuery','no projeto data-resources','a_fazer','card',1,NULL,0),
                (8,'orquestradora','Lambda de preços','aumentar a memória','fazendo','card',1,NULL,0),
                (9,'orquestradora','Notebook do Mercado','ajustar o filtro','a_fazer','card',1,NULL,0),
                (10,'orquestradora','Classes de s3cret','sem sistema citado','a_fazer','card',1,NULL,0),
                (11,'orquestradora','Cutover: Hub lendo da plataforma de dados e rotinas do GCP pausadas','repontar e pausar','a_fazer','card',1,NULL,0);").unwrap();
        let conn = open(&dir);
        assert!(colunas(&conn, "cards").contains(&"depende_de".to_string()));
        assert_eq!(conta(&conn, "SELECT count(*) FROM cards WHERE id IN (3,7,8,9,10,11) AND cadeira='dev-dados'"), 6, "os abertos Acme vão para a dev-dados");
        let aviso = setting(&conn, "migracao_v2_aviso").expect("1ª mensagem pós-instalação");
        assert!(aviso.contains("rig por sistema") && aviso.contains("Os 6 cards abertos") && aviso.contains("reenderecar_card") && aviso.contains("depende_de"), "{aviso}");
        for linha in ["#3 \"Card Acme aberto\": dev-dados (fica)", "#7 \"Corrigir a scheduled query do BigQuery\": dev-dados → sugerida dev-gcp",
                      "#8 \"Lambda de preços\": dev-dados → sugerida dev-aws", "#9 \"Notebook do Mercado\": dev-dados (fica)",
                      "#10 \"Classes de s3cret\": dev-dados (fica)",
                      "#11 \"Cutover: Hub lendo da plataforma de dados e rotinas do GCP pausadas\": dev-dados (cita dados e gcp: confira; se escreve em mais de um, um card por sistema com depende_de)"] {
            assert!(aviso.contains(linha), "sem \"{linha}\" em: {aviso}");
        }
        assert!(!aviso.contains("#2 ") && !aviso.contains("#5 ") && !aviso.contains("#6 "), "feito e arquivado ficam de fora: {aviso}");
        drop(conn);
        let conn = open(&dir);
        assert_eq!(backups(&dir).len(), 1, "rodar de novo não refaz backup");
        assert_eq!(setting(&conn, "migracao_v2_aviso"), Some(aviso), "nem refaz o aviso");
        assert_eq!(conta(&conn, "SELECT count(*) FROM events WHERE kind='migracao_v2'"), 1);
    }

    #[test]
    fn cadeira_sugerida_pelo_sistema_mais_citado_no_card() {
        let rig = crate::rig::Rig::embutido();
        let s = |t: &str, d: &str, p: bool| cadeira_sugerida(&rig, t, d, p).unwrap();
        assert_eq!(s("Ajustar o Cloud Run da API", "", false), "dev-gcp");
        // Só escrita trava (refinamento): card só de leitura vai ao pesquisador do rig, fora da fila de escrita.
        assert_eq!(s("Investigar o segfault da CF x", "a Cloud Function no GCP", false), "pesquisador-gcp");
        assert_eq!(s("Conferir os runs do notebook-4BO9", "Só leitura: list_pipeline_runs. Nada alterado na plataforma de dados.", false), "pesquisador-dados");
        // "_" cola na palavra: dados_client.py não é citação da plataforma de dados.
        assert_eq!(citacoes("dados_client.py l59", "dados"), 0);
        assert_eq!(s("Glue job do ProcessDailyRevenue", "", false), "dev-aws");
        assert_eq!(s("Redeploy do sirius-precificacao", "", false), "dev-aws");
        assert_eq!(s("notebook da plataforma de dados", "roda em paralelo ao GCP e ao BigQuery", false), "dev-dados", "o título pesa mais");
        assert_eq!(s("Hub lendo da plataforma de dados e rotinas do GCP pausadas", "", false), "dev-dados", "empate fica no rig da padrão");
        assert_eq!(s("Lambdas e buckets", "", false), "dev-dados", "termo só como palavra inteira");
        assert_eq!(s("qualquer coisa", "", false), "dev-dados", "sem sistema citado: a padrão");
        assert_eq!(s("lambda pessoal", "", true), "dev-pessoal", "pessoal fica no rig pessoal");
        // Card que cita dois sistemas não sai como "(fica)" calado: o aviso manda conferir e separar por sistema.
        assert_eq!(sistemas_citados("Cutover: Hub lendo da plataforma de dados e rotinas do GCP pausadas", ""), vec!["dados", "gcp"]);
        assert_eq!(sistemas_citados("Glue job", ""), vec!["aws"]);
    }

    /// G2: card de task pessoal da V1 (pessoal=0, task personal=1) vai para a padrão pessoal, e as padrões
    /// vêm do catálogo vigente no disco, não de nomes fixos.
    #[test]
    fn migracao_v2_usa_task_pessoal_e_a_padrao_do_catalogo_vigente() {
        let dir = banco_v1();
        Connection::open(dir.join("maestro.db")).unwrap().execute_batch(
            "INSERT INTO tasks(id,title,status,personal) VALUES('t-pessoal','antiga','concluida',1);
             INSERT INTO cards(id,task_id,title,status,tipo,pessoal) VALUES(7,'t-pessoal','Card V1 pessoal','feito','card',0);",
        ).unwrap();
        let rig = crate::rig::pasta(&dir);
        std::fs::create_dir_all(&rig).unwrap();
        std::fs::write(rig.join("rig.yaml"), crate::rig::RIG_EMBUTIDO
            .replace("nome: dev-dados", "nome: executor").replace("nome: dev-pessoal", "nome: secretaria")).unwrap();
        let conn = open(&dir);
        let cadeira = |id: i64| -> Option<String> { conn.query_row("SELECT cadeira FROM cards WHERE id=?1", params![id], |r| r.get(0)).unwrap() };
        assert_eq!(cadeira(7).as_deref(), Some("secretaria"), "task pessoal → padrão pessoal");
        assert_eq!(cadeira(5).as_deref(), Some("secretaria"));
        assert_eq!(cadeira(3).as_deref(), Some("executor"));
        assert_eq!(conta(&conn, "SELECT count(*) FROM licoes WHERE card_id=5 AND cadeira='secretaria'"), 1);
    }

    /// Card aberto da V1 de task pessoal (pessoal=0, task personal=1): o backfill o põe numa cadeira do modo
    /// pessoal e também o marca como pessoal, senão a regra dos cards abertos recusaria todo rig.yaml.
    #[test]
    fn migracao_v2_card_aberto_de_task_pessoal_nao_trava_o_rig() {
        let dir = banco_v1();
        Connection::open(dir.join("maestro.db")).unwrap().execute_batch(
            "INSERT INTO tasks(id,title,status,personal) VALUES('t-pessoal','antiga','concluida',1);
             INSERT INTO cards(id,task_id,title,status,tipo,pessoal) VALUES(7,'t-pessoal','Card V1 pessoal','a_fazer','card',0);",
        ).unwrap();
        let conn = open(&dir);
        let (cadeira, pessoal): (String, i64) = conn
            .query_row("SELECT cadeira, COALESCE(pessoal,0) FROM cards WHERE id=7", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((cadeira.as_str(), pessoal), ("dev-pessoal", 1));
        let abertos = crate::rig::cards_abertos(&conn);
        let (_, erro, _) = crate::rig::escolher(Some(crate::rig::RIG_EMBUTIDO), None, &abertos, &[]);
        assert!(erro.is_none(), "{erro:?}");
    }

    #[test]
    fn migracao_v2_sem_backup_aborta_o_backfill_e_o_quadro_segue_de_pe() {
        let dir = banco_v1();
        let antes = contagens(&Connection::open(dir.join("maestro.db")).unwrap());
        // `backup` como arquivo: a pasta do backup não pode ser criada.
        std::fs::write(dir.join("backup"), "não é pasta").unwrap();
        let conn = open(&dir);
        assert_eq!(contagens(&conn), antes);
        assert_eq!(conta(&conn, "SELECT count(*) FROM cards WHERE cadeira IS NOT NULL"), 0, "nenhum backfill sem backup");
        assert_eq!(conta(&conn, "SELECT count(*) FROM licoes WHERE cadeira IS NOT NULL"), 0, "nenhum backfill sem backup");
        // Só o abrir_lote fica recusado: o binário V2 segue lendo o quadro, as sessões e as lições.
        for t in ["cards", "sessions", "licoes"] {
            assert!(colunas(&conn, t).contains(&"cadeira".to_string()), "{t} sem cadeira: o binário V2 quebraria");
        }
        assert_eq!(conta(&conn, "SELECT count(*) FROM assentos"), 0);
        assert_eq!(crate::board::ler(&conn, 2).map(|c| c.title), Some("Card Acme".to_string()));
        assert_eq!(crate::board::cards_do_lote(&conn, 1).len(), 1, "o lote não some (o vigiar_lote o fecharia)");
        let snap = snapshot(&conn);
        assert_eq!(snap["cards"].as_array().unwrap().len(), 5, "os 5 cards não arquivados no quadro");
        assert_eq!(snap["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(snap["licoes"].as_array().unwrap().len(), 2);
        assert_eq!(setting(&conn, "migracao_v2"), None);
        let erro = setting(&conn, "migracao_v2_erro").unwrap();
        assert!(erro.contains("backup"), "{erro}");
        assert_eq!(conta(&conn, "SELECT count(*) FROM events WHERE kind='migracao_v2'"), 1);
        drop(conn);
        // Resolvido o problema, o boot seguinte migra e limpa o erro.
        std::fs::remove_file(dir.join("backup")).unwrap();
        let conn = open(&dir);
        assert_eq!(setting(&conn, "migracao_v2").as_deref(), Some("1"));
        assert_eq!(setting(&conn, "migracao_v2_erro"), None);
        assert_eq!(backups(&dir).len(), 1, "o backfill só roda com backup");
        assert_eq!(conta(&conn, "SELECT count(*) FROM cards WHERE cadeira='dev-pessoal'"), 1);
        assert_eq!(contagens(&conn), antes);
    }

    #[test]
    fn snapshot_traz_as_30_ultimas_licoes_e_a_contagem() {
        let dir = pasta();
        let conn = open(&dir);
        for i in 0..35 {
            conn.execute("INSERT INTO licoes(ts,origem,peso,texto,origem_ref) VALUES(1,'parecer','normal',?1,?2)", params![format!("l{i}"), format!("nota:{i}")]).unwrap();
        }
        let snap = snapshot(&conn);
        let l = snap["licoes"].as_array().unwrap();
        assert_eq!((l.len(), snap["licoes_total"].as_i64()), (30, Some(35)));
        assert_eq!(l[0]["texto"], "l34", "a mais nova primeiro");
    }
}
