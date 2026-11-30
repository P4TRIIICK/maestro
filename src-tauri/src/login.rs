//! Login sozinho na AWS pelo Safari (fatia 12, design `permissoes-e-login-sozinho`).
//!
//! Quando o SSO da AWS vence, o Maestro roda `aws sso login --no-browser`, abre a URL de verificação no
//! Safari do Patrick por AppleScript e confirma as duas telas ("Confirmar e continuar" → "Permitir") por
//! `do JavaScript`, esperando cada seletor por polling. Se a tela pedir senha ou segundo fator (host do
//! Google ou campo de senha), não digita nada: avisa o Patrick uma vez e só o rig do sistema espera; o vigia
//! tenta o fluxo inteiro de novo a cada `nova_tentativa` (sem novo aviso) e solta o rig quando passar. Um
//! login por vez (`Logins::trava`). O GCP fica de fora por enquanto (pede a senha do Google).
//!
//! `aws` e `osascript` são procurados no PATH de `Comandos` (o do shell de login; `MAESTRO_LOGIN_PATH`
//! o troca), nunca no PATH do processo: os testes põem binários de mentira ali e nunca chegam aos reais.

use crate::core::Core;
use crate::db;
use regex::Regex;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Sistemas com login sozinho. O nome do sistema é o nome do rig (ADR 005).
pub const SISTEMAS: &[&str] = &["aws"];

/// Único host em que o Maestro abre a página e clica: o SSO da Acme. Login de outra organização (outra
/// sso-session do `~/.aws/config`, um `AWS_PROFILE` herdado do shell) nunca é confirmado sozinho.
pub const HOST_SSO: &str = "acme.awsapps.example";

/// Script da tela atual (só lê, não clica): `senha` (host do Google, campo de senha ou de código de
/// segundo fator), `confirmar` (botão "Confirmar e continuar"), `permitir` (botão "Permitir") ou `esperando`.
/// Fora do `HOST_SSO` (e fora do Google) é sempre `esperando`: nada é clicado ali.
pub const JS_TELA: &str = "(function(){try{var h=location.host||'';\
if(/(^|\\.)google\\./.test(h)||document.querySelector('input[type=password],input[autocomplete=one-time-code]'))return 'senha';\
if(h!=='acme.awsapps.example')return 'esperando';\
if(document.getElementById('cli_verification_btn'))return 'confirmar';\
if(document.querySelector('[data-testid=allow-access-button]'))return 'permitir';\
return 'esperando'}catch(e){return 'esperando'}})()";
/// "Confirmar e continuar" (tela `#/device?user_code=…`), só no `HOST_SSO`.
pub const JS_CONFIRMAR: &str = "if(location.host==='acme.awsapps.example')document.getElementById('cli_verification_btn').click()";
/// "Permitir" (tela seguinte), só no `HOST_SSO`.
pub const JS_PERMITIR: &str = "if(location.host==='acme.awsapps.example')document.querySelector('[data-testid=allow-access-button]').click()";

/// Quanto o fluxo espera por cada passo.
#[derive(Clone, Copy, Debug)]
pub struct Prazos {
    /// `aws sso login` imprimir a URL de verificação.
    pub url: Duration,
    /// Cada tela (botão Confirmar, botão Permitir) aparecer no Safari.
    pub tela: Duration,
    /// `aws sso login` terminar depois do "Permitir".
    pub fim: Duration,
    /// Intervalo do polling.
    pub passo: Duration,
    /// `aws sts get-caller-identity` responder.
    pub sts: Duration,
    /// Tela de senha: o `aws sso login` fica vivo esperando o Patrick terminar na janela aberta, até isto.
    pub espera_patrick: Duration,
    /// Tela de senha: de quanto em quanto o vigia tenta o fluxo inteiro de novo (sem novo aviso) enquanto o
    /// rig espera; a primeira tentativa só vem depois de `espera_patrick` (o login da janela já morreu).
    pub nova_tentativa: Duration,
}

impl Prazos {
    pub const REAIS: Prazos = Prazos {
        url: Duration::from_secs(30),
        tela: Duration::from_secs(60),
        fim: Duration::from_secs(60),
        passo: Duration::from_secs(1),
        sts: Duration::from_secs(30),
        espera_patrick: Duration::from_secs(10 * 60),
        nova_tentativa: Duration::from_secs(30 * 60),
    };
}

/// Onde e como rodar `aws` e `osascript`.
#[derive(Clone, Debug)]
pub struct Comandos {
    pub path: String,
    pub env: HashMap<String, String>,
    pub prazos: Prazos,
    /// Card: o login do rig vive na VPS (o rig tem cadeira `host: vps`). O `aws` roda lá por ssh (o
    /// `~/.aws/config` e o token são os da VPS); o Safari que confirma o código continua no Mac.
    pub vps: Option<Vps>,
}

/// Onde fica a VPS do login (card).
#[derive(Clone, Debug, PartialEq)]
pub struct Vps {
    /// O `ssh` do Mac.
    pub ssh_bin: String,
    /// O `Host` do `~/.ssh/config` (`remoto::VPS_SSH`).
    pub alvo: String,
}

impl Comandos {
    /// Do shell de login (`env`), com `MAESTRO_LOGIN_PATH` por cima do PATH quando preenchido.
    pub fn do_ambiente(env: &HashMap<String, String>, login_path: Option<String>) -> Comandos {
        let path = login_path.filter(|p| !p.trim().is_empty())
            .or_else(|| env.get("PATH").cloned())
            .unwrap_or_default();
        Comandos { path, env: env.clone(), prazos: Prazos::REAIS, vps: None }
    }

    /// Os comandos do login do rig `sistema`: com cadeira `host: vps` no rig, o `aws` roda na VPS.
    pub fn do_rig(&self, core: &Core, sistema: &str) -> Comandos {
        let mut c = self.clone();
        if core.rig().rig_tem_vps(sistema) {
            c.vps = Some(Vps { ssh_bin: core.ssh_bin.clone(), alvo: crate::remoto::VPS_SSH.to_string() });
        }
        c
    }

    /// Onde roda o `aws`, para as mensagens.
    fn onde(&self) -> &'static str {
        if self.vps.is_some() { " na VPS" } else { "" }
    }
}

/// Como terminou o fluxo de login de um sistema.
#[derive(Clone, Debug, PartialEq)]
pub enum Fim {
    /// O login ainda valia: nada foi aberto.
    JaValido,
    /// Renovado sozinho pelo Safari.
    Renovado,
    /// A tela pediu senha ou segundo fator: nada foi digitado, a janela fica aberta para o Patrick.
    PedeSenha,
    /// Outra falha (motivo em português).
    Falhou(String),
}

fn achar(bin: &str, path: &str) -> Option<PathBuf> {
    path.split(':').filter(|d| !d.is_empty()).map(|d| PathBuf::from(d).join(bin)).find(|c| c.is_file())
}

/// Comando de `bin` achado no PATH de `c` (sem cair no PATH do processo).
fn comando(c: &Comandos, bin: &str) -> Result<Command, String> {
    let p = achar(bin, &c.path).ok_or(format!("{bin} não encontrado no PATH do Maestro"))?;
    let mut cmd = Command::new(p);
    cmd.envs(&c.env).env("PATH", &c.path).stdin(Stdio::null());
    Ok(cmd)
}

fn matar(pid: u32) {
    unsafe {
        libc::kill(pid as i32, libc::SIGKILL);
    }
}

/// O `ssh` à VPS com o script `script` (card). O ssh local leva só o necessário para conectar (nada do
/// ambiente de login do Mac, que tem segredos); `tty` = `-tt`, para o comando de lá morrer junto se o ssh
/// for morto (o `aws sso login` fica esperando o clique e não pode sobrar na VPS).
fn ssh_vps(c: &Comandos, v: &Vps, script: &str, tty: bool) -> Command {
    let mut cmd = Command::new(&v.ssh_bin);
    cmd.env_clear();
    for k in ["HOME", "USER", "LOGNAME", "SSH_AUTH_SOCK", "TMPDIR"] {
        if let Some(x) = c.env.get(k).cloned().or_else(|| std::env::var(k).ok()) {
            cmd.env(k, x);
        }
    }
    cmd.env("PATH", &c.path);
    cmd.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"]);
    if tty {
        cmd.arg("-tt");
    }
    cmd.arg(&v.alvo).arg(script).stdin(Stdio::null());
    cmd
}

/// O script de lá que roda `aws` com `args`, cada um entre aspas simples.
pub fn script_aws(args: &[&str]) -> String {
    let mut s = String::from("exec aws");
    for a in args {
        s.push(' ');
        s.push_str(&crate::remoto::sq(a));
    }
    s
}

/// O `aws` com `args`: no Mac (PATH do login) ou, com `vps`, na VPS por ssh.
fn comando_aws(c: &Comandos, args: &[&str], tty: bool) -> Result<Command, String> {
    match &c.vps {
        Some(v) => Ok(ssh_vps(c, v, &script_aws(args), tty)),
        None => {
            let mut cmd = comando(c, "aws")?;
            cmd.args(args);
            Ok(cmd)
        }
    }
}

/// Roda e espera até `prazo`: (saiu com 0, stdout, stderr).
fn rodar(c: &Comandos, bin: &str, args: &[&str], prazo: Duration) -> Result<(bool, String, String), String> {
    let mut cmd = if bin == "aws" { comando_aws(c, args, false)? } else {
        let mut cmd = comando(c, bin)?;
        cmd.args(args);
        cmd
    };
    let child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("{bin} não rodou: {e}"))?;
    let pid = child.id();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        tx.send(child.wait_with_output()).ok();
    });
    match rx.recv_timeout(prazo) {
        Ok(Ok(o)) => Ok((o.status.success(), String::from_utf8_lossy(&o.stdout).trim().to_string(), String::from_utf8_lossy(&o.stderr).trim().to_string())),
        Ok(Err(e)) => Err(format!("{bin} falhou: {e}")),
        Err(_) => {
            matar(pid);
            Err(format!("{bin} não respondeu em {}s", prazo.as_secs()))
        }
    }
}

