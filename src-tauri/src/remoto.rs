//! Card (docs/pesquisas/vps-cadeiras.md §9, cards 6 e 7): a cadeira `host: vps` abre o `claude` na VPS por
//! `ssh -tt`, dentro do mesmo PTY do Maestro (terminal, scrollback, injeção de mensagem e resize seguem iguais),
//! e o transcript dela é espelhado no `~/.claude/projects` do Mac, onde os leitores do Maestro o procuram.
//!
//! - Os arquivos da sessão (settings, mcp, env, system prompt e prompt) vão para a VPS em 0600 por stdin de um
//!   `ssh` à parte, nunca pela linha de comando (o `mcp.json` leva chave; o `ps` da VPS mostraria).
//! - Na VPS só vai o `env` da cadeira e as variáveis do Maestro (nada do `.zshrc` do Mac).
//! - O `ssh` do PTY usa conexão própria (`ControlPath=none`): pelo master do ControlMaster, matar o `ssh` local
//!   não derruba o processo remoto (conferido em 23/11: o `sleep` remoto sobreviveu); com conexão própria, sim.
//! - A VPS sai para a Anthropic pelo proxy do Mac (card, `HTTPS_PROXY` no `~/.claude/settings.json` de lá):
//!   sem ele, o comando remoto se recusa a abrir o `claude`, para nunca sair pelo IP da Azure.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// O `Host` do `~/.ssh/config` do Mac que leva à VPS (card).
pub const VPS_SSH: &str = "vps-maestro";

/// Card: domínios que a sessão da VPS acessa direto pela Azure, fora do proxy do Mac. O filtro do
/// tinyproxy do Mac (`~/.config/tinyproxy-vps/filtro`) só deixa passar Anthropic (anthropic.com, claude.ai,
/// claude.com) e nega o resto: sem isto, gh, gcloud/bq, aws, o MCP da plataforma de dados e o pip falham na VPS. O proxy
/// continua valendo para a Anthropic. Na lista do `NO_PROXY`, um domínio vale também para os subdomínios.
pub const DIRETO_DA_VPS: &[&str] = &[
    "github.com", "githubusercontent.com", "googleapis.com", "google.com", "amazonaws.com", "awsapps.com",
    "acme.example.com", "acme.example", "acme.properties", "dados.ai", "pypi.org", "pythonhosted.org",
];

/// O `NO_PROXY` da sessão da VPS: o host do Maestro no Mac (MCP e hooks) e cada `DIRETO_DA_VPS` nas duas formas,
/// `x.com` e `.x.com`. O httplib2 do bq/gcloud só pula o proxy para os subdomínios com a forma de ponto
/// (`bigquery.googleapis.com` com `googleapis.com` sozinho dá erro no `bq ls`, conferido na VPS em 24/11); o host
/// exato (`github.com` do git) precisa da forma sem ponto.
pub fn no_proxy_da_vps(host_mac: &str) -> String {
    let mut v = vec![host_mac.to_string()];
    for d in DIRETO_DA_VPS {
        v.push(d.to_string());
        v.push(format!(".{d}"));
    }
    v.join(",")
}

/// Código de saída do comando remoto quando a VPS está sem o proxy do Mac.
pub const SAIDA_SEM_PROXY: i32 = 78;

/// Pasta da sessão na VPS, relativa ao HOME de lá.
pub fn pasta_remota(id: &str) -> String {
    format!(".maestro/sessions/{id}")
}

