//! Worktree por equipe (V2.2, fatia 15 — design `docs/design/equipes-por-pedido.md`, ADR 006).
//!
//! Quando a pasta do pedido é um repositório git, cada equipe (pedido × rig) trabalha num worktree próprio,
//! `<pai do repo principal>/wt/<repo>-pedido-<id>-<rig>`, na branch `maestro/pedido-<id>-<rig>` criada a partir
//! do HEAD da pasta. Pasta que não é repo: a equipe trabalha na própria pasta.
//!
//! Regras de segurança: nunca `--force`, nunca `prune` global, nunca apagar branch com trabalho, nunca shell
//! (sempre `Command` com args separados), variáveis `GIT_*` herdadas removidas, hooks desligados no `worktree add`.
//! O módulo nunca comita. Estado guardado no próprio git: `branch.<b>.maestroOrigem` e `branch.<b>.maestroBase`.
//!
//! Pontos de chamada (ligação com a fatia 14): [`preparar`] ao sentar a equipe e [`desmontar`] ao fechar o pedido.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

/// Variáveis que desviariam o git para outro repositório (sessão dentro de hook, cargo test num worktree).
const VARS_GIT: [&str; 6] = ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY", "GIT_PREFIX"];

/// Marcador do coletor de uso de IA (`core::mark_private`): não conta como mudança da equipe.
const MARCADOR_PRIVADO: &str = ".uso-ia-privado";

/// Quantos arquivos sujos o motivo lista no máximo.
const MAX_ARQUIVOS: usize = 20;

// ---------------------------------------------------------------- tipos

/// Onde a equipe vai trabalhar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preparo {
    SemWorktree { pasta: PathBuf, motivo: MotivoSemWorktree },
    Criado { pasta_trabalho: PathBuf, worktree: PathBuf, branch: String, origem: String, base: String, avisos: Vec<String> },
    Reaproveitado { pasta_trabalho: PathBuf, worktree: PathBuf, branch: String, avisos: Vec<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotivoSemWorktree {
    NaoRepo,
    /// Repo de cima é o `$HOME` versionado, ou a pasta é ignorada pelo repo de cima.
    ForaDoProjeto,
    RepoSemCommits,
    GitAusente,
}

/// Falha ao preparar: o chamador falha fechado (a equipe não senta e a orquestradora avisa).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErroWorktree {
    RigInvalido(String),
    CaminhoOcupado { caminho: PathBuf },
    WorktreeComOutraBranch { caminho: PathBuf, branch: String },
    Git { comando: String, saida: String },
}

/// O que o fechamento do pedido fez com o worktree da equipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Desmonte {
    /// Sem repo, ou sem worktree/branch deste pedido+rig.
    NadaADesmontar,
    Removido { worktree: PathBuf, branch: String, branch_apagada: bool, avisos: Vec<String> },
    Mantido { worktree: PathBuf, branch: String, motivos: Vec<MotivoMantido> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MotivoMantido {
    /// Até 20 arquivos; ignora `.uso-ia-privado`.
    MudancasNaoComitadas { arquivos: Vec<String> },
    CommitsNaoMergeados { n: usize, origem: String },
    SubmodulosInicializados,
    Travado(String),
    /// A equipe trocou de branch (ou destacou o HEAD) no worktree: pode haver commits soltos.
    HeadForaDaBranch { head: String },
    /// Commits do reflog do worktree que nenhuma ref alcança (HEAD destacado e voltou): somem com o worktree.
    CommitsSoltos { n: usize },
    /// Repositório git aninhado em pasta ignorada (o `worktree remove` apagaria os commits dele).
    RepoAninhado { caminho: String },
    /// Um comando git falhou no meio da checagem: na dúvida, mantém.
    ErroGit(String),
}

impl Preparo {
    /// Pasta onde a sessão da equipe sobe: worktree + subpasta, ou a pasta original sem worktree.
    pub fn pasta_de_trabalho(&self) -> &Path {
        match self {
            Preparo::SemWorktree { pasta, .. } => pasta,
            Preparo::Criado { pasta_trabalho, .. } | Preparo::Reaproveitado { pasta_trabalho, .. } => pasta_trabalho,
        }
    }

    pub fn avisos(&self) -> &[String] {
        match self {
            Preparo::SemWorktree { .. } => &[],
            Preparo::Criado { avisos, .. } | Preparo::Reaproveitado { avisos, .. } => avisos,
        }
    }
}

// ---------------------------------------------------------------- mensagens

fn curto(sha: &str) -> &str {
    &sha[..sha.len().min(7)]
}

impl fmt::Display for MotivoSemWorktree {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            MotivoSemWorktree::NaoRepo => "pasta não é repositório git",
            MotivoSemWorktree::ForaDoProjeto => "pasta fora de um projeto git (repo do $HOME ou pasta ignorada)",
            MotivoSemWorktree::RepoSemCommits => "repositório sem commits",
            MotivoSemWorktree::GitAusente => "git não encontrado",
        })
    }
}

