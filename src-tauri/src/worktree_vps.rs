//! Card (docs/pesquisas/vps-cadeiras.md §9, card 8): o worktree da equipe num rig com cadeira `host: vps`.
//!
//! O Mac segue com o worktree dele (a revisora, o QA e o coletor leem o código no disco do Mac); a VPS ganha um
//! worktree da mesma branch no **mesmo caminho** (o repo está clonado lá pelo mesmo caminho e `/Users/usuario` é link
//! para o HOME de lá, card), onde a sessão remota trabalha e comita. O código volta ao Mac por `git fetch`
//! do repo da VPS (`<host>:<repo>`, pelo mesmo `ssh` do Maestro) e `merge --ff-only` no worktree do Mac.
//!
//! - Ao sentar a equipe ([`preparar_na_vps`]): a branch vai do Mac para a VPS por `git push` (nunca forçado) e a
//!   VPS cria o worktree; se a VPS já tem a branch à frente (equipe que senta de novo), o Mac a traz antes.
//! - Na entrega do card ([`trazer_da_vps`]): `fetch` + `merge --ff-only` no worktree local. Falha = a entrega não
//!   anda (a revisora não pode ler código velho).
//! - Ao fechar o pedido ([`desmontar_na_vps`]): só depois de o Mac desmontar o dele (o Mac confere o merge); a VPS
//!   só remove o worktree limpo e só apaga a branch se ela ainda aponta para o commit que o Mac conferiu.
//!
//! Do lado da VPS roda um script python (`python3 -c`, entrada JSON no stdin), como o preparo da sessão do:
//! nenhum caminho vai interpolado no shell de lá.

use super::*;
use std::io::Write as _;
use std::process::Stdio;
use std::time::{Duration, Instant};

/// Onde fica a VPS: o binário do `ssh` (o do `Core`, falso nos testes) e o `Host` do `~/.ssh/config`.
#[derive(Debug, Clone)]
pub struct Vps {
    pub ssh_bin: String,
    pub alvo: String,
}

impl Vps {
    pub fn do_core(core: &crate::core::Core) -> Vps {
        Vps { ssh_bin: core.ssh_bin.clone(), alvo: crate::remoto::VPS_SSH.into() }
    }
}

/// A nota do fechamento quando a VPS desmontou tudo (só ela não avisa o Patrick).
pub const NOTA_REMOVIDO: &str = "VPS: worktree removido e branch apagada";

/// Prazo de cada `ssh`/`git` que fala com a VPS: nada segura o vigia para sempre.
const PRAZO: Duration = Duration::from_secs(60);

/// Ref local onde o Mac guarda a branch que veio da VPS.
fn ref_da_vps(branch: &str) -> String {
    format!("refs/remotes/vps/{branch}")
}

/// O script que roda na VPS. Entrada: `{"acao", "principal", "wt", "branch", "sha"?}`; saída: uma linha JSON.
/// - `sha`: `{"repo": bool, "sha": str|null}` — a branch no repo de lá.
/// - `preparar`: cria (ou reaproveita) o worktree no caminho `wt` com a branch; `{"estado": "criado"|"reaproveitado",
///   "avisos": [...]}` ou `{"erro": "..."}`. Nunca `--force`, nunca `prune` global.
/// - `desmontar`: `{"estado": "nada"|"removido"|"mantido", "motivos": [...]}`. Só remove worktree limpo, na branch,
///   com a branch no `sha` conferido pelo Mac; a branch sai por compare-and-swap (`update-ref -d <ref> <sha>`).
const WT_PY: &str = r#"import json, os, subprocess, sys
p = json.load(sys.stdin)
env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
env["GIT_TERMINAL_PROMPT"] = "0"
def g(*a, cwd=None):
    r = subprocess.run(["git", "-C", cwd or p["principal"]] + list(a), capture_output=True, text=True, env=env)
    return r.returncode, r.stdout, r.stderr.strip()
def fim(**k):
    print(json.dumps(k)); sys.exit(0)
