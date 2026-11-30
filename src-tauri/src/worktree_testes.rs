//! Testes do módulo `worktree` (fatia 15). Cada teste cria repositórios com `git init` numa `PastaTeste`
//! do TMPDIR — nunca toca repositório real. Os comandos de teste removem as variáveis GIT_* herdadas.

use super::*;
use crate::core::teste::PastaTeste;
use std::process::Command;

/// Roda git num repo de teste (com identidade e sem assinatura/hooks), panica se falhar.
fn g(dir: &Path, args: &[&str]) -> String {
    let mut c = Command::new(git_bin().expect("git"));
    c.arg("-C").arg(dir).args([
        "-c",
        "user.name=Teste",
        "-c",
        "user.email=teste@exemplo.invalid",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "init.defaultBranch=main",
    ]);
    c.args(args);
    for v in VARS_GIT {
        c.env_remove(v);
    }
    let o = c.output().unwrap();
    assert!(o.status.success(), "git {args:?} falhou: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

/// Repo `<base>/<nome>` com um commit inicial.
fn repo(base: &Path, nome: &str) -> PathBuf {
    let r = base.join(nome);
    std::fs::create_dir_all(&r).unwrap();
    g(&r, &["init", "-q"]);
    std::fs::write(r.join("a.txt"), "a\n").unwrap();
    g(&r, &["add", "."]);
    g(&r, &["commit", "-q", "-m", "inicial"]);
    r
}

fn commit(dir: &Path, arquivo: &str, conteudo: &str) {
    std::fs::write(dir.join(arquivo), conteudo).unwrap();
    g(dir, &["add", arquivo]);
    g(dir, &["commit", "-q", "-m", &format!("muda {arquivo}")]);
}

fn amb() -> Ambiente {
    Ambiente { home: None }
}

fn wt_de(p: &Preparo) -> PathBuf {
    match p {
        Preparo::Criado { worktree, .. } | Preparo::Reaproveitado { worktree, .. } => worktree.clone(),
        outro => panic!("esperava worktree, veio {outro:?}"),
    }
}

fn existe_branch(r: &Path, b: &str) -> bool {
    let o = comando_git(r, &["rev-parse", "--verify", "-q", &format!("refs/heads/{b}")]).unwrap();
    o.ok
}

// ---------- nomes puros ----------

#[test]
fn nomes_puros_validam_o_rig() {
    assert_eq!(nome_branch(7, "dados").unwrap(), "maestro/pedido-7-dados");
    assert_eq!(caminho_worktree(Path::new("/x/r e"), 7, "dados").unwrap(), PathBuf::from("/x/wt/r e-pedido-7-dados"));
    for ruim in ["", "Dados", "-a", "a b", "a/b", "a..b", "á"] {
        assert!(matches!(nome_branch(1, ruim), Err(ErroWorktree::RigInvalido(_))), "{ruim}");
    }
}

// ---------- preparar ----------

#[test]
fn pasta_que_nao_e_repo_devolve_a_propria_pasta_sem_criar_nada() {
    let t = PastaTeste::nova();
    let p = t.join("pedido-3");
    std::fs::create_dir_all(&p).unwrap();
    let r = preparar_em(&amb(), &p, 3, "dados").unwrap();
    assert!(matches!(r, Preparo::SemWorktree { motivo: MotivoSemWorktree::NaoRepo, .. }));
    assert_eq!(r.pasta_de_trabalho(), p.as_path());
    assert!(!t.join("wt").exists());
    assert_eq!(std::fs::read_dir(&p).unwrap().count(), 0);
    // pasta que nem existe: também NaoRepo, sem criar a pasta
    let sumida = t.join("nao-existe");
    let r = preparar_em(&amb(), &sumida, 3, "dados").unwrap();
    assert!(matches!(r, Preparo::SemWorktree { motivo: MotivoSemWorktree::NaoRepo, .. }));
    assert!(!sumida.exists());
    // dentro de um .git: não é work tree
    let r0 = repo(&t, "r");
    let r = preparar_em(&amb(), &r0.join(".git"), 3, "dados").unwrap();
    assert!(matches!(r, Preparo::SemWorktree { motivo: MotivoSemWorktree::NaoRepo, .. }));
}

#[test]
fn pasta_no_home_versionado_ou_ignorada_fica_fora_do_projeto() {
    let t = PastaTeste::nova();
    let home = repo(&t, "home");
    let p = home.join("maestro-tarefas/pedido-1");
    std::fs::create_dir_all(&p).unwrap();
    let a = Ambiente { home: Some(home.clone()) };
    let r = preparar_em(&a, &p, 1, "dados").unwrap();
    assert!(matches!(r, Preparo::SemWorktree { motivo: MotivoSemWorktree::ForaDoProjeto, .. }), "{r:?}");
    assert!(!existe_branch(&home, "maestro/pedido-1-dados"));
    // pasta ignorada pelo repo de cima
    let proj = repo(&t, "proj");
    std::fs::write(proj.join(".gitignore"), "tarefas/\n").unwrap();
    commit(&proj, ".gitignore", "tarefas/\n");
    let p = proj.join("tarefas/pedido-2");
    std::fs::create_dir_all(&p).unwrap();
    let r = preparar_em(&amb(), &p, 2, "dados").unwrap();
    assert!(matches!(r, Preparo::SemWorktree { motivo: MotivoSemWorktree::ForaDoProjeto, .. }), "{r:?}");
    assert!(!t.join("wt").exists());
}

#[test]
fn repo_sem_commits_roda_na_pasta_original() {
    let t = PastaTeste::nova();
    let r = t.join("vazio");
    std::fs::create_dir_all(&r).unwrap();
    g(&r, &["init", "-q"]);
    let p = preparar_em(&amb(), &r, 1, "dados").unwrap();
    assert!(matches!(p, Preparo::SemWorktree { motivo: MotivoSemWorktree::RepoSemCommits, .. }));
    assert_eq!(p.pasta_de_trabalho(), r.as_path());
    assert!(p.to_string().contains("sem commits"));
    assert!(!t.join("wt").exists());
}

#[test]
fn cria_worktree_e_branch_a_partir_do_head_e_grava_a_origem() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let sha = g(&r, &["rev-parse", "HEAD"]);
    let p = preparar_em(&amb(), &r, 4, "dados").unwrap();
    let Preparo::Criado { pasta_trabalho, worktree, branch, origem, base, .. } = &p else { panic!("{p:?}") };
    let esperado = canon(&t.join("wt/r-pedido-4-dados"));
    assert_eq!(*worktree, esperado);
    assert_eq!(*pasta_trabalho, esperado);
    assert_eq!(branch, "maestro/pedido-4-dados");
    assert_eq!(origem, "main");
    assert_eq!(*base, sha);
    assert!(worktree.join("a.txt").is_file());
    assert_eq!(g(&r, &["config", "branch.maestro/pedido-4-dados.maestroOrigem"]), "main");
    assert_eq!(g(&r, &["config", "branch.maestro/pedido-4-dados.maestroBase"]), sha);
    assert!(p.to_string().starts_with("worktree criado em "), "{p}");
    assert!(p.to_string().contains(&format!("main@{}", &sha[..7])), "{p}");
}

#[test]
fn chamar_de_novo_reaproveita_sem_escrever() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let a = preparar_em(&amb(), &r, 1, "dados").unwrap();
    let b = preparar_em(&amb(), &r, 1, "dados").unwrap();
    assert!(matches!(b, Preparo::Reaproveitado { .. }), "{b:?}");
    assert_eq!(wt_de(&a), wt_de(&b));
    assert_eq!(g(&r, &["worktree", "list", "--porcelain"]).matches("worktree ").count(), 2);
}