impl fmt::Display for Preparo {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Preparo::SemWorktree { pasta, motivo: MotivoSemWorktree::RepoSemCommits } => {
                write!(f, "repositório sem commits: sem worktree, a equipe roda na pasta original sem isolamento ({})", pasta.display())
            }
            Preparo::SemWorktree { pasta, motivo } => write!(f, "{motivo}: a equipe trabalha em {}", pasta.display()),
            Preparo::Criado { worktree, branch, origem, base, .. } => {
                write!(f, "worktree criado em {} (branch {branch} a partir de {origem}@{})", worktree.display(), curto(base))
            }
            Preparo::Reaproveitado { worktree, branch, .. } => write!(f, "worktree reaproveitado em {} (branch {branch})", worktree.display()),
        }
    }
}

impl fmt::Display for ErroWorktree {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            ErroWorktree::RigInvalido(r) => write!(f, "rig inválido para nome de branch: {r:?} (use a-z, 0-9 e '-')"),
            ErroWorktree::CaminhoOcupado { caminho } => write!(f, "caminho do worktree ocupado por outra coisa: {} (nada foi apagado)", caminho.display()),
            ErroWorktree::WorktreeComOutraBranch { caminho, branch } => {
                write!(f, "já existe um worktree em {} com a branch {branch} (nada foi mexido)", caminho.display())
            }
            ErroWorktree::Git { comando, saida } => write!(f, "git {comando} falhou: {saida}"),
        }
    }
}

impl std::error::Error for ErroWorktree {}

impl fmt::Display for MotivoMantido {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            MotivoMantido::MudancasNaoComitadas { arquivos } => write!(f, "{} arquivos não comitados", arquivos.len()),
            MotivoMantido::CommitsNaoMergeados { n, origem } => write!(f, "{n} commits fora de {origem}"),
            MotivoMantido::SubmodulosInicializados => f.write_str("submódulos inicializados"),
            MotivoMantido::Travado(m) => write!(f, "worktree travado ({m})"),
            MotivoMantido::HeadForaDaBranch { head } => write!(f, "o worktree está em {head}, fora da branch da equipe"),
            MotivoMantido::CommitsSoltos { n } => write!(f, "{n} commits soltos no reflog do worktree (fora de qualquer branch)"),
            MotivoMantido::RepoAninhado { caminho } => write!(f, "repositório git aninhado em {caminho} (ignorado, seria apagado)"),
            MotivoMantido::ErroGit(e) => write!(f, "erro do git na checagem: {e}"),
        }
    }
}

impl fmt::Display for Desmonte {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Desmonte::NadaADesmontar => f.write_str("nada a desmontar"),
            Desmonte::Removido { worktree, branch, branch_apagada: true, .. } => {
                write!(f, "worktree {} removido e branch {branch} apagada", worktree.display())
            }
            Desmonte::Removido { worktree, branch, .. } => write!(f, "worktree {} removido; branch {branch} mantida", worktree.display()),
            Desmonte::Mantido { worktree, motivos, .. } => {
                let m: Vec<String> = motivos.iter().map(|m| m.to_string()).collect();
                write!(f, "worktree {} mantido: {} — faça o merge e feche de novo", worktree.display(), m.join(" / "))
            }
        }
    }
}

// ---------------------------------------------------------------- nomes puros

/// Rig válido para nome de branch: `^[a-z0-9][a-z0-9-]*$`.
fn rig_valido(rig: &str) -> bool {
    let mut cs = rig.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit())
        && cs.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// `maestro/pedido-<id>-<rig>`.
pub fn nome_branch(pedido_id: i64, rig: &str) -> Result<String, ErroWorktree> {
    if !rig_valido(rig) {
        return Err(ErroWorktree::RigInvalido(rig.to_string()));
    }
    Ok(format!("maestro/pedido-{pedido_id}-{rig}"))
}

