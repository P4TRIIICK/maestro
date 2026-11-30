use crate::core::{Core, Out};
use crate::db::now;
use rusqlite::params;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use sysinfo::{ProcessesToUpdate, System};

#[derive(Default)]
struct Tokens {
    offset: u64,
    seen: HashSet<String>,
    input: i64,
    output: i64,
    cache: i64,
    ctx: i64,
}

/// Onde o Claude Code do Mac grava o transcript da sessão `sid` aberta em `cwd` (o espelho da sessão da VPS, card
///, grava no mesmo lugar). Nos testes, num HOME de mentira no TMPDIR: nada cai no `~/.claude/projects` real.
pub fn transcript_guess(cwd: &str, sid: &str) -> PathBuf {
    let home = if cfg!(test) { std::env::temp_dir().join("maestro-teste-home").to_string_lossy().to_string() } else { std::env::var("HOME").unwrap_or_default() };
    let slug: String = cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    PathBuf::from(home).join(".claude/projects").join(slug).join(format!("{sid}.jsonl"))
}

fn read_new(path: &PathBuf, offset: &mut u64) -> String {
    let Ok(mut f) = std::fs::File::open(path) else { return String::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len < *offset {
        *offset = 0;
    }
    if f.seek(SeekFrom::Start(*offset)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    // Só consome até a última linha completa.
    let end = buf.iter().rposition(|b| *b == b'\n').map(|i| i + 1).unwrap_or(0);
    *offset += end as u64;
    String::from_utf8_lossy(&buf[..end]).to_string()
}

/// Devolve true se o trecho trouxe uma medição nova do tamanho do contexto.
fn count_tokens(t: &mut Tokens, chunk: &str) -> bool {
    let mut fresh = false;
    for line in chunk.lines() {
        if !line.contains("\"usage\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let m = &v["message"];
        let id = m["id"].as_str().unwrap_or("").to_string();
        if id.is_empty() || !t.seen.insert(id) {
            continue;
        }
        let u = &m["usage"];
        t.input += u["input_tokens"].as_i64().unwrap_or(0);
        t.output += u["output_tokens"].as_i64().unwrap_or(0);
        let cache = u["cache_creation_input_tokens"].as_i64().unwrap_or(0) + u["cache_read_input_tokens"].as_i64().unwrap_or(0);
        t.cache += cache;
        // Tamanho do contexto = tudo que entrou na última chamada (subagentes não contam).
        if v["isSidechain"].as_bool() != Some(true) {
            t.ctx = u["input_tokens"].as_i64().unwrap_or(0) + cache;
            fresh = true;
        }
    }
    fresh
}

/// Tokens (entrada, saída, cache, contexto) de um transcript inteiro, contados como o vigia conta (testes).
#[cfg(test)]
pub fn tokens_do_transcript(path: &PathBuf) -> (i64, i64, i64, i64) {
    let mut t = Tokens::default();
    let chunk = read_new(path, &mut t.offset);
    count_tokens(&mut t, &chunk);
    (t.input, t.output, t.cache, t.ctx)
}

pub fn spawn(core: Arc<Core>) {
    // Sistema: CPU, memória, processos claude.
    let c = core.clone();
    core.rt.spawn(async move {
        let mut sys = System::new();
        let mut hist_cpu: Vec<f32> = Vec::new();
        let mut hist_mem: Vec<f32> = Vec::new();
        // Varrer todos os processos é a parte cara do ciclo: só a cada 3 ciclos (6 s); CPU e memória seguem a cada 2 s.
        let mut ciclo = 0u32;
        let mut claude_mem = 0u64;
        let mut claude_n = 0;
        loop {
            sys.refresh_cpu_usage();
            sys.refresh_memory();
            if ciclo % 3 == 0 {
                sys.refresh_processes(ProcessesToUpdate::All);
                claude_mem = 0;
                claude_n = 0;
                for p in sys.processes().values() {
                    let n = p.name().to_string_lossy().to_lowercase();
                    if n == "claude" || n.starts_with("claude ") {
                        claude_mem += p.memory();
                        claude_n += 1;
                    }
                }
            }
            ciclo = ciclo.wrapping_add(1);
            let cpu = sys.global_cpu_usage();
            let total = sys.total_memory() as f64;
            let used = sys.used_memory() as f64;
            hist_cpu.push(cpu);
            hist_mem.push((used / total * 100.0) as f32);
            if hist_cpu.len() > 60 {
                hist_cpu.remove(0);
                hist_mem.remove(0);
            }
            let m = json!({
                "cpu": cpu, "cores": sys.cpus().len(),
                "mem_used": used, "mem_total": total,
                "swap_used": sys.used_swap(), "swap_total": sys.total_swap(),
                "claude_mem": claude_mem, "claude_procs": claude_n,
                "hist_cpu": hist_cpu, "hist_mem": hist_mem, "ts": now(),
            });
            c.mem_used.store(used as u64, Ordering::Relaxed);
            c.mem_total.store(total as u64, Ordering::Relaxed);
            c.mem_guard();
            c.watch_stalled();
            keep_awake(c.live_count() > 0);
            let mut m = m;
            m["mem_cap"] = json!(c.mem_cap());
            *c.metrics.lock().unwrap() = m.clone();
            let _ = c.tx.send(Out::Metrics(Arc::new(m.to_string())));
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });

    // Card: espelho dos transcripts das sessões da VPS no Mac, a cada 5 s (antes de os leitores abaixo lerem).
    let c = core.clone();
    std::thread::spawn(move || {
        let mut vivas = HashSet::new();
        loop {
            crate::remoto::rodada_do_espelho(&c, &mut vivas);
            std::thread::sleep(Duration::from_secs(5));
        }
    });

    // Tokens por sessão + vigia de limite em sessões de fora do Maestro.
    let c = core.clone();
    core.rt.spawn(async move {
        let mut tok: HashMap<String, Tokens> = HashMap::new();
        let mut ext: HashMap<PathBuf, u64> = HashMap::new();
        let home = std::env::var("HOME").unwrap_or_default();
        let projects = PathBuf::from(home).join(".claude/projects");
        let mut first = true;
        loop {
            let sessions: Vec<_> = c.sessions.lock().unwrap().values().cloned().collect();
            for s in &sessions {
                let path = s
                    .transcript
                    .lock()
                    .unwrap()
                    .clone()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| transcript_guess(&s.cwd, &s.id));
                let t = tok.entry(s.id.clone()).or_default();
                let chunk = read_new(&path, &mut t.offset);
                if chunk.is_empty() {
                    continue;
                }
                let fresh = count_tokens(t, &chunk);
                c.db.lock().unwrap().execute(
                    "UPDATE sessions SET tokens_in=?1, tokens_out=?2, tokens_cache=?3, ctx=?4 WHERE id=?5",
                    params![t.input, t.output, t.cache, t.ctx, s.id]).ok();
                c.touch();
                if fresh && t.ctx > crate::core::CTX_LIMIT && s.alive.load(Ordering::Relaxed)
                    && !s.ctx_warned.swap(true, Ordering::Relaxed)
                {
                    t.ctx = 0;
                    c.post_message("maestro", s, &crate::core::aviso_de_contexto(&s.role));
                }
            }

            let cutoff = std::time::SystemTime::now() - Duration::from_secs(900);
            if let Ok(dirs) = std::fs::read_dir(&projects) {
                for d in dirs.flatten() {
                    let Ok(files) = std::fs::read_dir(d.path()) else { continue };
                    for f in files.flatten() {
                        let p = f.path();
                        if p.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                            continue;
                        }
                        let Ok(meta) = f.metadata() else { continue };
                        if meta.modified().map(|m| m < cutoff).unwrap_or(true) {
                            continue;
                        }
                        let sid = p.file_stem().and_then(|x| x.to_str()).unwrap_or("").to_string();
                        let is_ours = c.session(&sid).is_some();
                        let off = ext.entry(p.clone()).or_insert(if first { meta.len() } else { 0 });
                        if *off == 0 && !first {
                            *off = meta.len();
                            continue;
                        }
                        let chunk = read_new(&p, off);
                        if is_ours || chunk.is_empty() {
                            continue;
                        }
                        if chunk.contains("\"rate_limit\"") && chunk.contains("isApiErrorMessage") {
                            c.log("limite", None, None, &format!("sessão de fora do Maestro bateu o limite ({})", &sid[..sid.len().min(8)]));
                            let cc = c.clone();
                            c.rt.spawn(async move {
                                crate::switcher::switch_and_resume(cc, None, "sessao-externa").await;
                            });
                        }
                    }
                }
            }
            first = false;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });

    // Conta do switcher: a cada 30 s com sessões vivas (60 s sem), e troca preventiva.
    let c = core.clone();
    core.rt.spawn(async move {
        loop {
            crate::switcher::refresh_account(&c).await;
            let live = c.live_count() > 0;
            if live {
                crate::switcher::guard(&c).await;
                crate::switcher::vigia_vps(&c);
            }
            tokio::time::sleep(Duration::from_secs(if live { 30 } else { 60 })).await;
        }
    });

    // Snapshot para a interface, no máximo 4 por segundo.
    let c = core.clone();
    core.rt.spawn(async move {
        loop {
            if c.dirty.swap(false, Ordering::Relaxed) {
                let snap = c.snapshot().to_string();
                let _ = c.tx.send(Out::Snapshot(Arc::new(snap)));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });

    // Orquestradora sempre de pé (único caminho de vida dela), troca diária, vigia do lote, vigias de sessão
    // presa, o resumo diário no TaskDex (fora do modo isolado: a cópia do banco traz os links reais) e o placar.
    let c = core;
    let rt = c.rt.clone();
    let taskdex = crate::core::efeitos_de_boot(c.isolado).taskdex_diario;
    // Fatia 13: o placar de uso de IA sai no boot e a cobrança a cada 2h (8h às 22h de Brasília) sai pelo tick.
    // O caminho é resolvido a cada uso: uma versão nova da skill (v4, ...) vale sem reiniciar o app.
    let (home, env_faixas, isolado) = (std::env::var("HOME").unwrap_or_default(), std::env::var("MAESTRO_FAIXAS").ok(), c.isolado);
    let faixas = move || crate::placar::caminho_faixas(&home, isolado, env_faixas.clone());
    rt.spawn(async move {
        // Espera o servidor subir: o hook e o MCP dela falam com ele desde o primeiro segundo.
        tokio::time::sleep(Duration::from_secs(3)).await;
        crate::placar::no_boot(&c, &faixas());
        loop {
            c.garantir_orquestradora();
            c.troca_diaria(crate::db::now());
            c.recarregar_rig();
            crate::board::vigiar_lote(&c);
            crate::login::vigiar(&c, 60);
            c.vigiar_presos();
            if taskdex {
                crate::board::taskdex_diario(&c, crate::db::now());
            }
            crate::placar::tick(&c, crate::placar::relogio(c.isolado), &faixas());
            // Fatia 19: o pedido da daily às 18h de Brasília, de segunda a sexta.
            crate::daily::tick(&c, crate::placar::relogio(c.isolado));
            // 15 s (era 5): estes vigias não precisam de mais que isso e cada acordada custa bateria.
            tokio::time::sleep(Duration::from_secs(15)).await;
        }
    });
}

/// `-s`: segura o Mac acordado só na tomada (na bateria o macOS dorme normalmente, sem checar a fonte de energia).
/// `-w <pid do Maestro>`: o caffeinate sai junto quando o app fecha ou cai, sem ficar órfão (ppid 1).
fn caffeinate_args() -> Vec<String> {
    vec!["-s".into(), "-w".into(), std::process::id().to_string()]
}

/// Impede o Mac de dormir enquanto há sessões vivas, só ligado na tomada (as sessões da VPS falam com o Maestro por ele).
fn keep_awake(on: bool) {
    static CAF: std::sync::Mutex<Option<std::process::Child>> = std::sync::Mutex::new(None);
    let mut g = CAF.lock().unwrap();
    let running = g.as_mut().map(|c| matches!(c.try_wait(), Ok(None))).unwrap_or(false);
    if on && !running {
        *g = std::process::Command::new("/usr/bin/caffeinate").args(caffeinate_args()).spawn().ok();
    } else if !on && running {
        if let Some(mut c) = g.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn caffeinate_morre_junto_com_o_maestro() {
        // `-w <pid>`: o caffeinate sai quando o Maestro sai (SIGTERM ou queda), sem ficar órfão.
        let a = super::caffeinate_args();
        let pid = std::process::id().to_string();
        assert!(a.windows(2).any(|w| w[0] == "-w" && w[1] == pid), "{a:?}");
    }

    #[test]
    fn caffeinate_so_segura_o_mac_na_tomada() {
        // `-s` vale só na tomada; `-i` (qualquer fonte) e `-m` (disco) fariam o Mac gastar bateria acordado.
        let a = super::caffeinate_args();
        assert!(a.contains(&"-s".to_string()), "{a:?}");
        assert!(!a.contains(&"-i".to_string()) && !a.contains(&"-m".to_string()), "{a:?}");
    }
}
