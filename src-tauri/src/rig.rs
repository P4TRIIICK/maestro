//! Catálogo das cadeiras: `<dir>/rig/rig.yaml` (rigs → pods → cadeiras), proposta V2 §2.
//! O Maestro valida o arquivo a cada parse, recarrega no tick quando o mtime muda e, com o arquivo
//! inválido, mantém o último catálogo válido (I9). No boot a ordem é `rig.yaml` → `rig.validado.yaml` →
//! catálogo embutido. A orquestradora aparece no yaml só para a UI: a pasta dela continua sendo
//! `<dir>/orquestradora`. Rig = o sistema em que o trabalho escreve (ADR 005): cada rig de trabalho tem a
//! sua dev (`escreve: true`, a fila de escrita do rig), o seu pesquisador, o seu revisor (código) e o seu QA
//! (comportamento, só em dev/sandbox; ADR 008).
use crate::core::Core;
use crate::db;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

pub const PAPEIS: [&str; 4] = ["orquestradora", "trabalhador", "revisor", "qa"];
pub const MODOS: [&str; 2] = ["acme", "pessoal"];
const VERSAO: u32 = 2;
/// Teto do `rig.yaml`, conferido antes do parse.
const TETO_BYTES: usize = 256 * 1024;

/// Catálogo embutido no binário: semente do `rig/` e último recurso do boot.
pub const RIG_EMBUTIDO: &str = include_str!("../rig/rig.yaml");
/// `CLAUDE.md` de template por cargo (`<cargo>-<rig>`), em `prompts/cadeiras/` junto dos outros prompts (),
/// com `{nome}`, `{rig}` e `{teste}` (o ambiente de teste da cadeira, `nenhum` sem ele); cadeira de outro nome
/// ganha o genérico.
const TEMPLATES: [(&str, &str); 4] = [
    ("dev-", include_str!("../prompts/cadeiras/dev.md")),
    ("pesquisador-", include_str!("../prompts/cadeiras/pesquisador.md")),
    ("revisor-", include_str!("../prompts/cadeiras/revisor.md")),
    ("qa-", include_str!("../prompts/cadeiras/qa.md")),
];
const TEMPLATE_GENERICO: &str = include_str!("../rig/cadeira-CLAUDE.md");
/// `CLAUDE.md` curto de cada rig do catálogo inicial (`rig/rigs/<rig>/CLAUDE.md`, a camada do rig).
const CLAUDE_MD_DOS_RIGS: [(&str, &str); 4] = [
    ("dados", include_str!("../rig/rigs/dados/CLAUDE.md")),
    ("gcp", include_str!("../rig/rigs/gcp/CLAUDE.md")),
    ("aws", include_str!("../rig/rigs/aws/CLAUDE.md")),
    ("pessoal", include_str!("../rig/rigs/pessoal/CLAUDE.md")),
];

fn ociosidade_padrao() -> u32 {
    15
}

/// Teto de equipes (uma por pedido) em cada rig ao mesmo tempo (ADR 006).
fn equipes_por_rig_padrao() -> u32 {
    3
}