/// `<pai do principal>/wt/<nome do principal>-pedido-<id>-<rig>`.
pub fn caminho_worktree(principal: &Path, pedido_id: i64, rig: &str) -> Result<PathBuf, ErroWorktree> {
    nome_branch(pedido_id, rig)?;
    let nome = principal.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "repo".into());
    let pai = principal.parent().unwrap_or(principal);
    Ok(pai.join("wt").join(format!("{nome}-pedido-{pedido_id}-{rig}")))
}

// ---------------------------------------------------------------- git

/// Binário do git: PATH do processo, depois os lugares comuns (o app aberto pelo Finder não tem o PATH do shell).
fn git_bin() -> Option<PathBuf> {
    static BIN: OnceLock<Option<PathBuf>> = OnceLock::new();
    BIN.get_or_init(|| {
        let path = std::env::var("PATH").unwrap_or_default();
        path.split(':')
            .filter(|d| !d.is_empty())
            .map(|d| PathBuf::from(d).join("git"))
            .chain(["/opt/homebrew/bin/git", "/usr/local/bin/git", "/usr/bin/git"].map(PathBuf::from))
            .find(|c| c.is_file())
    })
    .clone()
}

struct Saida {
    ok: bool,
    codigo: Option<i32>,
    stdout: String,
    stderr: String,
}

/// `git -C <dir> <args>`, sem shell e sem as variáveis GIT_* herdadas. Err só se o git não rodou.
fn comando_git(dir: &Path, args: &[&str]) -> Result<Saida, ErroWorktree> {
    let bin = git_bin().ok_or_else(|| ErroWorktree::Git { comando: args.join(" "), saida: "git não encontrado".into() })?;
    let mut c = Command::new(bin);
    c.arg("-C").arg(dir).args(args).env("GIT_TERMINAL_PROMPT", "0").env("GIT_OPTIONAL_LOCKS", "0");
    for v in VARS_GIT {
        c.env_remove(v);
    }
    let o = c.output().map_err(|e| ErroWorktree::Git { comando: args.join(" "), saida: e.to_string() })?;
    Ok(Saida {
        ok: o.status.success(),
        codigo: o.status.code(),
        stdout: String::from_utf8_lossy(&o.stdout).to_string(),
        stderr: String::from_utf8_lossy(&o.stderr).trim().to_string(),
    })
}

/// Como [`comando_git`], mas exige sucesso e devolve o stdout aparado.
fn git_ok(dir: &Path, args: &[&str]) -> Result<String, ErroWorktree> {
    let s = comando_git(dir, args)?;
    if !s.ok {
        return Err(ErroWorktree::Git { comando: args.join(" "), saida: s.stderr });
    }
    Ok(s.stdout.trim_end_matches(['\n', '\r']).to_string())
}

/// Caminho canônico (resolve /var → /private/var); se não existe, canoniza o pai e mantém o nome.
fn canon(p: &Path) -> PathBuf {
    if let Ok(c) = p.canonicalize() {
        return c;
    }
    match (p.parent(), p.file_name()) {
        (Some(pai), Some(nome)) if !pai.as_os_str().is_empty() => canon(pai).join(nome),
        _ => p.to_path_buf(),
    }
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap_or_default()
}

/// Trava por repositório (chave = git-common-dir canônico): serializa add+config e remove+update-ref.
fn trava(common: &Path) -> Arc<Mutex<()>> {
    static TRAVAS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let mut m = TRAVAS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    m.entry(common.to_path_buf()).or_default().clone()
}

// ---------------------------------------------------------------- detecção

/// Ambiente injetável nos testes (o `$HOME` real não entra nos testes).
struct Ambiente {
    home: Option<PathBuf>,
}

impl Ambiente {
    fn do_processo() -> Ambiente {
        Ambiente { home: std::env::var_os("HOME").map(PathBuf::from) }
    }
}

/// O repositório por trás da pasta do pedido.
struct Repo {
    /// Raiz do worktree principal (pai do git-common-dir) — onde rodam os comandos de repo.
    principal: PathBuf,
    common: PathBuf,
    /// Subpasta da pasta do pedido dentro do seu worktree (`rev-parse --show-prefix`), ex.: `sub/dir/`.
    prefixo: String,
    /// Commit do HEAD da pasta do pedido.
    head: String,
    /// Branch do HEAD, ou None se destacado.
    branch_head: Option<String>,
}