rb = "refs/heads/" + p["branch"]
rc, out, _ = g("rev-parse", "--is-inside-work-tree")
if rc != 0 or out.strip() != "true":
    fim(repo=False, sha=None, erro="o repositório não existe na VPS em " + p["principal"] + ": clone-o lá pelo mesmo caminho")
rc, out, _ = g("rev-parse", "--verify", "-q", rb)
sha = out.strip() if rc == 0 else None
if p["acao"] == "sha":
    fim(repo=True, sha=sha)
def entradas():
    rc, out, err = g("worktree", "list", "--porcelain", "-z")
    if rc != 0:
        fim(erro="git worktree list falhou: " + err)
    v = []
    for l in out.split("\0"):
        if not l:
            continue
        k, _, val = l.partition(" ")
        if k == "worktree":
            v.append({"caminho": val, "branch": None, "travado": None, "prunable": False})
        elif v and k == "branch":
            v[-1]["branch"] = val[len("refs/heads/"):] if val.startswith("refs/heads/") else val
        elif v and k == "locked":
            v[-1]["travado"] = val or "sem motivo"
        elif v and k == "prunable":
            v[-1]["prunable"] = True
    return v
wt = p["wt"]
real = os.path.realpath(wt)
avisos = []
ents = entradas()
if p["acao"] == "preparar":
    if sha is None:
        fim(erro="a branch " + p["branch"] + " não chegou à VPS")
    for e in ents:
        mesma = e["branch"] == p["branch"]
        aqui = os.path.realpath(e["caminho"]) == real
        if not (mesma or aqui):
            continue
        if e["prunable"] or not os.path.exists(e["caminho"]):
            rc, _, err = g("worktree", "remove", e["caminho"])
            if rc != 0:
                fim(erro="registro órfão em " + e["caminho"] + " não saiu: " + err)
            avisos.append("registro órfão limpo na VPS em " + e["caminho"])
            continue
        if not mesma:
            fim(erro="já existe um worktree na VPS em " + e["caminho"] + " com a branch " + str(e["branch"] or "(HEAD destacado)") + " (nada foi mexido)")
        if not aqui:
            fim(erro="a branch " + p["branch"] + " está na VPS em " + e["caminho"] + ", fora do caminho do Mac " + wt + " (nada foi mexido)")
        fim(estado="reaproveitado", avisos=avisos)
    if os.path.lexists(wt) and (not os.path.isdir(wt) or os.listdir(wt)):
        fim(erro="caminho do worktree ocupado na VPS: " + wt + " (nada foi apagado)")
    rc, _, err = g("-c", "core.hooksPath=/dev/null", "worktree", "add", "-q", wt, p["branch"])
    if rc != 0:
        fim(erro="git worktree add na VPS falhou: " + err)
    fim(estado="criado", avisos=avisos)
if p["acao"] == "avancar":
    # O Mac mandou o commit para uma ref de entrada (a branch pode estar em uso no worktree de lá, e o git recusa
    # push nela): a branch avança só por fast-forward, pelo worktree que a usa ou pela ref com compare-and-swap.
    alvo, entrada = p["sha"], "refs/maestro/entrada/" + p["branch"]
    def sai(**k):
        g("update-ref", "-d", entrada)
        fim(**k)
    if sha is not None and g("merge-base", "--is-ancestor", sha, alvo)[0] != 0:
        sai(erro="a branch " + p["branch"] + " da VPS (" + sha[:7] + ") tem commits que o Mac não tem: nada foi mexido")
    e = next((e for e in ents if e["branch"] == p["branch"] and os.path.exists(e["caminho"])), None)
    if e is not None:
        rc, _, err = g("-c", "core.hooksPath=/dev/null", "merge", "--ff-only", "-q", alvo, cwd=e["caminho"])
    else:
        rc, _, err = g("update-ref", rb, alvo, sha or "")
    if rc != 0:
        sai(erro="a branch não avançou na VPS: " + err)
    sai(estado="avancado")