/// Perfil SSO do `~/.aws/config`: o nome, o start URL (da `sso-session` ou o `sso_start_url` legado) e a
/// chave do token (perfis com a mesma chave dividem o login: uma `sso-session`, ou o mesmo start URL legado).
#[derive(Clone, Debug, PartialEq)]
pub struct PerfilSso {
    pub nome: String,
    pub inicio: String,
    pub chave: String,
}

/// Perfis SSO de um `~/.aws/config` (`[default]`, `[profile X]` e `[sso-session Y]`). Perfil sem SSO fica de fora.
pub fn perfis_sso(texto: &str) -> Vec<PerfilSso> {
    #[derive(Default)]
    struct Secao {
        sessao: Option<String>,
        inicio: Option<String>,
    }
    let (mut perfis, mut sessoes): (Vec<(String, Secao)>, HashMap<String, Secao>) = (Vec::new(), HashMap::new());
    enum Atual {
        Perfil(usize),
        Sessao(String),
        Outra,
    }
    let mut atual = Atual::Outra;
    for linha in texto.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with(';')) {
        if let Some(cab) = linha.strip_prefix('[').and_then(|l| l.strip_suffix(']')).map(str::trim) {
            atual = if cab == "default" {
                perfis.push(("default".into(), Secao::default()));
                Atual::Perfil(perfis.len() - 1)
            } else if let Some(n) = cab.strip_prefix("profile ") {
                perfis.push((n.trim().into(), Secao::default()));
                Atual::Perfil(perfis.len() - 1)
            } else if let Some(n) = cab.strip_prefix("sso-session ") {
                sessoes.insert(n.trim().into(), Secao::default());
                Atual::Sessao(n.trim().into())
            } else {
                Atual::Outra
            };
            continue;
        }
        let Some((k, v)) = linha.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim().to_string());
        let sec = match &atual {
            Atual::Perfil(i) => &mut perfis[*i].1,
            Atual::Sessao(n) => sessoes.get_mut(n).unwrap(),
            Atual::Outra => continue,
        };
        match k {
            "sso_session" => sec.sessao = Some(v),
            "sso_start_url" => sec.inicio = Some(v),
            _ => {}
        }
    }
    perfis.into_iter().filter_map(|(nome, p)| match p.sessao {
        Some(s) => sessoes.get(&s).and_then(|x| x.inicio.clone()).map(|inicio| PerfilSso { nome, inicio, chave: format!("sessao:{s}") }),
        None => p.inicio.map(|inicio| PerfilSso { nome, chave: format!("url:{inicio}"), inicio }),
    }).collect()
}

/// Host de uma URL `https://host/...`.
fn host_de(url: &str) -> &str {
    let resto = url.strip_prefix("https://").unwrap_or(url);
    resto.split(['/', '?', '#']).next().unwrap_or("")
}

/// Texto do `~/.aws/config` do login: o do Mac ou, com `vps`, o da VPS (lido por ssh; vazio se não der).
fn texto_config_aws(c: &Comandos) -> String {
    if let Some(v) = &c.vps {
        let mut cmd = ssh_vps(c, v, "cat \"${AWS_CONFIG_FILE:-$HOME/.aws/config}\"", false);
        return cmd.stdout(Stdio::piped()).stderr(Stdio::null()).output().ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
    }
    config_aws(c).and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default()
}

/// Caminho do `~/.aws/config` do ambiente do login (`AWS_CONFIG_FILE`, senão `$HOME/.aws/config`).
fn config_aws(c: &Comandos) -> Option<PathBuf> {
    if let Some(f) = c.env.get("AWS_CONFIG_FILE").filter(|f| !f.trim().is_empty()) {
        return Some(PathBuf::from(f));
    }
    c.env.get("HOME").cloned().or_else(|| std::env::var("HOME").ok()).map(|h| PathBuf::from(h).join(".aws").join("config"))
}

/// O que conferir e renovar: um perfil (`--profile`), ou `None` = sem `--profile` (sem `~/.aws/config`
/// com perfil SSO da Acme, como antes).
#[derive(Clone, Debug, PartialEq)]
pub struct Alvo {
    pub perfil: Option<String>,
}

impl Alvo {
    fn args<'a>(&'a self, base: &[&'a str]) -> Vec<&'a str> {
        let mut v = base.to_vec();
        if let Some(p) = &self.perfil {
            v.extend(["--profile", p.as_str()]);
        }
        v
    }

    fn nome(&self) -> String {
        self.perfil.as_deref().map(|p| format!("perfil {p}")).unwrap_or_else(|| "perfil do shell".into())
    }
}

/// Alvos do login: com `perfil`, só ele (tem de ser perfil SSO da Acme); sem, um por login (chave do
/// token) entre os perfis SSO da Acme do `~/.aws/config`, o `default` na frente do grupo dele. Perfil de
/// outra organização é recusado: o Maestro não confirma login fora do `HOST_SSO`.
pub fn alvos(c: &Comandos, perfil: Option<&str>) -> Result<Vec<Alvo>, String> {
    let texto = texto_config_aws(c);
    let perfis = perfis_sso(&texto);
    if let Some(p) = perfil {
        return match perfis.iter().find(|x| x.nome == p) {
            None => Err(format!("o perfil {p} não é um perfil SSO do ~/.aws/config")),
            Some(x) if host_de(&x.inicio) != HOST_SSO => Err(format!(
                "o perfil {p} entra por {}, fora do SSO da Acme ({HOST_SSO}): o Maestro não confirma sozinho login de outra organização.                  Peça ao Patrick (perguntar_ao_patrick) e não chame renovar_login de novo para esse perfil", host_de(&x.inicio))),
            Some(_) => Ok(vec![Alvo { perfil: Some(p.to_string()) }]),
        };
    }
    let acme: Vec<&PerfilSso> = perfis.iter().filter(|x| host_de(&x.inicio) == HOST_SSO).collect();
    if acme.is_empty() {
        return Ok(vec![Alvo { perfil: None }]);
    }
    let mut grupos: Vec<(&str, &str)> = Vec::new();
    for x in acme {
        match grupos.iter_mut().find(|(k, _)| *k == x.chave) {
            Some(g) if x.nome == "default" => g.1 = &x.nome,
            Some(_) => {}
            None => grupos.push((&x.chave, &x.nome)),
        }
    }
    Ok(grupos.into_iter().map(|(_, n)| Alvo { perfil: Some(n.to_string()) }).collect())
}

/// `aws sts get-caller-identity [--profile X]` responde: o login do alvo vale.
pub fn aws_valido(c: &Comandos, alvo: &Alvo) -> bool {
    matches!(rodar(c, "aws", &alvo.args(&["sts", "get-caller-identity"]), c.prazos.sts), Ok((true, _, _)))
}

/// Todos os logins SSO da Acme valem (um alvo por login). A espera do Patrick não usa isto: confere só
/// os alvos que falharam (`Espera::Patrick::falhos`).
#[cfg(test)]
pub fn todos_validos(c: &Comandos) -> bool {
    alvos(c, None).is_ok_and(|v| v.iter().all(|a| aws_valido(c, a)))
}

/// Texto como string literal do AppleScript.
fn texto_applescript(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

pub fn script_abrir(url: &str) -> String {
    format!("tell application \"Safari\"\nmake new document with properties {{URL:\"{}\"}}\nreturn id of front window\nend tell", texto_applescript(url))
}

pub fn script_js(janela: i64, js: &str) -> String {
    format!("tell application \"Safari\" to do JavaScript \"{}\" in current tab of window id {janela}", texto_applescript(js))
}

pub fn script_fechar(janela: i64) -> String {
    format!("tell application \"Safari\" to close current tab of window id {janela}")
}

fn osascript(c: &Comandos, script: &str) -> Result<String, String> {
    match rodar(c, "osascript", &["-e", script], c.prazos.sts)? {
        (true, out, _) => Ok(out),
        (false, _, err) => Err(err),
    }
}

/// Erro do `osascript` que não passa sozinho: JavaScript de Apple Events desligado no Safari ou o macOS
/// sem a permissão de automação. Vira motivo para o Patrick; os outros (página carregando) seguem no polling.
fn erro_de_ajuste(e: &str) -> Option<String> {
    let l = e.to_lowercase();
    if l.contains("javascript") && (l.contains("apple event") || l.contains("eventos apple") || l.contains("apple events")) {
        return Some("o Safari recusou o JavaScript: ligue Desenvolvedor › Permitir JavaScript de Apple Events".into());
    }
    if l.contains("-1743") || l.contains("not authorized to send apple events") || l.contains("não está autorizado") {
        return Some("o macOS não deixou o Maestro controlar o Safari: libere em Ajustes › Privacidade e Segurança › Automação".into());
    }
    None
}

/// URL com código que o `aws sso login --no-browser` imprime, de qualquer host.
fn url_com_codigo(linha: &str) -> Option<String> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"https://\S*user_code=[A-Za-z0-9-]+").unwrap());
    re.find(linha).map(|m| m.as_str().to_string())
}

/// URL de verificação que o `aws sso login --no-browser` imprime (a que já traz o código), só do SSO da
/// Acme (`https://acme.awsapps.example/...`).
pub fn url_de_verificacao(linha: &str) -> Option<String> {
    url_com_codigo(linha).filter(|u| u.starts_with(&format!("https://{HOST_SSO}/")))
}

/// `aws sso login --no-browser` em curso: as linhas de stdout e stderr chegam pelo canal e ficam no `saida`.
struct LoginEmCurso {
    child: Child,
    linhas: mpsc::Receiver<String>,
    saida: Arc<Mutex<String>>,
}