#[test]
fn dois_pedidos_no_mesmo_repo_em_threads_dao_dois_worktrees() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let hs: Vec<_> = [(1, "dados"), (2, "dados"), (1, "maestro")]
        .into_iter()
        .map(|(id, rig)| {
            let r = r.clone();
            std::thread::spawn(move || preparar_em(&Ambiente { home: None }, &r, id, rig).unwrap())
        })
        .collect();
    let mut wts: Vec<PathBuf> = hs.into_iter().map(|h| wt_de(&h.join().unwrap())).collect();
    wts.sort();
    wts.dedup();
    assert_eq!(wts.len(), 3);
    for b in ["maestro/pedido-1-dados", "maestro/pedido-2-dados", "maestro/pedido-1-maestro"] {
        assert!(existe_branch(&r, b), "{b}");
    }
}

#[test]
fn branch_preexistente_e_reaproveitada_sem_perder_commits() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let p = preparar_em(&amb(), &r, 1, "dados").unwrap();
    let wt = wt_de(&p);
    commit(&wt, "b.txt", "trabalho da equipe\n");
    let sha_equipe = g(&wt, &["rev-parse", "HEAD"]);
    // app reiniciou e alguém apagou só a pasta+registro: a branch fica
    g(&r, &["worktree", "remove", wt.to_str().unwrap()]);
    commit(&r, "c.txt", "main andou\n");
    let p = preparar_em(&amb(), &r, 1, "dados").unwrap();
    let Preparo::Reaproveitado { avisos, worktree, .. } = &p else { panic!("{p:?}") };
    assert_eq!(g(worktree, &["rev-parse", "HEAD"]), sha_equipe);
    assert!(avisos.iter().any(|a| a.contains("branch já existia com 1 commits")), "{avisos:?}");
}