fn detectar(amb: &Ambiente, pasta: &Path) -> Result<Repo, MotivoSemWorktree> {
    if git_bin().is_none() {
        return Err(MotivoSemWorktree::GitAusente);
    }
    if !pasta.is_dir() {
        return Err(MotivoSemWorktree::NaoRepo);
    }
    let q = |args: &[&str]| comando_git(pasta, args).ok().filter(|o| o.ok).map(|o| o.stdout.trim().to_string());
    if q(&["rev-parse", "--is-inside-work-tree"]).as_deref() != Some("true") {
        return Err(MotivoSemWorktree::NaoRepo);
    }
    let topo = q(&["rev-parse", "--show-toplevel"]).ok_or(MotivoSemWorktree::NaoRepo)?;
    let topo = canon(Path::new(&topo));
    if amb.home.as_deref().map(canon).as_deref() == Some(topo.as_path()) {
        return Err(MotivoSemWorktree::ForaDoProjeto);
    }
    let prefixo = q(&["rev-parse", "--show-prefix"]).unwrap_or_default();
    if !prefixo.is_empty() && comando_git(&topo, &["check-ignore", "-q", &prefixo]).map(|o| o.ok).unwrap_or(false) {
        return Err(MotivoSemWorktree::ForaDoProjeto);
    }
    let head = q(&["rev-parse", "--verify", "-q", "HEAD^{commit}"]).ok_or(MotivoSemWorktree::RepoSemCommits)?;
    let common = q(&["rev-parse", "--path-format=absolute", "--git-common-dir"]).ok_or(MotivoSemWorktree::NaoRepo)?;
    let common = canon(Path::new(&common));
    let principal = if common.file_name().is_some_and(|n| n == ".git") { common.parent().unwrap_or(&topo).to_path_buf() } else { topo.clone() };
    let branch_head = q(&["symbolic-ref", "-q", "--short", "HEAD"]).filter(|b| !b.is_empty());
    Ok(Repo { principal, common, prefixo, head, branch_head })
}

/// Uma entrada de `git worktree list --porcelain -z`.
#[derive(Debug, Default)]
struct Entrada {
    caminho: PathBuf,
    branch: Option<String>,
    destacado: bool,
    travado: Option<String>,
    prunable: bool,
}

fn listar(repo: &Repo) -> Result<Vec<Entrada>, ErroWorktree> {
    // -z: caminho com quebra de linha não parte o registro.
    let saida = git_ok(&repo.principal, &["worktree", "list", "--porcelain", "-z"])?;
    let mut v: Vec<Entrada> = Vec::new();
    for linha in saida.split('\0').filter(|l| !l.is_empty()) {
        let (k, val) = linha.split_once(' ').unwrap_or((linha, ""));
        match k {
            "worktree" => v.push(Entrada { caminho: canon(Path::new(val)), ..Default::default() }),
            _ if v.is_empty() => {}
            "branch" => v.last_mut().unwrap().branch = Some(val.trim_start_matches("refs/heads/").to_string()),
            "detached" => v.last_mut().unwrap().destacado = true,
            "locked" => v.last_mut().unwrap().travado = Some(val.to_string()),
            "prunable" => v.last_mut().unwrap().prunable = true,
            _ => {}
        }
    }
    Ok(v)
}

fn existe_ref(repo: &Repo, branch: &str) -> Option<String> {
    let r = format!("refs/heads/{branch}");
    comando_git(&repo.principal, &["rev-parse", "--verify", "-q", &r]).ok().filter(|o| o.ok).map(|o| o.stdout.trim().to_string())
}

fn config(repo: &Repo, branch: &str, chave: &str) -> Option<String> {
    let k = format!("branch.{branch}.{chave}");
    comando_git(&repo.principal, &["config", "--get", &k]).ok().filter(|o| o.ok).map(|o| o.stdout.trim().to_string())
}

/// Ref sem ambiguidade para a origem: `refs/heads/<origem>` se for branch local, senão o próprio valor (sha).
/// Nome curto seria resolvido como tag antes de branch.
fn ref_origem(repo: &Repo, origem: &str) -> String {
    let r = format!("refs/heads/{origem}");
    if comando_git(&repo.principal, &["rev-parse", "--verify", "-q", &r]).map(|o| o.ok).unwrap_or(false) {
        r
    } else {
        origem.to_string()
    }
}

fn conta(repo: &Repo, intervalo: &str) -> Option<usize> {
    comando_git(&repo.principal, &["rev-list", "--count", intervalo]).ok().filter(|o| o.ok).and_then(|o| o.stdout.trim().parse().ok())
}