impl LoginEmCurso {
    fn abrir(c: &Comandos, alvo: &Alvo) -> Result<LoginEmCurso, String> {
        let mut child = comando_aws(c, &alvo.args(&["sso", "login", "--no-browser"]), true)?
            .stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("aws sso login não rodou: {e}"))?;
        let (tx, linhas) = mpsc::channel();
        let saida = Arc::new(Mutex::new(String::new()));
        fn ler(r: impl Read + Send + 'static, tx: mpsc::Sender<String>, saida: Arc<Mutex<String>>) {
            std::thread::spawn(move || {
                for l in BufReader::new(r).lines().map_while(Result::ok) {
                    saida.lock().unwrap().push_str(&format!("{l}\n"));
                    tx.send(l).ok();
                }
            });
        }
        ler(child.stdout.take().unwrap(), tx.clone(), saida.clone());
        ler(child.stderr.take().unwrap(), tx, saida.clone());
        Ok(LoginEmCurso { child, linhas, saida })
    }

    /// Últimas linhas da saída, para o motivo de uma falha.
    fn cauda(&self) -> String {
        let s = self.saida.lock().unwrap();
        let v: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
        v[v.len().saturating_sub(2)..].join(" / ")
    }

    /// Terminou? Some(sucesso) quando saiu com 0 e disse "Successfully logged into Start URL".
    fn terminou(&mut self) -> Option<bool> {
        let st = self.child.try_wait().ok().flatten()?;
        // Dá tempo dos leitores esvaziarem o pipe.
        std::thread::sleep(Duration::from_millis(50));
        Some(st.success() && self.saida.lock().unwrap().contains("Successfully logged into Start URL"))
    }

    fn matar(mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }

    /// Fica vivo esperando o Patrick terminar na janela aberta, até `prazo`; depois morre.
    fn esperar_o_patrick(mut self, prazo: Duration) {
        std::thread::spawn(move || {
            let fim = Instant::now() + prazo;
            while Instant::now() < fim {
                if self.child.try_wait().ok().flatten().is_some() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            self.matar();
        });
    }
}

/// Fase do fluxo no Safari: o botão que se espera agora.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fase {
    Confirmar,
    Permitir,
    Fim,
}

impl Fase {
    fn espera(self) -> &'static str {
        match self {
            Fase::Confirmar => "o botão Confirmar e continuar",
            Fase::Permitir => "o botão Permitir",
            Fase::Fim => "o aws sso login terminar",
        }
    }
}

/// Fluxo da AWS para cada alvo, na ordem: o primeiro que pede senha ou falha encerra (um aviso só).
#[cfg(test)]
pub fn fluxo_aws(c: &Comandos, alvos: &[Alvo]) -> Fim {
    fluxo_aws_com_falho(c, alvos, false).0
}

/// Fluxo da AWS para cada alvo, na ordem: o primeiro que pede senha ou falha encerra (um aviso só); devolve
/// também o alvo que pediu senha ou falhou (é o que a espera do Patrick confere antes de soltar o rig).
/// `tentativa`: nova tentativa do vigia (ver `fluxo_alvo`).
fn fluxo_aws_com_falho(c: &Comandos, alvos: &[Alvo], tentativa: bool) -> (Fim, Option<Alvo>) {
    let mut renovou = false;
    for a in alvos {
        match fluxo_alvo(c, a, tentativa) {
            Fim::JaValido => {}
            Fim::Renovado => renovou = true,
            Fim::Falhou(m) if alvos.len() > 1 || a.perfil.is_some() => return (Fim::Falhou(format!("{} ({m})", a.nome())), Some(a.clone())),
            f => return (f, Some(a.clone())),
        }
    }
    (if renovou { Fim::Renovado } else { Fim::JaValido }, None)
}

/// Fluxo de um alvo: confere o `sts`; vencido, roda `aws sso login --no-browser [--profile X]`, abre a URL
/// no Safari (só a do SSO da Acme), clica "Confirmar e continuar" e "Permitir" quando cada um aparece,
/// espera o login terminar, fecha a aba e confere o `sts` de novo. Tela de senha/2FA: não digita nada,
/// deixa a janela e o login abertos para o Patrick (até `espera_patrick`) e devolve `PedeSenha`; numa
/// `tentativa` do vigia (o Patrick já foi avisado), mata o login e fecha a aba na hora.
fn fluxo_alvo(c: &Comandos, alvo: &Alvo, tentativa: bool) -> Fim {
    if aws_valido(c, alvo) {
        return Fim::JaValido;
    }
    let mut login = match LoginEmCurso::abrir(c, alvo) {
        Ok(l) => l,
        Err(e) => return Fim::Falhou(e),
    };
    let limite = Instant::now() + c.prazos.url;
    let url = loop {
        let resta = limite.saturating_duration_since(Instant::now());
        match login.linhas.recv_timeout(resta.max(Duration::from_millis(1))) {
            Ok(l) => {
                if let Some(u) = url_de_verificacao(&l) {
                    break u;
                }
                if let Some(u) = url_com_codigo(&l) {
                    login.matar();
                    return Fim::Falhou(format!(
                        "o aws sso login pediu login em {}, fora do SSO da Acme ({HOST_SSO}): o Maestro não abre nem confirma login de outra organização",
                        host_de(&u)));
                }
            }
            Err(_) => {
                let motivo = match login.terminou() {
                    Some(_) => format!("o aws sso login saiu sem a URL de verificação ({})", login.cauda()),
                    None => format!("o aws sso login não mostrou a URL de verificação em {}s", c.prazos.url.as_secs()),
                };
                login.matar();
                return Fim::Falhou(motivo);
            }
        }
        if Instant::now() >= limite {
            login.matar();
            return Fim::Falhou(format!("o aws sso login não mostrou a URL de verificação em {}s", c.prazos.url.as_secs()));
        }
    };
    let janela = match osascript(c, &script_abrir(&url)) {
        Ok(id) => match id.trim().parse::<i64>() {
            Ok(n) => n,
            Err(_) => {
                login.matar();
                return Fim::Falhou(format!("o Safari não devolveu a janela aberta ({id})"));
            }
        },
        Err(e) => {
            login.matar();
            return Fim::Falhou(erro_de_ajuste(&e).unwrap_or_else(|| format!("o Safari não abriu a URL ({e})")));
        }
    };
    let fechar = || {
        osascript(c, &script_fechar(janela)).ok();
    };
    let (mut fase, mut limite) = (Fase::Confirmar, Instant::now() + c.prazos.tela);
    loop {
        if let Some(ok) = login.terminou() {
            fechar();
            if !ok {
                return Fim::Falhou(format!("o aws sso login terminou sem login ({})", login.cauda()));
            }
            return if aws_valido(c, alvo) { Fim::Renovado } else { Fim::Falhou("o aws sso login terminou, mas o aws sts get-caller-identity não responde".into()) };
        }
        if Instant::now() >= limite {
            login.matar();
            fechar();
            return Fim::Falhou(format!("esperei {} por {}s e nada", fase.espera(), match fase { Fase::Fim => c.prazos.fim, _ => c.prazos.tela }.as_secs()));
        }
        match osascript(c, &script_js(janela, JS_TELA)) {
            Ok(tela) => match tela.trim() {
                "senha" => {
                    if tentativa {
                        login.matar();
                        fechar();
                    } else {
                        login.esperar_o_patrick(c.prazos.espera_patrick);
                    }
                    return Fim::PedeSenha;
                }
                "confirmar" => {
                    osascript(c, &script_js(janela, JS_CONFIRMAR)).ok();
                    if fase == Fase::Confirmar {
                        (fase, limite) = (Fase::Permitir, Instant::now() + c.prazos.tela);
                    }
                }
                "permitir" => {
                    osascript(c, &script_js(janela, JS_PERMITIR)).ok();
                    if fase != Fase::Fim {
                        (fase, limite) = (Fase::Fim, Instant::now() + c.prazos.fim);
                    }
                }
                _ => {}
            },
            Err(e) => {
                if let Some(m) = erro_de_ajuste(&e) {
                    login.matar();
                    fechar();
                    return Fim::Falhou(m);
                }
            }
        }
        std::thread::sleep(c.prazos.passo);
    }
}

/// O rig do sistema espera o login.
#[derive(Clone, Debug, PartialEq)]
pub enum Espera {
    /// Checagem antes do lote em curso.
    Conferindo,
    /// O login sozinho não deu: o Patrick foi avisado (uma vez) e o rig espera até o login valer de novo.
    /// `aguardam`: sessões que chamaram `renovar_login` e receberam a espera; o Maestro as avisa quando o
    /// login volta (elas estão paradas num card e não chamam de novo). `falhos`: os alvos cujo login não
    /// deu; o rig só é solto quando **eles** valem (o `default` do mesmo grupo valer não basta). `tentar`
    /// (só na tela de senha): quando o vigia tenta o fluxo inteiro de novo, sem novo aviso.
    Patrick { motivo: String, conferido: i64, aguardam: Vec<String>, falhos: Vec<Alvo>, tentar: Option<Instant> },
}

/// Estado do login sozinho no Core.
pub struct Logins {
    /// Onde rodar `aws`/`osascript` (os testes trocam pelos de mentira).
    pub comandos: Mutex<Comandos>,
    /// Um login por vez.
    trava: Mutex<()>,
    /// Sistemas (= rigs) que esperam o login.
    espera: Mutex<HashMap<String, Espera>>,
    /// Uma reconferência de fundo por vez.
    conferindo: AtomicBool,
}

impl Logins {
    pub fn novo(comandos: Comandos) -> Logins {
        Logins { comandos: Mutex::new(comandos), trava: Mutex::new(()), espera: Mutex::new(HashMap::new()), conferindo: AtomicBool::new(false) }
    }

    /// O rig espera o login do sistema dele: as cadeiras não recebem card nem parecer.
    pub fn rig_espera(&self, rig: &str) -> bool {
        self.espera.lock().unwrap().contains_key(rig)
    }

    pub fn espera_de(&self, sistema: &str) -> Option<Espera> {
        self.espera.lock().unwrap().get(sistema).cloned()
    }

    /// Antes de sentar as cadeiras do lote: o rig do sistema espera até a checagem acabar.
    pub fn segurar(&self, sistema: &str) {
        self.espera.lock().unwrap().entry(sistema.to_string()).or_insert(Espera::Conferindo);
    }
}

/// Roda `f` fora do laço do tokio quando chamado de dentro dele (o fluxo leva minutos).
fn bloqueante<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        _ => f(),
    }
}

/// Resultado de `renovar`: `ok` = o login do sistema vale agora.
#[derive(Clone, Debug, PartialEq)]
pub struct Renovacao {
    pub ok: bool,
    pub texto: String,
}