#[test]
fn caminho_ocupado_por_pasta_nao_vazia_da_erro_e_nao_apaga() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let alvo = t.join("wt/r-pedido-1-dados");
    std::fs::create_dir_all(&alvo).unwrap();
    std::fs::write(alvo.join("alheio.txt"), "não apague\n").unwrap();
    let e = preparar_em(&amb(), &r, 1, "dados").unwrap_err();
    assert!(matches!(e, ErroWorktree::CaminhoOcupado { .. }), "{e:?}");
    assert_eq!(std::fs::read_to_string(alvo.join("alheio.txt")).unwrap(), "não apague\n");
    assert!(!existe_branch(&r, "maestro/pedido-1-dados"));
    // pasta vazia é aceita
    std::fs::remove_file(alvo.join("alheio.txt")).unwrap();
    assert!(matches!(preparar_em(&amb(), &r, 1, "dados").unwrap(), Preparo::Criado { .. }));
}

#[test]
fn worktree_com_outra_branch_no_caminho_da_erro() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let alvo = t.join("wt/r-pedido-1-dados");
    g(&r, &["worktree", "add", "-q", "-b", "outra", alvo.to_str().unwrap()]);
    let e = preparar_em(&amb(), &r, 1, "dados").unwrap_err();
    assert!(matches!(&e, ErroWorktree::WorktreeComOutraBranch { branch, .. } if branch == "outra"), "{e:?}");
}

#[test]
fn branch_em_uso_noutro_caminho_e_reaproveitada_la() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let outro = t.join("outro lugar");
    g(&r, &["worktree", "add", "-q", "-b", "maestro/pedido-1-dados", outro.to_str().unwrap()]);
    let p = preparar_em(&amb(), &r, 1, "dados").unwrap();
    let Preparo::Reaproveitado { worktree, avisos, .. } = &p else { panic!("{p:?}") };
    assert_eq!(*worktree, canon(&outro));
    assert!(avisos.iter().any(|a| a.contains("branch já estava em")), "{avisos:?}");
}

#[test]
fn registro_orfao_e_limpo_so_nesse_caminho() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let wt = wt_de(&preparar_em(&amb(), &r, 1, "dados").unwrap());
    // outro worktree órfão (disco externo desmontado) que NÃO pode ser podado
    let alheio = t.join("externo/x");
    g(&r, &["worktree", "add", "-q", "-b", "alheio", alheio.to_str().unwrap()]);
    std::fs::remove_dir_all(t.join("externo")).unwrap();
    std::fs::remove_dir_all(&wt).unwrap();
    let p = preparar_em(&amb(), &r, 1, "dados").unwrap();
    let Preparo::Reaproveitado { avisos, .. } = &p else { panic!("{p:?}") };
    assert!(avisos.iter().any(|a| a.contains("registro órfão limpo")), "{avisos:?}");
    assert!(wt.join("a.txt").is_file());
    let lista = g(&r, &["worktree", "list", "--porcelain"]);
    assert!(lista.contains("branch refs/heads/alheio"), "o órfão alheio foi podado: {lista}");
}