/// Pasta de trabalho: worktree + subpasta do pedido; se a subpasta não é versionada, a raiz (com aviso).
fn pasta_trabalho(worktree: &Path, prefixo: &str, avisos: &mut Vec<String>) -> PathBuf {
    if prefixo.is_empty() {
        return worktree.to_path_buf();
    }
    let p = worktree.join(prefixo.trim_end_matches('/'));
    if p.is_dir() {
        p
    } else {
        avisos.push(format!("subpasta {prefixo} não existe no worktree (não versionada): a equipe trabalha na raiz"));
        worktree.to_path_buf()
    }
}

// ---------------------------------------------------------------- preparar

/// Ponto de chamada da fatia 14 ao sentar a equipe: dada a pasta do pedido, devolve onde a equipe trabalha.
/// `Err` = falha fechada: a equipe não senta.
pub fn preparar(pasta_pedido: &Path, pedido_id: i64, rig: &str) -> Result<Preparo, ErroWorktree> {
    preparar_em(&Ambiente::do_processo(), pasta_pedido, pedido_id, rig)
}

fn preparar_em(amb: &Ambiente, pasta: &Path, pedido_id: i64, rig: &str) -> Result<Preparo, ErroWorktree> {
    let repo = match detectar(amb, pasta) {
        Ok(r) => r,
        Err(motivo) => return Ok(Preparo::SemWorktree { pasta: pasta.to_path_buf(), motivo }),
    };
    let branch = nome_branch(pedido_id, rig)?;
    if !comando_git(&repo.principal, &["check-ref-format", "--branch", &branch])?.ok {
        return Err(ErroWorktree::RigInvalido(rig.to_string()));
    }
    let wt = caminho_worktree(&repo.principal, pedido_id, rig)?;
    let tr = trava(&repo.common);
    let _g = tr.lock().unwrap_or_else(|e| e.into_inner());
    let mut avisos = Vec::new();

    for e in listar(&repo)? {
        let mesma_branch = e.branch.as_deref() == Some(branch.as_str());
        if e.caminho == wt || mesma_branch {
            if e.prunable || !e.caminho.exists() {
                // Registro órfão: limpa só este caminho (sem prune global, sem --force).
                git_ok(&repo.principal, &["worktree", "remove", s(&e.caminho)])?;
                avisos.push(format!("registro órfão limpo em {}", e.caminho.display()));
                continue;
            }
            if !mesma_branch {
                let achada = e.branch.clone().unwrap_or_else(|| "(HEAD destacado)".into());
                return Err(ErroWorktree::WorktreeComOutraBranch { caminho: e.caminho, branch: achada });
            }
            if e.caminho != wt {
                avisos.push(format!("branch já estava em {}", e.caminho.display()));
            }
            let pt = pasta_trabalho(&e.caminho, &repo.prefixo, &mut avisos);
            return Ok(Preparo::Reaproveitado { pasta_trabalho: pt, worktree: e.caminho, branch, avisos });
        }
    }

    if wt.exists() && (!wt.is_dir() || std::fs::read_dir(&wt).map(|mut d| d.next().is_some()).unwrap_or(true)) {
        return Err(ErroWorktree::CaminhoOcupado { caminho: wt });
    }

    let submodulos = || repo.principal.join(".gitmodules").is_file();
    if existe_ref(&repo, &branch).is_some() {
        // Branch de equipe anterior: reaproveita sem -b/-B, nunca reescreve a ref.
        git_ok(&repo.principal, &["-c", "core.hooksPath=/dev/null", "worktree", "add", s(&wt), &branch])?;
        let origem = config(&repo, &branch, "maestroOrigem").unwrap_or_else(|| repo.branch_head.clone().unwrap_or(repo.head.clone()));
        let base = config(&repo, &branch, "maestroBase");
        let rb = format!("refs/heads/{branch}");
        let n = conta(&repo, &format!("{}..{rb}", ref_origem(&repo, &origem))).or_else(|| base.and_then(|b| conta(&repo, &format!("{b}..{rb}"))));
        if config(&repo, &branch, "maestroOrigem").is_none() {
            // Branch sem origem gravada (fantasma de versão anterior): grava, senão o fechamento a mantém para sempre.
            git_ok(&repo.principal, &["config", &format!("branch.{branch}.maestroOrigem"), &origem])?;
        }
        avisos.push(match n {
            Some(n) => format!("branch já existia com {n} commits além da origem ({origem})"),
            None => "branch já existia (origem desconhecida)".into(),
        });
        if submodulos() {
            avisos.push("submódulos não inicializados no worktree".into());
        }
        let wt = canon(&wt);
        let pt = pasta_trabalho(&wt, &repo.prefixo, &mut avisos);
        return Ok(Preparo::Reaproveitado { pasta_trabalho: pt, worktree: wt, branch, avisos });
    }

    if let Err(e) = git_ok(&repo.principal, &["-c", "core.hooksPath=/dev/null", "worktree", "add", "-q", "-b", &branch, s(&wt), &repo.head]) {
        // O add pode criar a branch e falhar no checkout (filtro/LFS ausente): desfaz só a branch que ele criou.
        let em_uso = listar(&repo).map(|v| v.iter().any(|e| e.branch.as_deref() == Some(branch.as_str()))).unwrap_or(true);
        if !em_uso {
            let _ = comando_git(&repo.principal, &["update-ref", "-d", &format!("refs/heads/{branch}"), &repo.head]);
        }
        return Err(e);
    }
    let origem = repo.branch_head.clone().unwrap_or_else(|| repo.head.clone());
    git_ok(&repo.principal, &["config", &format!("branch.{branch}.maestroOrigem"), &origem])?;
    git_ok(&repo.principal, &["config", &format!("branch.{branch}.maestroBase"), &repo.head])?;
    if repo.branch_head.is_none() {
        avisos.push(format!("HEAD destacado em {}", curto(&repo.head)));
    }
    if submodulos() {
        avisos.push("submódulos não inicializados no worktree".into());
    }
    let wt = canon(&wt);
    let pt = pasta_trabalho(&wt, &repo.prefixo, &mut avisos);
    Ok(Preparo::Criado { pasta_trabalho: pt, worktree: wt, branch, origem, base: repo.head.clone(), avisos })
}