if p["acao"] == "desmontar":
    e = next((e for e in ents if e["branch"] == p["branch"]), None) or next((e for e in ents if os.path.realpath(e["caminho"]) == real), None)
    if e is None and sha is None:
        fim(estado="nada", motivos=[])
    motivos = []
    if e is not None:
        if e["travado"]:
            fim(estado="mantido", motivos=["worktree travado na VPS (" + e["travado"] + ")"])
        if e["prunable"] or not os.path.exists(e["caminho"]):
            rc, _, err = g("worktree", "remove", e["caminho"])
            if rc != 0:
                fim(estado="mantido", motivos=["registro órfão não saiu: " + err])
            e = None
        else:
            if e["branch"] != p["branch"]:
                motivos.append("o worktree da VPS está em " + str(e["branch"] or "HEAD destacado") + ", fora da branch da equipe")
            rc, out, err = g("status", "--porcelain=v1", "-z", "--untracked-files=all", cwd=e["caminho"])
            if rc != 0:
                fim(estado="mantido", motivos=["git status na VPS falhou: " + err])
            sujos = [x[3:] for x in out.split("\0") if len(x) > 3 and x[3:] != ".uso-ia-privado"]
            if sujos:
                motivos.append(str(len(sujos)) + " arquivos não comitados na VPS: " + ", ".join(sujos[:20]))
    if sha is not None and sha != p.get("sha"):
        motivos.append("a branch na VPS está em " + sha[:7] + ", não no commit que o Mac conferiu (" + str(p.get("sha"))[:7] + ")")
    if motivos:
        fim(estado="mantido", motivos=motivos)
    if e is not None:
        m = os.path.join(e["caminho"], ".uso-ia-privado")
        if os.path.isfile(m):
            os.remove(m)
        rc, _, err = g("worktree", "remove", e["caminho"])
        if rc != 0:
            fim(estado="mantido", motivos=["git worktree remove na VPS falhou: " + err])
    if sha is not None:
        rc, _, err = g("update-ref", "-d", rb, sha)
        if rc != 0:
            fim(estado="mantido", motivos=["a branch andou na VPS durante o fechamento: mantida"])
        g("config", "--remove-section", "branch." + p["branch"])
    fim(estado="removido", motivos=[])
fim(erro="ação desconhecida: " + str(p["acao"]))
"#;

/// Roda um processo com stdin e prazo; devolve (ok, stdout, stderr).
fn rodar(mut c: Command, stdin: &[u8], prazo: Duration) -> Result<(bool, String, String), String> {
    let mut filho = c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    if let Some(mut w) = filho.stdin.take() {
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
                return Err(format!("passou de {} s", prazo.as_secs()));
            }
        }
    }
    let o = filho.wait_with_output().map_err(|e| e.to_string())?;
    Ok((o.status.success(), String::from_utf8_lossy(&o.stdout).to_string(), String::from_utf8_lossy(&o.stderr).trim().to_string()))
}

/// Roda o [`WT_PY`] na VPS com a entrada `p` e devolve o JSON da última linha.
fn na_vps(vps: &Vps, p: serde_json::Value) -> Result<serde_json::Value, ErroWorktree> {
    let erro = |saida: String| ErroWorktree::Git { comando: format!("(na VPS) {}", p["acao"].as_str().unwrap_or("?")), saida };
    let mut c = Command::new(&vps.ssh_bin);
    c.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=15", &vps.alvo, &format!("python3 -c {}", crate::remoto::sq(WT_PY))]);
    let (_, out, err) = rodar(c, &serde_json::to_vec(&p).unwrap_or_default(), PRAZO).map_err(|e| erro(format!("ssh para a VPS: {e}")))?;
    out.lines().rev().find(|l| l.trim_start().starts_with('{')).and_then(|l| serde_json::from_str(l).ok())
        .ok_or_else(|| erro(format!("resposta ilegível da VPS: {}", format!("{out}{err}").trim().chars().take(400).collect::<String>())))
}