/// O login vale de novo: o rig segue e cada sessão que esperava (menos `sid`, que recebe a resposta da
/// própria chamada) recebe a mensagem do Maestro para retomar o card.
fn liberar(core: &Arc<Core>, sistema: &str, sid: Option<&str>) {
    let antes = core.logins.espera.lock().unwrap().remove(sistema);
    let Some(Espera::Patrick { aguardam, .. }) = antes else { return };
    let s = sistema.to_uppercase();
    core.log("login", Some(db::ORQ), sid, &format!("login da {s} válido de novo: o rig {sistema} segue"));
    let texto = format!(
        "[Maestro] O login da {s} voltou a valer (aws sts get-caller-identity responde). Rode de novo o comando que parou no \
         login vencido e siga o seu card; não precisa chamar renovar_login.");
    for a in aguardam.iter().filter(|a| Some(a.as_str()) != sid) {
        if core.aponta_orquestradora(a) {
            core.mensagem_para_orquestradora("maestro", &texto);
        } else if let Some(x) = core.session(a) {
            core.post_message("maestro", &x, &texto);
        } else {
            core.mensagem_para_orquestradora("maestro", &format!(
                "[Maestro] O login da {s} voltou a valer, mas a sessão {} que esperava por ele não está no ar: confira o card dela.",
                &a[..8.min(a.len())]));
        }
    }
}

/// A sessão `sid` recebeu a espera do login: entra nas que o `liberar` avisa.
fn aguardar(core: &Core, sistema: &str, sid: Option<&str>) {
    let mut espera = core.logins.espera.lock().unwrap();
    let (Some(sid), Some(Espera::Patrick { aguardam, .. })) = (sid, espera.get_mut(sistema)) else { return };
    if !aguardam.iter().any(|a| a == sid) {
        aguardam.push(sid.to_string());
    }
}

/// Título e corpo do aviso único ao Patrick.
fn aviso(sistema: &str, motivo: &str, senha: bool, vps: bool) -> (String, String) {
    let s = sistema.to_uppercase();
    if vps {
        // Card: o login do rig é o da VPS; o do Terminal do Mac não solta o rig.
        let cmd = format!("ssh {} aws sso login --no-browser", crate::remoto::VPS_SSH);
        return if senha {
            (format!("{s} (VPS) precisa que você confirme no Google"),
             format!("A {s} da VPS pediu sua senha/2FA no Safari. Quando puder, termine na janela aberta (ou rode `{cmd}` no Terminal \
                      e abra a URL); o Maestro tenta de novo sozinho a cada 30 min e solta o rig {sistema} quando passar."))
        } else {
            (format!("{s} (VPS): o login sozinho não deu"),
             format!("{motivo}. Rode `{cmd}` no Terminal e abra a URL no Safari; as cadeiras do rig {sistema} esperam e os outros rigs seguem."))
        };
    }
    if senha {
        (format!("{s} precisa que você confirme no Google"),
         format!("A {s} pediu sua senha/2FA no Safari. Quando puder, entre em https://{HOST_SSO}/start no Safari (ou rode \
                  `aws sso login` no Terminal); o Maestro tenta de novo sozinho a cada 30 min e solta o rig {sistema} quando passar."))
    } else {
        (format!("{s}: o login sozinho não deu"),
         format!("{motivo}. Rode aws sso login no Terminal; as cadeiras do rig {sistema} esperam e os outros rigs seguem."))
    }
}

/// O login de `falho` não deu: o rig espera e o Patrick é avisado só na primeira vez (até o login valer de novo).
/// Na tela de senha o vigia tenta de novo sozinho: a primeira vez só depois de `espera_patrick` (o login da
/// janela aberta morreu) e de `nova_tentativa`.
fn precisa_do_patrick(core: &Core, c: &Comandos, sistema: &str, motivo: &str, senha: bool, sid: Option<&str>, falho: Option<Alvo>) {
    let prazos = &c.prazos;
    let ja = {
        let mut e = core.logins.espera.lock().unwrap();
        let (aguardam, mut falhos, tentar) = match e.get(sistema) {
            Some(Espera::Patrick { aguardam, falhos, tentar, .. }) => (aguardam.clone(), falhos.clone(), *tentar),
            _ => (Vec::new(), Vec::new(), None),
        };
        if let Some(f) = falho.filter(|f| !falhos.contains(f)) {
            falhos.push(f);
        }
        let tentar = tentar.or(senha.then(|| Instant::now() + prazos.espera_patrick.max(prazos.nova_tentativa)));
        matches!(e.insert(sistema.to_string(), Espera::Patrick { motivo: motivo.to_string(), conferido: db::now(), aguardam, falhos, tentar }),
            Some(Espera::Patrick { .. }))
    };
    aguardar(core, sistema, sid);
    if ja {
        return;
    }
    let (titulo, corpo) = aviso(sistema, motivo, senha, c.vps.is_some());
    core.log("login", Some(db::ORQ), sid, &format!("Patrick avisado: {titulo} ({motivo})"));
    core.notify(&titulo, &corpo);
}

/// `renovar_login {sistema, perfil?}`: confere e, vencido, renova sozinho (sem `perfil`, cada login SSO da
/// Acme do `~/.aws/config`; com, só o dele). Um login por vez; com o Patrick já avisado, só confere os
/// alvos que falharam (não reabre o Safari em laço) e, valendo eles, solta o rig e segue o fluxo do pedido.
/// Perfil de outra organização é recusado sem o rig esperar.
pub fn renovar(core: &Arc<Core>, sistema: &str, perfil: Option<&str>, sid: Option<&str>) -> Renovacao {
    if !SISTEMAS.contains(&sistema) {
        return Renovacao { ok: false, texto: format!(
            "login sozinho só na aws por enquanto: {} fica de fora (o GCP pede a senha do Google na reautenticação)",
            if sistema.is_empty() { "sistema vazio" } else { sistema }) };
    }
    bloqueante(|| {
        let _t = core.logins.trava.lock().unwrap();
        let c = core.logins.comandos.lock().unwrap().do_rig(core, sistema);
        let s = sistema.to_uppercase();
        let alvos = match alvos(&c, perfil) {
            Ok(a) => a,
            Err(e) => {
                core.log("login", Some(db::ORQ), sid, &format!("renovar_login recusado: {e}"));
                return Renovacao { ok: false, texto: e };
            }
        };
        if let Some(Espera::Patrick { motivo, falhos, tentar, .. }) = core.logins.espera_de(sistema) {
            if !falhos.iter().all(|a| aws_valido(&c, a)) {
                if let Some(Espera::Patrick { conferido, .. }) = core.logins.espera.lock().unwrap().get_mut(sistema) {
                    *conferido = db::now();
                }
                aguardar(core, sistema, sid);
                return Renovacao { ok: false, texto: format!(
                    "o login da {s} espera o Patrick ({motivo}); ele já foi avisado e {}. \
                     As cadeiras do rig {sistema} esperam; os outros rigs seguem. Não chame renovar_login em laço.",
                    if tentar.is_some() { "o Maestro tenta de novo sozinho a cada 30 min" } else { "o Maestro solta o rig quando ele logar" }) };
            }
            // O que falhou vale de novo: solta o rig e confere o pedido (que pode ser outro perfil) pelo fluxo normal.
            liberar(core, sistema, sid);
        }
        let quais = match perfil { Some(p) => format!(" (perfil {p})"), None => String::new() };
        let (fim, falho) = fluxo_aws_com_falho(&c, &alvos, false);
        match fim {
            Fim::JaValido => {
                liberar(core, sistema, sid);
                Renovacao { ok: true, texto: format!("login da {s}{}{quais} válido (nada a renovar)", c.onde()) }
            }
            Fim::Renovado => {
                liberar(core, sistema, sid);
                core.log("login", Some(db::ORQ), sid, &format!("login da {s} renovado sozinho pelo Safari"));
                Renovacao { ok: true, texto: format!("login da {s}{}{quais} renovado sozinho pelo Safari: aws sts get-caller-identity responde", c.onde()) }
            }
            Fim::PedeSenha => {
                let motivo = "a tela pediu senha ou segundo fator";
                precisa_do_patrick(core, &c, sistema, motivo, true, sid, falho);
                Renovacao { ok: false, texto: format!(
                    "o login da {s} parou numa tela de senha ou segundo fator: o Maestro não digitou nada e avisou o Patrick. \
                     As cadeiras do rig {sistema} esperam; os outros rigs seguem.") }
            }
            Fim::Falhou(m) => {
                precisa_do_patrick(core, &c, sistema, &m, false, sid, falho);
                Renovacao { ok: false, texto: format!(
                    "o login sozinho da {s} não deu: {m}. O Patrick foi avisado; as cadeiras do rig {sistema} esperam e os outros rigs seguem.") }
            }
        }
    })
}

/// Sistemas com login sozinho entre os rigs das cadeiras dos cards do lote.
pub fn sistemas_do_lote(core: &Core, cadeiras: &[Option<String>]) -> Vec<String> {
    let rig = core.rig();
    let mut v: Vec<String> = Vec::new();
    for c in cadeiras.iter().flatten() {
        if let Some(r) = rig.rig_da(c) {
            if SISTEMAS.contains(&r.nome.as_str()) && !v.contains(&r.nome) {
                v.push(r.nome.clone());
            }
        }
    }
    v
}

/// Checagem antes de abrir o lote (com o rig já segurado): confere e renova; devolve o trecho da resposta.
pub fn antes_do_lote(core: &Arc<Core>, sistema: &str) -> String {
    let r = renovar(core, sistema, None, None);
    if r.ok {
        format!(" Login da {}: {}.", sistema.to_uppercase(), r.texto)
    } else {
        format!(" O rig {sistema} espera o login: {}", r.texto)
    }
}