// ---------------------------------------------------------------- desmontar

/// Ponto de chamada da fatia 14 ao fechar o pedido. Nunca usa `--force` e nunca falha "para cima":
/// devolve o que fez e por quê.
pub fn desmontar(pasta_pedido: &Path, pedido_id: i64, rig: &str) -> Desmonte {
    desmontar_em(&Ambiente::do_processo(), pasta_pedido, pedido_id, rig)
}

/// Arquivos sujos do worktree (modificados, staged, untracked), sem o marcador privado.
fn sujos(wt: &Path) -> Result<Vec<String>, ErroWorktree> {
    let s = comando_git(wt, &["status", "--porcelain=v1", "-z", "--untracked-files=all", "--ignore-submodules=none"])?;
    if !s.ok {
        return Err(ErroWorktree::Git { comando: "status".into(), saida: s.stderr });
    }
    let mut v = Vec::new();
    let mut partes = s.stdout.split('\0').filter(|p| !p.is_empty());
    while let Some(p) = partes.next() {
        if p.len() < 4 {
            continue;
        }
        let (xy, caminho) = (&p[..2], &p[3..]);
        if xy.contains('R') || xy.contains('C') {
            partes.next(); // nome antigo do rename/cópia
        }
        if caminho != MARCADOR_PRIVADO {
            v.push(caminho.to_string());
        }
    }
    Ok(v)
}

/// Commits do reflog do HEAD do worktree que nenhuma ref alcança (somem com o worktree).
fn soltos(repo: &Repo, wt: &Path) -> Result<usize, ErroWorktree> {
    let shas = git_ok(wt, &["reflog", "show", "--format=%H", "HEAD"])?;
    let mut v: Vec<&str> = shas.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    v.sort_unstable();
    v.dedup();
    if v.is_empty() {
        return Ok(0);
    }
    let mut args = vec!["rev-list", "--count", "--ignore-missing"];
    args.extend(v);
    args.extend(["--not", "--all"]);
    git_ok(&repo.principal, &args)?.trim().parse().map_err(|_| ErroWorktree::Git { comando: "rev-list --count".into(), saida: "contagem ilegível".into() })
}

/// Primeiro repositório git aninhado (pasta com `.git`) dentro dos itens ignorados, relativo ao worktree.
fn repo_aninhado(wt: &Path, ignorados: &[String]) -> Option<String> {
    fn busca(p: &Path) -> Option<PathBuf> {
        let md = std::fs::symlink_metadata(p).ok()?;
        if !md.is_dir() {
            return None;
        }
        if std::fs::symlink_metadata(p.join(".git")).is_ok() {
            return Some(p.to_path_buf());
        }
        std::fs::read_dir(p).ok()?.flatten().filter(|e| e.file_name() != ".git").find_map(|e| busca(&e.path()))
    }
    ignorados.iter().find_map(|i| busca(&wt.join(i.trim_end_matches('/')))).map(|p| {
        p.strip_prefix(wt).map(|r| r.to_string_lossy().to_string()).unwrap_or_else(|_| p.display().to_string())
    })
}