/// `git -C <dir> <args>` no Mac falando com a VPS: o ssh é o do Maestro, sem prompt, e com prazo.
fn git_vps(vps: &Vps, dir: &Path, args: &[&str]) -> Result<String, ErroWorktree> {
    let erro = |saida: String| ErroWorktree::Git { comando: args.join(" "), saida };
    let bin = git_bin().ok_or_else(|| erro("git não encontrado".into()))?;
    let mut c = Command::new(bin);
    c.arg("-C").arg(dir).args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_SSH_COMMAND", format!("{} -o BatchMode=yes -o ConnectTimeout=15", crate::remoto::sq(&vps.ssh_bin)));
    for v in VARS_GIT {
        c.env_remove(v);
    }
    match rodar(c, b"", PRAZO).map_err(erro)? {
        (true, out, _) => Ok(out.trim().to_string()),
        (false, _, err) => Err(erro(err)),
    }
}

/// O repo da VPS no mesmo caminho, como URL do git (`host:/caminho`).
fn url(vps: &Vps, principal: &Path) -> String {
    format!("{}:{}", vps.alvo, s(principal))
}

/// A branch `branch` da VPS vem para `refs/remotes/vps/<branch>` do Mac; devolve o sha.
fn buscar(vps: &Vps, repo: &Repo, branch: &str) -> Result<String, ErroWorktree> {
    let rs = format!("+refs/heads/{branch}:{}", ref_da_vps(branch));
    git_vps(vps, &repo.principal, &["fetch", "-q", "--no-tags", &url(vps, &repo.principal), &rs])?;
    git_ok(&repo.principal, &["rev-parse", "--verify", "-q", &ref_da_vps(branch)])
}

fn ancestral(repo: &Repo, a: &str, b: &str) -> bool {
    comando_git(&repo.principal, &["merge-base", "--is-ancestor", a, b]).map(|o| o.codigo == Some(0)).unwrap_or(false)
}

/// Leva a branch local para o sha `alvo` (que já está no Mac), só por fast-forward: no worktree que a tem em uso
/// (`merge --ff-only`, atualiza os arquivos), ou na ref direto se nenhum worktree a usa.
fn avancar_local(repo: &Repo, branch: &str, alvo: &str) -> Result<(), ErroWorktree> {
    let rb = format!("refs/heads/{branch}");
    let atual = existe_ref(repo, branch);
    if atual.as_deref() == Some(alvo) {
        return Ok(());
    }
    if let Some(a) = &atual {
        if !ancestral(repo, a, alvo) {
            return Err(ErroWorktree::Git {
                comando: "merge --ff-only".into(),
                saida: format!("a branch {branch} do Mac ({}) tem commits que a da VPS ({}) não tem: não dá para avançar sem perder trabalho", curto(a), curto(alvo)),
            });
        }
    }
    match listar(repo)?.into_iter().find(|e| e.branch.as_deref() == Some(branch) && e.caminho.exists()) {
        Some(e) => git_ok(&e.caminho, &["-c", "core.hooksPath=/dev/null", "merge", "--ff-only", "-q", alvo]).map(|_| ()),
        None => match &atual {
            Some(a) => git_ok(&repo.principal, &["update-ref", &rb, alvo, a]).map(|_| ()),
            None => git_ok(&repo.principal, &["update-ref", &rb, alvo, ""]).map(|_| ()),
        },
    }
}

fn erro_vps(r: &serde_json::Value) -> Option<String> {
    r["erro"].as_str().map(str::to_string)
}