/// Aspas simples de shell (POSIX): o texto vai literal, qualquer que seja.
pub fn sq(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Nome de variável de ambiente que o `env` da sessão remota aceita (o resto é descartado).
pub fn nome_de_env_ok(k: &str) -> bool {
    let mut c = k.chars();
    c.next().is_some_and(|p| p.is_ascii_alphabetic() || p == '_') && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

/// O arquivo `env` da sessão remota, lido com `set -a; . env`: uma linha `K='v'` por variável válida.
pub fn arquivo_env(vars: &[(String, String)]) -> String {
    vars.iter()
        .filter(|(k, _)| nome_de_env_ok(k))
        .map(|(k, v)| format!("{k}={}\n", sq(v)))
        .collect()
}

/// Roda na VPS (`python3 -c`) e lê do stdin `{"dir", "cwd", "arquivos": {nome: texto}}`: grava os arquivos em
/// `~/<dir>` (pasta 0700, arquivos 0600, umask antes de criar), cria o cwd e confia nele (e no caminho real dele,
/// já que `/Users/usuario` é link para o HOME) no `~/.claude.json`, com escrita atômica, como o `trust_folder` do Mac;
/// e tira o `maestro` do cache de "precisa de OAuth" do Claude Code.
const PREPARO_PY: &str = r#"import json, os, signal, subprocess, sys, time
os.umask(0o077)
p = json.load(sys.stdin)
home = os.path.expanduser("~")
# Caso: um `claude` antigo com este session id ainda vivo na VPS (o ssh do Mac caiu, mas o processo de lá
# ficou) gravaria no mesmo histórico que o novo. Antes de abrir o novo: SIGTERM e, se não sair no prazo, SIGKILL.
def processos():
    if os.path.isdir("/proc/self"):
        for e in os.listdir("/proc"):
            if e.isdigit():
                try:
                    with open("/proc/%s/cmdline" % e, "rb") as h:
                        a = h.read().split(b"\0")
                except OSError:
                    continue
                yield int(e), [x.decode("utf-8", "replace") for x in a if x]
    else:
        out = subprocess.run(["ps", "-A", "-o", "pid=", "-o", "args="], capture_output=True, text=True).stdout
        for linha in out.splitlines():
            c = linha.split()
            if c and c[0].isdigit():
                yield int(c[0]), c[1:]
def e_o_claude_do_sid(a, sid):
    if not a or "claude" not in [os.path.basename(x) for x in a[:2]]:
        return False
    return any(a[i] in ("--resume", "--session-id") and a[i + 1] == sid for i in range(len(a) - 1))
def vivo(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    try:
        with open("/proc/%d/stat" % pid) as h:
            return h.read().rsplit(")", 1)[1].split()[0] != "Z"
    except OSError:
        st = subprocess.run(["ps", "-o", "stat=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
        return bool(st) and not st.startswith("Z")
sid = p.get("sid")
if sid:
    eu = os.getpid()
    alvos = [pid for pid, a in processos() if pid != eu and e_o_claude_do_sid(a, sid)]
    for pid in alvos:
        try:
            os.kill(pid, signal.SIGTERM)
        except OSError:
            pass
    fim = time.time() + float(p.get("espera_kill", 5))
    while any(vivo(x) for x in alvos) and time.time() < fim:
        time.sleep(0.1)
    for pid in alvos:
        como = "TERM"
        if vivo(pid):
            como = "KILL"
            try:
                os.kill(pid, signal.SIGKILL)
            except OSError:
                pass
        print("encerrado %d %s" % (pid, como))
d = os.path.join(home, p["dir"])
os.makedirs(d, mode=0o700, exist_ok=True)
os.chmod(d, 0o700)
for nome, texto in p["arquivos"].items():
    if "/" in nome or nome.startswith("."):
        sys.exit("nome de arquivo inválido: " + nome)
    f = os.path.join(d, nome)
    fd = os.open(f, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as h:
        h.write(texto)
    os.chmod(f, 0o600)
cwd = p["cwd"]
os.makedirs(cwd, exist_ok=True)
cj = os.path.join(home, ".claude.json")
try:
    with open(cj, encoding="utf-8") as h:
        v = json.load(h)
except FileNotFoundError:
    v = {}
if isinstance(v, dict):
    proj = v.setdefault("projects", {})
    mudou = False
    for k in dict.fromkeys([cwd.rstrip("/") or "/", os.path.realpath(cwd)]):
        e = proj.setdefault(k, {})
        if isinstance(e, dict) and e.get("hasTrustDialogAccepted") is not True:
            e["hasTrustDialogAccepted"] = True
            mudou = True
    if mudou:
        tmp = cj + ".maestro-%d" % os.getpid()
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as h:
            json.dump(v, h, indent=2)
        os.replace(tmp, cj)
# O MCP do Maestro nunca pede OAuth: uma recusa velha (rede, proxy) no cache de "precisa de login" do Claude
# Code faria a sessão nova pular o servidor e oferecer só o `authenticate` (conferido em 23/11).
na = os.path.join(home, ".claude", "mcp-needs-auth-cache.json")
try:
    with open(na, encoding="utf-8") as h:
        c = json.load(h)
    if isinstance(c, dict) and "maestro" in c:
        del c["maestro"]
        tmp = na + ".maestro-%d" % os.getpid()
        fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as h:
            json.dump(c, h)
        os.replace(tmp, na)
except (FileNotFoundError, ValueError):
    pass
print("ok")
"#;

/// Opções de todo `ssh` do Maestro para a VPS: nunca para pedindo senha nem confirmação.
fn opcoes_ssh() -> Vec<String> {
    ["-o", "BatchMode=yes", "-o", "ConnectTimeout=15"].map(String::from).to_vec()
}

/// `argv` (sem o binário) e stdin do `ssh` que prepara a sessão na VPS. Nenhum conteúdo de arquivo vai no argv.
/// O `sid` vai no stdin: antes de gravar, o preparo encerra o `claude` antigo com esse session id (card).
pub fn preparo(alvo: &str, id: &str, cwd: &str, arquivos: &[(&str, String)]) -> (Vec<String>, Vec<u8>) {
    let mut argv = opcoes_ssh();
    argv.push(alvo.into());
    argv.push(format!("python3 -c {}", sq(PREPARO_PY)));
    let mapa: serde_json::Map<String, serde_json::Value> = arquivos.iter().map(|(n, t)| (n.to_string(), serde_json::Value::String(t.clone()))).collect();
    let stdin = serde_json::json!({ "dir": pasta_remota(id), "cwd": cwd, "arquivos": mapa, "sid": id });
    (argv, serde_json::to_vec(&stdin).unwrap_or_default())
}

/// Roda o preparo (`ssh` com stdin), com prazo: erro com a saída do ssh se falhar. No sucesso, os `claude` antigos
/// do mesmo session id que ele encerrou na VPS (`"<pid> TERM|KILL"`, card).
pub fn preparar(ssh_bin: &str, argv: &[String], stdin: &[u8], prazo: Duration) -> Result<Vec<String>, String> {
    let mut filho = Command::new(ssh_bin)
        .args(argv)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ssh para a VPS não abriu: {e}"))?;
    if let Some(mut w) = filho.stdin.take() {
        // Sem esperar o filho: o stdin cai ao sair do bloco e o python lê o EOF.
        let _ = w.write_all(stdin);
    }
    let fim = Instant::now() + prazo;
    loop {
        match filho.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < fim => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = filho.kill();
                let _ = filho.wait();
                return Err(format!("o preparo da sessão na VPS passou de {} s", prazo.as_secs()));
            }
        }
    }
    let out = filho.wait_with_output().map_err(|e| e.to_string())?;
    let saida = String::from_utf8_lossy(&out.stdout);
    if out.status.success() && saida.trim_end().ends_with("ok") {
        return Ok(encerrados(&saida));
    }
    let msg = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    Err(format!("o preparo da sessão na VPS falhou ({}): {}", out.status, msg.trim().chars().take(400).collect::<String>()))
}

/// As linhas `encerrado <pid> <sinal>` da saída do preparo, como `"<pid> <sinal>"`.
pub fn encerrados(saida: &str) -> Vec<String> {
    saida.lines().filter_map(|l| l.trim().strip_prefix("encerrado ")).map(String::from).collect()
}

/// Script que a VPS roda no PTY do ssh: confere o proxy, entra no cwd, carrega o `env` da sessão e troca o shell
/// pelo `claude` (`exec`: o fim do ssh derruba o `claude` por SIGHUP). `args` são os do `claude` sem settings, mcp,
/// system prompt e prompt, que vêm dos arquivos da pasta da sessão.
pub fn comando_remoto(id: &str, cwd: &str, args: &[String]) -> String {
    let d = format!("\"$HOME\"/{}", sq(&pasta_remota(id)));
    let args: Vec<String> = args.iter().map(|a| sq(a)).collect();
    format!(
        "d={d}; \
         grep -qs HTTPS_PROXY \"$HOME/.claude/settings.json\" || {{ echo 'maestro: a VPS está sem o proxy do Mac (HTTPS_PROXY no ~/.claude/settings.json): o claude não abre pelo IP da VPS'; exit {SAIDA_SEM_PROXY}; }}; \
         cd {cwd} || exit 1; \
         set -a; . \"$d/env\"; set +a; \
         exec claude {args} --settings \"$d/settings.json\" --mcp-config \"$d/mcp.json\" --append-system-prompt \"$(cat \"$d/system.txt\")\" \"$(cat \"$d/prompt.txt\")\"",
        cwd = sq(cwd),
        args = args.join(" "),
    )
}

/// `argv` (sem o binário) do `ssh` que fica no PTY da sessão. `ControlPath=none`: conexão própria, para o kill
/// do ssh local derrubar o `claude` remoto (pelo master do ControlMaster ele sobrevive).
pub fn argv_do_pty(alvo: &str, script: &str) -> Vec<String> {
    let mut argv = vec!["-tt".to_string(), "-o".into(), "ControlPath=none".into()];
    argv.extend(opcoes_ssh());
    argv.extend(["-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=4"].map(String::from));
    argv.push(alvo.into());
    argv.push(script.into());
    argv
}

/// Caminho de transcript da VPS que o espelho aceita: absoluto, `.jsonl`, sem `..` e só com caracteres seguros
/// (vai no comando que o ssh roda no shell de lá).
pub fn caminho_remoto_ok(p: &str) -> bool {
    p.starts_with('/') && p.ends_with(".jsonl") && !p.contains("..")
        && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-'))
}

/// `argv` (sem o binário) do `ssh` de uma rodada do espelho: a 1ª linha da saída é o tamanho do transcript na
/// VPS (`wc -c`), o resto é só o que passa dos `ja_tem` bytes que o Mac já tem (`tail -c +N`). É o `rsync --append`
/// do card, feito à mão: o rsync do macOS (openrsync) aceita `--append` mas copia o arquivo inteiro, também pela VPS
/// (conferido em 23/11). O tamanho deixa o Mac notar uma cópia maior que a de lá e refazê-la.
pub fn argv_do_espelho(alvo: &str, remoto: &str, ja_tem: u64) -> Vec<String> {
    let mut argv: Vec<String> = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"].map(String::from).to_vec();
    argv.push(alvo.into());
    argv.push(format!("wc -c < {p} && tail -c +{n} {p}", p = sq(remoto), n = ja_tem + 1));
    argv
}

/// Uma rodada do espelho de uma sessão: acrescenta à cópia do Mac o que o transcript da VPS tem a mais, com prazo.
/// `true` se a cópia ficou em dia com o que o ssh trouxe.
pub fn espelhar(ssh_bin: &str, alvo: &str, remoto: &str, local: &Path) -> bool {
    espelhar_com_prazo(ssh_bin, alvo, remoto, local, Duration::from_secs(20))
}

/// Prazo do espelho feito dentro do hook: o `curl` do hook desiste em 5 s (`-m 5`) e, se cair antes da resposta,
/// o hook se perde; o que não couber aqui chega na rodada seguinte da thread (5 s).
pub const PRAZO_DO_HOOK: Duration = Duration::from_millis(2500);

/// Eventos em que a sessão remota espelha o transcript antes de o Maestro tratar o hook: quem lê o transcript logo
/// depois (o diálogo do Notification, o fim de turno do Stop) vê o que a VPS acabou de escrever, não a cópia de
/// até 5 s atrás. Também cobre a sessão que nasce e cai entre duas rodadas da thread.
pub const EVENTOS_QUE_ESPELHAM: [&str; 3] = ["Stop", "StopFailure", "Notification"];

/// Espelho síncrono da sessão remota no hook (`EVENTOS_QUE_ESPELHAM`), com `PRAZO_DO_HOOK`. `transcript_path` é o
/// da VPS que veio no payload. `false` se a sessão não é remota, o evento não espelha ou o ssh falhou.
pub fn espelhar_no_hook(core: &crate::core::Core, ev: &str, sid: &str, transcript_path: Option<&str>) -> bool {
    if !EVENTOS_QUE_ESPELHAM.contains(&ev) {
        return false;
    }
    let Some(s) = core.session(sid).filter(|s| s.remota) else { return false };
    let remoto = transcript_path.map(String::from).or_else(|| s.transcript_remoto.lock().unwrap().clone());
    let Some(remoto) = remoto else { return false };
    let local = crate::metrics::transcript_guess(&s.cwd, &s.id);
    espelhar_com_prazo(&core.espelho_bin, VPS_SSH, &remoto, &local, PRAZO_DO_HOOK)
}

/// Trava de cada cópia do Mac: a thread de 5 s e os hooks (lição) espelham o mesmo arquivo, e medir o
/// tamanho, buscar e acrescentar tem de ser uma coisa só, senão dois acréscimos do mesmo trecho duplicam linhas.
fn trava_da_copia(local: &Path) -> std::sync::Arc<std::sync::Mutex<()>> {
    static TRAVAS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, std::sync::Arc<std::sync::Mutex<()>>>>> =
        std::sync::OnceLock::new();
    TRAVAS.get_or_init(Default::default).lock().unwrap().entry(local.to_path_buf()).or_default().clone()
}

/// Um escritor por cópia: espera a trava até o `prazo` (no hook, se a thread já está copiando, ela traz o mesmo
/// trecho) e então busca e acrescenta. Se a cópia do Mac passou do tamanho da de lá (não devia, mas uma cópia
/// estragada não se conserta sozinha acrescentando), ela é refeita do zero na mesma rodada.
fn espelhar_com_prazo(ssh_bin: &str, alvo: &str, remoto: &str, local: &Path, prazo: Duration) -> bool {
    if !caminho_remoto_ok(remoto) {
        return false;
    }
    let fim = Instant::now() + prazo;
    let trava = trava_da_copia(local);
    let _vez = loop {
        match trava.try_lock() {
            Ok(g) => break g,
            Err(std::sync::TryLockError::Poisoned(p)) => break p.into_inner(),
            Err(_) if Instant::now() < fim => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return false,
        }
    };
    if let Some(p) = local.parent() {
        std::fs::create_dir_all(p).ok();
    }
    for _ in 0..2 {
        let ja_tem = std::fs::metadata(local).map(|m| m.len()).unwrap_or(0);
        let Some(saida) = buscar(ssh_bin, alvo, remoto, ja_tem, fim) else { return false };
        let Some(q) = saida.iter().position(|b| *b == b'\n') else { return false };
        let Some(tamanho_la) = std::str::from_utf8(&saida[..q]).ok().and_then(|t| t.trim().parse::<u64>().ok()) else { return false };
        if ja_tem > tamanho_la {
            // Cópia maior que a de lá: recomeça do zero (a 2ª volta traz tudo).
            if std::fs::write(local, b"").is_err() {
                return false;
            }
            continue;
        }
        let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(local) else { return false };
        return f.write_all(&saida[q + 1..]).is_ok();
    }
    false
}

/// Roda o ssh do espelho até `fim` e devolve a saída inteira, só se ele saiu 0: uma busca cortada pelo prazo não
/// acrescenta nada (nada de linha pela metade na cópia do Mac).
fn buscar(ssh_bin: &str, alvo: &str, remoto: &str, ja_tem: u64, fim: Instant) -> Option<Vec<u8>> {
    let mut filho = Command::new(ssh_bin)
        .args(argv_do_espelho(alvo, remoto, ja_tem))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // A saída é lida numa thread: com o pipe cheio o ssh pararia antes de sair.
    let mut out = filho.stdout.take()?;
    let leitor = std::thread::spawn(move || {
        let mut v = Vec::new();
        std::io::Read::read_to_end(&mut out, &mut v).map(|_| v)
    });
    let ok = loop {
        match filho.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) if Instant::now() < fim => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = filho.kill();
                let _ = filho.wait();
                break false;
            }
        }
    };
    let v = leitor.join().ok()?.ok()?;
    ok.then_some(v)
}

/// Uma rodada do espelho: copia o transcript de cada sessão da VPS viva (e, uma última vez, o da que acabou de
/// cair, para o fim do turno chegar ao Mac) para o caminho que os leitores do Maestro usam (`transcript_guess`
/// do cwd: o slug do Mac, já que o da VPS sai do caminho real `/home/...`). `vivas` guarda as remotas vivas da
/// rodada anterior. Devolve quantas copiou.
pub fn rodada_do_espelho(core: &crate::core::Core, vivas: &mut std::collections::HashSet<String>) -> usize {
    use std::sync::atomic::Ordering;
    let sessoes: Vec<_> = core.sessions.lock().unwrap().values().filter(|s| s.remota).cloned().collect();
    let mut agora = std::collections::HashSet::new();
    let mut copiadas = 0;
    for s in sessoes {
        let viva = s.alive.load(Ordering::Relaxed);
        if viva {
            agora.insert(s.id.clone());
        } else if !vivas.contains(&s.id) {
            continue;
        }
        let Some(remoto) = s.transcript_remoto.lock().unwrap().clone() else { continue };
        let local = crate::metrics::transcript_guess(&s.cwd, &s.id);
        if espelhar(&core.espelho_bin, VPS_SSH, &remoto, &local) {
            copiadas += 1;
        }
    }
    *vivas = agora;
    copiadas
}

#[cfg(test)]
pub mod tests {
    use super::*;

    #[test]
    fn aspas_de_shell_levam_o_texto_literal() {
        for t in ["simples", "com espaço", "it's", "$HOME `x` $(y) \"z\"", "a'b'c", "", "linha\nnova"] {
            let o = Command::new("/bin/sh").arg("-c").arg(format!("printf %s {}", sq(t))).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&o.stdout), t);
        }
    }

    #[test]
    fn env_remoto_so_leva_nomes_validos_e_valores_literais() {
        let vars = vec![
            ("MAESTRO_SID".to_string(), "abc".to_string()),
            ("COM_ASPAS".into(), "it's $HOME".into()),
            ("1RUIM".into(), "x".into()),
            ("RUIM; rm -rf /".into(), "x".into()),
        ];
        let env = arquivo_env(&vars);
        assert!(!env.contains("RUIM"), "nome inválido fica de fora: {env}");
        let dir = crate::core::teste::PastaTeste::nova();
        std::fs::write(dir.join("env"), &env).unwrap();
        let o = Command::new("/bin/sh").arg("-c")
            .arg(format!("set -a; . {}; set +a; printf '%s|%s' \"$MAESTRO_SID\" \"$COM_ASPAS\"", sq(&dir.join("env").to_string_lossy())))
            .output().unwrap();
        assert_eq!(String::from_utf8_lossy(&o.stdout), "abc|it's $HOME");
    }

    /// O preparo grava na VPS sem nada de conteúdo no argv: o segredo do mcp.json só vai pelo stdin.
    #[test]
    fn preparo_leva_os_arquivos_so_pelo_stdin() {
        let segredo = "Bearer segredo-do-mcp-123";
        let (argv, stdin) = preparo(VPS_SSH, "sid-1", "/Users/usuario/x", &[("mcp.json", format!("{{\"h\":\"{segredo}\"}}")), ("env", "A='1'\n".into())]);
        assert!(argv.iter().all(|a| !a.contains(segredo)), "o segredo foi para a linha de comando: {argv:?}");
        assert!(argv.contains(&"BatchMode=yes".to_string()));
        assert_eq!(argv[argv.len() - 2], VPS_SSH);
        assert!(argv.last().unwrap().starts_with("python3 -c '"));
        let v: serde_json::Value = serde_json::from_slice(&stdin).unwrap();
        assert_eq!(v["dir"], ".maestro/sessions/sid-1");
        assert_eq!(v["cwd"], "/Users/usuario/x");
        assert!(v["arquivos"]["mcp.json"].as_str().unwrap().contains(segredo));
        assert_eq!(v["sid"], "sid-1", "o sid vai ao preparo, que encerra o claude antigo dele");
    }

    /// Card: o preparo rodado de verdade (python3 local) com processos de mentira. Encerra só o `claude` com
    /// `--resume`/`--session-id` deste sid: com SIGTERM o que sai, com SIGKILL o que ignora o TERM depois do prazo;
    /// o `claude` de outro sid e o processo que não é `claude` com o mesmo sid ficam. Sem processo antigo, só `ok`.
    #[test]
    fn preparo_encerra_o_claude_antigo_do_mesmo_sid() {
        use std::os::unix::fs::PermissionsExt;
        let home = crate::core::teste::PastaTeste::nova();
        let sid = format!("sid-velho-{}", std::process::id());
        let falso = |nome: &str, corpo: &str| {
            let d = home.join(nome);
            std::fs::create_dir_all(&d).unwrap();
            let f = d.join(if nome == "outro" { "outro" } else { "claude" });
            // Avisa que já passou do `trap` (o TERM antes dele mataria o teimoso).
            std::fs::write(&f, format!("#!/bin/sh\n{corpo}\ntouch \"$0.pronto\"\nwhile :; do sleep 0.1; done\n")).unwrap();
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
            f
        };
        let rodar = |espera: f64| {
            let (argv, stdin) = preparo(VPS_SSH, &sid, &home.join("cwd").to_string_lossy(), &[("env", "A='1'\n".into())]);
            let mut v: serde_json::Value = serde_json::from_slice(&stdin).unwrap();
            v["espera_kill"] = serde_json::json!(espera);
            let mut f = Command::new("/bin/sh").arg("-c").arg(argv.last().unwrap()).env("HOME", &**home)
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
            f.stdin.take().unwrap().write_all(&serde_json::to_vec(&v).unwrap()).unwrap();
            let o = f.wait_with_output().unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
            String::from_utf8_lossy(&o.stdout).to_string()
        };
        // Processo antigo não existe: só o ok, nada encerrado.
        let saida = rodar(1.0);
        assert_eq!(saida.trim(), "ok");
        assert!(encerrados(&saida).is_empty());
        // Processo antigo existe.
        let abrir = |f: &std::path::Path, args: &[&str]| Command::new(f).args(args).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let mut resume = abrir(&falso("a", ""), &["--resume", &sid, "--dangerously-skip-permissions"]);
        let mut teimoso = abrir(&falso("b", "trap '' TERM"), &["--session-id", &sid]);
        let mut outro_sid = abrir(&falso("c", ""), &["--resume", "sid-de-outra-cadeira"]);
        let mut nao_claude = abrir(&falso("outro", ""), &["--resume", &sid]);
        let prontos = || ["a/claude", "b/claude", "c/claude", "outro/outro"].iter().all(|n| home.join(format!("{n}.pronto")).exists());
        let ate = Instant::now() + Duration::from_secs(10);
        while !prontos() && Instant::now() < ate {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(prontos());
        let t0 = Instant::now();
        let saida = rodar(1.0);
        assert!(saida.trim_end().ends_with("ok"), "{saida}");
        let mut e = encerrados(&saida);
        e.sort();
        let mut esperado = vec![format!("{} TERM", resume.id()), format!("{} KILL", teimoso.id())];
        esperado.sort();
        assert_eq!(e, esperado, "{saida}");
        assert!(t0.elapsed() >= Duration::from_millis(900), "o SIGKILL só vem depois do prazo do TERM");
        let sinal = |c: &mut std::process::Child| { use std::os::unix::process::ExitStatusExt; c.wait().unwrap().signal() };
        assert_eq!(sinal(&mut resume), Some(15));
        assert_eq!(sinal(&mut teimoso), Some(9));
        assert!(outro_sid.try_wait().unwrap().is_none(), "o claude de outro sid fica");
        assert!(nao_claude.try_wait().unwrap().is_none(), "o que não é claude fica");
        for c in [&mut outro_sid, &mut nao_claude] {
            c.kill().ok();
            c.wait().ok();
        }
        assert!(home.join(".maestro/sessions").join(&sid).join("env").exists(), "o preparo segue depois de encerrar");
    }

    #[test]
    fn encerrados_le_so_as_linhas_do_preparo() {
        assert_eq!(encerrados("encerrado 12 TERM\nencerrado 13 KILL\nok\n"), vec!["12 TERM", "13 KILL"]);
        assert!(encerrados("ok\n").is_empty());
    }

    /// O script do preparo, rodado de verdade (python3 local) com HOME numa pasta de teste: arquivos 0600 numa
    /// pasta 0700, o cwd criado e confiado no `.claude.json` (sem perder o que já havia lá).
    #[test]
    fn script_do_preparo_grava_0600_e_confia_na_pasta() {
        use std::os::unix::fs::PermissionsExt;
        let home = crate::core::teste::PastaTeste::nova();
        std::fs::write(home.join(".claude.json"), r#"{"numStartups": 3, "projects": {"/outra": {"x": 1}}}"#).unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(home.join(".claude/mcp-needs-auth-cache.json"), r#"{"maestro":{"timestamp":1},"outro":{"timestamp":2}}"#).unwrap();
        let cwd = home.join("dev/proj");
        let (argv, stdin) = preparo(VPS_SSH, "sid-2", &cwd.to_string_lossy(), &[("settings.json", "{}".into()), ("mcp.json", "{\"k\":\"s\"}".into())]);
        let script = argv.last().unwrap().clone();
        let mut f = Command::new("/bin/sh").arg("-c").arg(&script).env("HOME", &**home)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        f.stdin.take().unwrap().write_all(&stdin).unwrap();
        let o = f.wait_with_output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "ok");
        let d = home.join(".maestro/sessions/sid-2");
        assert_eq!(std::fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        for n in ["settings.json", "mcp.json"] {
            assert_eq!(std::fs::metadata(d.join(n)).unwrap().permissions().mode() & 0o777, 0o600, "{n}");
        }
        assert_eq!(std::fs::read_to_string(d.join("mcp.json")).unwrap(), "{\"k\":\"s\"}");
        assert!(cwd.is_dir());
        let cj: serde_json::Value = serde_json::from_slice(&std::fs::read(home.join(".claude.json")).unwrap()).unwrap();
        assert_eq!(cj["numStartups"], 3, "o resto do .claude.json fica");
        assert_eq!(cj["projects"]["/outra"]["x"], 1);
        assert_eq!(cj["projects"][cwd.to_string_lossy().as_ref()]["hasTrustDialogAccepted"], true);
        assert_eq!(std::fs::metadata(home.join(".claude.json")).unwrap().permissions().mode() & 0o777, 0o600);
        let na: serde_json::Value = serde_json::from_slice(&std::fs::read(home.join(".claude/mcp-needs-auth-cache.json")).unwrap()).unwrap();
        assert_eq!(na, serde_json::json!({"outro": {"timestamp": 2}}), "só o maestro sai do cache de OAuth");
    }

    /// O comando do PTY, rodado por um shell de verdade com um `claude` de mentira no PATH: sem proxy não abre;
    /// com proxy, entra no cwd, carrega o env da sessão e passa os argumentos e os textos dos arquivos intactos.
    #[test]
    fn comando_remoto_confere_o_proxy_e_abre_o_claude_com_os_arquivos() {
        let home = crate::core::teste::PastaTeste::nova();
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let falso = bin.join("claude");
        std::fs::write(&falso, "#!/bin/sh\npwd -P > \"$HOME/saida\"\necho \"$MAESTRO_SID\" >> \"$HOME/saida\"\nfor a in \"$@\"; do printf '[%s]\\n' \"$a\"; done >> \"$HOME/saida\"\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&falso, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cwd = home.join("pasta com espaço");
        std::fs::create_dir_all(&cwd).unwrap();
        let d = home.join(pasta_remota("sid-3"));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("env"), arquivo_env(&[("MAESTRO_SID".into(), "sid-3".into())])).unwrap();
        std::fs::write(d.join("system.txt"), "sistema com 'aspas' e $HOME\nduas linhas").unwrap();
        std::fs::write(d.join("prompt.txt"), "o card").unwrap();
        let script = comando_remoto("sid-3", &cwd.to_string_lossy(), &["--session-id".into(), "sid-3".into(), "-n".into(), "nome com espaço".into()]);
        let rodar = || Command::new("/bin/sh").arg("-c").arg(&script).env("HOME", &**home)
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display())).output().unwrap();
        let o = rodar();
        assert_eq!(o.status.code(), Some(SAIDA_SEM_PROXY), "sem o proxy, não abre: {}", String::from_utf8_lossy(&o.stdout));
        assert!(!home.join("saida").exists(), "o claude não pode ter rodado");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(home.join(".claude/settings.json"), r#"{"env":{"HTTPS_PROXY":"http://100.64.0.9:8888"}}"#).unwrap();
        let o = rodar();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let saida = std::fs::read_to_string(home.join("saida")).unwrap();
        let dd = d.to_string_lossy();
        let esperado = format!(
            "{}\nsid-3\n[--session-id]\n[sid-3]\n[-n]\n[nome com espaço]\n[--settings]\n[{dd}/settings.json]\n[--mcp-config]\n[{dd}/mcp.json]\n[--append-system-prompt]\n[sistema com 'aspas' e $HOME\nduas linhas]\n[o card]\n",
            std::fs::canonicalize(&cwd).unwrap().display());
        assert_eq!(saida, esperado);
    }

    #[test]
    fn ssh_do_pty_tem_conexao_propria_e_nao_pede_nada() {
        let a = argv_do_pty(VPS_SSH, "exec claude");
        assert_eq!(a[0], "-tt");
        let junto = a.join(" ");
        assert!(junto.contains("-o ControlPath=none"), "sem o master do ControlMaster: {junto}");
        assert!(junto.contains("-o BatchMode=yes"));
        assert_eq!(&a[a.len() - 2..], &[VPS_SSH.to_string(), "exec claude".to_string()]);
    }

    #[test]
    fn espelho_so_aceita_caminho_seguro_e_usa_append() {
        assert!(caminho_remoto_ok("/home/usuario/.claude/projects/-home-usuario-dev-x/3f1c-aa.jsonl"));
        for ruim in ["relativo.jsonl", "/a/../b.jsonl", "/a/b.txt", "/a/b c.jsonl", "/a/$(rm).jsonl", "/a/b;x.jsonl"] {
            assert!(!caminho_remoto_ok(ruim), "{ruim}");
        }
        let a = argv_do_espelho(VPS_SSH, "/h/x.jsonl", 41);
        assert_eq!(&a[..4], &["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"]);
        assert_eq!(a[4], "vps-maestro");
        assert_eq!(a[5], "wc -c < '/h/x.jsonl' && tail -c +42 '/h/x.jsonl'", "o tamanho de lá e só o que passa dos 41 bytes");
        assert!(!espelhar("/usr/bin/false", VPS_SSH, "/a/../b.jsonl", Path::new("/tmp/nada")), "caminho ruim nem roda");
    }

    /// `ssh` de mentira para o espelho: roda no shell local o comando que iria à VPS (o último argumento).
    pub fn ssh_local_de_teste(dir: &Path) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("ssh-local");
        std::fs::write(&bin, "#!/bin/sh\nfor a in \"$@\"; do c=\"$a\"; done\nexec /bin/sh -c \"$c\"\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin
    }

    /// O espelho de verdade (o `tail -c +N` pelo ssh) sobre um "remoto" local: só o que cresceu vem, acrescentado
    /// ao fim da cópia do Mac sem regravá-la (a marca no Mac fica), e sem crescimento nada muda.
    #[test]
    fn espelho_acrescenta_so_o_que_cresceu() {
        let dir = crate::core::teste::PastaTeste::nova();
        let fonte = dir.join("remoto.jsonl");
        std::fs::write(&fonte, "{\"a\":1}\n").unwrap();
        let ssh = ssh_local_de_teste(&dir);
        let ssh = ssh.to_string_lossy();
        let local = dir.join("mac/projects/slug/sid.jsonl");
        assert!(espelhar(&ssh, VPS_SSH, &fonte.to_string_lossy(), &local));
        assert_eq!(std::fs::read_to_string(&local).unwrap(), "{\"a\":1}\n");
        // Marca o que já está no Mac (mesmo tamanho): só o que passa desse tamanho vem, e a marca fica; uma cópia
        // inteira a apagaria.
        std::fs::write(&local, "XXXXXXX\n").unwrap();
        std::fs::OpenOptions::new().append(true).open(&fonte).unwrap().write_all(b"{\"b\":2}\n").unwrap();
        assert!(espelhar(&ssh, VPS_SSH, &fonte.to_string_lossy(), &local));
        assert_eq!(std::fs::read_to_string(&local).unwrap(), "XXXXXXX\n{\"b\":2}\n", "só o que cresceu veio");
        assert!(espelhar(&ssh, VPS_SSH, &fonte.to_string_lossy(), &local));
        assert_eq!(std::fs::read_to_string(&local).unwrap(), "XXXXXXX\n{\"b\":2}\n", "sem crescimento, nada muda");
    }

    /// Lição: o hook e a thread de 5 s espelham o mesmo arquivo ao mesmo tempo (aqui com um ssh lento, que
    /// mede antes de dormir). Com um escritor por cópia, ela termina igual à de lá, sem trecho duplicado, e a rodada
    /// seguinte traz o que cresceu.
    #[test]
    fn espelho_com_hook_e_thread_ao_mesmo_tempo_fica_igual_ao_remoto() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::core::teste::PastaTeste::nova();
        let fonte = dir.join("remoto.jsonl");
        std::fs::write(&fonte, "{\"a\":1}\n{\"turno\":\"fim\"}\n").unwrap();
        let ssh = dir.join("ssh-lento");
        std::fs::write(&ssh, "#!/bin/sh\nfor a in \"$@\"; do c=\"$a\"; done\nsleep 0.3\nexec /bin/sh -c \"$c\"\n").unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let local = dir.join("mac/projects/slug/sid.jsonl");
        for _ in 0..3 {
            let hs: Vec<_> = (0..4).map(|i| {
                let (ssh, fonte, local) = (ssh.clone(), fonte.clone(), local.clone());
                std::thread::spawn(move || {
                    let prazo = if i == 0 { Duration::from_secs(20) } else { PRAZO_DO_HOOK };
                    espelhar_com_prazo(&ssh.to_string_lossy(), VPS_SSH, &fonte.to_string_lossy(), &local, prazo)
                })
            }).collect();
            for h in hs {
                h.join().unwrap();
            }
            assert_eq!(std::fs::read(&local).unwrap(), std::fs::read(&fonte).unwrap(), "a cópia do Mac é a de lá");
            std::fs::OpenOptions::new().append(true).open(&fonte).unwrap().write_all(b"{\"mais\":1}\n").unwrap();
        }
    }

    /// Uma cópia do Mac maior que a de lá (estragada) não fica estragada para sempre: a rodada a refaz do zero.
    /// E uma busca cortada pelo prazo não acrescenta nada.
    #[test]
    fn copia_maior_que_a_de_la_e_refeita_e_busca_cortada_nao_escreve() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::core::teste::PastaTeste::nova();
        let fonte = dir.join("remoto.jsonl");
        std::fs::write(&fonte, "{\"a\":1}\n{\"b\":2}\n").unwrap();
        let ssh = ssh_local_de_teste(&dir);
        let local = dir.join("mac/sid.jsonl");
        std::fs::create_dir_all(local.parent().unwrap()).unwrap();
        std::fs::write(&local, "{\"a\":1}\n{\"a\":1}\n{\"b\":2}\n").unwrap();
        assert!(espelhar(&ssh.to_string_lossy(), VPS_SSH, &fonte.to_string_lossy(), &local));
        assert_eq!(std::fs::read(&local).unwrap(), std::fs::read(&fonte).unwrap(), "refeita do zero");
        let lento = dir.join("ssh-muito-lento");
        std::fs::write(&lento, "#!/bin/sh\necho 999\nprintf '{\"meio'\nexec sleep 5\n").unwrap();
        std::fs::set_permissions(&lento, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!espelhar_com_prazo(&lento.to_string_lossy(), VPS_SSH, &fonte.to_string_lossy(), &local, Duration::from_millis(300)));
        assert_eq!(std::fs::read(&local).unwrap(), std::fs::read(&fonte).unwrap(), "nada pela metade");
    }
}