/// Worktree destacado (fora do principal) cujo reflog mostra que já esteve na branch da equipe.
fn destacado_da_branch<'a>(repo: &Repo, entradas: &'a [Entrada], branch: &str) -> Option<&'a Entrada> {
    entradas.iter().filter(|e| e.destacado && e.caminho != repo.principal && e.caminho.exists()).find(|e| {
        git_ok(&e.caminho, &["reflog", "show", "--format=%gs", "HEAD"])
            .map(|l| l.lines().any(|m| m.contains(&format!("from {branch} to ")) || m.ends_with(&format!(" to {branch}"))))
            .unwrap_or(false)
    })
}

/// A branch (`refs/heads/...` ou sha) está contida na origem (ancestral, upstream da origem, ou equivalente por patch).
/// `origem` já resolvida por [`ref_origem`]: nomes curtos seriam sombreados por tags.
fn mergeado(repo: &Repo, branch: &str, origem: &str) -> bool {
    let anc = |alvo: &str| comando_git(&repo.principal, &["merge-base", "--is-ancestor", branch, alvo]).map(|o| o.codigo == Some(0)).unwrap_or(false);
    if anc(origem) {
        return true;
    }
    if origem.starts_with("refs/heads/") {
        let up = comando_git(&repo.principal, &["for-each-ref", "--format=%(upstream)", origem]).ok().filter(|o| o.ok).map(|o| o.stdout.trim().to_string());
        if let Some(up) = up.filter(|u| !u.is_empty()) {
            if anc(&up) {
                return true;
            }
        }
    }
    match comando_git(&repo.principal, &["cherry", origem, branch]) {
        Ok(o) if o.ok => {
            let linhas: Vec<&str> = o.stdout.lines().filter(|l| !l.trim().is_empty()).collect();
            !linhas.is_empty() && linhas.iter().all(|l| l.starts_with('-'))
        }
        _ => false,
    }
}