#[test]
fn head_destacado_grava_o_sha_como_origem() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let sha = g(&r, &["rev-parse", "HEAD"]);
    g(&r, &["checkout", "-q", "--detach"]);
    let p = preparar_em(&amb(), &r, 1, "dados").unwrap();
    let Preparo::Criado { origem, base, avisos, .. } = &p else { panic!("{p:?}") };
    assert_eq!(*origem, sha);
    assert_eq!(*base, sha);
    assert!(avisos.iter().any(|a| a.contains(&format!("HEAD destacado em {}", &sha[..7]))), "{avisos:?}");
    // sem commits além da base: desmonta
    assert!(matches!(desmontar_em(&amb(), &r, 1, "dados"), Desmonte::Removido { branch_apagada: true, .. }));
    // com commits: mantém
    let wt = wt_de(&preparar_em(&amb(), &r, 2, "dados").unwrap());
    commit(&wt, "b.txt", "x\n");
    let d = desmontar_em(&amb(), &r, 2, "dados");
    assert!(matches!(&d, Desmonte::Mantido { motivos, .. } if matches!(motivos[..], [MotivoMantido::CommitsNaoMergeados { n: 1, .. }])), "{d:?}");
}

#[test]
fn caminho_com_espaco_funciona() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r e");
    let p = preparar_em(&amb(), &r, 1, "dados").unwrap();
    assert_eq!(wt_de(&p), canon(&t.join("wt/r e-pedido-1-dados")));
    assert!(wt_de(&p).join("a.txt").is_file());
    assert!(matches!(desmontar_em(&amb(), &r, 1, "dados"), Desmonte::Removido { .. }));
}

#[test]
fn pasta_que_ja_e_worktree_usa_o_repo_principal_e_cai_no_subdir() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    std::fs::create_dir_all(r.join("sub/dir")).unwrap();
    commit(&r, "sub/dir/x.txt", "x\n");
    let feat = t.join("wt/r-feat-x");
    g(&r, &["worktree", "add", "-q", "-b", "feat-x", feat.to_str().unwrap()]);
    let p = preparar_em(&amb(), &feat.join("sub/dir"), 9, "dados").unwrap();
    let Preparo::Criado { worktree, pasta_trabalho, origem, .. } = &p else { panic!("{p:?}") };
    assert_eq!(*worktree, canon(&t.join("wt/r-pedido-9-dados")));
    assert_eq!(*pasta_trabalho, worktree.join("sub/dir"));
    assert!(pasta_trabalho.join("x.txt").is_file());
    assert_eq!(origem, "feat-x");
    assert!(!t.join("wt/wt").exists());
}

#[test]
fn rig_invalido_num_repo_e_erro() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    assert!(matches!(preparar_em(&amb(), &r, 1, "Rig Ruim"), Err(ErroWorktree::RigInvalido(_))));
}

#[test]
fn ignora_git_dir_herdado_do_ambiente() {
    // GIT_DIR apontando para outro repo não pode desviar o módulo
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let isca = repo(&t, "isca");
    let o = {
        let mut c = Command::new(git_bin().unwrap());
        c.arg("-C").arg(&r).args(["rev-parse", "--show-toplevel"]).env("GIT_DIR", isca.join(".git"));
        for v in VARS_GIT {
            c.env_remove(v);
        }
        c.output().unwrap()
    };
    assert_eq!(canon(Path::new(String::from_utf8_lossy(&o.stdout).trim())), canon(&r));
}

// ---------- desmontar ----------

#[test]
fn desmontar_sem_nada_e_nada_a_desmontar() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    assert!(matches!(desmontar_em(&amb(), &r, 1, "dados"), Desmonte::NadaADesmontar));
    assert!(matches!(desmontar_em(&amb(), &t.join("nada"), 1, "dados"), Desmonte::NadaADesmontar));
}