/// Tick: o rig que espera o Patrick volta sozinho quando os alvos que falharam valem de novo (ele logou à
/// mão ou terminou na janela aberta). Confere no máximo a cada `intervalo` s, em segundo plano, sem abrir o Safari.
/// Na tela de senha, quando vence o `tentar`, roda o fluxo inteiro de novo nos alvos que falharam (sem novo
/// aviso; a aba aberta fecha): passou, solta o rig; ainda pede senha, espera `nova_tentativa` pela próxima.
pub fn vigiar(core: &Arc<Core>, intervalo: i64) {
    let (agora, ja) = (db::now(), Instant::now());
    let vencidos: Vec<(String, Vec<Alvo>, bool)> = core.logins.espera.lock().unwrap().iter()
        .filter_map(|(s, e)| match e {
            Espera::Patrick { conferido, falhos, tentar, .. } => {
                let tentar = tentar.is_some_and(|t| ja >= t);
                (tentar || agora - conferido >= intervalo).then(|| (s.clone(), falhos.clone(), tentar))
            }
            _ => None,
        }).collect();
    if vencidos.is_empty() || core.logins.conferindo.swap(true, Ordering::SeqCst) {
        return;
    }
    let core = core.clone();
    std::thread::spawn(move || {
        if let Ok(_t) = core.logins.trava.try_lock() {
            let base = core.logins.comandos.lock().unwrap().clone();
            for (s, falhos, tentar) in vencidos {
                let c = base.do_rig(&core, &s);
                if !matches!(core.logins.espera_de(&s), Some(Espera::Patrick { .. })) {
                    continue;
                }
                let valeu = if tentar {
                    matches!(fluxo_aws_com_falho(&c, &falhos, true).0, Fim::JaValido | Fim::Renovado)
                } else {
                    falhos.iter().all(|a| aws_valido(&c, a))
                };
                if valeu {
                    if tentar {
                        core.log("login", Some(db::ORQ), None, &format!("login da {} renovado sozinho numa nova tentativa", s.to_uppercase()));
                    }
                    liberar(&core, &s, None);
                } else if let Some(Espera::Patrick { conferido, tentar: t, .. }) = core.logins.espera.lock().unwrap().get_mut(&s) {
                    *conferido = db::now();
                    if tentar {
                        *t = Some(Instant::now() + c.prazos.nova_tentativa);
                    }
                }
            }
        }
        core.logins.conferindo.store(false, Ordering::SeqCst);
    });
}

#[cfg(test)]
pub mod teste {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    /// `aws` de mentira: `sts get-caller-identity [--profile P]` vale com o arquivo `valido` e sem o
    /// `vencido-P` (P = `default` sem `--profile`); `sso login --no-browser [--profile P]` imprime a URL
    /// (a do arquivo `url`, se existir) e espera o `permitido` (o clique em "Permitir" do `osascript` de
    /// mentira), depois cria `valido` e apaga `vencido-P`; `sem-url` faz o login sair sem URL.
    pub const AWS_FALSO: &str = r#"#!/bin/sh
D="$(dirname "$0")"
echo "$*" >> "$D/aws.log"
P=default
ANT=""
for A in "$@"; do if [ "$ANT" = "--profile" ]; then P="$A"; fi; ANT="$A"; done
case "$1 $2" in
  "sts get-caller-identity")
    if [ -f "$D/valido" ] && [ ! -f "$D/vencido-$P" ]; then echo '{"Account":"123"}'; exit 0; fi
    echo "Error when retrieving token from sso: Token has expired and refresh failed" >&2; exit 255;;
  "sso login")
    if [ -f "$D/sem-url" ]; then echo "Missing the following required SSO configuration values" >&2; exit 252; fi
    rm -f "$D/confirmou" "$D/permitido"
    echo "Browser will not be automatically opened."
    echo "Please visit the following URL:"
    if [ -f "$D/url" ]; then cat "$D/url"; echo; else echo "https://acme.awsapps.example/start/#/device?user_code=ABCD-EFGH"; fi
    i=0
    while [ ! -f "$D/permitido" ]; do sleep 0.05; i=$((i+1)); if [ $i -gt 600 ]; then exit 1; fi; done
    touch "$D/valido"; rm -f "$D/vencido-$P"
    echo "Successfully logged into Start URL: https://acme.awsapps.example/start"
    exit 0;;
esac
exit 2
"#;

    /// `osascript` de mentira: registra cada script em `osascript.log`; abrir devolve a janela 4242; os
    /// cliques criam `confirmou`/`permitido`; a tela é `tela` (se existir) ou a que segue os cliques;
    /// `js-desligado` imita o Safari com o JavaScript de Apple Events desligado.
    pub const OSASCRIPT_FALSO: &str = r#"#!/bin/sh
D="$(dirname "$0")"
S="$*"
printf '%s\n----\n' "$S" >> "$D/osascript.log"
case "$S" in
  *"make new document"*) echo 4242;;
  *"cli_verification_btn').click()"*) touch "$D/confirmou";;
  *"allow-access-button]').click()"*) touch "$D/permitido";;
  *"close current tab"*) touch "$D/fechou";;
  *"do JavaScript"*)
    if [ -f "$D/js-desligado" ]; then echo "execution error: Safari got an error: You must enable the 'Allow JavaScript from Apple Events' option in Safari's Develop menu to use 'do JavaScript'. (8)" >&2; exit 1; fi
    if [ -f "$D/tela" ]; then cat "$D/tela"
    elif [ ! -f "$D/confirmou" ]; then echo confirmar
    elif [ ! -f "$D/permitido" ]; then echo permitir
    else echo esperando; fi;;