fn desmontar_em(amb: &Ambiente, pasta: &Path, pedido_id: i64, rig: &str) -> Desmonte {
    let Ok(repo) = detectar(amb, pasta) else { return Desmonte::NadaADesmontar };
    let (Ok(branch), Ok(wt_padrao)) = (nome_branch(pedido_id, rig), caminho_worktree(&repo.principal, pedido_id, rig)) else {
        return Desmonte::NadaADesmontar;
    };
    let tr = trava(&repo.common);
    let _g = tr.lock().unwrap_or_else(|e| e.into_inner());
    let mantido_erro = |wt: &Path, e: ErroWorktree| Desmonte::Mantido { worktree: wt.to_path_buf(), branch: branch.clone(), motivos: vec![MotivoMantido::ErroGit(e.to_string())] };

    let entradas = match listar(&repo) {
        Ok(v) => v,
        Err(e) => return mantido_erro(&wt_padrao, e),
    };
    let entrada = entradas
        .iter()
        .find(|e| e.branch.as_deref() == Some(branch.as_str()))
        .or_else(|| entradas.iter().find(|e| e.caminho == wt_padrao))
        .or_else(|| destacado_da_branch(&repo, &entradas, &branch));
    let sha = existe_ref(&repo, &branch);
    if entrada.is_none() && sha.is_none() {
        return Desmonte::NadaADesmontar;
    }
    let wt = entrada.map(|e| e.caminho.clone()).unwrap_or(wt_padrao);
    let mut motivos = Vec::new();
    let mut avisos = Vec::new();
    let mut worktree_vivo = false;
    let mut ignorados: Vec<String> = Vec::new();

    if let Some(e) = entrada {
        if let Some(m) = &e.travado {
            return Desmonte::Mantido { worktree: wt, branch, motivos: vec![MotivoMantido::Travado(m.clone())] };
        }
        if e.prunable || !e.caminho.exists() {
            if let Err(err) = git_ok(&repo.principal, &["worktree", "remove", s(&e.caminho)]) {
                return mantido_erro(&wt, err);
            }
            avisos.push(format!("registro órfão limpo em {}", e.caminho.display()));
        } else {
            worktree_vivo = true;
            if e.branch.as_deref() != Some(branch.as_str()) {
                let head = e.branch.clone().unwrap_or_else(|| "HEAD destacado".into());
                motivos.push(MotivoMantido::HeadForaDaBranch { head });
            }
            match sujos(&wt) {
                Ok(a) if !a.is_empty() => motivos.push(MotivoMantido::MudancasNaoComitadas { arquivos: a.into_iter().take(MAX_ARQUIVOS).collect() }),
                Ok(_) => {}
                Err(err) => return mantido_erro(&wt, err),
            }
            match soltos(&repo, &wt) {
                Ok(0) => {}
                Ok(n) => motivos.push(MotivoMantido::CommitsSoltos { n }),
                Err(err) => return mantido_erro(&wt, err),
            }
            match comando_git(&wt, &["status", "--porcelain=v1", "-z", "--ignored=matching", "--untracked-files=normal"]) {
                Ok(o) if o.ok => {
                    ignorados = o.stdout.split('\0').filter_map(|p| p.strip_prefix("!! ")).map(str::to_string).collect();
                    if let Some(caminho) = repo_aninhado(&wt, &ignorados) {
                        motivos.push(MotivoMantido::RepoAninhado { caminho });
                    }
                }
                Ok(o) => return mantido_erro(&wt, ErroWorktree::Git { comando: "status --ignored".into(), saida: o.stderr }),
                Err(err) => return mantido_erro(&wt, err),
            }
            if wt.join(".gitmodules").is_file() {
                match comando_git(&wt, &["submodule", "status"]) {
                    Ok(o) if o.ok => {
                        if o.stdout.lines().any(|l| !l.is_empty() && !l.starts_with('-')) {
                            motivos.push(MotivoMantido::SubmodulosInicializados);
                        }
                    }
                    Ok(o) => motivos.push(MotivoMantido::ErroGit(o.stderr)),
                    Err(err) => return mantido_erro(&wt, err),
                }
            }
        }
    }

    if sha.is_some() {
        let base = config(&repo, &branch, "maestroBase");
        match config(&repo, &branch, "maestroOrigem").or(base.clone()) {
            Some(origem) => {
                let (ro, rb) = (ref_origem(&repo, &origem), format!("refs/heads/{branch}"));
                if !mergeado(&repo, &rb, &ro) {
                    let n = conta(&repo, &format!("{ro}..{rb}")).or_else(|| base.and_then(|b| conta(&repo, &format!("{b}..{rb}")))).unwrap_or(0);
                    motivos.push(MotivoMantido::CommitsNaoMergeados { n, origem });
                }
            }
            None => {
                motivos.push(MotivoMantido::CommitsNaoMergeados { n: 0, origem: "(origem desconhecida)".into() });
            }
        }
    }

    if !motivos.is_empty() {
        return Desmonte::Mantido { worktree: wt, branch, motivos };
    }

    if worktree_vivo {
        let marcador = wt.join(MARCADOR_PRIVADO);
        if marcador.is_file() && std::fs::remove_file(&marcador).is_err() {
            return mantido_erro(&wt, ErroWorktree::Git { comando: "rm .uso-ia-privado".into(), saida: "não deu para apagar o marcador".into() });
        }
        if !ignorados.is_empty() {
            avisos.push(format!("{} itens ignorados (ex.: target/, node_modules, .env) apagados com o worktree", ignorados.len()));
        }
        if let Err(err) = git_ok(&repo.principal, &["worktree", "remove", s(&wt)]) {
            return mantido_erro(&wt, err);
        }
    }

    let mut branch_apagada = false;
    if let Some(sha) = sha {
        // Compare-and-swap: só apaga se a ref ainda aponta para o commit verificado.
        let r = format!("refs/heads/{branch}");
        match comando_git(&repo.principal, &["update-ref", "-d", &r, &sha]) {
            Ok(o) if o.ok => {
                branch_apagada = true;
                let _ = comando_git(&repo.principal, &["config", "--remove-section", &format!("branch.{branch}")]);
            }
            _ => avisos.push(format!("branch {branch} andou durante o fechamento: mantida")),
        }
    }
    Desmonte::Removido { worktree: wt, branch, branch_apagada, avisos }
}

#[cfg(test)]
#[path = "worktree_testes.rs"]
mod testes;

/// Card: o worktree da equipe também na VPS, quando o rig tem cadeira `host: vps`.
#[path = "worktree_vps.rs"]
pub mod vps;