#[test]
fn desmontar_limpo_e_mergeado_remove_e_apaga_a_branch() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let wt = wt_de(&preparar_em(&amb(), &r, 1, "dados").unwrap());
    commit(&wt, "b.txt", "feito\n");
    g(&r, &["merge", "-q", "--no-edit", "maestro/pedido-1-dados"]);
    // arquivo ignorado some com o worktree, e é contado no aviso
    std::fs::write(wt.join(".gitignore"), "target/\n").unwrap();
    commit(&wt, ".gitignore", "target/\n");
    g(&r, &["merge", "-q", "--no-edit", "maestro/pedido-1-dados"]);
    std::fs::create_dir_all(wt.join("target")).unwrap();
    std::fs::write(wt.join("target/lixo"), "x").unwrap();
    let d = desmontar_em(&amb(), &r, 1, "dados");
    let Desmonte::Removido { branch_apagada, avisos, .. } = &d else { panic!("{d:?}") };
    assert!(*branch_apagada);
    assert!(avisos.iter().any(|a| a.contains("ignorad")), "{avisos:?}");
    assert!(!wt.exists());
    assert!(!existe_branch(&r, "maestro/pedido-1-dados"));
    assert!(comando_git(&r, &["config", "--get", "branch.maestro/pedido-1-dados.maestroOrigem"]).map(|o| !o.ok).unwrap());
    assert!(d.to_string().contains("removido e branch maestro/pedido-1-dados apagada"), "{d}");
}

#[test]
fn desmontar_com_squash_conta_como_mergeado() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let wt = wt_de(&preparar_em(&amb(), &r, 1, "dados").unwrap());
    commit(&wt, "b.txt", "feito\n");
    g(&r, &["merge", "-q", "--squash", "maestro/pedido-1-dados"]);
    g(&r, &["commit", "-q", "-m", "squash"]);
    let d = desmontar_em(&amb(), &r, 1, "dados");
    assert!(matches!(d, Desmonte::Removido { branch_apagada: true, .. }), "{d:?}");
}

#[test]
fn desmontar_sujo_ou_nao_mergeado_mantem_com_motivo() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let wt = wt_de(&preparar_em(&amb(), &r, 1, "dados").unwrap());
    commit(&wt, "b.txt", "feito\n");
    std::fs::write(wt.join("novo.txt"), "untracked\n").unwrap();
    std::fs::write(wt.join("a.txt"), "modificado\n").unwrap();
    let d = desmontar_em(&amb(), &r, 1, "dados");
    let Desmonte::Mantido { motivos, .. } = &d else { panic!("{d:?}") };
    assert!(motivos.iter().any(|m| matches!(m, MotivoMantido::MudancasNaoComitadas { arquivos } if arquivos.len() == 2)), "{motivos:?}");
    assert!(motivos.iter().any(|m| matches!(m, MotivoMantido::CommitsNaoMergeados { n: 1, origem } if origem == "main")), "{motivos:?}");
    assert!(wt.join("novo.txt").is_file());
    assert!(existe_branch(&r, "maestro/pedido-1-dados"));
    let s = d.to_string();
    assert!(s.contains("mantido") && s.contains("2 arquivos não comitados") && s.contains("1 commits fora de main"), "{s}");
}

#[test]
fn marcador_uso_ia_privado_nao_conta_como_sujo() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let wt = wt_de(&preparar_em(&amb(), &r, 1, "dados").unwrap());
    std::fs::write(wt.join(".uso-ia-privado"), "").unwrap();
    let d = desmontar_em(&amb(), &r, 1, "dados");
    assert!(matches!(d, Desmonte::Removido { branch_apagada: true, .. }), "{d:?}");
    assert!(!wt.exists());
}

#[test]
fn desmontar_worktree_travado_mantem() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let wt = wt_de(&preparar_em(&amb(), &r, 1, "dados").unwrap());
    g(&r, &["worktree", "lock", "--reason", "disco externo", wt.to_str().unwrap()]);
    let d = desmontar_em(&amb(), &r, 1, "dados");
    assert!(matches!(&d, Desmonte::Mantido { motivos, .. } if matches!(&motivos[..], [MotivoMantido::Travado(m)] if m == "disco externo")), "{d:?}");
    assert!(wt.exists());
}

