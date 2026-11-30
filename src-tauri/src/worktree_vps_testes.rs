//! Testes do worktree na VPS (card). A "VPS" é um segundo clone no TMPDIR: o `ssh` falso roda o comando no
//! shell local trocando `/mac/` por `/vps/` (no comando e, no script python, também no stdin), o que imita o mesmo
//! caminho nas duas máquinas. Nunca toca repositório real.

use super::*;
use crate::core::teste::PastaTeste;

fn g(dir: &Path, args: &[&str]) -> String {
    let mut c = Command::new(git_bin().expect("git"));
    c.arg("-C").arg(dir).args(["-c", "user.name=Teste", "-c", "user.email=teste@exemplo.invalid", "-c", "commit.gpgsign=false",
        "-c", "core.hooksPath=/dev/null", "-c", "init.defaultBranch=main"]);
    c.args(args);
    for v in VARS_GIT {
        c.env_remove(v);
    }
    let o = c.output().unwrap();
    assert!(o.status.success(), "git {args:?} falhou: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

fn commit(dir: &Path, arquivo: &str, conteudo: &str) {
    std::fs::write(dir.join(arquivo), conteudo).unwrap();
    g(dir, &["add", arquivo]);
    g(dir, &["commit", "-q", "-m", &format!("muda {arquivo}")]);
}

struct Cena {
    _dir: PastaTeste,
    base: PathBuf,
    mac: PathBuf,
    vps: Vps,
}

impl Cena {
    /// `base/mac/repo` com um commit e `base/vps/repo`, clone dele (o repo da VPS no "mesmo caminho").
    fn nova() -> Cena {
        use std::os::unix::fs::PermissionsExt;
        let dir = PastaTeste::nova();
        let base = canon(&dir);
        let mac = base.join("mac/repo");
        std::fs::create_dir_all(&mac).unwrap();
        g(&mac, &["init", "-q"]);
        commit(&mac, "a.txt", "a\n");
        std::fs::create_dir_all(base.join("vps")).unwrap();
        g(&base.join("vps"), &["clone", "-q", s(&mac), "repo"]);
        let ssh = base.join("ssh-vps");
        std::fs::write(&ssh, "#!/bin/sh\nfor a in \"$@\"; do c=\"$a\"; done\n\
            c=$(printf '%s' \"$c\" | sed 's|/mac/|/vps/|g')\n\
            case \"$c\" in python3*) sed 's|/mac/|/vps/|g' | /bin/sh -c \"$c\";; *) exec /bin/sh -c \"$c\";; esac\n").unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let vps = Vps { ssh_bin: s(&ssh).into(), alvo: "vps-teste".into() };
        Cena { _dir: dir, base, mac, vps }
    }

    fn preparar(&self, pedido: i64) -> Preparo {
        preparar_em(&Ambiente { home: None }, &self.mac, pedido, "pessoal").unwrap()
    }

    /// O mesmo caminho do Mac, na "VPS".
    fn na_vps(&self, p: &Path) -> PathBuf {
        PathBuf::from(s(p).replace("/mac/", "/vps/"))
    }
}

fn wt(p: &Preparo) -> PathBuf {
    match p {
        Preparo::Criado { worktree, .. } | Preparo::Reaproveitado { worktree, .. } => worktree.clone(),
        outro => panic!("esperava worktree, veio {outro:?}"),
    }
}

fn tem_ref(r: &Path, b: &str) -> bool {
    comando_git(r, &["rev-parse", "--verify", "-q", &format!("refs/heads/{b}")]).unwrap().ok
}

/// Aceite do card: a equipe senta com o worktree na VPS (mesmo caminho, mesma branch) e, depois do commit lá, a
/// entrega traz a branch para o worktree do Mac (arquivos no disco). Sem commit novo, a entrega só confere.
#[test]
fn senta_com_worktree_na_vps_e_a_entrega_traz_a_branch_ao_mac() {
    let c = Cena::nova();
    let prep = c.preparar(7);
    let avisos = preparar_na_vps(&c.vps, &prep).unwrap();
    assert!(avisos.iter().any(|a| a.contains("worktree criado na VPS")), "{avisos:?}");
    let (wt_mac, wt_vps) = (wt(&prep), c.na_vps(&wt(&prep)));
    assert!(wt_vps.ends_with("wt/repo-pedido-7-pessoal"), "{}", wt_vps.display());
    assert_eq!(g(&wt_vps, &["symbolic-ref", "--short", "HEAD"]), "maestro/pedido-7-pessoal", "mesma branch, mesmo caminho");

    commit(&wt_vps, "feito-na-vps.txt", "da vps\n");
    let m = trazer_da_vps(&c.vps, &wt_mac, "maestro/pedido-7-pessoal").unwrap();
    assert!(m.contains("1 commits"), "{m}");
    assert_eq!(std::fs::read_to_string(wt_mac.join("feito-na-vps.txt")).unwrap(), "da vps\n", "o código está no disco do Mac");
    assert_eq!(g(&wt_mac, &["rev-parse", "HEAD"]), g(&wt_vps, &["rev-parse", "HEAD"]));
    let m = trazer_da_vps(&c.vps, &wt_mac, "maestro/pedido-7-pessoal").unwrap();
    assert!(m.contains("já em dia"), "{m}");
}

/// Equipe que senta de novo: o worktree da VPS é reaproveitado, e o que a VPS já tinha à frente vem ao Mac
/// (nunca o contrário por cima). Mac e VPS divergentes: nada é mexido e a entrega falha com o motivo.
#[test]
fn senta_de_novo_reaproveita_e_divergencia_nao_mexe_em_nada() {
    let c = Cena::nova();
    let prep = c.preparar(8);
    preparar_na_vps(&c.vps, &prep).unwrap();
    let (wt_mac, wt_vps) = (wt(&prep), c.na_vps(&wt(&prep)));
    commit(&wt_vps, "b.txt", "b\n");
    let prep2 = c.preparar(8);
    let avisos = preparar_na_vps(&c.vps, &prep2).unwrap();
    assert!(avisos.iter().any(|a| a.contains("reaproveitado")), "{avisos:?}");
    assert!(avisos.iter().any(|a| a.contains("VPS estava à frente")), "{avisos:?}");
    assert!(wt_mac.join("b.txt").is_file(), "o Mac veio até a VPS");

    commit(&wt_mac, "so-no-mac.txt", "m\n");
    commit(&wt_vps, "so-na-vps.txt", "v\n");
    let antes = g(&wt_mac, &["rev-parse", "HEAD"]);
    let e = trazer_da_vps(&c.vps, &wt_mac, "maestro/pedido-8-pessoal").unwrap_err().to_string();
    assert!(e.contains("não dá para avançar sem perder trabalho"), "{e}");
    assert_eq!(g(&wt_mac, &["rev-parse", "HEAD"]), antes, "o Mac ficou como estava");
    let e = preparar_na_vps(&c.vps, &c.preparar(8)).unwrap_err().to_string();
    assert!(e.contains("divergiu"), "{e}");
}

/// Lição: equipe que senta de novo com o Mac à frente da VPS (a branch em uso no worktree de lá, onde o git
/// recusa push). A branch vai a uma ref de entrada e o worktree da VPS avança por fast-forward, com os arquivos;
/// a ref de entrada não fica. Com arquivo da VPS que o avanço sobrescreveria, nada é mexido e a equipe não senta.
#[test]
fn senta_de_novo_com_o_mac_a_frente_avanca_o_worktree_da_vps() {
    let c = Cena::nova();
    let prep = c.preparar(12);
    preparar_na_vps(&c.vps, &prep).unwrap();
    let (wt_mac, wt_vps) = (wt(&prep), c.na_vps(&wt(&prep)));
    commit(&wt_mac, "do-mac.txt", "m\n");
    let avisos = preparar_na_vps(&c.vps, &c.preparar(12)).unwrap();
    assert!(avisos.iter().any(|a| a.contains("levada à VPS")) && avisos.iter().any(|a| a.contains("reaproveitado")), "{avisos:?}");
    assert_eq!(std::fs::read_to_string(wt_vps.join("do-mac.txt")).unwrap(), "m\n", "o worktree da VPS avançou com os arquivos");
    assert_eq!(g(&wt_vps, &["rev-parse", "HEAD"]), g(&wt_mac, &["rev-parse", "HEAD"]));
    assert!(g(&c.na_vps(&c.mac), &["for-each-ref", "refs/maestro/"]).is_empty(), "a ref de entrada não fica");

    commit(&wt_mac, "conflito.txt", "do mac\n");
    std::fs::write(wt_vps.join("conflito.txt"), "rascunho da vps\n").unwrap();
    let antes = g(&wt_vps, &["rev-parse", "HEAD"]);
    let e = preparar_na_vps(&c.vps, &c.preparar(12)).unwrap_err().to_string();
    assert!(e.contains("não avançou na VPS"), "{e}");
    assert_eq!(g(&wt_vps, &["rev-parse", "HEAD"]), antes);
    assert_eq!(std::fs::read_to_string(wt_vps.join("conflito.txt")).unwrap(), "rascunho da vps\n", "nada da VPS se perdeu");
}

/// Falha fechada: repo que não está clonado na VPS, ou VPS fora de alcance, não deixa a equipe sentar.
/// Pasta que não é repo não vai à VPS.
#[test]
fn sem_repo_na_vps_ou_sem_ssh_a_equipe_nao_senta() {
    let c = Cena::nova();
    let prep = c.preparar(9);
    std::fs::rename(c.base.join("vps/repo"), c.base.join("vps/outro")).unwrap();
    let e = preparar_na_vps(&c.vps, &prep).unwrap_err().to_string();
    assert!(e.contains("clone-o lá pelo mesmo caminho"), "{e}");
    let sem_ssh = Vps { ssh_bin: "/usr/bin/false".into(), alvo: "vps-teste".into() };
    assert!(preparar_na_vps(&sem_ssh, &prep).is_err());
    let nao_repo = Preparo::SemWorktree { pasta: c.base.clone(), motivo: MotivoSemWorktree::NaoRepo };
    assert_eq!(preparar_na_vps(&sem_ssh, &nao_repo).unwrap(), Vec::<String>::new());
}

/// Fechar o pedido: o trabalho da VPS vem ao Mac antes da conferência. Sem merge, os dois ficam. Mergeado e limpo,
/// os dois saem (worktree e branch, na VPS também). Arquivo não comitado na VPS segura só o worktree de lá.
#[test]
fn fechar_o_pedido_desmonta_a_vps_so_depois_do_mac_e_so_limpo() {
    let c = Cena::nova();
    let prep = c.preparar(10);
    preparar_na_vps(&c.vps, &prep).unwrap();
    let wt_vps = c.na_vps(&wt(&prep));
    commit(&wt_vps, "c.txt", "c\n");
    let (d, nota) = desmontar_na_vps(&c.vps, &c.mac, 10, "pessoal");
    assert!(matches!(&d, Desmonte::Mantido { motivos, .. } if motivos.iter().any(|m| matches!(m, MotivoMantido::CommitsNaoMergeados { n: 1, .. }))), "{d:?}");
    assert!(nota.unwrap().contains("mantido"), "a VPS fica junto");
    assert!(wt_vps.is_dir() && tem_ref(&c.na_vps(&c.mac), "maestro/pedido-10-pessoal"));

    g(&c.mac, &["merge", "-q", "--ff-only", "maestro/pedido-10-pessoal"]);
    let (d, nota) = desmontar_na_vps(&c.vps, &c.mac, 10, "pessoal");
    assert!(matches!(d, Desmonte::Removido { branch_apagada: true, .. }), "{d:?}");
    assert_eq!(nota.as_deref(), Some("VPS: worktree removido e branch apagada"));
    assert!(!wt_vps.exists() && !tem_ref(&c.na_vps(&c.mac), "maestro/pedido-10-pessoal"));

    // VPS fora de alcance no fechamento: os dois ficam e a nota diz (o quadro avisa o Patrick por ela).
    let prep = c.preparar(13);
    preparar_na_vps(&c.vps, &prep).unwrap();
    let fora = Vps { ssh_bin: "/usr/bin/false".into(), alvo: "vps-teste".into() };
    let (d, nota) = desmontar_na_vps(&fora, &c.mac, 13, "pessoal");
    assert!(matches!(d, Desmonte::Mantido { .. }), "{d:?}");
    assert!(nota.as_deref().is_some_and(|n| n.contains("fora de alcance") && n != NOTA_REMOVIDO), "{nota:?}");
    assert!(wt(&prep).is_dir() && c.na_vps(&wt(&prep)).is_dir());

    let prep = c.preparar(11);
    preparar_na_vps(&c.vps, &prep).unwrap();
    let wt_vps = c.na_vps(&wt(&prep));
    std::fs::write(wt_vps.join("rascunho.txt"), "x").unwrap();
    let (d, nota) = desmontar_na_vps(&c.vps, &c.mac, 11, "pessoal");
    assert!(matches!(d, Desmonte::Removido { .. }), "o do Mac sai: {d:?}");
    let nota = nota.unwrap();
    assert!(nota.contains("mantido") && nota.contains("rascunho.txt"), "{nota}");
    assert!(wt_vps.join("rascunho.txt").is_file(), "nada da VPS se perdeu");
}

/// Prova com a VPS de verdade (não roda no `cargo test`): `MAESTRO_VPS_REAL=<repo>` aponta um repo do Mac
/// clonado na VPS pelo mesmo caminho. Senta a equipe (pedido 917917), comita na VPS por ssh, traz ao Mac,
/// mergeia na origem e fecha o pedido: nada fica nem no Mac nem na VPS.
#[test]
#[ignore]
fn prova_com_a_vps_real() {
    let Some(repo) = std::env::var_os("MAESTRO_VPS_REAL").map(PathBuf::from) else { return };
    let vps = Vps { ssh_bin: "/usr/bin/ssh".into(), alvo: crate::remoto::VPS_SSH.into() };
    let prep = preparar_em(&Ambiente { home: None }, &repo, 917917, "pessoal").unwrap();
    let w = wt(&prep);
    eprintln!("Mac: {prep}");
    eprintln!("VPS: {:?}", preparar_na_vps(&vps, &prep).unwrap());
    let ssh = |cmd: &str| {
        let o = Command::new("/usr/bin/ssh").args(["-o", "BatchMode=yes", crate::remoto::VPS_SSH, cmd]).output().unwrap();
        assert!(o.status.success(), "{cmd}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    let q = crate::remoto::sq(s(&w));
    eprintln!("VPS worktree: {}", ssh(&format!("hostname; cd {q} && pwd -P && git branch --show-current")));
    ssh(&format!("cd {q} && date -u > feito-na-vps.txt && git add feito-na-vps.txt && git -c user.name=Teste -c user.email=teste@exemplo.invalid commit -q -m 'teste na VPS'"));
    eprintln!("entrega: {}", trazer_da_vps(&vps, &w, "maestro/pedido-917917-pessoal").unwrap());
    eprintln!("Mac tem: {}", std::fs::read_to_string(w.join("feito-na-vps.txt")).unwrap().trim());
    assert_eq!(g(&w, &["rev-parse", "HEAD"]), ssh(&format!("git -C {q} rev-parse HEAD")));
    g(&repo, &["merge", "-q", "--ff-only", "maestro/pedido-917917-pessoal"]);
    let (d, nota) = desmontar_na_vps(&vps, &repo, 917917, "pessoal");
    eprintln!("fechar: {d}; {nota:?}");
    assert!(matches!(d, Desmonte::Removido { branch_apagada: true, .. }), "{d:?}");
    assert_eq!(nota.as_deref(), Some("VPS: worktree removido e branch apagada"));
    eprintln!("VPS depois: {}", ssh(&format!("git -C {} worktree list; git -C {} branch --list 'maestro/*' | wc -l; ls -d {q} 2>&1 || true",
        crate::remoto::sq(s(&repo)), crate::remoto::sq(s(&repo)))));
}