esac
exit 0
"#;

    /// Pasta `dir` com o `aws` e o `osascript` de mentira; o PATH devolvido só tem ela e o sistema básico
    /// (sem /opt/homebrew nem /usr/local: o `aws` real nunca é achado).
    pub fn binarios_falsos(dir: &Path) -> String {
        std::fs::create_dir_all(dir).unwrap();
        for (nome, corpo) in [("aws", AWS_FALSO), ("osascript", OSASCRIPT_FALSO)] {
            let p = dir.join(nome);
            std::fs::write(&p, corpo).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        format!("{}:/bin:/usr/bin", dir.display())
    }

    pub const PRAZOS_DE_TESTE: Prazos = Prazos {
        url: Duration::from_secs(5),
        tela: Duration::from_millis(1500),
        fim: Duration::from_secs(5),
        passo: Duration::from_millis(20),
        sts: Duration::from_secs(5),
        espera_patrick: Duration::from_millis(300),
        // Longe dos testes que chamam o vigia logo depois da tela de senha: só o teste da nova tentativa encurta.
        nova_tentativa: Duration::from_secs(60),
    };

    /// `~/.aws/config` de mentira com a forma do real: perfis legados da Acme (um login só), um perfil
    /// numa `sso-session` própria da Acme (outro login), perfis de outra organização e um perfil sem SSO.
    pub const CONFIG_FALSO: &str = "[default]
sso_start_url = https://acme.awsapps.example/start
sso_region = us-east-1
region = us-west-2

[profile acme-org]
sso_start_url = https://acme.awsapps.example/start

[profile outra-org-dev]
 sso_session = outra-org

[sso-session outra-org]
sso_start_url = https://outra-org.awsapps.example/start

[profile time-dados]
sso_session = dados

[sso-session dados]
sso_start_url = https://acme.awsapps.example/start

[profile sre-dataops]
role_arn = arn:aws:iam::1:role/x
source_profile = default
";

    /// O `aws` lê o `config` da pasta (`AWS_CONFIG_FILE`): nunca o `~/.aws/config` real.
    pub fn comandos_falsos(dir: &Path) -> Comandos {
        let path = binarios_falsos(dir);
        std::fs::write(dir.join("config"), CONFIG_FALSO).unwrap();
        let env: HashMap<String, String> = [("AWS_CONFIG_FILE".to_string(), dir.join("config").display().to_string())].into();
        Comandos { path, env, prazos: PRAZOS_DE_TESTE, vps: None }
    }

    /// Logins do `core_de_teste`: `aws` de mentira com login válido (nenhum teste antigo chega ao real).
    pub fn logins_de_teste(dir: &Path) -> Logins {
        let bin = dir.join("login-bin");
        let c = comandos_falsos(&bin);
        std::fs::write(bin.join("valido"), "").unwrap();
        Logins::novo(c)
    }

    /// Scripts que o `osascript` de mentira recebeu.
    pub fn scripts(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("osascript.log")).unwrap_or_default()
            .split("\n----\n").filter(|s| !s.is_empty()).map(String::from).collect()
    }

    /// Chamadas ao `aws` de mentira.
    pub fn chamadas_aws(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("aws.log")).unwrap_or_default().lines().map(String::from).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::teste::*;
    use super::*;
    use crate::core::teste::{core_de_teste, PastaTeste};

    fn fluxo(c: &Comandos) -> Fim {
        fluxo_aws(c, &alvos(c, None).unwrap())
    }

    fn com(dir: &std::path::Path, arquivos: &[&str]) -> Comandos {
        let c = comandos_falsos(dir);
        for a in arquivos {
            std::fs::write(dir.join(a), if *a == "tela" { "senha" } else { "" }).unwrap();
        }
        c
    }

    #[test]
    fn url_de_verificacao_e_a_que_traz_o_codigo() {
        assert_eq!(url_de_verificacao("https://acme.awsapps.example/start/#/device?user_code=QWER-TYUI").as_deref(),
            Some("https://acme.awsapps.example/start/#/device?user_code=QWER-TYUI"));
        assert_eq!(url_de_verificacao("https://device.sso.us-west-2.amazonaws.com/"), None);
        assert_eq!(url_de_verificacao("Then enter the code: QWER-TYUI"), None);
    }

    /// Achado 2: só a URL do SSO da Acme vale; outra organização (ou outro host) nunca é aberta.
    #[test]
    fn url_de_verificacao_so_do_sso_da_acme() {
        assert_eq!(url_de_verificacao("x https://evil.example/p?user_code=AB-CD"), None);
        assert_eq!(url_de_verificacao("https://outra-org.awsapps.example/start/#/device?user_code=AB-CD"), None);
        assert_eq!(url_de_verificacao("https://acme.awsapps.example.evil.example/start/#/device?user_code=AB-CD"), None);
    }

    /// Achado 2: `aws sso login` de outra organização (perfil outra-org herdado do shell) não abre o Safari nem clica.
    #[test]
    fn login_de_outra_organizacao_nao_abre_nem_clica() {
        let dir = PastaTeste::nova();
        let c = com(&dir, &[]);
        std::fs::write(dir.join("url"), "https://outra-org.awsapps.example/start/#/device?user_code=ABCD-EFGH").unwrap();
        match fluxo(&c) {
            Fim::Falhou(m) => assert!(m.contains("outra-org.awsapps.example") && m.contains("acme.awsapps.example"), "{m}"),
            f => panic!("{f:?}"),
        }
        assert!(scripts(&dir).is_empty(), "{:?}", scripts(&dir));
    }

    #[test]
    fn scripts_do_safari_seguem_o_fluxo_validado() {
        assert!(script_abrir("https://x/#/device?user_code=A-B").contains("make new document with properties {URL:\"https://x/#/device?user_code=A-B\"}"));
        let js = script_js(7, JS_CONFIRMAR);
        assert_eq!(js, "tell application \"Safari\" to do JavaScript \"if(location.host==='acme.awsapps.example')document.getElementById('cli_verification_btn').click()\" in current tab of window id 7");
        assert!(script_js(7, JS_PERMITIR).contains("if(location.host==='acme.awsapps.example')document.querySelector('[data-testid=allow-access-button]').click()"));
        // Achado 2: fora do SSO da Acme a leitura da tela não aponta botão nenhum para clicar.
        let fora = JS_TELA.find("h!=='acme.awsapps.example')return 'esperando'").expect("tela confere o host");
        assert!(fora < JS_TELA.find("cli_verification_btn").unwrap() && fora > JS_TELA.find("'senha'").unwrap());
        // A barra invertida da regex do Google sobrevive à string do AppleScript.
        assert!(script_js(7, JS_TELA).contains("/(^|\\\\.)google\\\\./"), "{}", script_js(7, JS_TELA));
        assert!(!JS_TELA.contains(".click()"), "a leitura da tela não clica nada");
        assert_eq!(script_fechar(7), "tell application \"Safari\" to close current tab of window id 7");
    }

    /// Vencido → renova: abre a URL no Safari, clica Confirmar e Permitir, fecha a aba e o sts volta a responder.
    #[test]
    fn vencido_renova_pelo_safari_e_fecha_a_aba() {
        let dir = PastaTeste::nova();
        let c = com(&dir, &[]);
        assert_eq!(fluxo(&c), Fim::Renovado);
        let s = scripts(&dir);
        assert!(s[0].contains("make new document with properties {URL:\"https://acme.awsapps.example/start/#/device?user_code=ABCD-EFGH\"}"), "{s:?}");
        let conf = s.iter().position(|x| x.contains(JS_CONFIRMAR)).expect("clicou Confirmar");
        let perm = s.iter().position(|x| x.contains(JS_PERMITIR)).expect("clicou Permitir");
        assert!(conf < perm, "Confirmar antes de Permitir");
        assert!(s.last().unwrap().contains("close current tab of window id 4242"), "fecha a aba aberta: {s:?}");
        assert!(chamadas_aws(&dir).contains(&"sso login --no-browser --profile default".to_string()), "{:?}", chamadas_aws(&dir));
        assert!(todos_validos(&c));
    }

    #[test]
    fn valido_nao_abre_o_safari() {
        let dir = PastaTeste::nova();
        let c = com(&dir, &["valido"]);
        assert_eq!(fluxo(&c), Fim::JaValido);
        assert!(scripts(&dir).is_empty());
        // Um sts por login SSO da Acme: os perfis legados (default) e a sso-session dados; nada da outra organização.
        assert_eq!(chamadas_aws(&dir), ["sts get-caller-identity --profile default", "sts get-caller-identity --profile time-dados"]);
    }

    /// Tela de senha/2FA: não clica nem digita nada e deixa a janela aberta para o Patrick.
    #[test]
    fn tela_de_senha_nao_clica_nada_e_deixa_a_janela() {
        let dir = PastaTeste::nova();
        let c = com(&dir, &["tela"]);
        assert_eq!(fluxo(&c), Fim::PedeSenha);
        let s = scripts(&dir);
        assert!(!s.iter().any(|x| x.contains(".click()") || x.contains("close")), "{s:?}");
    }

    #[test]
    fn javascript_de_apple_events_desligado_vira_motivo_claro() {
        let dir = PastaTeste::nova();
        let c = com(&dir, &["js-desligado"]);
        match fluxo(&c) {
            Fim::Falhou(m) => assert!(m.contains("Permitir JavaScript de Apple Events"), "{m}"),
            f => panic!("{f:?}"),
        }
        assert!(scripts(&dir).last().unwrap().contains("close current tab"), "fecha a aba");
    }

    #[test]
    fn login_sem_url_falha_sem_abrir_o_safari() {
        let dir = PastaTeste::nova();
        let c = com(&dir, &["sem-url"]);
        match fluxo(&c) {
            Fim::Falhou(m) => assert!(m.contains("sem a URL de verificação") && m.contains("Missing the following"), "{m}"),
            f => panic!("{f:?}"),
        }
        assert!(scripts(&dir).is_empty());
    }

    /// Tela que nunca mostra o botão: desiste no prazo, mata o login e fecha a aba.
    #[test]
    fn tela_sem_botao_desiste_no_prazo() {
        let dir = PastaTeste::nova();
        let c = comandos_falsos(&dir);
        std::fs::write(dir.join("tela"), "esperando").unwrap();
        match fluxo(&c) {
            Fim::Falhou(m) => assert!(m.contains("Confirmar e continuar"), "{m}"),
            f => panic!("{f:?}"),
        }
        assert!(scripts(&dir).last().unwrap().contains("close current tab"));
    }

    #[test]
    fn aws_fora_do_path_nao_cai_no_aws_do_processo() {
        let dir = PastaTeste::nova();
        let env: HashMap<String, String> = [("AWS_CONFIG_FILE".to_string(), dir.join("sem-config").display().to_string())].into();
        let c = Comandos { path: dir.to_string_lossy().to_string(), env, prazos: PRAZOS_DE_TESTE, vps: None };
        match fluxo(&c) {
            Fim::Falhou(m) => assert!(m.contains("aws não encontrado no PATH do Maestro"), "{m}"),
            f => panic!("{f:?}"),
        }
    }

    #[test]
    fn maestro_login_path_troca_o_path_do_shell() {
        let env: HashMap<String, String> = [("PATH".to_string(), "/opt/homebrew/bin:/usr/bin".to_string())].into();
        assert_eq!(Comandos::do_ambiente(&env, Some("/tmp/falsos".into())).path, "/tmp/falsos");
        assert_eq!(Comandos::do_ambiente(&env, Some(" ".into())).path, "/opt/homebrew/bin:/usr/bin");
        assert_eq!(Comandos::do_ambiente(&env, None).path, "/opt/homebrew/bin:/usr/bin");
    }

    fn avisos(core: &Core) -> i64 {
        core.db.lock().unwrap().query_row(
            "SELECT count(*) FROM events WHERE kind='login' AND text LIKE 'Patrick avisado:%'", [], |r| r.get(0)).unwrap()
    }

    fn falsos_no_core(core: &Core, dir: &std::path::Path, arquivos: &[&str]) {
        *core.logins.comandos.lock().unwrap() = com(dir, arquivos);
    }

    /// Tela de senha: avisa uma vez, o rig aws espera, e chamar de novo não reabre o Safari nem avisa de novo.
    #[test]
    fn senha_avisa_uma_vez_e_nao_tenta_de_novo_em_laco() {
        let (core, d) = core_de_teste();
        let bin = d.join("falsos");
        falsos_no_core(&core, &bin, &["tela"]);
        let r = renovar(&core, "aws", None, None);
        assert!(!r.ok && r.texto.contains("senha ou segundo fator"), "{r:?}");
        assert!(core.logins.rig_espera("aws") && !core.logins.rig_espera("dados"));
        assert_eq!(avisos(&core), 1);
        let abertos = scripts(&bin).iter().filter(|s| s.contains("make new document")).count();
        for _ in 0..3 {
            let r = renovar(&core, "aws", None, None);
            assert!(!r.ok && r.texto.contains("já foi avisado"), "{r:?}");
        }
        assert_eq!(avisos(&core), 1, "aviso único");
        assert_eq!(scripts(&bin).iter().filter(|s| s.contains("make new document")).count(), abertos, "não reabre o Safari");
        // O Patrick termina o login: o rig volta a seguir.
        std::fs::write(bin.join("valido"), "").unwrap();
        let r = renovar(&core, "aws", None, None);
        assert!(r.ok, "{r:?}");
        assert!(!core.logins.rig_espera("aws"));
    }

    /// `ssh` de mentira do login na VPS: registra o argv em `ssh.log` e o ambiente em `ssh-env.log` e roda no
    /// shell local o script que iria à VPS (o último argumento).
    fn ssh_de_login(dir: &std::path::Path) -> String {
        use std::os::unix::fs::PermissionsExt;
        let bin = dir.join("ssh-login");
        std::fs::write(&bin, "#!/bin/sh\nD=\"$(dirname \"$0\")\"\necho \"$*\" >> \"$D/ssh.log\"\nenv >> \"$D/ssh-env.log\"\n\
                              for a in \"$@\"; do c=\"$a\"; done\nexec /bin/sh -c \"$c\"\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        bin.to_string_lossy().to_string()
    }

    /// Card: com `vps`, o `aws` (sts e sso login) roda na VPS por ssh, com o `~/.aws/config` de lá, e o
    /// `sso login` com `-tt` (morre junto com o ssh); o Safari que confirma o código continua no Mac. O ssh não
    /// leva o ambiente de login do Mac (segredos, o `AWS_CONFIG_FILE` daqui).
    #[test]
    fn na_vps_o_aws_roda_por_ssh_e_o_safari_confirma_no_mac() {
        let dir = PastaTeste::nova();
        let mut c = comandos_falsos(&dir);
        // O config do Mac não tem perfil SSO da Acme; o da "VPS" (HOME de lá) tem: os alvos vêm do de lá.
        std::fs::write(dir.join("config"), "[profile so-no-mac]\nsso_start_url = https://acme.awsapps.example/start\n").unwrap();
        let casa = dir.join("casa-vps");
        std::fs::create_dir_all(casa.join(".aws")).unwrap();
        std::fs::write(casa.join(".aws/config"), CONFIG_FALSO).unwrap();
        c.env.insert("HOME".into(), casa.to_string_lossy().to_string());
        c.env.insert("SEGREDO_DO_ZSHRC".into(), "nao-vai".into());
        c.vps = Some(Vps { ssh_bin: ssh_de_login(&dir), alvo: "vps-teste".into() });
        assert_eq!(alvos(&c, None).unwrap(), vec![Alvo { perfil: Some("default".into()) }, Alvo { perfil: Some("time-dados".into()) }]);
        assert_eq!(fluxo(&c), Fim::Renovado);
        let ssh = std::fs::read_to_string(dir.join("ssh.log")).unwrap();
        assert!(ssh.contains("-o BatchMode=yes -o ConnectTimeout=10 vps-teste exec aws 'sts' 'get-caller-identity' '--profile' 'default'"), "{ssh}");
        assert!(ssh.contains("-tt vps-teste exec aws 'sso' 'login' '--no-browser' '--profile' 'default'"), "{ssh}");
        assert!(!ssh.contains("so-no-mac"), "o config do Mac não vale para a VPS: {ssh}");
        let env = std::fs::read_to_string(dir.join("ssh-env.log")).unwrap();
        assert!(!env.contains("SEGREDO_DO_ZSHRC") && !env.contains("AWS_CONFIG_FILE"), "o login do Mac não vai à VPS: {env}");
        assert!(scripts(&dir).iter().any(|s| s.contains("make new document") && s.contains("user_code=ABCD-EFGH")), "o Safari do Mac abre a URL");
        assert!(scripts(&dir).iter().any(|s| s.contains("allow-access-button")), "e confirma");
        // Argumento com aspas vai literal (aspas simples de shell), sem virar comando lá.
        assert_eq!(script_aws(&["sts", "x'; rm -rf ~; '"]), r#"exec aws 'sts' 'x'\''; rm -rf ~; '\'''"#);
    }

    /// Card: o login do rig é o da VPS quando o rig tem cadeira `host: vps`; o aviso ao Patrick manda
    /// rodar o login na VPS.
    #[test]
    fn rig_com_cadeira_na_vps_renova_o_login_de_la() {
        let (core, dir) = core_de_teste();
        let bin = dir.join("login-vps");
        let mut c = comandos_falsos(&bin);
        std::fs::write(bin.join("valido"), "").unwrap();
        let casa = bin.join("casa-vps");
        std::fs::create_dir_all(casa.join(".aws")).unwrap();
        std::fs::write(casa.join(".aws/config"), CONFIG_FALSO).unwrap();
        c.env.insert("HOME".into(), casa.to_string_lossy().to_string());
        *core.logins.comandos.lock().unwrap() = c.clone();
        assert!(c.do_rig(&core, "aws").vps.is_none(), "rig sem vps: login do Mac");
        assert!(renovar(&core, "aws", None, None).texto.starts_with("login da AWS válido"));
        let yaml = crate::rig::RIG_EMBUTIDO.replacen("nome: dev-aws, papel: trabalhador,", "nome: dev-aws, papel: trabalhador, host: vps,", 1);
        assert_ne!(yaml, crate::rig::RIG_EMBUTIDO);
        let (rig, _) = crate::rig::ler(&yaml, &[]).unwrap();
        *core.rig.write().unwrap() = Arc::new(rig);
        let v = c.do_rig(&core, "aws").vps.expect("rig com vps: login da VPS");
        assert_eq!((v.ssh_bin.as_str(), v.alvo.as_str()), (core.ssh_bin.as_str(), crate::remoto::VPS_SSH));
        assert!(c.do_rig(&core, "dados").vps.is_none(), "só o rig com a cadeira na VPS");
        let (titulo, corpo) = aviso("aws", "x", false, true);
        assert!(titulo.contains("VPS") && corpo.contains("ssh vps-maestro aws sso login --no-browser"), "{corpo}");
    }

    #[test]
    fn gcp_fica_de_fora() {
        let (core, _d) = core_de_teste();
        let r = renovar(&core, "gcp", None, None);
        assert!(!r.ok && r.texto.contains("só na aws"), "{r:?}");
    }

    /// Um login por vez: duas chamadas juntas rodam o `aws sso login` uma vez só.
    #[test]
    fn um_login_por_vez() {
        let (core, d) = core_de_teste();
        let bin = d.join("falsos");
        falsos_no_core(&core, &bin, &[]);
        let hs: Vec<_> = (0..2).map(|_| { let c = core.clone(); std::thread::spawn(move || renovar(&c, "aws", None, None)) }).collect();
        for h in hs {
            assert!(h.join().unwrap().ok);
        }
        assert_eq!(chamadas_aws(&bin).iter().filter(|l| l.starts_with("sso login")).count(), 1, "{:?}", chamadas_aws(&bin));
    }

    /// O vigia libera o rig quando o login volta a valer (o Patrick logou à mão), sem abrir o Safari.
    #[test]
    fn vigia_libera_o_rig_quando_o_login_volta() {
        let (core, d) = core_de_teste();
        let bin = d.join("falsos");
        falsos_no_core(&core, &bin, &["tela"]);
        renovar(&core, "aws", None, None);
        assert!(core.logins.rig_espera("aws"));
        let abertos = scripts(&bin).len();
        vigiar(&core, 0);
        assert!(crate::core::teste::esperar(5, || !core.logins.conferindo.load(Ordering::SeqCst)));
        assert!(core.logins.rig_espera("aws"), "ainda vencido");
        std::fs::write(bin.join("valido"), "").unwrap();
        vigiar(&core, 0);
        assert!(crate::core::teste::esperar(5, || !core.logins.rig_espera("aws")));
        assert_eq!(scripts(&bin).len(), abertos, "o vigia não abre o Safari");
    }

    /// Achado 3: os perfis SSO do `~/.aws/config` saem agrupados por login (sso-session ou start URL).
    #[test]
    fn perfis_sso_do_config_agrupados_por_login() {
        let p = perfis_sso(CONFIG_FALSO);
        let nomes: Vec<(&str, &str)> = p.iter().map(|x| (x.nome.as_str(), x.chave.as_str())).collect();
        assert_eq!(nomes, [
            ("default", "url:https://acme.awsapps.example/start"),
            ("acme-org", "url:https://acme.awsapps.example/start"),
            ("outra-org-dev", "sessao:outra-org"),
            ("time-dados", "sessao:dados"),
        ]);
        assert_eq!(p[2].inicio, "https://outra-org.awsapps.example/start");
        let dir = PastaTeste::nova();
        let c = comandos_falsos(&dir);
        let nomes = |v: Vec<Alvo>| v.into_iter().map(|a| a.perfil.unwrap()).collect::<Vec<_>>();
        assert_eq!(nomes(alvos(&c, None).unwrap()), ["default", "time-dados"]);
        assert_eq!(nomes(alvos(&c, Some("acme-org")).unwrap()), ["acme-org"]);
        let e = alvos(&c, Some("outra-org-dev")).unwrap_err();
        assert!(e.contains("outra-org.awsapps.example") && e.contains("outra organização"), "{e}");
        assert!(alvos(&c, Some("sre-dataops")).unwrap_err().contains("não é um perfil SSO"));
        // Sem config legível: o perfil do shell, como antes.
        std::fs::remove_file(dir.join("config")).unwrap();
        assert_eq!(alvos(&c, None).unwrap(), [Alvo { perfil: None }]);
    }

    /// Achado 3: o default vale, mas a sso-session dados venceu: renova só ela, com `--profile`.
    #[test]
    fn perfil_com_login_proprio_vencido_e_renovado() {
        let (core, d) = core_de_teste();
        let bin = d.join("falsos");
        falsos_no_core(&core, &bin, &["valido", "vencido-time-dados"]);
        let r = renovar(&core, "aws", None, None);
        assert!(r.ok && r.texto.contains("renovado sozinho"), "{r:?}");
        let ch = chamadas_aws(&bin);
        assert_eq!(ch.iter().filter(|l| l.starts_with("sso login")).collect::<Vec<_>>(), ["sso login --no-browser --profile time-dados"], "{ch:?}");
        assert!(todos_validos(&core.logins.comandos.lock().unwrap().clone()));
    }

    /// Achado 3: `renovar_login` com perfil confere aquele perfil; o de outra organização é recusado sem o
    /// rig esperar, sem aviso e sem abrir nada.
    #[test]
    fn renovar_com_perfil() {
        let (core, d) = core_de_teste();
        let bin = d.join("falsos");
        falsos_no_core(&core, &bin, &["valido", "vencido-acme-org"]);
        let r = renovar(&core, "aws", Some("acme-org"), None);
        assert!(r.ok && r.texto.contains("perfil acme-org"), "{r:?}");
        assert!(chamadas_aws(&bin).contains(&"sso login --no-browser --profile acme-org".to_string()));
        let antes = chamadas_aws(&bin).len();
        let r = renovar(&core, "aws", Some("outra-org-dev"), None);
        assert!(!r.ok && r.texto.contains("outra organização"), "{r:?}");
        assert_eq!(chamadas_aws(&bin).len(), antes, "nem confere o perfil de fora");
        assert!(!core.logins.rig_espera("aws"));
        assert_eq!(avisos(&core), 0);
    }

    /// Achado (revisão 2): o perfil pedido falha, mas o representante do grupo dele (default) vale. A espera
    /// só é solta quando o perfil que falhou vale: sem Safari de novo, sem segundo aviso, sem segundo login.
    #[test]
    fn espera_so_solta_quando_o_perfil_que_falhou_vale() {
        let (core, d) = core_de_teste();
        let bin = d.join("falsos");
        falsos_no_core(&core, &bin, &["valido", "vencido-acme-org", "tela"]);
        let r = renovar(&core, "aws", Some("acme-org"), Some("sid-a"));
        assert!(!r.ok && r.texto.contains("senha ou segundo fator"), "{r:?}");
        assert_eq!(avisos(&core), 1);
        let perfil = Alvo { perfil: Some("acme-org".into()) };
        for _ in 0..2 {
            let r = renovar(&core, "aws", Some("acme-org"), Some("sid-a"));
            assert!(!r.ok && r.texto.contains("já foi avisado"), "{r:?}");
            assert!(core.logins.rig_espera("aws"));
        }
        // Pedir outro perfil (ou nenhum) não solta a espera enquanto o que falhou não vale.
        let r = renovar(&core, "aws", None, Some("sid-b"));
        assert!(!r.ok && r.texto.contains("já foi avisado"), "{r:?}");
        vigiar(&core, 0);
        assert!(crate::core::teste::esperar(5, || !core.logins.conferindo.load(Ordering::SeqCst)));
        assert!(core.logins.rig_espera("aws"), "o vigia não solta com o perfil que falhou vencido");
        let c = core.logins.comandos.lock().unwrap().clone();
        assert!(!aws_valido(&c, &perfil));
        assert_eq!(avisos(&core), 1, "aviso único");
        assert_eq!(scripts(&bin).iter().filter(|s| s.contains("make new document")).count(), 1, "não reabre o Safari");
        assert_eq!(chamadas_aws(&bin).iter().filter(|l| l.starts_with("sso login")).count(), 1, "um login só");
        // O Patrick termina o login do perfil: o vigia solta o rig.
        std::fs::remove_file(bin.join("vencido-acme-org")).unwrap();
        vigiar(&core, 0);
        assert!(crate::core::teste::esperar(5, || !core.logins.rig_espera("aws")));
    }

    /// Com a espera solta (o perfil que falhou voltou), um perfil pedido ainda vencido segue o fluxo normal
    /// em vez de receber um ok falso.
    #[test]
    fn espera_solta_nao_da_ok_falso_para_outro_perfil_vencido() {
        let (core, d) = core_de_teste();
        let bin = d.join("falsos");
        falsos_no_core(&core, &bin, &["valido", "vencido-time-dados", "tela"]);
        assert!(!renovar(&core, "aws", Some("time-dados"), None).ok);
        // time-dados volta; acme-org vence; a tela deixa de pedir senha.
        std::fs::remove_file(bin.join("vencido-time-dados")).unwrap();
        std::fs::remove_file(bin.join("tela")).unwrap();
        std::fs::write(bin.join("vencido-acme-org"), "").unwrap();
        let r = renovar(&core, "aws", Some("acme-org"), None);
        assert!(r.ok && r.texto.contains("renovado sozinho"), "{r:?}");
        assert!(!core.logins.rig_espera("aws"));
        let c = core.logins.comandos.lock().unwrap().clone();
        assert!(aws_valido(&c, &Alvo { perfil: Some("acme-org".into()) }));
    }

    /// K1: tela de senha com nova tentativa curta (prazo injetado) e o vigia esperando a thread dele acabar.
    fn senha_com_nova_tentativa(core: &Arc<Core>, bin: &std::path::Path) {
        falsos_no_core(core, bin, &["tela"]);
        core.logins.comandos.lock().unwrap().prazos.nova_tentativa = Duration::from_millis(400);
    }

    fn vigiar_e_esperar(core: &Arc<Core>, intervalo: i64) {
        vigiar(core, intervalo);
        assert!(crate::core::teste::esperar(10, || !core.logins.conferindo.load(Ordering::SeqCst)));
    }

    fn abertas(bin: &std::path::Path) -> usize {
        scripts(bin).iter().filter(|s| s.contains("make new document")).count()
    }

    fn logins_sso(bin: &std::path::Path) -> usize {
        chamadas_aws(bin).iter().filter(|l| l.starts_with("sso login")).count()
    }

    /// K1 (repro da sonda): a tela pede senha, a espera da janela expira e o login morre; depois o Patrick
    /// entra no portal (a sessão do Safari volta a valer). O vigia tenta o fluxo inteiro de novo sozinho,
    /// passa pelos botões e solta o rig, sem novo aviso. Antes, o rig aws ficava preso para sempre.
    #[test]
    fn vigia_tenta_de_novo_depois_da_espera_e_solta_o_rig_sem_novo_aviso() {
        let (core, d) = core_de_teste();
        let bin = d.join("falsos");
        senha_com_nova_tentativa(&core, &bin);
        let r = renovar(&core, "aws", None, Some("sid-a"));
        assert!(!r.ok && r.texto.contains("senha ou segundo fator"), "{r:?}");
        assert_eq!(avisos(&core), 1);
        std::thread::sleep(Duration::from_millis(600));
        // O Patrick entrou no portal: a tela não pede mais senha.
        std::fs::remove_file(bin.join("tela")).unwrap();
        // O intervalo do sts não venceu: quem dispara é a nova tentativa.
        vigiar_e_esperar(&core, 3600);
        assert!(!core.logins.rig_espera("aws"), "a nova tentativa solta o rig");
        assert_eq!(avisos(&core), 1, "sem novo aviso");
        assert_eq!(logins_sso(&bin), 2, "{:?}", chamadas_aws(&bin));
        assert!(scripts(&bin).last().unwrap().contains("close current tab of window id 4242"), "fecha a aba da tentativa");
        let n: i64 = core.db.lock().unwrap().query_row(
            "SELECT count(*) FROM messages WHERE from_sid='maestro' AND text LIKE '%login da AWS voltou a valer%'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "quem esperou é avisado");
    }

    /// K1: enquanto a tela segue pedindo senha, cada tentativa abre uma aba só, mata o login, fecha a aba e
    /// não avisa de novo; antes do prazo da próxima, o vigia não tenta.
    #[test]
    fn tentativas_repetidas_nao_avisam_e_abrem_uma_aba_por_vez() {
        let (core, d) = core_de_teste();
        let bin = d.join("falsos");
        senha_com_nova_tentativa(&core, &bin);
        renovar(&core, "aws", None, None);
        assert_eq!((abertas(&bin), logins_sso(&bin)), (1, 1));
        vigiar_e_esperar(&core, 3600);
        assert_eq!((abertas(&bin), logins_sso(&bin)), (1, 1), "antes do prazo não tenta");
        for n in 2..=3 {
            std::thread::sleep(Duration::from_millis(600));
            vigiar_e_esperar(&core, 3600);
            assert_eq!((abertas(&bin), logins_sso(&bin)), (n, n), "uma aba e um login por tentativa");
            let s = scripts(&bin);
            assert!(s.last().unwrap().contains("close current tab of window id 4242"), "fecha a aba: {s:?}");
            assert!(!s.iter().any(|x| x.contains(".click()")), "não clica na tela de senha");
            vigiar_e_esperar(&core, 3600);
            assert_eq!(abertas(&bin), n, "logo depois de uma tentativa não tenta outra");
        }
        assert!(core.logins.rig_espera("aws"));
        assert_eq!(avisos(&core), 1, "aviso único");
        // O login de cada tentativa morre com ela (não fica esperando o "Permitir" do Patrick).
        let vivos = std::process::Command::new("pgrep").args(["-f", &format!("{}/aws sso login", bin.display())]).output().unwrap();
        assert!(String::from_utf8_lossy(&vivos.stdout).trim().is_empty(), "aws sso login vivo depois da tentativa");
    }

    /// K1: a nova tentativa respeita o login por vez: com outro login em curso, o vigia não abre o segundo.
    #[test]
    fn nova_tentativa_respeita_um_login_por_vez() {
        let (core, d) = core_de_teste();
        let bin = d.join("falsos");
        senha_com_nova_tentativa(&core, &bin);
        renovar(&core, "aws", None, None);
        std::thread::sleep(Duration::from_millis(600));
        {
            let _outro = core.logins.trava.lock().unwrap();
            vigiar_e_esperar(&core, 3600);
            assert_eq!(logins_sso(&bin), 1, "com a trava tomada não roda outro aws sso login");
        }
        vigiar_e_esperar(&core, 3600);
        assert_eq!(logins_sso(&bin), 2, "solta a trava: a tentativa roda no tick seguinte");
    }

    /// K1: o aviso da tela de senha diz onde entrar e que o Maestro tenta de novo sozinho.
    #[test]
    fn aviso_de_senha_diz_onde_entrar_e_que_tenta_de_novo() {
        let (_, corpo) = aviso("aws", "a tela pediu senha ou segundo fator", true, false);
        assert_eq!(corpo, "A AWS pediu sua senha/2FA no Safari. Quando puder, entre em https://acme.awsapps.example/start no Safari \
            (ou rode `aws sso login` no Terminal); o Maestro tenta de novo sozinho a cada 30 min e solta o rig aws quando passar.");
    }

    /// Achado 1: quem recebeu a espera é avisado quando o login volta; quem chama e recebe o ok, não.
    #[test]
    fn quem_esperou_o_login_e_avisado_quando_ele_volta() {
        let (core, d) = core_de_teste();
        let bin = d.join("falsos");
        falsos_no_core(&core, &bin, &["tela"]);
        renovar(&core, "aws", None, Some("sid-a"));
        renovar(&core, "aws", None, Some("sid-b"));
        renovar(&core, "aws", None, Some("sid-a"));
        match core.logins.espera_de("aws") {
            Some(Espera::Patrick { aguardam, .. }) => assert_eq!(aguardam, ["sid-a", "sid-b"]),
            e => panic!("{e:?}"),
        }
        std::fs::write(bin.join("valido"), "").unwrap();
        // sid-b pergunta de novo e recebe o ok direto; sid-a (fora do mapa aqui) chega pela orquestradora.
        assert!(renovar(&core, "aws", None, Some("sid-b")).ok);
        let n: i64 = core.db.lock().unwrap().query_row(
            "SELECT count(*) FROM messages WHERE from_sid='maestro' AND text LIKE '%login da AWS voltou a valer%sid-a%'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        let n: i64 = core.db.lock().unwrap().query_row(
            "SELECT count(*) FROM messages WHERE from_sid='maestro' AND text LIKE '%sid-b%'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "quem recebeu o ok não é avisado de novo");
    }
}