#[test]
fn desmontar_com_head_fora_da_branch_mantem() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let wt = wt_de(&preparar_em(&amb(), &r, 1, "dados").unwrap());
    g(&wt, &["checkout", "-q", "-b", "desvio"]);
    commit(&wt, "b.txt", "solto\n");
    let d = desmontar_em(&amb(), &r, 1, "dados");
    assert!(matches!(&d, Desmonte::Mantido { motivos, .. } if motivos.iter().any(|m| matches!(m, MotivoMantido::HeadForaDaBranch { head } if head == "desvio"))), "{d:?}");
    assert!(wt.exists());
}

#[test]
fn submodulos_nao_sao_inicializados_e_inicializado_mantem_o_worktree() {
    let t = PastaTeste::nova();
    let sub = repo(&t, "sub");
    let r = repo(&t, "r");
    g(&r, &["-c", "protocol.file.allow=always", "submodule", "add", "-q", sub.to_str().unwrap(), "s"]);
    g(&r, &["commit", "-q", "-m", "submódulo"]);
    let p = preparar_em(&amb(), &r, 1, "dados").unwrap();
    assert!(p.avisos().iter().any(|a| a.contains("submódulos não inicializados")), "{p:?}");
    let wt = wt_de(&p);
    assert!(!wt.join("s/a.txt").exists());
    g(&wt, &["-c", "protocol.file.allow=always", "submodule", "update", "--init", "-q"]);
    let d = desmontar_em(&amb(), &r, 1, "dados");
    assert!(matches!(&d, Desmonte::Mantido { motivos, .. } if motivos.contains(&MotivoMantido::SubmodulosInicializados)), "{d:?}");
    assert!(wt.join("s/a.txt").exists());
}

// ---------- quebras achadas na revisão (TDD) ----------

#[test]
fn tag_com_o_nome_da_branch_ou_da_origem_nao_engana_o_mergeado() {
    let t = PastaTeste::nova();
    // tag com o nome da branch da equipe apontando para main
    let r = repo(&t, "r");
    let wt = wt_de(&preparar_em(&amb(), &r, 1, "x").unwrap());
    commit(&wt, "trabalho.txt", "t\n");
    g(&r, &["tag", "maestro/pedido-1-x", "main"]);
    let d = desmontar_em(&amb(), &r, 1, "x");
    assert!(matches!(&d, Desmonte::Mantido { motivos, .. } if motivos.iter().any(|m| matches!(m, MotivoMantido::CommitsNaoMergeados { n: 1, .. }))), "{d:?}");
    assert!(existe_branch(&r, "maestro/pedido-1-x"));
    // tag com o nome da origem ('main') apontando para o trabalho da equipe
    let r2 = repo(&t, "r2");
    let wt2 = wt_de(&preparar_em(&amb(), &r2, 1, "x").unwrap());
    commit(&wt2, "trabalho.txt", "t\n");
    g(&r2, &["tag", "main", "refs/heads/maestro/pedido-1-x"]);
    let d = desmontar_em(&amb(), &r2, 1, "x");
    assert!(matches!(&d, Desmonte::Mantido { motivos, .. } if motivos.iter().any(|m| matches!(m, MotivoMantido::CommitsNaoMergeados { n: 1, .. }))), "{d:?}");
    assert!(existe_branch(&r2, "maestro/pedido-1-x"));
}

#[test]
fn commit_solto_no_reflog_do_worktree_mantem() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let wt = wt_de(&preparar_em(&amb(), &r, 1, "x").unwrap());
    g(&wt, &["checkout", "-q", "--detach"]);
    commit(&wt, "solto.txt", "s\n");
    g(&wt, &["checkout", "-q", "maestro/pedido-1-x"]);
    let d = desmontar_em(&amb(), &r, 1, "x");
    assert!(matches!(&d, Desmonte::Mantido { motivos, .. } if motivos.contains(&MotivoMantido::CommitsSoltos { n: 1 })), "{d:?}");
    assert!(wt.exists());
    assert!(d.to_string().contains("1 commits soltos"), "{d}");
}