/// Teto de equipes somando todos os rigs (ADR 006).
fn equipes_total_padrao() -> u32 {
    6
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rig {
    pub versao: u32,
    #[serde(default = "ociosidade_padrao")]
    pub ociosidade_min: u32,
    /// Até quantas equipes (uma por pedido) cada rig senta ao mesmo tempo; acima disso o pedido aguarda equipe.
    #[serde(default = "equipes_por_rig_padrao")]
    pub equipes_por_rig: u32,
    /// Até quantas equipes no total, somando os rigs.
    #[serde(default = "equipes_total_padrao")]
    pub equipes_total: u32,
    pub rigs: Vec<UmRig>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UmRig {
    pub nome: String,
    pub modo: String,
    pub pods: Vec<Pod>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Pod {
    pub nome: String,
    pub cadeiras: Vec<Cadeira>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Cadeira {
    pub nome: String,
    pub papel: String,
    #[serde(default)]
    pub padrao: bool,
    #[serde(default)]
    pub descricao: String,
    /// Sem lista, a cadeira tem os MCPs da V1.
    #[serde(default)]
    pub mcps: Option<Vec<String>>,
    /// Card para esta cadeira escreve no sistema do rig: ela é a fila de escrita do rig (no máximo uma por
    /// rig, I10). A que não escreve só lê e não trava ninguém.
    #[serde(default)]
    pub escreve: bool,
    /// Onde a cadeira testa (o QA, ADR 008): o ambiente de dev/sandbox do rig em texto, ou `nenhum` quando o rig
    /// ainda não tem um.
    #[serde(default)]
    pub teste: Option<String>,
    /// Variáveis injetadas no ambiente da sessão sentada nesta cadeira (ex.: `AWS_PROFILE` de dev para o QA), por
    /// cima das do login; as do próprio Maestro (`MAESTRO_SID`, `PATH`...) não são trocadas.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Onde a sessão da cadeira roda (pesquisa vps-cadeiras §9, card 3): `local` (padrão, o Mac) ou `vps`. A `vps`
    /// recebe nas URLs do MCP e dos hooks o host Tailscale do Mac e as lições pelo HTTP (card), e abre o `claude`
    /// na VPS por `ssh -tt` com o transcript espelhado no Mac (card, `remoto.rs`).
    #[serde(default, skip_serializing_if = "Host::e_local")]
    pub host: Host,
}

/// Onde a sessão da cadeira roda: no Mac (`local`, o padrão) ou na VPS (`vps`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Host {
    #[default]
    Local,
    Vps,
}

impl Host {
    pub fn e_local(&self) -> bool {
        *self == Host::Local
    }
}

impl Cadeira {
    /// O ambiente de teste da cadeira (ADR 008), ou `nenhum`: sem o campo, vazio ou `nenhum`.
    pub fn ambiente_de_teste(&self) -> &str {
        self.teste.as_deref().map(str::trim).filter(|t| !t.is_empty()).unwrap_or("nenhum")
    }

    /// Fatia 04: a cadeira não tem ambiente de teste (`teste: nenhum`): o Maestro grava `qa_sem_ambiente` sozinho.
    pub fn sem_ambiente(&self) -> bool {
        self.ambiente_de_teste().eq_ignore_ascii_case("nenhum")
    }
}

/// Erro do `rig.yaml`, com linha e coluna quando dá para apontar.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RigErro {
    pub mensagem: String,
    pub linha: Option<usize>,
    pub coluna: Option<usize>,
}

impl RigErro {
    fn sem_local(mensagem: impl Into<String>) -> RigErro {
        RigErro { mensagem: mensagem.into(), linha: None, coluna: None }
    }

    pub fn texto(&self) -> String {
        match (self.linha, self.coluna) {
            (Some(l), Some(c)) => format!("linha {l}, coluna {c}: {}", self.mensagem),
            (Some(l), None) => format!("linha {l}: {}", self.mensagem),
            _ => self.mensagem.clone(),
        }
    }
}

/// Estado da carga: o mtime do último `rig.yaml` lido e o erro dele (None = o arquivo vale).
#[derive(Debug, Clone, Default)]
pub struct CargaRig {
    pub mtime: Option<SystemTime>,
    pub erro: Option<RigErro>,
    /// O `erro` é a recusa do `validar_abertos` (arquivo válido, cadeira que sai com card aberto): passa
    /// sem o arquivo mudar, quando o card é arquivado ou concluído, e o tick revalida mesmo sem mtime novo.
    pub por_abertos: bool,
}

pub fn modo(pessoal: bool) -> &'static str {
    if pessoal {
        "pessoal"
    } else {
        "acme"
    }
}

impl Rig {
    pub fn embutido() -> Rig {
        serde_yaml::from_str(RIG_EMBUTIDO).expect("rig.yaml embutido válido")
    }

    /// Todas as cadeiras, com o rig de cada uma, na ordem do arquivo.
    pub fn cadeiras(&self) -> impl Iterator<Item = (&UmRig, &Cadeira)> {
        self.rigs.iter().flat_map(|r| r.pods.iter().flat_map(move |p| p.cadeiras.iter().map(move |c| (r, c))))
    }

    pub fn cadeira(&self, nome: &str) -> Option<(&UmRig, &Cadeira)> {
        self.cadeiras().find(|(_, c)| c.nome == nome)
    }

    /// Rig, pod e cadeira pelo nome da cadeira (as camadas do `CLAUDE.md`).
    pub fn lugar(&self, nome: &str) -> Option<(&UmRig, &Pod, &Cadeira)> {
        self.rigs.iter().find_map(|r| r.pods.iter().find_map(|p| p.cadeiras.iter().find(|c| c.nome == nome).map(|c| (r, p, c))))
    }

    /// Cadeiras que recebem card no modo: trabalhador de rig desse modo (I3/I4).
    pub fn trabalhadoras(&self, pessoal: bool) -> Vec<&Cadeira> {
        self.cadeiras().filter(|(r, c)| c.papel == "trabalhador" && r.modo == modo(pessoal)).map(|(_, c)| c).collect()
    }

    /// Cadeira padrão do modo: a primeira trabalhadora `padrao` no arquivo.
    pub fn padrao(&self, pessoal: bool) -> Option<&Cadeira> {
        self.trabalhadoras(pessoal).into_iter().find(|c| c.padrao)
    }

    /// I3/I4: a cadeira de destino de um card do modo. Sem cadeira, a padrão do modo; cadeira que não é
    /// trabalhadora desse modo é recusada com a lista das válidas.
    pub fn destino(&self, cadeira: Option<&str>, pessoal: bool) -> Result<String, String> {
        let m = modo(pessoal);
        let validas: Vec<&str> = self.trabalhadoras(pessoal).iter().map(|c| c.nome.as_str()).collect();
        let Some(x) = cadeira.map(str::trim).filter(|x| !x.is_empty()) else {
            return self.padrao(pessoal).map(|c| c.nome.clone())
                .ok_or(format!("o rig.yaml não tem cadeira padrão para o modo {m}"));
        };
        if validas.contains(&x) {
            return Ok(x.to_string());
        }
        let porque = match self.cadeira(x) {
            None => "não existe no rig.yaml".to_string(),
            Some((_, c)) if c.papel != "trabalhador" => format!("é de papel {} (card só vai para cadeira trabalhadora)", c.papel),
            Some((r, _)) => format!("é do modo {}", r.modo),
        };
        Err(format!("a cadeira {x} {porque}; este card é do modo {m}, use uma destas: {}", validas.join(", ")))
    }

    /// O rig da cadeira: cada cadeira tem um só assento, no modo do rig dela.
    pub fn rig_da(&self, cadeira: &str) -> Option<&UmRig> {
        self.cadeira(cadeira).map(|(r, _)| r)
    }

    /// O rig tem alguma cadeira na VPS (card): a equipe dele ganha o worktree também lá.
    pub fn rig_tem_vps(&self, rig: &str) -> bool {
        self.cadeiras().any(|(r, c)| r.nome == rig && c.host == Host::Vps)
    }

    /// Nomes das cadeiras do rig, na ordem do arquivo.
    pub fn cadeiras_do_rig(&self, rig: &str) -> Vec<&str> {
        self.cadeiras().filter(|(r, _)| r.nome == rig).map(|(_, c)| c.nome.as_str()).collect()
    }

    /// A revisora do rig (§ revisora por rig): a cadeira de papel revisor dele. A validação garante uma, e
    /// só uma, em todo rig com trabalhadora.
    pub fn revisora_do_rig(&self, rig: &str) -> Option<&Cadeira> {
        self.cadeiras().find(|(r, c)| r.nome == rig && c.papel == "revisor").map(|(_, c)| c)
    }

    /// O QA do rig (fatia 03, ADR 008): exatamente um por rig de trabalho (validação da fatia 01).
    pub fn qa_do_rig(&self, rig: &str) -> Option<&Cadeira> {
        self.cadeiras().find(|(r, c)| r.nome == rig && c.papel == "qa").map(|(_, c)| c)
    }

    /// A revisora do rig da cadeira (quem julga os cards dela).
    pub fn revisora_da(&self, cadeira: &str) -> Option<&Cadeira> {
        self.rig_da(cadeira).and_then(|r| self.revisora_do_rig(&r.nome))
    }

    /// A revisora do rig da cadeira padrão do modo: a do "passa" da V1, dado por sessão sem cadeira.
    pub fn revisora_padrao(&self, pessoal: bool) -> Option<&Cadeira> {
        self.padrao(pessoal).and_then(|c| self.revisora_da(&c.nome))
    }

    /// Cadeiras trabalhadoras do rig que só leem (o pesquisador): o trabalhador do rig pede pesquisa a elas.
    pub fn leitoras_do_rig(&self, rig: &str) -> Vec<&Cadeira> {
        self.cadeiras().filter(|(r, c)| r.nome == rig && c.papel == "trabalhador" && !c.escreve).map(|(_, c)| c).collect()
    }
}

#[cfg(test)]
impl Rig {
    /// Catálogo embutido com os tetos de equipes de antes do vigente (3 por rig, 6 no total): os testes das equipes
    /// por pedido (ADR 006) montam o teto com poucos pedidos.
    pub fn embutido_3_6() -> Rig {
        Rig { equipes_por_rig: 3, equipes_total: 6, ..Rig::embutido() }
    }
}

fn nome_valido(n: &str) -> bool {
    (1..=32).contains(&n.len()) && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Termo do arquivo para achar linha e coluna, e qual ocorrência dele (1 = a primeira).
type Termo = Option<(String, usize)>;

/// Nomes já vistos, sem diferenciar caixa: no APFS `Dev-Dados` e `dev-dados` são a mesma pasta.
#[derive(Default)]
struct Vistos(Vec<String>);

impl Vistos {
    /// None = nome novo; Some(n) = repetido, e é a n-ésima ocorrência desta grafia no arquivo.
    fn repetido(&mut self, nome: &str) -> Option<usize> {
        let ja = self.0.iter().any(|v| v.eq_ignore_ascii_case(nome));
        let n = self.0.iter().filter(|v| *v == nome).count() + 1;
        self.0.push(nome.to_string());
        ja.then_some(n)
    }
}

/// Regras do §2. Erro = (mensagem, termo do arquivo onde está o problema).
fn validar(rig: &Rig) -> Result<(), (String, Termo)> {
    let erro = |m: String, t: &str| Err((m, Some((t.to_string(), 1))));
    let repetido = |m: String, t: &str, n: usize| Err((m, Some((t.to_string(), n))));
    if rig.versao != VERSAO {
        return erro(format!("versao {} desconhecida: use versao: {VERSAO}", rig.versao), "versao");
    }
    if rig.rigs.is_empty() {
        return erro("o rig.yaml precisa de pelo menos um rig".into(), "rigs");
    }
    if rig.equipes_por_rig == 0 {
        return erro("equipes_por_rig precisa ser pelo menos 1".into(), "equipes_por_rig");
    }
    if rig.equipes_total < rig.equipes_por_rig {
        return erro(format!("equipes_total ({}) não pode ser menor que equipes_por_rig ({})", rig.equipes_total, rig.equipes_por_rig), "equipes_total");
    }
    let (mut rigs, mut cadeiras) = (Vistos::default(), Vistos::default());
    for r in &rig.rigs {
        if !nome_valido(&r.nome) {
            return erro(format!("nome de rig inválido \"{}\": use letras, números e \"-\", até 32", r.nome), &r.nome);
        }
        if let Some(n) = rigs.repetido(&r.nome) {
            return repetido(format!("rig {} repetido", r.nome), &r.nome, n);
        }
        if !MODOS.contains(&r.modo.as_str()) {
            return erro(format!("modo \"{}\" do rig {} inválido: use {}", r.modo, r.nome, MODOS.join(" ou ")), &r.modo);
        }
        let mut pods = Vistos::default();
        for p in &r.pods {
            if !nome_valido(&p.nome) {
                return erro(format!("nome de pod inválido \"{}\": use letras, números e \"-\", até 32", p.nome), &p.nome);
            }
            if pods.repetido(&p.nome).is_some() {
                return erro(format!("pod {} repetido no rig {}", p.nome, r.nome), &r.nome);
            }
            for c in &p.cadeiras {
                if !nome_valido(&c.nome) {
                    return erro(format!("nome de cadeira inválido \"{}\": use letras, números e \"-\", até 32", c.nome), &c.nome);
                }
                if let Some(n) = cadeiras.repetido(&c.nome) {
                    return repetido(format!("cadeira {} repetida (o nome é o endereço dela)", c.nome), &c.nome, n);
                }
                if !PAPEIS.contains(&c.papel.as_str()) {
                    return erro(format!("papel \"{}\" da cadeira {} inválido: use {}", c.papel, c.nome, PAPEIS.join(", ")), &c.papel);
                }
                if c.host == Host::Vps && c.papel == "orquestradora" {
                    return erro(format!("a orquestradora roda no Mac: tire host: vps da cadeira {}", c.nome), &c.nome);
                }
                // Card: o isolamento do QA (ADR 008: env limpo e pastas vazias de AWS, gcloud e kube) só existe no
                // spawn local; na VPS ele herdaria o login de lá.
                if c.host == Host::Vps && c.papel == "qa" {
                    return erro(format!("o QA roda no Mac, isolado (ADR 008): tire host: vps da cadeira {}", c.nome), &c.nome);
                }
                if c.escreve && c.papel != "trabalhador" {
                    return erro(format!("só cadeira trabalhadora escreve; tire escreve da cadeira {} (papel {})", c.nome, c.papel), &c.nome);
                }
            }
        }
        // I10: um card escrevendo por rig. A fila de escrita é a fila serial da cadeira que escreve.
        let escrevem: Vec<&str> = r.pods.iter().flat_map(|p| p.cadeiras.iter()).filter(|c| c.escreve).map(|c| c.nome.as_str()).collect();
        if escrevem.len() > 1 {
            return erro(format!("o rig {} tem {} cadeiras com escreve: true ({}): no máximo uma por rig, a fila de escrita do rig",
                r.nome, escrevem.len(), escrevem.join(", ")), escrevem[1]);
        }
        let trabalham = r.pods.iter().flat_map(|p| p.cadeiras.iter()).any(|c| c.papel == "trabalhador");
        let revisoras = r.pods.iter().flat_map(|p| p.cadeiras.iter()).filter(|c| c.papel == "revisor").count();
        if trabalham && revisoras != 1 {
            return erro(format!("o rig {} precisa de exatamente uma revisora (papel revisor) para julgar os cards dele (tem {revisoras})", r.nome), &r.nome);
        }
        // ADR 008: o QA testa o comportamento do card em dev/sandbox; rig de trabalho sem QA passaria card sem teste.
        let qas = r.pods.iter().flat_map(|p| p.cadeiras.iter()).filter(|c| c.papel == "qa").count();
        if trabalham && qas != 1 {
            return erro(format!("o rig {} precisa de exatamente um QA (papel qa) para testar o comportamento dos cards dele (tem {qas})", r.nome), &r.nome);
        }
    }
    let orqs = rig.cadeiras().filter(|(_, c)| c.papel == "orquestradora").count();
    if orqs != 1 {
        return erro(format!("o rig.yaml precisa de exatamente uma orquestradora (tem {orqs})"), "rigs");
    }
    let usados: Vec<&str> = MODOS.iter().copied().filter(|m| rig.rigs.iter().any(|r| r.modo == *m)).collect();
    for m in usados {
        let pessoal = m == "pessoal";
        let Some(padrao) = rig.padrao(pessoal) else {
            return erro(format!("o modo {m} precisa de uma cadeira trabalhadora com padrao: true"), m);
        };
        // Card sem cadeira cai numa cadeira da fila de escrita, nunca na que só lê.
        if !padrao.escreve {
            return erro(format!("a cadeira padrão do modo {m} ({}) precisa de escreve: true: card sem cadeira cai na fila de escrita do rig", padrao.nome), &padrao.nome);
        }
    }
    Ok(())
}

/// N-ésima ocorrência (1 = a primeira) do termo como palavra inteira: linha e coluna (base 1) para o
/// erro de validação, que o serde_yaml não localiza. Termo vazio (nome/modo/papel "") não tem lugar
/// no texto: sem esta guarda o `find("")` não avança e o laço gira para sempre (I9).
fn onde(texto: &str, termo: &str, n: usize) -> (Option<usize>, Option<usize>) {
    if termo.is_empty() {
        return (None, None);
    }
    let borda = |c: Option<char>| c.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'));
    let mut achadas = 0;
    for (i, linha) in texto.lines().enumerate() {
        let mut ini = 0;
        while let Some(p) = linha[ini..].find(termo) {
            let a = ini + p;
            let b = a + termo.len();
            if borda(linha[..a].chars().next_back()) && borda(linha[b..].chars().next()) {
                achadas += 1;
                if achadas == n {
                    return (Some(i + 1), Some(linha[..a].chars().count() + 1));
                }
            }
            ini = b;
        }
    }
    (None, None)
}

/// Lê e valida o texto do `rig.yaml`. Devolve o catálogo e os avisos (MCP desconhecido não é erro).
pub fn ler(texto: &str, mcps_conhecidos: &[String]) -> Result<(Rig, Vec<String>), RigErro> {
    if texto.len() > TETO_BYTES {
        return Err(RigErro::sem_local(format!("rig.yaml grande demais ({} KB; o teto é {} KB)", texto.len() / 1024, TETO_BYTES / 1024)));
    }
    let rig: Rig = serde_yaml::from_str(texto).map_err(|e| {
        let l = e.location();
        RigErro { mensagem: e.to_string(), linha: l.as_ref().map(|l| l.line()), coluna: l.as_ref().map(|l| l.column()) }
    })?;
    if let Err((m, termo)) = validar(&rig) {
        let (linha, coluna) = termo.map(|(t, n)| onde(texto, &t, n)).unwrap_or((None, None));
        return Err(RigErro { mensagem: m, linha, coluna });
    }
    let mut avisos = Vec::new();
    for (_, c) in rig.cadeiras() {
        for m in c.mcps.iter().flatten() {
            if !mcps_conhecidos.iter().any(|k| crate::mcps::mesmo(k, m)) {
                avisos.push(format!("cadeira {}: MCP {m} desconhecido (fica na lista, mas não há MCP com esse nome agora)", c.nome));
            }
        }
    }
    Ok((rig, avisos))
}

/// Card que segura a cadeira dele no catálogo: não feito e não arquivado, ou num lote aberto.
#[derive(Debug, Clone)]
pub struct CardAberto {
    pub id: i64,
    pub cadeira: String,
    pub pessoal: bool,
    pub no_lote: bool,
}

pub fn cards_abertos(conn: &Connection) -> Vec<CardAberto> {
    conn.prepare(
        "SELECT id, cadeira, COALESCE(pessoal,0), COALESCE(lote_id IN (SELECT pedido FROM lotes WHERE fechado_em IS NULL),0) FROM cards
          WHERE COALESCE(tipo,'card')='card' AND arquivado IS NULL AND cadeira IS NOT NULL
            AND (status!='feito' OR lote_id IN (SELECT pedido FROM lotes WHERE fechado_em IS NULL)) ORDER BY id")
        .and_then(|mut st| st.query_map(params![], |r| Ok(CardAberto {
            id: r.get(0)?, cadeira: r.get(1)?, pessoal: r.get::<_, i64>(2)? == 1, no_lote: r.get::<_, i64>(3)? == 1,
        })).map(|it| it.filter_map(|x| x.ok()).collect()))
        .unwrap_or_default()
}

/// Cadeira com card aberto não sai do catálogo (nem deixa de servir ao modo do card): o card ficaria preso
/// (só o `reenderecar_card` da orquestradora muda a cadeira de um card em A fazer fora de lote), e no lote
/// aberto a fila ficaria sem assento.
/// Devolve a mensagem e a cadeira (para achar a linha no arquivo).
pub fn validar_abertos(rig: &Rig, abertos: &[CardAberto]) -> Result<(), (String, String)> {
    let Some((x, e)) = abertos.iter().find_map(|a| rig.destino(Some(&a.cadeira), a.pessoal).err().map(|e| (&a.cadeira, e))) else {
        return Ok(());
    };
    let dela: Vec<&CardAberto> = abertos.iter().filter(|a| &a.cadeira == x).collect();
    let ids = dela.iter().map(|a| format!("#{}", a.id)).collect::<Vec<_>>().join(", ");
    let cards = if dela.len() == 1 { format!("o card {ids} aberto") } else { format!("os cards {ids} abertos") };
    let lote: Vec<String> = dela.iter().filter(|a| a.no_lote).map(|a| format!("#{}", a.id)).collect();
    let lote = if lote.is_empty() { String::new() } else { format!(" (no lote aberto: {})", lote.join(", ")) };
    Err((format!("a cadeira {x} tem {cards}{lote}; reendereçe (reenderecar_card), arquive ou conclua antes de tirá-la ({e})"), x.clone()))
}

/// `ler` mais a regra dos cards abertos.
pub fn ler_e_validar(texto: &str, abertos: &[CardAberto], mcps: &[String]) -> Result<(Rig, Vec<String>), RigErro> {
    let (rig, avisos) = ler(texto, mcps)?;
    if let Err((m, cadeira)) = validar_abertos(&rig, abertos) {
        let (linha, coluna) = onde(texto, &cadeira, 1);
        return Err(RigErro { mensagem: m, linha, coluna });
    }
    Ok((rig, avisos))
}

/// Ordem do boot: `rig.yaml` → `rig.validado.yaml` → embutido. O erro é sempre o do `rig.yaml`.
pub fn escolher(texto: Option<&str>, validado: Option<&str>, abertos: &[CardAberto], mcps: &[String]) -> (Rig, Option<RigErro>, Vec<String>) {
    let erro = match texto {
        None => RigErro::sem_local("rig/rig.yaml não existe"),
        Some(t) => match ler_e_validar(t, abertos, mcps) {
            Ok((rig, avisos)) => return (rig, None, avisos),
            Err(e) => e,
        },
    };
    if let Some(Ok((rig, avisos))) = validado.map(|v| ler(v, mcps)) {
        return (rig, Some(erro), avisos);
    }
    (Rig::embutido(), Some(erro), vec![])
}

/// Catálogo que o boot vai usar, lido do disco sem o banco (a migração V2 roda antes do `Core`):
/// `rig.yaml` → `rig.validado.yaml` → embutido.
pub fn vigente_no_disco(dir: &Path) -> Rig {
    let p = pasta(dir);
    let texto = std::fs::read_to_string(p.join("rig.yaml")).ok();
    let validado = std::fs::read_to_string(p.join("rig.validado.yaml")).ok();
    escolher(texto.as_deref(), validado.as_deref(), &[], &[]).0
}

pub fn pasta(dir: &Path) -> PathBuf {
    dir.join("rig")
}

fn criar_pasta(p: &Path) {
    if !p.exists() {
        std::fs::create_dir_all(p).ok();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700)).ok();
    }
}

/// Escreve só se o arquivo não existe: nada que o Patrick editou é sobrescrito.
fn escrever_se_falta(p: &Path, conteudo: &str) {
    if !p.exists() {
        std::fs::write(p, conteudo).ok();
    }
}

/// Escrita atômica (`.tmp` + rename).
fn escrever(p: &Path, conteudo: &str) -> std::io::Result<()> {
    let tmp = p.with_extension("yaml.tmp");
    std::fs::write(&tmp, conteudo)?;
    std::fs::rename(&tmp, p)
}

/// Semente do `rig/`: o `rig.yaml` do template e as pastas das cadeiras dele, só quando não existe `rig/`
/// nenhum (§7.5). Com `rig/` já lá, nada do template entra: sem `rig.yaml` o boot cai no validado (§2), e
/// as pastas que faltam vêm do catálogo vigente (`garantir_pastas` no boot), não do embutido, para uma
/// cadeira renomeada não ganhar de volta a pasta do nome antigo.
pub fn semear(dir: &Path) {
    let p = pasta(dir);
    if p.exists() {
        return;
    }
    criar_pasta(&p);
    escrever_se_falta(&p.join("rig.yaml"), RIG_EMBUTIDO);
    garantir_pastas(dir, &Rig::embutido());
}

/// Pasta e `CLAUDE.md` de cada cadeira do catálogo que ainda não tem (a orquestradora mora em
/// `<dir>/orquestradora` e não ganha pasta aqui): o template do cargo (`dev-`, `pesquisador-`, `revisor-`,
/// `qa-`) com o nome e o rig, ou o genérico. E o `CLAUDE.md` do rig, para os rigs do catálogo inicial.
pub fn garantir_pastas(dir: &Path, rig: &Rig) {
    for (r, c) in rig.cadeiras().filter(|(_, c)| c.papel != "orquestradora") {
        let p = pasta(dir).join("cadeiras").join(&c.nome);
        criar_pasta(&p);
        let md = match TEMPLATES.iter().find(|(prefixo, _)| c.nome.starts_with(prefixo)) {
            Some((_, t)) => t.replace("{nome}", &c.nome).replace("{rig}", &r.nome).replace("{teste}", c.teste.as_deref().unwrap_or("nenhum")),
            None => TEMPLATE_GENERICO.replace("{nome}", &c.nome).replace("{papel}", &c.papel).replace("{descricao}", &c.descricao),
        };
        escrever_se_falta(&p.join("CLAUDE.md"), &md);
    }
    for r in &rig.rigs {
        if let Some((_, md)) = CLAUDE_MD_DOS_RIGS.iter().find(|(n, _)| *n == r.nome) {
            let p = pasta(dir).join("rigs").join(&r.nome);
            criar_pasta(&p);
            escrever_se_falta(&p.join("CLAUDE.md"), md);
        }
    }
}

fn mtime(p: &Path) -> Option<SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Boot: semeia, escolhe o catálogo e, se o `rig.yaml` vale, grava o `rig.validado.yaml`.
pub fn carregar_no_boot(dir: &Path, conn: &Connection, mcps: &[String]) -> (Rig, CargaRig, Vec<String>) {
    semear(dir);
    let p = pasta(dir);
    let texto = std::fs::read_to_string(p.join("rig.yaml")).ok();
    let validado = std::fs::read_to_string(p.join("rig.validado.yaml")).ok();
    let (rig, erro, avisos) = escolher(texto.as_deref(), validado.as_deref(), &cards_abertos(conn), mcps);
    let por_abertos = erro.is_some() && texto.as_deref().is_some_and(|t| ler(t, mcps).is_ok());
    if let (None, Some(t)) = (&erro, &texto) {
        escrever(&p.join("rig.validado.yaml"), t).ok();
    }
    garantir_pastas(dir, &rig);
    let mut avisos = avisos;
    if erro.is_none() {
        avisos.extend(arquivar_fora_do_catalogo(dir, conn, &rig));
    }
    (rig, CargaRig { mtime: mtime(&p.join("rig.yaml")), erro, por_abertos }, avisos)
}

/// Pasta do arquivo das cadeiras que saíram do catálogo: `rig/arquivo/cadeiras/` (fora de `rig/cadeiras/`).
pub fn pasta_do_arquivo(dir: &Path) -> PathBuf {
    pasta(dir).join("arquivo").join("cadeiras")
}

/// Boot com o `rig.yaml` válido (débito da demanda revisor e QA separados, ADR 008: a troca do catálogo deixou
/// `revisor-QA-*` para trás): tira de `assentos` as linhas de cadeira fora do catálogo (o assento é só o lugar
/// sentado; sessões, cards e lições ficam como histórico) e move a pasta `rig/cadeiras/<c>` de cada uma para
/// `rig/arquivo/cadeiras/<c>` (com sufixo se o nome já está lá). Nunca apaga. Só no boot: nenhuma sessão viva usa
/// a pasta, e com o `rig.yaml` inválido o catálogo de reserva pode não ter cadeiras que ainda valem. Devolve os
/// avisos (eventos "rig").
fn arquivar_fora_do_catalogo(dir: &Path, conn: &Connection, rig: &Rig) -> Vec<String> {
    let no_catalogo = |nome: &str| rig.cadeira(nome).is_some();
    let mut avisos = vec![];
    let fora: Vec<String> = conn.prepare("SELECT DISTINCT cadeira FROM assentos ORDER BY cadeira")
        .and_then(|mut st| st.query_map([], |r| r.get::<_, String>(0)).map(|it| it.filter_map(|x| x.ok()).collect::<Vec<_>>()))
        .unwrap_or_default().into_iter().filter(|c| !no_catalogo(c)).collect();
    for c in &fora {
        if let Ok(n) = conn.execute("DELETE FROM assentos WHERE cadeira=?1", params![c]) {
            avisos.push(format!("cadeira {c} fora do catálogo: {n} assento(s) tirado(s) (sessões, cards e lições ficam no histórico)"));
        }
    }
    let cadeiras = pasta(dir).join("cadeiras");
    let mut pastas: Vec<String> = std::fs::read_dir(&cadeiras).map(|it| it.flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| !n.starts_with('.') && !no_catalogo(n))
        .collect()).unwrap_or_default();
    pastas.sort();
    if pastas.is_empty() {
        return avisos;
    }
    let arquivo = pasta_do_arquivo(dir);
    if std::fs::create_dir_all(&arquivo).is_err() {
        return avisos;
    }
    for n in pastas {
        let mut destino = arquivo.join(&n);
        if destino.exists() {
            destino = arquivo.join(format!("{n}-{}", db::now()));
        }
        match std::fs::rename(cadeiras.join(&n), &destino) {
            Ok(()) => avisos.push(format!("cadeira {n} fora do catálogo: pasta movida para rig/arquivo/cadeiras/{}",
                destino.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default())),
            Err(e) => avisos.push(format!("cadeira {n} fora do catálogo: não consegui mover a pasta para rig/arquivo/cadeiras ({e})")),
        }
    }
    avisos
}

