//! Resumo leigo do parecer em uma linha (card). Depois de gravar o parecer (revisora ou QA), o Maestro roda
//! numa thread o `agentes/resumo-parecer/resumo_parecer.py` (a chamada ao LLM mora lá, com o timeout e o fallback) e
//! grava a linha em `card_notes.resumo` da nota do parecer. Nunca bloqueia o fluxo: o parecer já foi gravado e o
//! card já andou; se o script falha, demora ou o LLM cai no veredito, a coluna fica NULL e a mesa e a aba seguem
//! mostrando o "Veredito:" de hoje. O passa/não passa vem do tipo do parecer, nunca daqui.

use crate::core::Core;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Acima do `TIMEOUT_S` do script (45 s): a margem cobre o python subir; passou disso, o filho é morto.
pub const TIMEOUT: Duration = Duration::from_secs(60);

/// O script: `MAESTRO_RESUMO_PARECER` quando dado (o teste aponta para um falso); na instância isolada sem ele,
/// nenhum (o teste não chama o LLM); no app, o do repo de onde ele foi compilado.
pub fn caminho(isolado: bool, env: Option<String>) -> Option<PathBuf> {
    match env.map(|e| e.trim().to_string()).filter(|e| !e.is_empty()) {
        Some(e) => Some(PathBuf::from(e)),
        None if isolado => None,
        None => Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../agentes/resumo-parecer/resumo_parecer.py")),
    }
}

/// Rótulo do resultado para o LLM (só contexto: ele não reavalia).
fn resultado(tipo: &str) -> &'static str {
    match tipo {
        "parecer_passa" | "qa_passa" => "passa",
        "qa_sem_ambiente" => "sem ambiente de teste",
        _ => "não passa",
    }
}

/// Roda o script com a entrada no stdin. Ok com a linha do LLM; Err com o motivo (script ausente, lento, saída
/// inválida ou o próprio script caiu no veredito). Nunca entra em pânico.
pub fn rodar(script: &Path, claude: &str, path_env: &str, entrada: &str, timeout: Duration) -> Result<String, String> {
    if !script.is_file() {
        return Err(format!("resumo_parecer.py não encontrado em {}", script.display()));
    }
    let mut cmd = Command::new("python3");
    cmd.arg("-I").arg(script).arg("--claude").arg(claude).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    if let Some(d) = script.parent() {
        cmd.current_dir(d);
    }
    if !path_env.is_empty() {
        cmd.env("PATH", path_env);
    }
    cmd.env_remove("MAESTRO_SID");
    let mut filho = cmd.spawn().map_err(|e| format!("python3 não abriu: {e}"))?;
    if let Some(mut i) = filho.stdin.take() {
        i.write_all(entrada.as_bytes()).ok();
    }
    let out = filho.stdout.take();
    let leitor = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut o) = out {
            o.read_to_string(&mut s).ok();
        }
        s
    });
    let fim = Instant::now() + timeout;
    loop {
        match filho.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() >= fim => {
                filho.kill().ok();
                filho.wait().ok();
                return Err(format!("resumo_parecer.py passou de {} s", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Err(format!("resumo_parecer.py: {e}")),
        }
    }
    let saida = leitor.join().unwrap_or_default();
    let v: Value = serde_json::from_str(saida.trim()).map_err(|_| format!("saída do resumo_parecer.py não é JSON: {}", saida.chars().take(200).collect::<String>()))?;
    let resumo = v["resumo"].as_str().unwrap_or("").trim();
    if v["origem"] != "llm" || resumo.is_empty() {
        return Err(format!("caiu no veredito: {}", v["erro"].as_str().unwrap_or("sem resumo")));
    }
    Ok(resumo.chars().take(crate::mcp::LIMITE_VEREDITO + 1).collect())
}

/// Grava o resumo na nota do parecer (só se ainda está vazio: um resumo nunca troca outro).
pub fn gravar(core: &Core, nota: i64, resumo: &str) -> bool {
    let n = core.db.lock().unwrap().execute("UPDATE card_notes SET resumo=?1 WHERE id=?2 AND resumo IS NULL", rusqlite::params![resumo, nota]).unwrap_or(0);
    if n > 0 {
        core.touch();
    }
    n > 0
}

/// Dispara o resumo da nota `nota` numa thread e volta na hora. A falha só vai ao log de eventos.
pub fn agendar(core: &Arc<Core>, nota: i64, card: i64, task_id: &str, titulo: &str, tipo: &str, parecer: &str) {
    let Some(script) = caminho(core.isolado, std::env::var("MAESTRO_RESUMO_PARECER").ok()) else { return };
    let entrada = json!({ "titulo": titulo, "resultado": resultado(tipo), "parecer": parecer }).to_string();
    let (core, task_id) = (core.clone(), task_id.to_string());
    std::thread::spawn(move || match rodar(&script, &core.claude_bin, &core.env_path, &entrada, TIMEOUT) {
        Ok(r) => {
            gravar(&core, nota, &r);
        }
        Err(e) => core.log("card", Some(&task_id), None, &format!("resumo do parecer do card #{card} (nota {nota}) ficou no veredito: {e}")),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn falso(dir: &Path, corpo: &str) -> PathBuf {
        let p = dir.join("falso.py");
        std::fs::write(&p, corpo).unwrap();
        p
    }

    fn tmp(nome: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("maestro-resumo-{nome}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn caminho_isolado_sem_env_nao_chama_nada() {
        assert_eq!(caminho(true, None), None);
        assert_eq!(caminho(true, Some(" ".into())), None);
        assert_eq!(caminho(true, Some("/x/f.py".into())), Some(PathBuf::from("/x/f.py")));
        assert!(caminho(false, None).unwrap().ends_with("agentes/resumo-parecer/resumo_parecer.py"));
    }

    #[test]
    fn script_do_repo_existe() {
        assert!(caminho(false, None).unwrap().is_file());
    }

    #[test]
    fn llm_ok_volta_a_linha() {
        let d = tmp("ok");
        let s = falso(&d, "import sys,json; e=json.load(sys.stdin); print(json.dumps({'resumo':'Pronto: '+e['resultado'],'origem':'llm','erro':None}))");
        assert_eq!(rodar(&s, "claude", "", r#"{"resultado":"passa"}"#, TIMEOUT), Ok("Pronto: passa".into()));
    }

    #[test]
    fn veredito_lento_ausente_ou_lixo_viram_erro() {
        let d = tmp("falha");
        let s = falso(&d, "import json; print(json.dumps({'resumo':'não passa: x','origem':'veredito','erro':'timeout de 45s'}))");
        assert!(rodar(&s, "claude", "", "{}", TIMEOUT).unwrap_err().contains("caiu no veredito: timeout"));
        let s = falso(&d, "import time; time.sleep(5)");
        assert!(rodar(&s, "claude", "", "{}", Duration::from_secs(1)).unwrap_err().contains("passou de 1 s"));
        let s = falso(&d, "print('lixo')");
        assert!(rodar(&s, "claude", "", "{}", TIMEOUT).unwrap_err().contains("não é JSON"));
        assert!(rodar(&d.join("nao-existe.py"), "claude", "", "{}", TIMEOUT).unwrap_err().contains("não encontrado"));
    }
}