/// Ao sentar a equipe num rig com cadeira na VPS, depois do [`preparar`] do Mac: a mesma branch vai à VPS e o
/// worktree nasce lá no mesmo caminho. Devolve os avisos. Pasta que não é repo: nada a fazer (a sessão remota cria
/// a pasta, `remoto.rs`). `Err` = a equipe não senta.
pub fn preparar_na_vps(vps: &Vps, prep: &Preparo) -> Result<Vec<String>, ErroWorktree> {
    let (wt, branch) = match prep {
        Preparo::SemWorktree { .. } => return Ok(Vec::new()),
        Preparo::Criado { worktree, branch, .. } | Preparo::Reaproveitado { worktree, branch, .. } => (worktree, branch),
    };
    let repo = detectar(&Ambiente::do_processo(), wt).map_err(|m| ErroWorktree::Git { comando: "rev-parse".into(), saida: m.to_string() })?;
    let tr = trava(&repo.common);
    let _g = tr.lock().unwrap_or_else(|e| e.into_inner());
    let entrada = json_vps(&repo, wt, branch, None);
    let r = na_vps(vps, json_com(&entrada, "sha"))?;
    if r["repo"] == false {
        return Err(ErroWorktree::Git { comando: "(na VPS) sha".into(), saida: erro_vps(&r).unwrap_or_default() });
    }
    let local = existe_ref(&repo, branch).ok_or_else(|| ErroWorktree::Git { comando: "rev-parse".into(), saida: format!("a branch {branch} sumiu do Mac") })?;
    let mut avisos = Vec::new();
    // A branch vai a uma ref de entrada da VPS (a dela pode estar em uso no worktree de lá, e o git recusa push
    // nela) e lá avança só por fast-forward (lição).
    let empurrar = |avisos: &mut Vec<String>| -> Result<(), ErroWorktree> {
        let rs = format!("+refs/heads/{branch}:refs/maestro/entrada/{branch}");
        git_vps(vps, &repo.principal, &["push", "-q", "--no-verify", &url(vps, &repo.principal), &rs])?;
        let r = na_vps(vps, json_com(&json_vps(&repo, wt, branch, Some(&local)), "avancar"))?;
        if let Some(e) = erro_vps(&r) {
            return Err(ErroWorktree::Git { comando: "(na VPS) avançar a branch".into(), saida: e });
        }
        avisos.push(format!("branch {branch} levada à VPS em {}", curto(&local)));
        Ok(())
    };
    match r["sha"].as_str() {
        None => empurrar(&mut avisos)?,
        Some(la) if la == local => {}
        Some(_) => {
            // A VPS já tinha a branch (equipe que senta de novo): quem está à frente manda, sem reescrever nada.
            let la = buscar(vps, &repo, branch)?;
            if ancestral(&repo, &local, &la) {
                avancar_local(&repo, branch, &la)?;
                avisos.push(format!("a VPS estava à frente: o Mac veio para {}", curto(&la)));
            } else if ancestral(&repo, &la, &local) {
                empurrar(&mut avisos)?;
            } else {
                return Err(ErroWorktree::Git {
                    comando: "(na VPS) preparar".into(),
                    saida: format!("a branch {branch} divergiu entre o Mac ({}) e a VPS ({}): nada foi mexido", curto(&local), curto(&la)),
                });
            }
        }
    }
    let r = na_vps(vps, json_com(&entrada, "preparar"))?;
    if let Some(e) = erro_vps(&r) {
        return Err(ErroWorktree::Git { comando: "(na VPS) worktree add".into(), saida: e });
    }
    avisos.extend(r["avisos"].as_array().into_iter().flatten().filter_map(|a| a.as_str().map(str::to_string)));
    avisos.push(format!("worktree {} na VPS em {}", r["estado"].as_str().unwrap_or("?"), wt.display()));
    Ok(avisos)
}

fn json_vps(repo: &Repo, wt: &Path, branch: &str, sha: Option<&str>) -> serde_json::Value {
    serde_json::json!({ "principal": s(&repo.principal), "wt": s(wt), "branch": branch, "sha": sha })
}

fn json_com(base: &serde_json::Value, acao: &str) -> serde_json::Value {
    let mut v = base.clone();
    v["acao"] = acao.into();
    v
}