/// Teto somado das camadas de `CLAUDE.md` (rig → pod → cadeira) no `--append-system-prompt` (§2).
pub const TETO_CLAUDE_MD: usize = 8 * 1024;
const AVISO_CORTE: &str = "\n\n[Maestro] O CLAUDE.md desta cadeira (rig + pod + cadeira) passou de 8 KB e foi cortado aqui.";

/// `CLAUDE.md` do rig, do pod e da cadeira, nessa ordem, lidos agora do disco (vale no próximo spawn e no
/// revive). Camada ausente ou vazia fica de fora. Acima de 8 KB corta, sem partir caractere, e fecha com
/// o aviso. Devolve o texto e se cortou; None se a cadeira não está no catálogo.
/// No modo pessoal, o rig e o pod de um rig Acme ficam de fora (nada Acme chega a um assento pessoal,
/// decisão estrutural 2); só a camada da própria cadeira entra. Com o rig por sistema cada cadeira tem um
/// assento só, no modo do rig dela, e o caso não acontece no catálogo padrão.
pub fn camadas_claude_md(dir: &Path, rig: &Rig, cadeira: &str, pessoal: bool) -> Option<(String, bool)> {
    let (r, p, c) = rig.lugar(cadeira)?;
    let base = pasta(dir);
    let com_rig_e_pod = !pessoal || r.modo == "pessoal";
    let camadas = [
        (format!("rig {}", r.nome), base.join("rigs").join(&r.nome).join("CLAUDE.md"), com_rig_e_pod),
        (format!("pod {}", p.nome), base.join("rigs").join(&r.nome).join(&p.nome).join("CLAUDE.md"), com_rig_e_pod),
        (format!("cadeira {}", c.nome), base.join("cadeiras").join(&c.nome).join("CLAUDE.md"), true),
    ];
    let mut t = String::new();
    for (de, arq, _) in camadas.into_iter().filter(|x| x.2) {
        let Ok(md) = std::fs::read_to_string(arq) else { continue };
        if md.trim().is_empty() {
            continue;
        }
        t.push_str(&format!("\n\nCLAUDE.md do {de}:\n{}", md.trim()));
    }
    if t.len() <= TETO_CLAUDE_MD {
        return Some((t, false));
    }
    let mut fim = TETO_CLAUDE_MD - AVISO_CORTE.len();
    while !t.is_char_boundary(fim) {
        fim -= 1;
    }
    t.truncate(fim);
    t.push_str(AVISO_CORTE);
    Some((t, true))
}

/// `rig/cadeiras/<c>/plugin/` quando existe: vai no `--plugin-dir` (skills da cadeira).
pub fn plugin_da_cadeira(dir: &Path, cadeira: &str) -> Option<PathBuf> {
    let p = pasta(dir).join("cadeiras").join(cadeira).join("plugin");
    p.is_dir().then_some(p)
}

/// Texto do aviso à orquestradora (um por erro novo).
pub fn aviso_de_erro(e: &RigErro) -> String {
    format!("O rig/rig.yaml está inválido ({}). O Maestro segue com o último catálogo válido até o arquivo ser corrigido; os cards continuam indo para as cadeiras desse catálogo.", e.texto())
}

impl Core {
    /// Catálogo vigente (o último válido).
    pub fn rig(&self) -> Arc<Rig> {
        self.rig.read().unwrap().clone()
    }

    pub fn rig_erro(&self) -> Option<RigErro> {
        self.rig_carga.lock().unwrap().erro.clone()
    }

    /// Erro novo do `rig.yaml`: evento "rig" com linha e coluna e uma mensagem à orquestradora.
    pub fn avisar_rig_erro(self: &Arc<Self>, e: &RigErro) {
        self.log("rig", Some(db::ORQ), None, &format!("rig.yaml inválido ({}); mantido o último catálogo válido", e.texto()));
        self.mensagem_para_orquestradora("maestro", &aviso_de_erro(e));
    }

    /// Tick de 5 s: relê o `rig.yaml` quando o mtime muda, ou a cada tick enquanto ele estiver recusado só
    /// por card aberto (o card pode ter sido arquivado ou concluído; o arquivo tem teto de 256 KB). Válido →
    /// vira o catálogo, regrava o `rig.validado.yaml` e cria as pastas que faltam. Inválido → mantém o
    /// catálogo (I9) e avisa uma vez.
    pub fn recarregar_rig(self: &Arc<Self>) {
        let p = pasta(&self.dir).join("rig.yaml");
        let agora = mtime(&p);
        {
            let mut carga = self.rig_carga.lock().unwrap();
            if carga.mtime == agora && !carga.por_abertos {
                return;
            }
            carga.mtime = agora;
        }
        let mcps = self.mcps_conhecidos();
        let mut por_abertos = false;
        let r = match std::fs::read_to_string(&p) {
            Err(_) => Err(RigErro::sem_local("rig/rig.yaml não existe")),
            Ok(texto) => {
                let abertos = cards_abertos(&self.db.lock().unwrap());
                let r = ler_e_validar(&texto, &abertos, &mcps).map(|(rig, avisos)| (rig, avisos, texto.clone()));
                por_abertos = r.is_err() && ler(&texto, &mcps).is_ok();
                r
            }
        };
        match r {
            Ok((rig, avisos, texto)) => {
                escrever(&pasta(&self.dir).join("rig.validado.yaml"), &texto).ok();
                garantir_pastas(&self.dir, &rig);
                let n = rig.cadeiras().count();
                {
                    // Troca com o banco travado: o `regravar_licoes` lê o rig dentro dessa trava.
                    let _db = self.db.lock().unwrap();
                    *self.rig.write().unwrap() = Arc::new(rig);
                }
                {
                    let mut carga = self.rig_carga.lock().unwrap();
                    carga.erro = None;
                    carga.por_abertos = false;
                }
                // Cadeira nova já nasce com o seu lessons*.md.
                crate::board::regravar_licoes(self);
                self.log("rig", Some(db::ORQ), None, &format!("rig.yaml recarregado: {n} cadeiras"));
                for a in avisos {
                    self.log("rig", Some(db::ORQ), None, &a);
                }
            }
            Err(e) => {
                let novo = {
                    let mut carga = self.rig_carga.lock().unwrap();
                    let novo = carga.erro.as_ref() != Some(&e);
                    carga.erro = Some(e.clone());
                    carga.por_abertos = por_abertos;
                    novo
                };
                if !novo {
                    // Revalidação do tick sem mudança: nada a mostrar de novo.
                    return;
                }
                self.avisar_rig_erro(&e);
            }
        }
        self.touch();
    }

    /// `rig` do Snapshot (§6): a árvore do catálogo com os assentos, a fila e a contagem de lições.
    pub fn rig_snapshot(&self) -> Value {
        let rig = self.rig();
        let erro = self.rig_erro();
        let estados: HashMap<String, Viva> = self.sessions.lock().unwrap().iter()
            .map(|(k, s)| (k.clone(), Viva {
                status: s.status.lock().unwrap().clone(),
                ociosa_desde: s.ociosa_desde.load(std::sync::atomic::Ordering::Relaxed),
            })).collect();
        let pareceres: HashMap<(String, i64, String), (i64, String)> = self.parecer_em_maos.lock().unwrap().iter()
            .map(|(k, p)| (k.clone(), (p.card, p.sid.clone()))).collect();
        let db = self.db.lock().unwrap();
        snapshot(&rig, erro.as_ref(), &db, &self.dir, &estados, &pareceres)
    }
}

/// O que o snapshot da cadeira lê da sessão em memória.
pub struct Viva {
    pub status: String,
    /// Hora do Stop que a deixou ociosa (0 = não está ociosa desde um Stop).
    pub ociosa_desde: i64,
}