#[test]
fn worktree_add_que_falha_nao_deixa_branch_fantasma() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    commit(&r, ".gitattributes", "a.txt filter=quebra\n");
    g(&r, &["config", "filter.quebra.smudge", "false"]);
    g(&r, &["config", "filter.quebra.required", "true"]);
    assert!(preparar_em(&amb(), &r, 1, "x").is_err());
    assert!(!existe_branch(&r, "maestro/pedido-1-x"));
    assert!(comando_git(&r, &["config", "--get-regexp", "maestro"]).map(|o| !o.ok).unwrap());
    assert!(matches!(desmontar_em(&amb(), &r, 1, "x"), Desmonte::NadaADesmontar));
    g(&r, &["config", "--unset", "filter.quebra.required"]);
    g(&r, &["config", "--unset", "filter.quebra.smudge"]);
    assert!(matches!(preparar_em(&amb(), &r, 1, "x").unwrap(), Preparo::Criado { .. }));
    assert!(matches!(desmontar_em(&amb(), &r, 1, "x"), Desmonte::Removido { branch_apagada: true, .. }));
    // branch fantasma de versão anterior (sem maestroOrigem): reaproveitar grava a origem e o fechamento limpa
    g(&r, &["branch", "maestro/pedido-2-x"]);
    assert!(matches!(preparar_em(&amb(), &r, 2, "x").unwrap(), Preparo::Reaproveitado { .. }));
    let d = desmontar_em(&amb(), &r, 2, "x");
    assert!(matches!(d, Desmonte::Removido { branch_apagada: true, .. }), "{d:?}");
}

#[test]
fn repo_com_quebra_de_linha_no_nome_resenta_e_desmonta() {
    let t = PastaTeste::nova();
    let r = repo(&t, "a\nb");
    assert!(matches!(preparar_em(&amb(), &r, 1, "x").unwrap(), Preparo::Criado { .. }));
    let p = preparar_em(&amb(), &r, 1, "x");
    assert!(matches!(p, Ok(Preparo::Reaproveitado { .. })), "{p:?}");
    let d = desmontar_em(&amb(), &r, 1, "x");
    assert!(matches!(d, Desmonte::Removido { branch_apagada: true, .. }), "{d:?}");
    assert!(!t.join("wt/a\nb-pedido-1-x").exists());
}

#[test]
fn repo_git_aninhado_em_pasta_ignorada_mantem() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    commit(&r, ".gitignore", "vendor/\n");
    let wt = wt_de(&preparar_em(&amb(), &r, 1, "x").unwrap());
    let lib = wt.join("vendor/lib");
    std::fs::create_dir_all(&lib).unwrap();
    g(&lib, &["init", "-q"]);
    commit(&lib, "lib.txt", "l\n");
    let d = desmontar_em(&amb(), &r, 1, "x");
    assert!(matches!(&d, Desmonte::Mantido { motivos, .. } if motivos.iter().any(|m| matches!(m, MotivoMantido::RepoAninhado { caminho } if caminho == "vendor/lib"))), "{d:?}");
    assert!(lib.join("lib.txt").is_file());
}

#[test]
fn worktree_destacado_fora_do_caminho_padrao_e_achado_e_mantido() {
    let t = PastaTeste::nova();
    let r = repo(&t, "r");
    let outro = t.join("outro");
    g(&r, &["worktree", "add", "-q", "-b", "maestro/pedido-1-x", outro.to_str().unwrap()]);
    g(&r, &["config", "branch.maestro/pedido-1-x.maestroOrigem", "main"]);
    g(&outro, &["checkout", "-q", "--detach"]);
    commit(&outro, "solto.txt", "s\n");
    let d = desmontar_em(&amb(), &r, 1, "x");
    let Desmonte::Mantido { worktree, motivos, .. } = &d else { panic!("{d:?}") };
    assert_eq!(worktree, &canon(&outro));
    assert!(motivos.iter().any(|m| matches!(m, MotivoMantido::HeadForaDaBranch { .. })), "{motivos:?}");
    assert!(outro.exists());
    assert!(existe_branch(&r, "maestro/pedido-1-x"));
}