/// Na entrega do card: a branch da equipe vem da VPS e o worktree do Mac avança até ela (só fast-forward), para a
/// revisora e o coletor lerem no disco do Mac o que a sessão comitou na VPS. Devolve o que foi feito.
pub fn trazer_da_vps(vps: &Vps, pasta_trabalho: &Path, branch: &str) -> Result<String, ErroWorktree> {
    let repo = detectar(&Ambiente::do_processo(), pasta_trabalho).map_err(|m| ErroWorktree::Git { comando: "rev-parse".into(), saida: m.to_string() })?;
    let tr = trava(&repo.common);
    let _g = tr.lock().unwrap_or_else(|e| e.into_inner());
    let antes = existe_ref(&repo, branch);
    let la = buscar(vps, &repo, branch)?;
    if antes.as_deref() == Some(la.as_str()) {
        return Ok(format!("branch {branch} já em dia com a VPS ({})", curto(&la)));
    }
    avancar_local(&repo, branch, &la)?;
    let n = antes.as_deref().and_then(|a| conta(&repo, &format!("{a}..{la}")));
    Ok(match n {
        Some(n) => format!("branch {branch} trazida da VPS: {n} commits, agora em {}", curto(&la)),
        None => format!("branch {branch} trazida da VPS em {}", curto(&la)),
    })
}

/// Ao fechar o pedido num rig com cadeira na VPS. O Mac traz a branch antes (o que só existe na VPS entra na
/// conferência do merge), desmonta o dele e, só se o dele saiu, a VPS desmonta o dela com o mesmo commit.
/// Devolve o desmonte do Mac e a nota da VPS (None quando nada foi tentado lá).
pub fn desmontar_na_vps(vps: &Vps, pasta_pedido: &Path, pedido_id: i64, rig: &str) -> (Desmonte, Option<String>) {
    let amb = Ambiente::do_processo();
    let Ok(repo) = detectar(&amb, pasta_pedido) else { return (Desmonte::NadaADesmontar, None) };
    let (Ok(branch), Ok(wt)) = (nome_branch(pedido_id, rig), caminho_worktree(&repo.principal, pedido_id, rig)) else {
        return (Desmonte::NadaADesmontar, None);
    };
    let entrada = json_vps(&repo, &wt, &branch, None);
    let r = match na_vps(vps, json_com(&entrada, "sha")) {
        Ok(r) => r,
        Err(e) => {
            let d = Desmonte::Mantido { worktree: wt, branch, motivos: vec![MotivoMantido::ErroGit(format!("VPS fora de alcance: {e}"))] };
            return (d, Some("VPS: fora de alcance; worktree mantido no Mac e na VPS, feche de novo quando ela voltar".into()));
        }
    };
    if r["repo"] == false {
        return (desmontar_em(&amb, pasta_pedido, pedido_id, rig), None);
    }
    if r["sha"].is_string() {
        let trazido = {
            let tr = trava(&repo.common);
            let _g = tr.lock().unwrap_or_else(|e| e.into_inner());
            buscar(vps, &repo, &branch).and_then(|la| avancar_local(&repo, &branch, &la))
        };
        if let Err(e) = trazido {
            let d = Desmonte::Mantido { worktree: wt, branch, motivos: vec![MotivoMantido::ErroGit(format!("a branch não veio da VPS: {e}"))] };
            return (d, Some("VPS: a branch não veio; worktree mantido no Mac e na VPS".into()));
        }
    }
    let sha = existe_ref(&repo, &branch);
    let d = desmontar_em(&amb, pasta_pedido, pedido_id, rig);
    if !matches!(d, Desmonte::Removido { .. } | Desmonte::NadaADesmontar) {
        return (d, Some("VPS: mantido junto com o do Mac".into()));
    }
    let nota = match na_vps(vps, json_com(&json_vps(&repo, &wt, &branch, sha.as_deref()), "desmontar")) {
        Ok(r) => match r["estado"].as_str() {
            Some("nada") => return (d, None),
            Some("removido") => NOTA_REMOVIDO.to_string(),
            Some(e) => {
                let m: Vec<&str> = r["motivos"].as_array().into_iter().flatten().filter_map(|m| m.as_str()).collect();
                format!("VPS: {e}: {}", m.join(" / "))
            }
            None => format!("VPS: {}", erro_vps(&r).unwrap_or_else(|| "resposta sem estado".into())),
        },
        Err(e) => format!("VPS: não desmontou ({e})"),
    };
    (d, Some(nota))
}

#[cfg(test)]
#[path = "worktree_vps_testes.rs"]
mod testes;