/// Monta o `rig` do Snapshot. `estados` = o que está em memória de cada sessão (sid → status e ociosidade).
/// Por assento (um por cadeira e equipe sentada do rig, no modo do rig dela, mais a avulsa; a cadeira sem
/// nenhum mostra um vazio), além do
/// catálogo (§6): `equipe` (o pedido; 0 = a avulsa da orquestradora; null no vazio), `numero` (o número curto da
/// equipe no rig), `desde` (quando a sessão sentou), `em_maos_desde` (a última entrega do card em mãos a esta
/// cadeira), `ociosa_desde` (o Stop que a deixou ociosa), `reprovados` (os cards da fila que voltaram,
/// reprovados ou com "não passa", e vão na frente) e `aguardando` (os cards do lote da equipe desta cadeira que
/// esperam o predecessor passar na revisão: "#B aguarda #A"). Na revisora, a fila é a de pareceres da equipe
/// dela, sem o card que ela está revisando: esse é o card em mãos dela. Por rig, `equipes` (ADR 006): as
/// sentadas (número, pedido e título) e as que aguardam equipe, em ordem de chegada, com o `motivo` da espera
/// ("worktree" = o preparo do worktree falhou, com o `erro`; "rig" = teto do rig cheio; "total" = teto somando
/// os rigs; sem teto cheio e sem erro, nenhum). `pareceres` = (rig,
/// equipe, papel) → (card, sid de quem dá o parecer) do `parecer_em_maos`. O QA (fatia 04) é como a revisora: o
/// card em mãos é o que ele está testando, e a fila é a de testes da equipe (os cards em QA).
pub fn snapshot(rig: &Rig, erro: Option<&RigErro>, conn: &Connection, dir: &Path, estados: &HashMap<String, Viva>,
    pareceres: &HashMap<(String, i64, String), (i64, String)>) -> Value {
    let todas = crate::board::equipes(conn);
    let numero_de = |rig_nome: &str, equipe: i64| todas.iter().find(|e| e.rig == rig_nome && e.pedido == equipe).and_then(|e| e.numero);
    let assento = |cadeira: &str, rig_nome: &str, pessoal: bool, papel: &str, equipe: Option<i64>| -> Value {
        // Revisor e QA dão parecer: não pegam card em `fazendo`, e a fila é a de pareceres (ou de testes) da equipe.
        let revisor = matches!(papel, "revisor" | "qa");
        let (sid, pedido, desde): (Option<String>, Option<i64>, Option<i64>) = match equipe {
            Some(e) => conn.query_row(
                "SELECT sid, pedido, desde FROM assentos WHERE cadeira=?1 AND pessoal=?2 AND equipe=?3", params![cadeira, pessoal as i64, e],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap_or((None, None, None)),
            None => (None, None, None),
        };
        let eq = equipe.unwrap_or(0);
        let viva = sid.as_ref().and_then(|s| estados.get(s));
        let status = match (&sid, viva) {
            (None, _) => "vazia".to_string(),
            (Some(_), Some(v)) => v.status.clone(),
            (Some(_), None) => "encerrada".into(),
        };
        let ociosa_desde = viva.filter(|v| v.status == "ociosa" && v.ociosa_desde > 0).map(|v| v.ociosa_desde);
        // A revisora (e o QA) não tem card em `fazendo`: o que tem em mãos é o card do `parecer_em_maos` da equipe.
        let em_maos: Option<i64> = if revisor {
            pareceres.get(&(rig_nome.to_string(), eq, papel.to_string())).filter(|(_, s)| sid.as_deref() == Some(s.as_str())).map(|(c, _)| *c)
        } else {
            sid.as_ref().and_then(|s| crate::board::card_em_maos(conn, s))
        };
        let texto_em_maos = |c: i64| if revisor { format!("card #{c} enviado à {cadeira} para o parecer") } else { crate::board::texto_entregue(c, cadeira) };
        let em_maos_desde: Option<i64> = em_maos.zip(sid.as_ref()).and_then(|(c, s)| conn.query_row(
            "SELECT MAX(ts) FROM events WHERE kind='lote' AND sid=?1 AND text=?2",
            params![s, texto_em_maos(c)], |r| r.get(0)).ok().flatten());
        let fila: Vec<i64> = if revisor {
            crate::board::fila_do_papel(conn, rig, rig_nome, eq, papel).into_iter().filter(|c| Some(*c) != em_maos).collect()
        } else { crate::board::fila(conn, cadeira, pessoal, eq) };
        let reprovados: Vec<i64> = if revisor { vec![] } else {
            fila.iter().copied().filter(|c| crate::board::devolvido_depois_da_entrega(conn, *c)).collect()
        };
        let aguardando: Vec<Value> = if revisor { vec![] } else {
            crate::board::aguardando(conn, cadeira, pessoal, eq).into_iter().map(|(card, aguarda)| json!({ "card": card, "aguarda": aguarda })).collect()
        };
        json!({
            "pessoal": pessoal, "equipe": equipe, "numero": equipe.and_then(|e| numero_de(rig_nome, e)),
            "sid": sid, "status": status, "card_em_maos": em_maos, "pedido": pedido, "fila": fila,
            "desde": sid.as_ref().and(desde), "em_maos_desde": em_maos_desde, "ociosa_desde": ociosa_desde, "reprovados": reprovados,
            "aguardando": aguardando,
        })
    };
    let titulo = |p: i64| conn.query_row("SELECT COALESCE(title,'') FROM cards WHERE id=?1", params![p], |r| r.get::<_, String>(0)).unwrap_or_default();
    let rigs: Vec<Value> = rig.rigs.iter().map(|r| json!({
        "nome": r.nome, "modo": r.modo,
        "equipes": todas.iter().filter(|e| e.rig == r.nome).map(|e| {
            let mut v = json!({
                "numero": e.numero, "pedido": e.pedido, "titulo": titulo(e.pedido), "aguardando": e.numero.is_none(), "chegou": e.chegou,
            });
            // Quem aguarda diz por quê (a sala mostra): o worktree que falhou (com o erro); senão o teto do rig, se
            // ele está cheio; senão o total, se ele está cheio. Sem nenhum deles, nenhum motivo (não inventa teto).
            if e.numero.is_none() {
                let no_rig = todas.iter().filter(|x| x.rig == r.nome && x.numero.is_some()).count() as u32;
                let total = todas.iter().filter(|x| x.numero.is_some()).count() as u32;
                if let Some(erro) = &e.erro {
                    v["motivo"] = json!("worktree");
                    v["erro"] = json!(erro);
                } else if no_rig >= rig.equipes_por_rig {
                    v["motivo"] = json!("rig");
                } else if total >= rig.equipes_total {
                    v["motivo"] = json!("total");
                }
            }
            v
        }).collect::<Vec<_>>(),
        "pods": r.pods.iter().map(|p| json!({
            "nome": p.nome,
            "cadeiras": p.cadeiras.iter().map(|c| {
                let pessoal = r.modo == "pessoal";
                let assentos: Vec<Value> = match c.papel.as_str() {
                    "orquestradora" => vec![],
                    papel => {
                        // Um assento por equipe sentada do rig (vazio até a cadeira sentar) e os que a cadeira tem
                        // fora delas (a avulsa da orquestradora, equipe 0).
                        let mut equipes: Vec<i64> = crate::board::assentos_da_cadeira(conn, &c.nome, pessoal).into_iter().map(|(e, _)| e).collect();
                        equipes.extend(todas.iter().filter(|e| e.rig == r.nome && e.numero.is_some()).map(|e| e.pedido));
                        equipes.sort();
                        equipes.dedup();
                        if equipes.is_empty() {
                            vec![assento(&c.nome, &r.nome, pessoal, papel, None)]
                        } else {
                            equipes.into_iter().map(|e| assento(&c.nome, &r.nome, pessoal, papel, Some(e))).collect()
                        }
                    }
                };
                // A lição grava a cadeira executora: a revisora conta o que deixou passar no rig dela (o que ela lê).
                let licoes: i64 = if c.papel == "revisor" {
                    crate::board::licoes_do_assento(rig, &c.nome, pessoal).map(|(_, f)| crate::board::conta_licoes(conn, Some(f))).unwrap_or(0)
                } else { conn.query_row("SELECT count(*) FROM licoes WHERE cadeira=?1", params![c.nome], |x| x.get(0)).unwrap_or(0) };
                json!({
                    "nome": c.nome, "papel": c.papel, "descricao": c.descricao, "mcps": c.mcps, "padrao": c.padrao, "escreve": c.escreve, "teste": c.teste,
                    "tem_skills": pasta(dir).join("cadeiras").join(&c.nome).join("plugin").is_dir(),
                    "assentos": assentos, "licoes": licoes,
                })
            }).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })).collect();
    json!({ "erro": erro, "ociosidade_min": rig.ociosidade_min, "equipes_por_rig": rig.equipes_por_rig, "equipes_total": rig.equipes_total, "rigs": rigs })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::teste::PastaTeste;

    fn mcps() -> Vec<String> {
        vec!["taskdex".into(), "dados-app".into()]
    }

    /// Revisor e QA separados (ADR 008): 5 rigs e 17 cadeiras; em cada rig de trabalho, a dev escreve, o
    /// pesquisador só lê, o revisor (código) e o QA (comportamento) são dele; padrões `dev-dados` e `dev-pessoal`;
    /// MCPs por sistema, sem MCP de outro sistema; o QA não herda MCP de produção. Tetos do vigente: 5 por rig, 15
    /// no total. Ambiente de teste: `nenhum` em dados, gcp e aws (sem infra de dev/sandbox ainda), o worktree no pessoal.
    #[test]
    fn catalogo_embutido_tem_5_rigs_e_17_cadeiras_com_revisor_e_qa() {
        let (rig, avisos) = ler(RIG_EMBUTIDO, &mcps()).unwrap();
        assert!(avisos.is_empty(), "{avisos:?}");
        assert_eq!(rig.versao, 2);
        let rigs: Vec<&str> = rig.rigs.iter().map(|r| r.nome.as_str()).collect();
        assert_eq!(rigs, ["comando", "dados", "gcp", "aws", "pessoal"]);
        let nomes: Vec<&str> = rig.cadeiras().map(|(_, c)| c.nome.as_str()).collect();
        assert_eq!(nomes, ["orquestradora", "dev-dados", "pesquisador-dados", "revisor-dados", "qa-dados", "dev-gcp", "pesquisador-gcp", "revisor-gcp", "qa-gcp",
                           "dev-aws", "pesquisador-aws", "revisor-aws", "qa-aws", "dev-pessoal", "pesquisador-pessoal", "revisor-pessoal", "qa-pessoal"]);
        assert_eq!(rig.ociosidade_min, 15);
        assert_eq!((rig.equipes_por_rig, rig.equipes_total), (5, 15), "alinhado ao rig.yaml vigente");
        assert_eq!(rig.padrao(false).unwrap().nome, "dev-dados");
        assert_eq!(rig.padrao(true).unwrap().nome, "dev-pessoal");
        let escrevem: Vec<&str> = rig.cadeiras().filter(|(_, c)| c.escreve).map(|(_, c)| c.nome.as_str()).collect();
        assert_eq!(escrevem, ["dev-dados", "dev-gcp", "dev-aws", "dev-pessoal"], "só a dev escreve");
        let papel = |c: &str| rig.cadeira(c).unwrap().1.papel.clone();
        let mcps_de = |c: &str| rig.cadeira(c).unwrap().1.mcps.clone();
        let teste = |c: &str| rig.cadeira(c).unwrap().1.teste.clone();
        let l = |x: &[&str]| Some(x.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(mcps_de("dev-dados"), l(&["taskdex", "dados-app"]));
        assert_eq!((mcps_de("pesquisador-dados"), mcps_de("revisor-dados")), (l(&["dados-app"]), l(&["dados-app"])));
        for r in ["dados", "gcp", "aws", "pessoal"] {
            assert_eq!((papel(&format!("revisor-{r}")), papel(&format!("qa-{r}"))), ("revisor".to_string(), "qa".to_string()), "{r}");
            assert!(rig.cadeira(&format!("qa-{r}")).unwrap().1.env.is_empty(), "nenhuma credencial de dev/sandbox existe ainda: {r}");
        }
        for r in ["dados", "gcp", "aws"] {
            assert_eq!(mcps_de(&format!("qa-{r}")), l(&[]), "o QA não herda o MCP de produção: {r}");
            assert_eq!(teste(&format!("qa-{r}")).as_deref(), Some("nenhum"), "sem ambiente de dev/sandbox ainda: {r}");
        }
        assert_eq!(teste("qa-pessoal").as_deref(), Some("local, no worktree da equipe"));
        for r in ["gcp", "aws"] {
            assert_eq!(mcps_de(&format!("dev-{r}")), l(&["taskdex"]), "{r}");
            assert_eq!((mcps_de(&format!("pesquisador-{r}")), mcps_de(&format!("revisor-{r}"))), (l(&[]), l(&[])), "isolamento estrito: {r}");
        }
        for c in ["dev-pessoal", "pesquisador-pessoal", "revisor-pessoal", "qa-pessoal"] {
            assert_eq!(mcps_de(c), None, "rig pessoal sem lista (filtro pessoal da V2): {c}");
        }
    }

    /// Card (vps-cadeiras §9, card 3): sem `host`, a cadeira é `local` (todas as do catálogo embutido, e o
    /// campo não aparece no JSON); `host: vps` é aceito; outro valor é erro com linha; a orquestradora não vai à VPS.
    #[test]
    fn host_da_cadeira_e_local_por_padrao_e_vps_e_aceito() {
        let (rig, _) = ler(RIG_EMBUTIDO, &mcps()).unwrap();
        assert!(rig.cadeiras().all(|(_, c)| c.host == Host::Local), "sem o campo, tudo local");
        assert!(serde_json::to_string(&rig).unwrap().find("\"host\"").is_none(), "a cadeira local serializa igual a antes");
        let vps = RIG_EMBUTIDO.replacen("{ nome: pesquisador-pessoal, papel: trabalhador,", "{ nome: pesquisador-pessoal, papel: trabalhador, host: vps,", 1);
        assert_ne!(vps, RIG_EMBUTIDO);
        let (rig, _) = ler(&vps, &mcps()).unwrap();
        assert_eq!(rig.cadeira("pesquisador-pessoal").unwrap().1.host, Host::Vps);
        assert_eq!(rig.cadeira("dev-pessoal").unwrap().1.host, Host::Local, "só a cadeira marcada muda");
        let explicito = RIG_EMBUTIDO.replacen("{ nome: pesquisador-pessoal, papel: trabalhador,", "{ nome: pesquisador-pessoal, papel: trabalhador, host: local,", 1);
        assert_eq!(ler(&explicito, &mcps()).unwrap().0, ler(RIG_EMBUTIDO, &mcps()).unwrap().0, "host: local é o mesmo que sem o campo");
        let ruim = RIG_EMBUTIDO.replacen("{ nome: pesquisador-pessoal, papel: trabalhador,", "{ nome: pesquisador-pessoal, papel: trabalhador, host: nuvem,", 1);
        let e = ler(&ruim, &mcps()).unwrap_err();
        assert!(e.mensagem.contains("nuvem") && e.linha.is_some(), "{e:?}");
        let orq = RIG_EMBUTIDO.replacen("{ nome: orquestradora, papel: orquestradora }", "{ nome: orquestradora, papel: orquestradora, host: vps }", 1);
        assert_ne!(orq, RIG_EMBUTIDO);
        assert!(ler(&orq, &mcps()).unwrap_err().mensagem.contains("orquestradora roda no Mac"));
        let qa = RIG_EMBUTIDO.replacen("nome: qa-dados, papel: qa,", "nome: qa-dados, papel: qa, host: vps,", 1);
        assert_ne!(qa, RIG_EMBUTIDO);
        assert!(ler(&qa, &mcps()).unwrap_err().mensagem.contains("QA roda no Mac"), "o QA não perde o isolamento da ADR 008");
    }

    /// Revisor por rig: cada rig de trabalho tem o seu (achado pelo papel `revisor`, não pelo nome), e a cadeira sabe o
    /// revisor e o pesquisador do rig. O QA não é leitora (não recebe pesquisa) nem revisora.
    #[test]
    fn revisora_e_pesquisador_sao_do_rig_da_cadeira() {
        let rig = Rig::embutido();
        for r in ["dados", "gcp", "aws", "pessoal"] {
            assert_eq!(rig.revisora_do_rig(r).map(|c| c.nome.clone()), Some(format!("revisor-{r}")));
            assert_eq!(rig.revisora_da(&format!("dev-{r}")).map(|c| c.nome.clone()), Some(format!("revisor-{r}")));
            let leitoras: Vec<String> = rig.leitoras_do_rig(r).iter().map(|c| c.nome.clone()).collect();
            assert_eq!(leitoras, [format!("pesquisador-{r}")]);
            assert_eq!(rig.cadeiras_do_rig(r).len(), 4);
        }
        assert_eq!(rig.revisora_do_rig("comando"), None);
        assert_eq!(rig.revisora_padrao(false).map(|c| c.nome.as_str()), Some("revisor-dados"));
        assert_eq!(rig.revisora_padrao(true).map(|c| c.nome.as_str()), Some("revisor-pessoal"));
        assert_eq!(rig.rig_da("revisor-gcp").map(|r| r.modo.as_str()), Some("acme"));
    }

    /// ADR 008: rig de trabalho tem exatamente um QA (papel `qa`), e o QA não escreve. Rig sem trabalhadora (o comando)
    /// não precisa de QA.
    #[test]
    fn validacao_exige_um_qa_por_rig_de_trabalho_que_nao_escreve() {
        // Sem QA: recusado, apontando o rig.
        let sem_qa = RIG_EMBUTIDO.replacen("nome: qa-gcp, papel: qa,", "nome: qa-gcp, papel: trabalhador,", 1);
        let e = erro_de(&sem_qa);
        assert!(e.mensagem.contains("o rig gcp precisa de exatamente um QA (papel qa) para testar o comportamento dos cards dele (tem 0)"), "{e:?}");
        assert_eq!((e.linha, e.coluna), onde(&sem_qa, "gcp", 1), "{e:?}");
        // Dois QAs: recusado.
        invalido("nome: pesquisador-aws, papel: trabalhador,", "nome: pesquisador-aws, papel: qa,",
            "o rig aws precisa de exatamente um QA (papel qa) para testar o comportamento dos cards dele (tem 2)");
        // QA que escreve: recusado (só a trabalhadora escreve; o QA testa em dev/sandbox e não escreve).
        invalido("nome: qa-dados, papel: qa,", "nome: qa-dados, papel: qa, escreve: true,", "só cadeira trabalhadora escreve; tire escreve da cadeira qa-dados (papel qa)");
        // Papel qa é conhecido; o comando segue sem revisor e sem QA.
        assert!(PAPEIS.contains(&"qa"));
        assert!(ler(RIG_EMBUTIDO, &mcps()).is_ok());
    }

    /// Campos novos da cadeira: `teste` (o ambiente, ou `nenhum`) e `env` (variáveis injetadas na sessão sentada).
    /// Sem eles, a cadeira não tem ambiente declarado nem env.
    #[test]
    fn cadeira_le_teste_e_env() {
        let com_env = RIG_EMBUTIDO.replacen("nome: qa-aws, papel: qa,", "nome: qa-aws, papel: qa, env: { AWS_PROFILE: dev, AWS_REGION: us-east-1 },", 1);
        let (rig, _) = ler(&com_env, &mcps()).unwrap();
        let qa = rig.cadeira("qa-aws").unwrap().1;
        assert_eq!(qa.env.get("AWS_PROFILE").map(String::as_str), Some("dev"));
        assert_eq!(qa.env.get("AWS_REGION").map(String::as_str), Some("us-east-1"));
        let dev = rig.cadeira("dev-aws").unwrap().1;
        assert!(dev.env.is_empty() && dev.teste.is_none(), "{dev:?}");
        let e = erro_de(&RIG_EMBUTIDO.replacen("nome: qa-aws, papel: qa,", "nome: qa-aws, papel: qa, env: [AWS_PROFILE],", 1));
        assert!(e.linha.is_some(), "env é mapa: {e:?}");
    }

    #[test]
    fn mcp_desconhecido_e_aviso_nao_erro() {
        let (_, avisos) = ler(RIG_EMBUTIDO, &["taskdex".into()]).unwrap();
        assert_eq!(avisos.len(), 3, "dados-app aparece nas três cadeiras do rig dados: {avisos:?}");
        assert!(avisos[0].contains("MCP dados-app desconhecido"), "{avisos:?}");
    }

    fn erro_de(texto: &str) -> RigErro {
        ler(texto, &mcps()).unwrap_err()
    }

    #[test]
    fn yaml_quebrado_aponta_linha_e_coluna() {
        let quebrado = RIG_EMBUTIDO.replace("modo: pessoal\n", "modo: [pessoal\n");
        let e = erro_de(&quebrado);
        assert!(e.linha.is_some() && e.coluna.is_some(), "{e:?}");
        let campo = erro_de("versao: 1\nrigs: []\nextra: 1\n");
        assert!(campo.mensagem.contains("extra"), "deny_unknown_fields: {campo:?}");
        assert_eq!(campo.linha, Some(3), "{campo:?}");
    }

    /// Troca a primeira ocorrência e confere o erro (mensagem e linha do termo).
    fn invalido(de: &str, para: &str, trecho: &str) -> RigErro {
        assert!(RIG_EMBUTIDO.contains(de), "o template não tem {de}");
        let e = erro_de(&RIG_EMBUTIDO.replacen(de, para, 1));
        assert!(e.mensagem.contains(trecho), "esperava \"{trecho}\" em {e:?}");
        e
    }

    #[test]
    fn validacao_recusa_cada_regra_do_design() {
        invalido("versao: 2", "versao: 1", "versao 1");
        invalido("nome: dev-dados", "nome: dev_dados", "nome de cadeira inválido");
        invalido("nome: pesquisador-dados", "nome: dev-dados", "cadeira dev-dados repetida");
        invalido("nome: dados", "nome: comando", "rig comando repetido");
        invalido("papel: revisor", "papel: juiz", "papel \"juiz\"");
        invalido("modo: pessoal\n", "modo: casa\n", "modo \"casa\"");
        // Sai `modos`: nenhuma cadeira é compartilhada entre rigs.
        invalido("nome: revisor-dados, papel: revisor,", "nome: revisor-dados, papel: revisor, modos: [acme, pessoal],", "unknown field `modos`");
        invalido("nome: orquestradora, papel: orquestradora", "nome: orquestradora, papel: revisor", "exatamente uma orquestradora");
        invalido("nome: dev-pessoal, papel: trabalhador, escreve: true, padrao: true,", "nome: dev-pessoal, papel: trabalhador, escreve: true,",
            "o modo pessoal precisa de uma cadeira trabalhadora com padrao");
        let longo = format!("nome: {}", "a".repeat(33));
        invalido("nome: pesquisador-dados", &longo, "nome de cadeira inválido");
        // O erro de validação aponta a linha do termo; no nome repetido, a segunda ocorrência.
        let e = invalido("nome: pesquisador-dados", "nome: dev-dados", "repetida");
        assert_eq!((e.linha, e.coluna), onde(&RIG_EMBUTIDO.replacen("nome: pesquisador-dados", "nome: dev-dados", 1), "dev-dados", 2), "{e:?}");
        let e = invalido("papel: revisor", "papel: juiz", "juiz");
        assert_eq!((e.linha, e.coluna), onde(&RIG_EMBUTIDO.replacen("papel: revisor", "papel: juiz", 1), "juiz", 1), "{e:?}");
    }

    /// Fatia 08: `escreve: true` só na trabalhadora e no máximo uma por rig (a fila de escrita do rig, I10);
    /// todo rig com trabalhadora tem exatamente uma revisora; a padrão do modo escreve.
    #[test]
    fn validacao_do_rig_por_sistema() {
        // Duas cadeiras que escrevem no mesmo rig: recusado, apontando a segunda.
        let duas = RIG_EMBUTIDO.replacen("nome: pesquisador-dados, papel: trabalhador,", "nome: pesquisador-dados, papel: trabalhador, escreve: true,", 1);
        let e = erro_de(&duas);
        assert!(e.mensagem.contains("o rig dados tem 2 cadeiras com escreve: true (dev-dados, pesquisador-dados)") && e.mensagem.contains("no máximo uma por rig"), "{e:?}");
        assert_eq!((e.linha, e.coluna), onde(&duas, "pesquisador-dados", 1), "{e:?}");
        // Uma que escreve em cada rig vale (a do gcp não conta para o dados).
        assert!(ler(RIG_EMBUTIDO, &mcps()).is_ok());
        invalido("nome: revisor-dados, papel: revisor,", "nome: revisor-dados, papel: revisor, escreve: true,", "só cadeira trabalhadora escreve");
        invalido("nome: revisor-gcp, papel: revisor,", "nome: revisor-gcp, papel: trabalhador,", "o rig gcp precisa de exatamente uma revisora (papel revisor) para julgar os cards dele (tem 0)");
        invalido("nome: pesquisador-aws, papel: trabalhador,", "nome: pesquisador-aws, papel: revisor,", "o rig aws precisa de exatamente uma revisora (papel revisor) para julgar os cards dele (tem 2)");
        // A padrão cai na fila de escrita, nunca na cadeira que só lê.
        let so_le = RIG_EMBUTIDO.replacen("nome: dev-pessoal, papel: trabalhador, escreve: true, padrao: true,", "nome: dev-pessoal, papel: trabalhador, escreve: true,", 1)
            .replacen("nome: pesquisador-pessoal, papel: trabalhador,", "nome: pesquisador-pessoal, papel: trabalhador, padrao: true,", 1);
        let e = erro_de(&so_le);
        assert!(e.mensagem.contains("a cadeira padrão do modo pessoal (pesquisador-pessoal) precisa de escreve: true"), "{e:?}");
        // Rig sem trabalhadora (o comando) não precisa de revisora.
        assert!(Rig::embutido().revisora_do_rig("comando").is_none());
    }

    /// I9: nome, modo ou papel vazio vira RigErro, não trava. O `onde` com termo vazio girava para sempre
    /// quando a primeira linha começava por letra (sem o comentário do template). Roda numa thread com
    /// prazo para que uma regressão falhe em vez de pendurar a suíte.
    #[test]
    fn termo_vazio_vira_erro_sem_travar() {
        let sem_comentario: String = RIG_EMBUTIDO.lines().filter(|l| !l.starts_with('#')).map(|l| format!("{l}\n")).collect();
        let casos = vec![
            ("versao: 2\nrigs:\n  - nome: \"\"\n    modo: acme\n    pods: []\n".to_string(), "nome de rig inválido"),
            (sem_comentario.replacen("nome: comando", "nome: \"\"", 1), "nome de rig inválido"),
            (sem_comentario.replacen("papel: revisor", "papel: \"\"", 1), "papel \"\""),
            (sem_comentario.replacen("modo: pessoal\n", "modo: \"\"\n", 1), "modo \"\""),
            (sem_comentario.replacen("nome: pesquisador-dados", "nome: \"\"", 1), "nome de cadeira inválido"),
        ];
        for (texto, trecho) in casos {
            let (tx, rx) = std::sync::mpsc::channel();
            let t = texto.clone();
            std::thread::spawn(move || { let _ = tx.send(ler(&t, &mcps())); });
            let r = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or_else(|_| panic!("ler travou com:\n{texto}"));
            let e = r.unwrap_err();
            assert!(e.mensagem.contains(trecho), "esperava \"{trecho}\" em {e:?}");
        }
        assert_eq!(onde("versao: 1\n", "", 1), (None, None));
    }

    #[test]
    fn destino_aplica_i3_e_i4() {
        let rig = Rig::embutido();
        assert_eq!(rig.destino(None, false).unwrap(), "dev-dados");
        assert_eq!(rig.destino(Some(" "), true).unwrap(), "dev-pessoal");
        assert_eq!(rig.destino(Some("pesquisador-dados"), false).unwrap(), "pesquisador-dados");
        assert_eq!(rig.destino(Some("dev-gcp"), false).unwrap(), "dev-gcp");
        // I4: revisora e orquestradora nunca recebem card.
        for x in ["revisor-dados", "orquestradora"] {
            let e = rig.destino(Some(x), false).unwrap_err();
            assert!(e.contains("card só vai para cadeira trabalhadora") && e.contains("dev-dados, pesquisador-dados, dev-gcp"), "{e}");
        }
        // I3: pessoal só no rig pessoal, Acme só em rig acme.
        let e = rig.destino(Some("dev-dados"), true).unwrap_err();
        assert!(e.contains("é do modo acme") && e.contains("use uma destas: dev-pessoal, pesquisador-pessoal"), "{e}");
        let e = rig.destino(Some("dev-pessoal"), false).unwrap_err();
        assert!(e.contains("é do modo pessoal"), "{e}");
        let e = rig.destino(Some("faxineira"), false).unwrap_err();
        assert!(e.contains("não existe no rig.yaml"), "{e}");
    }

    #[test]
    fn cadeira_com_card_no_lote_aberto_nao_sai() {
        let sem_pesquisador = RIG_EMBUTIDO.replace(
            "          - { nome: pesquisador-dados, papel: trabalhador, mcps: [dados-app],\n              descricao: \"Lê e investiga a Dados; não altera nada.\" }\n", "");
        assert!(ler(&sem_pesquisador, &mcps()).is_ok(), "sem lote, tirar a cadeira vale");
        let no_lote: Vec<CardAberto> = [(7, "dev-dados"), (9, "pesquisador-dados")].iter()
            .map(|(id, c)| CardAberto { id: *id, cadeira: c.to_string(), pessoal: false, no_lote: true }).collect();
        let e = ler_e_validar(&sem_pesquisador, &no_lote, &mcps()).unwrap_err();
        assert!(e.mensagem.contains("pesquisador-dados tem o card #9 aberto (no lote aberto: #9)"), "{e:?}");
        assert!(ler_e_validar(RIG_EMBUTIDO, &no_lote, &mcps()).is_ok());
        // Virar revisora também tiraria a fila do assento.
        let virou = RIG_EMBUTIDO.replace("nome: pesquisador-dados, papel: trabalhador", "nome: pesquisador-dados, papel: revisor");
        assert!(ler_e_validar(&virou, &no_lote, &mcps()).is_err());
    }

    #[test]
    fn boot_cai_no_validado_e_depois_no_embutido() {
        let outro = RIG_EMBUTIDO.replace("ociosidade_min: 15", "ociosidade_min: 3");
        // Válido.
        let (rig, erro, _) = escolher(Some(&outro), None, &[], &mcps());
        assert_eq!((rig.ociosidade_min, erro), (3, None));
        // Inválido → validado, com o erro do rig.yaml.
        let (rig, erro, _) = escolher(Some("versao: ["), Some(&outro), &[], &mcps());
        assert_eq!(rig.ociosidade_min, 3);
        assert!(erro.unwrap().linha.is_some());
        // Ausente → validado.
        let (rig, erro, _) = escolher(None, Some(&outro), &[], &mcps());
        assert_eq!(rig.ociosidade_min, 3);
        assert!(erro.unwrap().mensagem.contains("não existe"));
        // Inválido e validado também inválido → embutido.
        let (rig, erro, _) = escolher(Some("versao: ["), Some("lixo: 1"), &[], &mcps());
        assert_eq!(rig, Rig::embutido());
        assert!(erro.is_some());
    }

    #[test]
    fn semente_cria_o_rig_e_nao_sobrescreve_nada() {
        let dir = PastaTeste::nova();
        semear(&dir);
        let p = pasta(&dir);
        assert_eq!(std::fs::read_to_string(p.join("rig.yaml")).unwrap(), RIG_EMBUTIDO);
        for c in ["dev-dados", "pesquisador-dados", "revisor-dados", "qa-dados", "dev-gcp", "pesquisador-aws", "revisor-pessoal", "qa-pessoal", "dev-pessoal"] {
            let md = std::fs::read_to_string(p.join("cadeiras").join(c).join("CLAUDE.md")).unwrap();
            assert!(md.contains(&format!("# Cadeira {c}\n")) && !md.contains('{'), "{c}: {md}");
        }
        // Templates por cargo, com o rig no texto: a dev é a líder e pede pesquisa ao pesquisador do rig.
        let dev = std::fs::read_to_string(p.join("cadeiras/dev-gcp/CLAUDE.md")).unwrap();
        assert!(dev.contains("líder do rig **gcp**") && dev.contains("cadeira pesquisador-gcp") && dev.contains("cadeira:revisor-gcp"), "{dev}");
        let rev = std::fs::read_to_string(p.join("cadeiras/revisor-aws/CLAUDE.md")).unwrap();
        assert!(rev.contains("o revisor do rig **aws**") && rev.contains("cadeira:qa-aws"), "{rev}");
        // Card: dev, pesquisador e revisor levam a regra do código de agente (60/40); a revisora não reprova por ela.
        let pesq = std::fs::read_to_string(p.join("cadeiras/pesquisador-aws/CLAUDE.md")).unwrap();
        for (c, md) in [("dev", &dev), ("pesquisador", &pesq), ("revisor", &rev)] {
            assert!(md.contains("parte natural de agente") && md.contains("meta 60/40 do Patrick") && md.contains("arquivo próprio fora de teste"), "{c}: {md}");
        }
        assert!(dev.contains("skills/<nome>/") && dev.contains("Nunca LLM onde uma regra simples resolve, nem código só para contar."), "{dev}");
        assert!(rev.contains("sozinha não reprova"), "{rev}");
        // ADR 008: o QA ganha o template dele, com o ambiente de teste do rig e o formato do parecer.
        let qa = std::fs::read_to_string(p.join("cadeiras/qa-aws/CLAUDE.md")).unwrap();
        assert!(qa.contains("o QA do rig **aws**") && qa.contains("Ambiente de teste deste rig: nenhum"), "{qa}");
        for trecho in ["Veredito:", "Ambiente:", "cenário → como testou → esperado → obtido", "caminho feliz", "regressão", "não deu para testar"] {
            assert!(qa.contains(trecho), "template do QA sem \"{trecho}\": {qa}");
        }
        let qa_pessoal = std::fs::read_to_string(p.join("cadeiras/qa-pessoal/CLAUDE.md")).unwrap();
        assert!(qa_pessoal.contains("Ambiente de teste deste rig: local, no worktree da equipe"), "{qa_pessoal}");
        // CLAUDE.md curto por rig (a camada do rig).
        for r in ["dados", "gcp", "aws", "pessoal"] {
            let md = std::fs::read_to_string(p.join("rigs").join(r).join("CLAUDE.md")).unwrap();
            assert!(md.starts_with(&format!("# Rig {r}\n")), "{r}: {md}");
        }
        assert!(!p.join("rigs/comando").exists(), "a orquestradora não lê camada de rig");
        assert!(!p.join("cadeiras/orquestradora").exists(), "a orquestradora mora em <dir>/orquestradora");
        std::fs::write(p.join("rig.yaml"), "meu").unwrap();
        std::fs::write(p.join("cadeiras/dev-dados/CLAUDE.md"), "meu cargo").unwrap();
        semear(&dir);
        assert_eq!(std::fs::read_to_string(p.join("rig.yaml")).unwrap(), "meu");
        assert_eq!(std::fs::read_to_string(p.join("cadeiras/dev-dados/CLAUDE.md")).unwrap(), "meu cargo");
        // Cadeira nova ganha o template genérico.
        let mut rig = Rig::embutido();
        rig.rigs[1].pods[0].cadeiras.push(Cadeira {
            nome: "analista".into(), papel: "trabalhador".into(), padrao: false, descricao: "Analisa.".into(), mcps: None, escreve: false,
            teste: None, env: Default::default(), host: Default::default(),
        });
        garantir_pastas(&dir, &rig);
        let md = std::fs::read_to_string(p.join("cadeiras/analista/CLAUDE.md")).unwrap();
        assert!(md.contains("Cadeira analista") && md.contains("(trabalhador). Analisa."), "{md}");
    }

    fn mensagens_do_rig(core: &Core) -> i64 {
        core.db.lock().unwrap().query_row(
            "SELECT count(*) FROM messages WHERE from_sid='maestro' AND text LIKE 'O rig/rig.yaml está inválido%'", [], |r| r.get(0)).unwrap()
    }

    /// Grava o `rig.yaml` com um mtime diferente do anterior (o tick só relê quando ele muda).
    fn gravar_rig(core: &Core, texto: &str) {
        let p = pasta(&core.dir).join("rig.yaml");
        let antes = mtime(&p);
        std::fs::write(&p, texto).unwrap();
        if mtime(&p) == antes {
            let f = std::fs::File::options().write(true).open(&p).unwrap();
            f.set_modified(antes.unwrap() + std::time::Duration::from_secs(1)).unwrap();
        }
    }

    #[test]
    fn recarga_no_tick_troca_o_catalogo_e_o_invalido_mantem_o_anterior_com_uma_mensagem_so() {
        let (core, _dir) = crate::core::teste::core_de_teste();
        assert_eq!(*core.rig(), Rig::embutido());
        core.recarregar_rig();
        assert_eq!(*core.rig(), Rig::embutido(), "sem mudança de mtime, nada muda");
        // Válido: vira o catálogo e o validado.
        let valido = RIG_EMBUTIDO.replace("ociosidade_min: 15", "ociosidade_min: 4");
        gravar_rig(&core, &valido);
        core.recarregar_rig();
        assert_eq!(core.rig().ociosidade_min, 4);
        assert_eq!(std::fs::read_to_string(pasta(&core.dir).join("rig.validado.yaml")).unwrap(), valido);
        // Inválido: o catálogo anterior continua, o Snapshot traz o erro com linha e coluna.
        gravar_rig(&core, &valido.replace("modo: pessoal\n", "modo: [pessoal\n"));
        core.recarregar_rig();
        assert_eq!(core.rig().ociosidade_min, 4, "I9: mantém o último válido");
        let snap = core.snapshot();
        assert!(snap["rig_erro"]["linha"].is_u64() && snap["rig_erro"]["coluna"].is_u64(), "{}", snap["rig_erro"]);
        assert_eq!(snap["rig"]["erro"], snap["rig_erro"]);
        assert_eq!(snap["rig"]["ociosidade_min"], 4);
        assert_eq!(mensagens_do_rig(&core), 1);
        let ev: i64 = core.db.lock().unwrap().query_row(
            "SELECT count(*) FROM events WHERE kind='rig' AND text LIKE 'rig.yaml inválido (linha %'", [], |r| r.get(0)).unwrap();
        assert_eq!(ev, 1);
        // O mesmo erro salvo de novo, ou os ticks seguintes, não repetem a mensagem.
        core.recarregar_rig();
        gravar_rig(&core, &valido.replace("modo: pessoal\n", "modo: [pessoal\n"));
        core.recarregar_rig();
        assert_eq!(mensagens_do_rig(&core), 1, "uma mensagem só");
        // Consertado: o erro some; e uma cadeira nova ganha pasta com CLAUDE.md.
        let com_nova = valido.replace(
            "          - { nome: revisor-dados,",
            "          - { nome: analista, papel: trabalhador, descricao: \"Analisa.\" }\n          - { nome: revisor-dados,");
        gravar_rig(&core, &com_nova);
        core.recarregar_rig();
        assert!(core.snapshot()["rig_erro"].is_null());
        assert!(core.rig().cadeira("analista").is_some());
        assert!(pasta(&core.dir).join("cadeiras/analista/CLAUDE.md").is_file());
        assert!(std::fs::read_to_string(pasta(&core.dir).join("cadeiras/analista/lessons.md")).unwrap().starts_with("# Lições da cadeira analista"),
            "a cadeira nova já nasce com o seu lessons.md");
        crate::core::teste::encerrar(&core);
    }

    #[test]
    fn recarga_recusa_tirar_cadeira_com_card_no_lote_aberto() {
        let (core, _dir) = crate::core::teste::core_de_teste();
        {
            let mut db = core.db.lock().unwrap();
            let p = crate::board::criar_pedido(&db, &crate::board::NovoPedido {
                titulo: "P", descricao: "d", pasta: None, taskdex_url: None, pessoal: false, origem: "chat", origem_ref: None, por: "orq",
            }, "/h").unwrap();
            let c = crate::board::criar_filho(&db, &core.rig(), p, "C", "d", "c", None, Some("pesquisador-dados"), "orq", "/h").unwrap();
            crate::board::reservar_lote(&mut db, &core.rig(), &[c.id]).unwrap();
        }
        let sem = RIG_EMBUTIDO.replace(
            "          - { nome: pesquisador-dados, papel: trabalhador, mcps: [dados-app],\n              descricao: \"Lê e investiga a Dados; não altera nada.\" }\n", "");
        gravar_rig(&core, &sem);
        core.recarregar_rig();
        assert!(core.rig().cadeira("pesquisador-dados").is_some(), "o catálogo anterior continua");
        let e = core.rig_erro().unwrap();
        assert!(e.mensagem.contains("no lote aberto"), "{e:?}");
        crate::core::teste::encerrar(&core);
    }

    /// G1: card aberto fora do lote também segura a cadeira; senão ele fica preso para sempre (nada muda a
    /// cadeira de um card e o `reservar_lote` o recusa).
    #[test]
    fn recarga_recusa_tirar_cadeira_com_card_aberto_fora_do_lote() {
        let (core, _dir) = crate::core::teste::core_de_teste();
        let id = {
            let db = core.db.lock().unwrap();
            let p = crate::board::criar_pedido(&db, &crate::board::NovoPedido {
                titulo: "P", descricao: "d", pasta: None, taskdex_url: None, pessoal: false, origem: "chat", origem_ref: None, por: "orq",
            }, "/h").unwrap();
            crate::board::criar_filho(&db, &core.rig(), p, "C", "d", "c", None, Some("pesquisador-dados"), "orq", "/h").unwrap().id
        };
        let renomeado = RIG_EMBUTIDO.replace("nome: pesquisador-dados", "nome: investigador");
        gravar_rig(&core, &renomeado);
        core.recarregar_rig();
        assert!(core.rig().cadeira("pesquisador-dados").is_some(), "o catálogo anterior continua");
        let e = core.rig_erro().expect("rig_erro");
        assert!(e.mensagem.contains(&format!("cadeira pesquisador-dados tem o card #{id} aberto")) && e.mensagem.contains("arquive ou conclua"), "{e:?}");
        // Arquivado ou feito não segura mais a cadeira.
        core.db.lock().unwrap().execute("UPDATE cards SET arquivado='arquivado' WHERE id=?1", params![id]).unwrap();
        gravar_rig(&core, &renomeado);
        core.recarregar_rig();
        assert!(core.rig_erro().is_none(), "{:?}", core.rig_erro());
        assert!(core.rig().cadeira("investigador").is_some());
        crate::core::teste::encerrar(&core);
    }

    /// A recusa por card aberto não depende do arquivo: arquivado o card, o próximo tick aplica o
    /// `rig.yaml` que já estava no disco e limpa o `rig_erro`, sem o Patrick salvar o arquivo de novo.
    #[test]
    fn recusa_por_card_aberto_passa_no_tick_seguinte_ao_arquivar_sem_regravar() {
        let (core, _dir) = crate::core::teste::core_de_teste();
        let id = {
            let db = core.db.lock().unwrap();
            let p = crate::board::criar_pedido(&db, &crate::board::NovoPedido {
                titulo: "P", descricao: "d", pasta: None, taskdex_url: None, pessoal: false, origem: "chat", origem_ref: None, por: "orq",
            }, "/h").unwrap();
            crate::board::criar_filho(&db, &core.rig(), p, "C", "d", "c", None, Some("pesquisador-dados"), "orq", "/h").unwrap().id
        };
        gravar_rig(&core, &RIG_EMBUTIDO.replace("nome: pesquisador-dados", "nome: investigador"));
        core.recarregar_rig();
        assert!(core.rig_erro().is_some_and(|e| e.mensagem.contains("arquive ou conclua")), "{:?}", core.rig_erro());
        core.recarregar_rig();
        assert!(core.rig_erro().is_some(), "com o card aberto segue recusado");
        let avisos = || core.db.lock().unwrap().query_row(
            "SELECT count(*) FROM messages WHERE text LIKE 'O rig/rig.yaml está inválido%'", [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(avisos(), 1, "o aviso à orquestradora sai uma vez só");
        core.db.lock().unwrap().execute("UPDATE cards SET arquivado='arquivado' WHERE id=?1", params![id]).unwrap();
        core.recarregar_rig();
        assert!(core.rig_erro().is_none(), "{:?}", core.rig_erro());
        assert!(core.rig().cadeira("investigador").is_some() && core.rig().cadeira("pesquisador-dados").is_none());
        crate::core::teste::encerrar(&core);
    }

    #[test]
    fn nome_repetido_so_por_caixa_e_erro() {
        let e = invalido("nome: pesquisador-dados", "nome: Dev-Dados", "cadeira Dev-Dados repetida");
        assert_eq!((e.linha, e.coluna), onde(&RIG_EMBUTIDO.replacen("nome: pesquisador-dados", "nome: Dev-Dados", 1), "Dev-Dados", 1), "{e:?}");
        invalido("nome: dados", "nome: Comando", "rig Comando repetido");
        let dois_pods = RIG_EMBUTIDO.replacen("    pods: [{ nome: principal,", "    pods: [{ nome: principal, cadeiras: [] }, { nome: Principal,", 1);
        let e = erro_de(&dois_pods);
        assert!(e.mensagem.contains("pod Principal repetido"), "{e:?}");
    }

    /// G4: a semente só cria pastas do catálogo vigente; o template embutido só entra sem `rig/` nenhum.
    #[test]
    fn boot_nao_recria_pasta_de_cadeira_renomeada() {
        let dir = PastaTeste::nova();
        let conn = db::open(&dir);
        carregar_no_boot(&dir, &conn, &mcps());
        let p = pasta(&dir);
        std::fs::write(p.join("rig.yaml"), RIG_EMBUTIDO.replace("nome: pesquisador-dados", "nome: investigador")).unwrap();
        std::fs::remove_dir_all(p.join("cadeiras/pesquisador-dados")).unwrap();
        let (rig, carga, _) = carregar_no_boot(&dir, &conn, &mcps());
        assert!(carga.erro.is_none() && rig.cadeira("investigador").is_some(), "{:?}", carga.erro);
        assert!(!p.join("cadeiras/pesquisador-dados").exists(), "a pasta da cadeira que saiu não volta");
        assert!(p.join("cadeiras/investigador/CLAUDE.md").is_file());
    }

    /// Débito da demanda revisor e QA separados (ADR 008): depois da troca do catálogo, o boot com o `rig.yaml`
    /// válido tira os assentos de cadeira fora do catálogo (as sessões, os cards e as lições ficam) e move a
    /// pasta dela para `rig/arquivo/cadeiras/` (nunca apaga). Com o `rig.yaml` inválido (o boot cai no validado
    /// ou no embutido), nada é tocado: a cadeira pode só estar fora do catálogo de reserva.
    #[test]
    fn boot_arquiva_pasta_e_tira_assento_de_cadeira_fora_do_catalogo() {
        let dir = PastaTeste::nova();
        let conn = db::open(&dir);
        carregar_no_boot(&dir, &conn, &mcps());
        let p = pasta(&dir);
        let velha = p.join("cadeiras/revisor-QA-dados");
        std::fs::create_dir_all(velha.join("plugin")).unwrap();
        std::fs::write(velha.join("lessons.md"), "lição antiga").unwrap();
        conn.execute_batch(
            "INSERT INTO assentos(cadeira,pessoal,equipe,sid,pedido,pasta,desde) VALUES
                ('revisor-QA-dados',0,7,'s-velha',7,'/x',1), ('revisor-dados',0,7,'s-nova',7,'/x',1);
             INSERT INTO sessions(id,task_id,name,role,status,created_at,cadeira) VALUES
                ('s-velha','orquestradora','revisor-QA-dados','revisor','encerrada',1,'revisor-QA-dados');
             INSERT INTO licoes(ts,origem,peso,texto,cadeira) VALUES (1,'parecer','normal','deixou passar','revisor-QA-dados');").unwrap();
        // rig.yaml inválido: o boot cai no validado e não mexe em nada.
        std::fs::write(p.join("rig.yaml"), "isto: [não é yaml válido").unwrap();
        let (_, carga, _) = carregar_no_boot(&dir, &conn, &mcps());
        assert!(carga.erro.is_some());
        let assentos = |c: &str| conn.query_row("SELECT count(*) FROM assentos WHERE cadeira=?1", params![c], |r| r.get::<_, i64>(0)).unwrap();
        assert!(velha.is_dir() && assentos("revisor-QA-dados") == 1, "com o rig.yaml inválido nada muda");
        std::fs::write(p.join("rig.yaml"), RIG_EMBUTIDO).unwrap();
        let (_, carga, avisos) = carregar_no_boot(&dir, &conn, &mcps());
        assert!(carga.erro.is_none(), "{:?}", carga.erro);
        assert_eq!((assentos("revisor-QA-dados"), assentos("revisor-dados")), (0, 1), "só o assento fora do catálogo sai");
        assert!(!velha.exists(), "a pasta saiu de rig/cadeiras");
        let arquivada = p.join("arquivo/cadeiras/revisor-QA-dados");
        assert_eq!(std::fs::read_to_string(arquivada.join("lessons.md")).unwrap(), "lição antiga", "movida, não apagada");
        assert!(arquivada.join("plugin").is_dir());
        assert!(avisos.iter().any(|a| a.contains("revisor-QA-dados") && a.contains("arquivo/cadeiras")), "{avisos:?}");
        let fica = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(fica("SELECT count(*) FROM sessions WHERE cadeira='revisor-QA-dados'"), 1, "o histórico da sessão fica");
        assert_eq!(fica("SELECT count(*) FROM licoes WHERE cadeira='revisor-QA-dados'"), 1, "a lição fica");
        assert!(p.join("cadeiras/revisor-dados").is_dir() && p.join("cadeiras/qa-dados").is_dir());
        // A mesma pasta de novo (o instalador rodou outra vez): vai ao arquivo com outro nome, sem sobrescrever.
        std::fs::create_dir_all(&velha).unwrap();
        let (_, _, avisos) = carregar_no_boot(&dir, &conn, &mcps());
        assert!(!velha.exists() && arquivada.join("lessons.md").is_file(), "{avisos:?}");
        let n = std::fs::read_dir(p.join("arquivo/cadeiras")).unwrap().filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("revisor-QA-dados")).count();
        assert_eq!(n, 2);
        // Sem nada fora do catálogo, nenhum aviso.
        let (_, _, avisos) = carregar_no_boot(&dir, &conn, &mcps());
        assert!(avisos.iter().all(|a| !a.contains("arquivo/cadeiras")), "{avisos:?}");
    }

    /// G5: rig.yaml acima do teto não é lido; fica o último catálogo válido.
    #[test]
    fn rig_yaml_grande_demais_e_erro_e_mantem_o_catalogo() {
        let (core, _dir) = crate::core::teste::core_de_teste();
        let mut grande = RIG_EMBUTIDO.replace("ociosidade_min: 15", "ociosidade_min: 9");
        while grande.len() < 300 * 1024 {
            grande.push_str("# preenchimento do teste de teto de tamanho do rig.yaml\n");
        }
        assert!(ler(&grande, &mcps()).is_err(), "o teto vale também no ler");
        gravar_rig(&core, &grande);
        core.recarregar_rig();
        assert_eq!(core.rig().ociosidade_min, 15, "mantém o último válido");
        let e = core.rig_erro().expect("rig_erro");
        assert!(e.mensagem.contains("rig.yaml grande demais"), "{e:?}");
        crate::core::teste::encerrar(&core);
    }

    /// E1: um `regravar_licoes` que esperava o banco quando a recarga trocou o catálogo grava com o rig
    /// vigente (lido dentro da trava do banco), nunca com o antigo: a cadeira que passou para o modo
    /// Acme não fica com a lição pessoal no `lessons.md`.
    #[test]
    fn regravar_licoes_concorrente_usa_o_rig_vigente_e_nao_o_que_leu_antes_da_trava() {
        let (core, _dir) = crate::core::teste::core_de_teste();
        {
            let db = core.db.lock().unwrap();
            let p = crate::board::criar_pedido(&db, &crate::board::NovoPedido {
                titulo: "P", descricao: "d", pasta: None, taskdex_url: None, pessoal: true, origem: "chat", origem_ref: None, por: "orq",
            }, "/h").unwrap();
            let c = crate::board::criar_filho(&db, &core.rig(), p, "C", "d", "c", None, Some("dev-pessoal"), "orq", "/h").unwrap().id;
            db.execute("INSERT INTO licoes(ts,origem,peso,card_id,texto,origem_ref,cadeira) VALUES(1,'reprovacao','alto',?1,'PESSOAL-SEGREDO da farmácia','nota:1','dev-pessoal')", params![c]).unwrap();
        }
        // `dev-pessoal` passa para o rig dados (acme); a padrão pessoal vira `casa`.
        let yaml = RIG_EMBUTIDO
            .replace("descricao: \"Lê a prova das entregas do rig dados e escreve o parecer.\" }",
                     "descricao: \"Lê a prova das entregas do rig dados e escreve o parecer.\" }\n          - { nome: dev-pessoal, papel: trabalhador }")
            .replace("- { nome: dev-pessoal, papel: trabalhador, escreve: true, padrao: true,", "- { nome: casa, papel: trabalhador, escreve: true, padrao: true,");
        let (novo, _) = ler(&yaml, &[]).unwrap();
        // O gravador concorrente chega com o banco travado (por outro gravador) e o catálogo ainda antigo.
        let trava = core.db.lock().unwrap();
        let c2 = core.clone();
        let t = std::thread::spawn(move || crate::board::regravar_licoes(&c2));
        std::thread::sleep(std::time::Duration::from_millis(300));
        *core.rig.write().unwrap() = Arc::new(novo.clone());
        drop(trava);
        t.join().unwrap();
        let arq = crate::board::caminho_das_licoes(&core.dir, &novo, "dev-pessoal", false).unwrap();
        let md = std::fs::read_to_string(&arq).unwrap_or_default();
        assert!(md.starts_with("# Lições da cadeira dev-pessoal") && !md.contains("PESSOAL"), "lição pessoal no arquivo Acme: {md}");
        crate::core::teste::encerrar(&core);
    }

    #[test]
    fn snapshot_mostra_a_arvore_com_assentos_fila_e_licoes() {
        let (core, _dir) = crate::core::teste::core_de_teste();
        let p = {
            let mut db = core.db.lock().unwrap();
            let p = crate::board::criar_pedido(&db, &crate::board::NovoPedido {
                titulo: "P", descricao: "d", pasta: None, taskdex_url: None, pessoal: false, origem: "chat", origem_ref: None, por: "orq",
            }, "/h").unwrap();
            let a = crate::board::criar_filho(&db, &core.rig(), p, "A", "d", "c", None, None, "orq", "/h").unwrap().id;
            let b = crate::board::criar_filho(&db, &core.rig(), p, "B", "d", "c", None, None, "orq", "/h").unwrap().id;
            crate::board::reservar_lote(&mut db, &core.rig(), &[a, b]).unwrap();
            crate::board::alocar_equipes(&db, &core.rig(), &|_, _, _| false);
            db.execute("INSERT INTO licoes(ts,origem,peso,card_id,texto,origem_ref,cadeira) VALUES(1,'parecer','normal',?1,'x','nota:1','dev-dados')", params![a]).unwrap();
            p
        };
        let rig = &core.snapshot()["rig"];
        assert!(rig["erro"].is_null());
        let rigs: Vec<&str> = rig["rigs"].as_array().unwrap().iter().map(|r| r["nome"].as_str().unwrap()).collect();
        assert_eq!(rigs, ["comando", "dados", "gcp", "aws", "pessoal"]);
        let cadeira = |r: usize, n: usize| rig["rigs"][r]["pods"][0]["cadeiras"][n].clone();
        assert_eq!(cadeira(0, 0)["assentos"], json!([]), "a orquestradora não tem assento");
        let dev = cadeira(1, 0);
        assert_eq!((dev["nome"].as_str(), dev["padrao"].as_bool(), dev["licoes"].as_i64()), (Some("dev-dados"), Some(true), Some(1)));
        assert_eq!(dev["mcps"], json!(["taskdex", "dados-app"]));
        assert_eq!(dev["tem_skills"], json!(false));
        let assento = &dev["assentos"][0];
        assert_eq!((assento["pessoal"].as_bool(), assento["status"].as_str()), (Some(false), Some("vazia")));
        assert_eq!(assento["fila"].as_array().unwrap().len(), 2);
        // Fatia 14: o assento é da equipe 1 do pedido, e o rig lista as equipes.
        assert_eq!((assento["equipe"].as_i64(), assento["numero"].as_i64()), (Some(p), Some(1)));
        assert_eq!(rig["rigs"][1]["equipes"], json!([{ "numero": 1, "pedido": p, "titulo": "P", "aguardando": false, "chegou": rig["rigs"][1]["equipes"][0]["chegou"] }]));
        assert_eq!(rig["rigs"][2]["equipes"], json!([]), "o gcp não tem equipe");
        assert_eq!((rig["equipes_por_rig"].as_i64(), rig["equipes_total"].as_i64()), (Some(5), Some(15)));
        assert_eq!((dev["escreve"].as_bool(), cadeira(1, 1)["escreve"].as_bool()), (Some(true), Some(false)));
        let rev = cadeira(1, 2);
        let modos: Vec<bool> = rev["assentos"].as_array().unwrap().iter().map(|a| a["pessoal"].as_bool().unwrap()).collect();
        assert_eq!(modos, [false], "um assento por cadeira, no modo do rig");
        let rev_pessoal = cadeira(4, 2);
        assert_eq!((rev_pessoal["nome"].as_str(), rev_pessoal["assentos"][0]["pessoal"].as_bool()), (Some("revisor-pessoal"), Some(true)));
        // ADR 008: o QA de cada rig tem o assento dele na equipe, como o revisor, e o ambiente de teste vai junto.
        for (r, nome, teste) in [(1, "qa-dados", "nenhum"), (2, "qa-gcp", "nenhum"), (3, "qa-aws", "nenhum"), (4, "qa-pessoal", "local, no worktree da equipe")] {
            let qa = cadeira(r, 3);
            assert_eq!((qa["nome"].as_str(), qa["papel"].as_str(), qa["teste"].as_str()), (Some(nome), Some("qa"), Some(teste)), "{qa}");
            assert!(qa.get("env").is_none(), "o env (credencial) não vai à tela: {qa}");
        }
        let qa = cadeira(1, 3);
        assert_eq!((qa["assentos"][0]["equipe"].as_i64(), qa["assentos"][0]["numero"].as_i64(), qa["assentos"][0]["status"].as_str()), (Some(p), Some(1), Some("vazia")));
        assert_eq!(assento["aguardando"], json!([]));
        crate::core::teste::encerrar(&core);
    }

    /// Fatia 16: quem aguarda equipe diz o motivo (teto do rig ou total); as sentadas não têm `motivo`.
    #[test]
    fn snapshot_diz_o_motivo_de_quem_aguarda_equipe() {
        let (core, _dir) = crate::core::teste::core_de_teste();
        crate::core::teste::tetos_3_6(&core);
        {
            let db = core.db.lock().unwrap();
            for (rig, pedido, numero, chegou) in [("dados", 1, Some(1), 10), ("dados", 2, Some(2), 11), ("dados", 3, Some(3), 12),
                ("dados", 4, None, 20), ("gcp", 5, Some(1), 13), ("gcp", 6, Some(2), 14), ("aws", 7, Some(1), 15), ("gcp", 8, None, 21)] {
                db.execute("INSERT INTO equipes(rig, pedido, numero, chegou) VALUES(?1, ?2, ?3, ?4)", params![rig, pedido, numero, chegou]).unwrap();
            }
        }
        let rig = &core.snapshot()["rig"];
        let motivos = |i: usize| rig["rigs"][i]["equipes"].as_array().unwrap().iter()
            .map(|e| (e["pedido"].as_i64().unwrap(), e["motivo"].as_str().map(String::from))).collect::<Vec<_>>();
        assert_eq!(motivos(1), [(1, None), (2, None), (3, None), (4, Some("rig".into()))], "o dados está no teto dele (3)");
        assert_eq!(motivos(2), [(5, None), (6, None), (8, Some("total".into()))], "o gcp tem vaga: o que segura é o total (6)");
        crate::core::teste::encerrar(&core);
    }

    /// Quem voltou a aguardar porque o worktree falhou diz isso, com o erro, e não um teto que não está cheio
    /// (achado A5 da revisão da integração); sem teto cheio e sem erro, não inventa motivo.
    #[test]
    fn snapshot_diz_o_worktree_de_quem_aguarda_por_falha_e_nao_inventa_teto() {
        let (core, _dir) = crate::core::teste::core_de_teste();
        {
            let db = core.db.lock().unwrap();
            db.execute("INSERT INTO equipes(rig, pedido, numero, chegou, erro_worktree, erro_em) VALUES('dados', 1, NULL, 10, 'worktree não preparado: x', 11)", []).unwrap();
            db.execute("INSERT INTO equipes(rig, pedido, numero, chegou) VALUES('gcp', 2, NULL, 12)", []).unwrap();
        }
        let rig = &core.snapshot()["rig"];
        let dados = &rig["rigs"][1]["equipes"][0];
        assert_eq!((dados["motivo"].as_str(), dados["erro"].as_str()), (Some("worktree"), Some("worktree não preparado: x")), "{dados}");
        let gcp = &rig["rigs"][2]["equipes"][0];
        assert!(gcp.get("motivo").is_none() && gcp.get("erro").is_none(), "nenhum teto cheio: {gcp}");
        crate::core::teste::encerrar(&core);
    }

    /// Contrato do snapshot real com a sala (src/mapaRegras.ts), achado A6 da revisão da integração: o
    /// `rig::snapshot` de um banco montado pelo motor (dados com 3 equipes e o 4º aguardando pelo teto do rig, gcp
    /// com uma equipe e outra aguardando pelo worktree que falhou, aws e pessoal sem equipe) tem de bater com
    /// `tests/fixtures/snapshot-real.json`, que o `npm test` passa pelas regras da sala. Mudou o Rust de
    /// propósito? Regere com `MAESTRO_ATUALIZAR_FIXTURES=1 cargo test snapshot_real_bate` e rode o `npm test`. Se o arquivo não existe, o teste o cria.
    #[test]
    fn snapshot_real_bate_com_a_fixture_do_contrato_da_sala() {
        const AGORA: i64 = 1_794_495_600_000;
        let pasta = PastaTeste::nova();
        let mut conn = db::open(&pasta);
        let rig = Rig::embutido_3_6();
        let novo = |conn: &Connection, titulo: &str, cadeira: &str| -> (i64, i64) {
            let p = crate::board::criar_pedido(conn, &crate::board::NovoPedido {
                titulo, descricao: "d", pasta: None, taskdex_url: None, pessoal: false, origem: "chat", origem_ref: None, por: "orq",
            }, "/h").unwrap();
            (p, crate::board::criar_filho(conn, &rig, p, &format!("card de {titulo}"), "d", "c", None, Some(cadeira), "orq", "/h").unwrap().id)
        };
        let mut cards = Vec::new();
        for (titulo, cadeira) in [("Barragem de outliers", "dev-dados"), ("Repontar tabela", "dev-dados"), ("Frescor da tabela", "dev-dados"),
            ("Notebook despesa", "dev-dados"), ("Scheduled query falhando", "dev-gcp"), ("Repo sem worktree", "dev-gcp")] {
            cards.push(novo(&conn, titulo, cadeira));
        }
        crate::board::reservar_lote(&mut conn, &rig, &cards.iter().map(|x| x.1).collect::<Vec<_>>()).unwrap();
        crate::board::alocar_equipes(&conn, &rig, &|_, _, _| false);
        let (p_wt, _) = cards[5];
        conn.execute("UPDATE equipes SET numero=NULL, subiu=NULL, erro_worktree='worktree não preparado: a pasta já existe', erro_em=?1 WHERE pedido=?2",
            params![AGORA, p_wt]).unwrap();
        for (i, (p, _)) in cards.iter().enumerate() {
            conn.execute("UPDATE equipes SET chegou=?1, subiu=?1 WHERE pedido=?2", params![AGORA - (10 - i as i64) * 60_000, p]).unwrap();
        }
        // A equipe 1 da dados sentada: a dev com o card em mãos, a revisora ainda vazia.
        let (p1, c1) = cards[0];
        conn.execute("INSERT INTO assentos(cadeira,pessoal,equipe,sid,pedido,pasta,desde) VALUES('dev-dados',0,?1,'s-dn1',?1,'/h',?2)", params![p1, AGORA - 600_000]).unwrap();
        conn.execute("UPDATE cards SET status='fazendo', assignee='s-dn1' WHERE id=?1", params![c1]).unwrap();
        let snap = snapshot(&rig, None, &conn, &pasta, &HashMap::new(), &HashMap::new());
        let cards_snap: Vec<Value> = conn.prepare("SELECT id, tipo, pai_id, COALESCE(title,''), status, COALESCE(pessoal,0) FROM cards WHERE tipo IN ('pedido','card') ORDER BY id").unwrap()
            .query_map([], |r| Ok(json!({ "id": r.get::<_, i64>(0)?, "tipo": r.get::<_, String>(1)?, "pai_id": r.get::<_, Option<i64>>(2)?,
                "title": r.get::<_, String>(3)?, "status": r.get::<_, String>(4)?, "pessoal": r.get::<_, i64>(5)? })))
            .unwrap().filter_map(|x| x.ok()).collect();
        let atual = serde_json::to_string_pretty(&json!({ "agora": AGORA, "rig": snap, "cards": cards_snap })).unwrap() + "\n";
        let arq = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/snapshot-real.json");
        if std::env::var("MAESTRO_ATUALIZAR_FIXTURES").is_ok() || !arq.exists() {
            std::fs::create_dir_all(arq.parent().unwrap()).unwrap();
            std::fs::write(&arq, &atual).unwrap();
        }
        let versionada = std::fs::read_to_string(&arq).unwrap_or_default();
        assert!(versionada == atual,
            "o snapshot real mudou e a fixture da sala não: regere com MAESTRO_ATUALIZAR_FIXTURES=1 e rode o npm test.\n{atual}");
    }

    /// O contador de lições da revisor-dados é o que ela lê (o que deixou passar), não as lições gravadas com a
    /// cadeira dela (a lição leva a cadeira executora): é a `versao` que refaz o painel lessons.md.
    #[test]
    fn snapshot_conta_para_a_revisora_o_que_ela_deixou_passar() {
        let (core, _dir) = crate::core::teste::core_de_teste();
        {
            let mut db = core.db.lock().unwrap();
            let p = crate::board::criar_pedido(&db, &crate::board::NovoPedido {
                titulo: "P", descricao: "d", pasta: None, taskdex_url: None, pessoal: false, origem: "chat", origem_ref: None, por: "orq",
            }, "/h").unwrap();
            let a = crate::board::criar_filho(&db, &core.rig(), p, "A", "d", "c", None, None, "orq", "/h").unwrap().id;
            crate::board::reservar_lote(&mut db, &core.rig(), &[a]).unwrap();
            db.execute("INSERT INTO sessions(id,task_id,name,role,cadeira) VALUES('rev',?1,'revisor-dados','revisor','revisor-dados')", params![db::ORQ]).unwrap();
            db.execute("UPDATE cards SET status='revisao', assignee='trab' WHERE id=?1", params![a]).unwrap();
            db.execute("INSERT INTO card_notes(card_id,ts,sid,kind,text) VALUES(?1,1,'trab','entrega','fiz')", params![a]).unwrap();
            db.execute("INSERT INTO card_notes(card_id,ts,sid,kind,text) VALUES(?1,2,'rev','parecer_passa','conferi')", params![a]).unwrap();
            crate::board::reprovar_tx(&mut db, a, "faltou o teste de borda do arquivo vazio", "insistir").unwrap();
        }
        let rig = &core.snapshot()["rig"];
        let cadeira = |n: usize| rig["rigs"][1]["pods"][0]["cadeiras"][n].clone();
        assert_eq!(cadeira(0)["licoes"].as_i64(), Some(1), "dev-dados: a lição do card que ela fez");
        assert_eq!((cadeira(2)["nome"].as_str(), cadeira(2)["licoes"].as_i64()), (Some("revisor-dados"), Some(1)), "o que ela deixou passar");
        crate::core::teste::encerrar(&core);
    }

    /// Mapa (fatia 10): o card que a revisora está revisando é o card em mãos dela (balão "parecer #N"), com a
    /// hora em que chegou a ela, e não entra no contador da fila de pareceres.
    #[test]
    fn snapshot_da_revisora_mostra_o_parecer_em_maos_fora_da_fila() {
        let (core, _dir) = crate::core::teste::core_de_teste();
        let (a, b) = {
            let mut db = core.db.lock().unwrap();
            let p = crate::board::criar_pedido(&db, &crate::board::NovoPedido {
                titulo: "P", descricao: "d", pasta: None, taskdex_url: None, pessoal: false, origem: "chat", origem_ref: None, por: "orq",
            }, "/h").unwrap();
            let f = |t: &str| crate::board::criar_filho(&db, &core.rig(), p, t, "d", "c", None, None, "orq", "/h").unwrap().id;
            let (a, b) = (f("A"), f("B"));
            crate::board::reservar_lote(&mut db, &core.rig(), &[a, b]).unwrap();
            db.execute("INSERT INTO assentos(cadeira,pessoal,equipe,sid,pedido,pasta,desde) VALUES('revisor-dados',0,?1,'rev',?1,'/h',1000)", params![p]).unwrap();
            for (c, ts) in [(a, 1), (b, 2)] {
                db.execute("UPDATE cards SET status='revisao', assignee='trab' WHERE id=?1", params![c]).unwrap();
                db.execute("INSERT INTO card_notes(card_id,ts,sid,kind,text) VALUES(?1,?2,'trab','entrega','fiz')", params![c, ts]).unwrap();
            }
            db.execute("INSERT INTO events(ts,kind,task_id,sid,text) VALUES(4000,'lote','t','rev',?1)",
                params![format!("card #{a} enviado à revisor-dados para o parecer")]).unwrap();
            (a, b)
        };
        let entrega: i64 = core.db.lock().unwrap().query_row("SELECT id FROM card_notes WHERE card_id=?1", params![a], |r| r.get(0)).unwrap();
        let eq = db::lotes_abertos(&core.db.lock().unwrap())[0];
        core.parecer_em_maos.lock().unwrap().insert(("dados".into(), eq, "revisor".into()), crate::board::ParecerEmMaos::novo(a, entrega, "rev".into(), 0, vec![]));
        let rig = &core.snapshot()["rig"];
        let rev = &rig["rigs"][1]["pods"][0]["cadeiras"][2]["assentos"][0];
        assert_eq!((rev["card_em_maos"].as_i64(), rev["em_maos_desde"].as_i64()), (Some(a), Some(4000)), "{rev}");
        assert_eq!(rev["fila"], json!([b]), "o que ela revisa não conta na fila");
        crate::core::teste::encerrar(&core);
    }

    /// Fatia 04: o card que o QA da equipe está testando é o card em mãos dele (balão "teste #N"), com a hora em
    /// que chegou; a fila dele é a de testes da equipe (os cards em QA), sem o em mãos, separada da do revisor.
    #[test]
    fn snapshot_do_qa_mostra_o_card_em_maos_e_a_fila_de_testes() {
        let (core, _dir) = crate::core::teste::core_de_teste();
        let (a, b, passa) = {
            let mut db = core.db.lock().unwrap();
            let p = crate::board::criar_pedido(&db, &crate::board::NovoPedido {
                titulo: "P", descricao: "d", pasta: None, taskdex_url: None, pessoal: false, origem: "chat", origem_ref: None, por: "orq",
            }, "/h").unwrap();
            let f = |t: &str| crate::board::criar_filho(&db, &core.rig(), p, t, "d", "c", None, None, "orq", "/h").unwrap().id;
            let (a, b) = (f("A"), f("B"));
            crate::board::reservar_lote(&mut db, &core.rig(), &[a, b]).unwrap();
            db.execute("INSERT INTO assentos(cadeira,pessoal,equipe,sid,pedido,pasta,desde) VALUES('qa-dados',0,?1,'qa',?1,'/h',1000)", params![p]).unwrap();
            let mut passa = 0;
            for (c, ts) in [(a, 1), (b, 2)] {
                db.execute("UPDATE cards SET status='revisao', assignee='trab', risco='normal', muda_comportamento=1 WHERE id=?1", params![c]).unwrap();
                db.execute("INSERT INTO card_notes(card_id,ts,sid,kind,text) VALUES(?1,?2,'trab','entrega','fiz')", params![c, ts]).unwrap();
                db.execute("INSERT INTO card_notes(card_id,ts,sid,kind,text) VALUES(?1,?2,'rev','parecer_passa','Veredito: ok')", params![c, ts + 10]).unwrap();
                if c == a {
                    passa = db.last_insert_rowid();
                }
            }
            db.execute("INSERT INTO events(ts,kind,task_id,sid,text) VALUES(5000,'lote','t','qa',?1)",
                params![format!("card #{a} enviado à qa-dados para o parecer")]).unwrap();
            (a, b, passa)
        };
        let eq = db::lotes_abertos(&core.db.lock().unwrap())[0];
        core.parecer_em_maos.lock().unwrap().insert(("dados".into(), eq, "qa".into()), crate::board::ParecerEmMaos::novo(a, passa, "qa".into(), 0, vec![]));
        let rig = &core.snapshot()["rig"];
        let cadeiras = rig["rigs"][1]["pods"][0]["cadeiras"].as_array().unwrap();
        let qa = &cadeiras.iter().find(|c| c["nome"] == "qa-dados").unwrap()["assentos"][0];
        assert_eq!((qa["card_em_maos"].as_i64(), qa["em_maos_desde"].as_i64()), (Some(a), Some(5000)), "{qa}");
        assert_eq!(qa["fila"], json!([b]), "o que ele testa não conta na fila");
        let rev = &cadeiras.iter().find(|c| c["nome"] == "revisor-dados").unwrap()["assentos"][0];
        assert_eq!((rev["card_em_maos"].clone(), rev["fila"].clone()), (Value::Null, json!([])), "o card em QA não está na fila do revisor: {rev}");
        crate::core::teste::encerrar(&core);
    }

    /// Tela Rig (fatia 06): o assento diz desde quando a sessão está sentada, desde quando o card está em
    /// mãos (a última entrega à cadeira), desde quando está ociosa (o Stop, em memória) e quais cards da
    /// fila voltaram reprovados (vão na frente).
    #[test]
    fn snapshot_do_assento_traz_desde_em_maos_ociosa_e_reprovados_da_fila() {
        let (core, _dir) = crate::core::teste::core_de_teste();
        let (a, b, c) = {
            let mut db = core.db.lock().unwrap();
            let p = crate::board::criar_pedido(&db, &crate::board::NovoPedido {
                titulo: "P", descricao: "d", pasta: None, taskdex_url: None, pessoal: false, origem: "chat", origem_ref: None, por: "orq",
            }, "/h").unwrap();
            let f = |t: &str| crate::board::criar_filho(&db, &core.rig(), p, t, "d", "c", None, None, "orq", "/h").unwrap().id;
            let (a, b, c) = (f("A"), f("B"), f("C"));
            crate::board::reservar_lote(&mut db, &core.rig(), &[a, b, c]).unwrap();
            db.execute("INSERT INTO assentos(cadeira,pessoal,equipe,sid,pedido,pasta,desde) VALUES('dev-dados',0,?1,'s1',?1,'/h',1000)", params![p]).unwrap();
            db.execute("UPDATE cards SET status='fazendo', assignee='s1' WHERE id=?1", params![a]).unwrap();
            // Duas entregas do mesmo card: vale a última. Entrega de outro card ou de outra cadeira não conta.
            for (ts, sid, texto) in [(2000, "s1", crate::board::texto_entregue(a, "dev-dados")), (5000, "s1", crate::board::texto_entregue(a, "dev-dados")),
                                     (9000, "s1", crate::board::texto_entregue(b, "dev-dados")), (9500, "s9", crate::board::texto_entregue(a, "pesquisador-dados"))] {
                db.execute("INSERT INTO events(ts,kind,task_id,sid,text) VALUES(?1,'lote','t',?2,?3)", params![ts, sid, texto]).unwrap();
            }
            // C voltou reprovado (sem entrega depois): vai na frente da fila e vem marcado.
            db.execute("INSERT INTO card_notes(card_id,ts,sid,kind,text) VALUES(?1,3000,'patrick','reprovado','x')", params![c]).unwrap();
            (a, b, c)
        };
        let estados: HashMap<String, Viva> = [("s1".to_string(), Viva { status: "ociosa".into(), ociosa_desde: 7000 })].into();
        let snap = snapshot(&core.rig(), None, &core.db.lock().unwrap(), &core.dir, &estados, &HashMap::new());
        let dev = &snap["rigs"][1]["pods"][0]["cadeiras"][0]["assentos"][0];
        assert_eq!((dev["sid"].as_str(), dev["status"].as_str(), dev["desde"].as_i64()), (Some("s1"), Some("ociosa"), Some(1000)));
        assert_eq!((dev["card_em_maos"].as_i64(), dev["em_maos_desde"].as_i64()), (Some(a), Some(5000)));
        assert_eq!(dev["ociosa_desde"].as_i64(), Some(7000));
        assert_eq!(dev["fila"], json!([c, b]), "o reprovado na frente");
        assert_eq!(dev["reprovados"], json!([c]));
        // Sem ninguém sentado: nada de desde, ociosa_desde nem em mãos.
        let pesq = &snap["rigs"][1]["pods"][0]["cadeiras"][1]["assentos"][0];
        assert_eq!(pesq["status"], "vazia");
        assert!(pesq["desde"].is_null() && pesq["ociosa_desde"].is_null() && pesq["em_maos_desde"].is_null(), "{pesq}");
        // Trabalhando: ociosa_desde não vale (zero vira null).
        let estados: HashMap<String, Viva> = [("s1".to_string(), Viva { status: "trabalhando".into(), ociosa_desde: 0 })].into();
        let snap = snapshot(&core.rig(), None, &core.db.lock().unwrap(), &core.dir, &estados, &HashMap::new());
        assert!(snap["rigs"][1]["pods"][0]["cadeiras"][0]["assentos"][0]["ociosa_desde"].is_null());
        crate::core::teste::encerrar(&core);
    }

    #[test]
    fn boot_grava_o_validado_so_com_o_rig_yaml_valido() {
        let dir = PastaTeste::nova();
        let conn = db::open(&dir);
        let (rig, carga, _) = carregar_no_boot(&dir, &conn, &mcps());
        assert_eq!((rig, carga.erro.is_none()), (Rig::embutido(), true));
        assert!(carga.mtime.is_some());
        let p = pasta(&dir);
        assert_eq!(std::fs::read_to_string(p.join("rig.validado.yaml")).unwrap(), RIG_EMBUTIDO);
        std::fs::write(p.join("rig.yaml"), "versao: [").unwrap();
        let (rig, carga, _) = carregar_no_boot(&dir, &conn, &mcps());
        assert_eq!(rig, Rig::embutido(), "veio do validado");
        assert!(carga.erro.is_some());
        assert_eq!(std::fs::read_to_string(p.join("rig.validado.yaml")).unwrap(), RIG_EMBUTIDO, "o validado não é trocado pelo inválido");
    }

    /// §2: no boot, `rig.yaml` ausente cai no `rig.validado.yaml`. A semente só escreve o `rig.yaml` onde
    /// não existe nada; senão trocaria em silêncio o catálogo do Patrick pelo template.
    #[test]
    fn boot_sem_rig_yaml_usa_o_validado_e_nao_o_template() {
        let dir = PastaTeste::nova();
        let conn = db::open(&dir);
        semear(&dir);
        let p = pasta(&dir);
        let meu = RIG_EMBUTIDO.replace("ociosidade_min: 15", "ociosidade_min: 7");
        std::fs::write(p.join("rig.yaml"), &meu).unwrap();
        let (rig, carga, _) = carregar_no_boot(&dir, &conn, &mcps());
        assert_eq!((rig.ociosidade_min, carga.erro), (7, None));
        assert_eq!(std::fs::read_to_string(p.join("rig.validado.yaml")).unwrap(), meu);
        std::fs::remove_file(p.join("rig.yaml")).unwrap();
        let (rig, carga, _) = carregar_no_boot(&dir, &conn, &mcps());
        assert_eq!(rig.ociosidade_min, 7, "veio do validado");
        assert!(carga.erro.expect("rig_erro").mensagem.contains("não existe"));
        assert_eq!(std::fs::read_to_string(p.join("rig.validado.yaml")).unwrap(), meu, "o validado não é trocado pelo template");
        assert!(!p.join("rig.yaml").exists(), "o template não recria o rig.yaml por cima do catálogo do Patrick");
    }

    /// §2: o CLAUDE.md da cadeira entra em camadas, rig → pod → cadeira, nessa ordem; camada que não existe
    /// fica de fora.
    #[test]
    fn claude_md_em_camadas_rig_pod_cadeira() {
        let dir = PastaTeste::nova();
        semear(&dir);
        let p = pasta(&dir);
        let rig = Rig::embutido();
        std::fs::create_dir_all(p.join("rigs/dados/principal")).unwrap();
        std::fs::write(p.join("rigs/dados/CLAUDE.md"), "REGRA DO RIG DADOS").unwrap();
        std::fs::write(p.join("rigs/dados/principal/CLAUDE.md"), "REGRA DO POD PRINCIPAL").unwrap();
        std::fs::write(p.join("cadeiras/dev-dados/CLAUDE.md"), "REGRA DA CADEIRA DEV").unwrap();
        let (t, cortou) = camadas_claude_md(&dir, &rig, "dev-dados", false).unwrap();
        assert!(!cortou);
        let (a, b, c) = (t.find("REGRA DO RIG DADOS").unwrap(), t.find("REGRA DO POD PRINCIPAL").unwrap(), t.find("REGRA DA CADEIRA DEV").unwrap());
        assert!(a < b && b < c, "{t}");
        // Só a da cadeira: as outras não existem.
        let (t, _) = camadas_claude_md(&dir, &rig, "dev-pessoal", true).unwrap();
        assert!(t.contains("Cadeira dev-pessoal") && t.contains("# Rig pessoal"), "{t}");
        assert!(!t.contains("REGRA DO RIG DADOS"), "rig de outra cadeira não entra: {t}");
        assert!(camadas_claude_md(&dir, &rig, "nao-existe", false).is_none());
    }

    /// §2: o teto somado das camadas é de 8 KB; acima disso corta (sem partir caractere) e avisa no texto.
    #[test]
    fn claude_md_em_camadas_corta_em_8_kb_com_aviso() {
        let dir = PastaTeste::nova();
        semear(&dir);
        let p = pasta(&dir);
        std::fs::create_dir_all(p.join("rigs/dados")).unwrap();
        std::fs::write(p.join("rigs/dados/CLAUDE.md"), "é".repeat(6_000)).unwrap();
        std::fs::write(p.join("cadeiras/dev-dados/CLAUDE.md"), "FIM DA CADEIRA").unwrap();
        let (t, cortou) = camadas_claude_md(&dir, &Rig::embutido(), "dev-dados", false).unwrap();
        assert!(cortou);
        assert!(t.len() <= TETO_CLAUDE_MD, "{} bytes", t.len());
        assert!(t.contains("cortado") && !t.contains("FIM DA CADEIRA"), "{}", &t[t.len() - 200..]);
    }

    #[test]
    fn plugin_da_cadeira_so_quando_a_pasta_existe() {
        let dir = PastaTeste::nova();
        semear(&dir);
        assert_eq!(plugin_da_cadeira(&dir, "dev-dados"), None);
        let pl = pasta(&dir).join("cadeiras/dev-dados/plugin");
        std::fs::create_dir_all(&pl).unwrap();
        assert_eq!(plugin_da_cadeira(&dir, "dev-dados"), Some(pl));
    }
}
