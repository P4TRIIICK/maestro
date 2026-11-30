//! Card: prova de que a extração dos prompts para `src-tauri/prompts/*.md` não mudou o texto. O
//! `testdata/prompts-antes.json` foi gravado com o código de antes da extração (commit 889bad7), numa matriz de
//! chamadas que passa por todos os ramos de cada função. Regravado no card, que só acrescentou a regra do
//! código de agente (60/40) na entrega do card (dev e pesquisador) e no parecer da revisora; desde então cada
//! prompt tem de sair idêntico ao arquivo. Regravado no card, que só acrescentou a regra do repo fora da pasta do
//! pedido (worktree próprio) no card de quem faz card.
//! Regravado no card, que afinou o checklist de entrega (itens 1, 3, 4 e 5, e o 7 novo) e pôs as 5 checagens
//! das reprovações que mais se repetem no pedido de parecer.
//! Regravar (só quando um texto mudar de propósito): `MAESTRO_GRAVAR_PROMPTS=1 cargo test prompts_golden`.

use crate::prompts::*;
use std::collections::BTreeMap;

const ANTES: &str = include_str!("../testdata/prompts-antes.json");

fn nr(escreve: bool, leitoras: &[&str], revisora: Option<&str>) -> NoRig {
    NoRig { rig: "dados".into(), revisora: revisora.map(Into::into), leitoras: leitoras.iter().map(|s| s.to_string()).collect(), escreve }
}

/// Todas as chamadas, uma por ramo. A chave diz a função e os argumentos.
pub(crate) fn matriz() -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    let mut put = |k: &str, v: String| {
        m.insert(k.to_string(), v);
    };
    put("const/AUTORIZACAO_WORKFLOW", AUTORIZACAO_WORKFLOW.into());
    put("const/TAREFAS_INTERNAS", TAREFAS_INTERNAS.into());
    put("const/CODIGO_60_40", CODIGO_60_40.into());
    put("const/CODIGO_AGENTE_CADEIRA", CODIGO_AGENTE_CADEIRA.into());
    put("const/PESSOAL", PESSOAL.into());
    put("const/PERGUNTAS_DO_TRABALHADOR", PERGUNTAS_DO_TRABALHADOR.into());
    put("const/PARECER_COM_WORKFLOW", PARECER_COM_WORKFLOW.into());
    put("const/CHECKLIST_PARECER", CHECKLIST_PARECER.into());
    put("orquestradora/3-6", orquestradora("orq-1", "/tmp/orq", 3, 6));
    put("orquestradora/5-15", orquestradora("orq-9", "/Users/x/maestro/orquestradora", 5, 15));
    put("revisora_do_rig/some", revisora_do_rig(Some("revisor-dados")));
    put("revisora_do_rig/none", revisora_do_rig(None));
    let rigs: [(&str, Option<NoRig>); 5] = [
        ("sem-rig", None),
        ("escreve-com-pesq-e-rev", Some(nr(true, &["pesquisador-dados", "outra"], Some("revisor-dados")))),
        ("escreve-sem-pesq-sem-rev", Some(nr(true, &[], None))),
        ("le", Some(nr(false, &["pesquisador-dados"], Some("revisor-dados")))),
        ("le-sem-rev", Some(nr(false, &[], None))),
    ];
    for papel in ["trabalhador", "revisor", "qa", "pesquisador"] {
        for cadeira in [Some("cad-x"), None] {
            for (nome, no) in &rigs {
                let k = format!("agente/{papel}/{}/{nome}", if cadeira.is_some() { "cadeira" } else { "sem-cadeira" });
                put(&k, agente("sid-1", "nome-x", "orq-1", papel, cadeira, no.as_ref()));
            }
        }
    }
    put("trabalhador/rev-sem-missao", trabalhador("dev-dados", Some("revisor-dados"), "CARD #7 · titulo\nObjetivo: x", ""));
    put("trabalhador/sem-rev-com-missao", trabalhador("pesquisador-dados", None, "CARD #8 · t", "  faça y  "));
    put("trabalhador/missao-em-branco", trabalhador("dev-aws", Some("revisor-aws"), "", "   "));
    put("insistir", insistir(7, 42, "faltou a prova"));
    put("reprovado_antes", reprovado_antes(42, "faltou a prova"));
    put("nao_passa/licao-rev", nao_passa(7, Some(42), Some("revisor-dados"), "parecer x"));
    put("nao_passa/sem", nao_passa(7, None, None, "parecer x"));
    put("nao_passa_do_qa/licao-qa", nao_passa_do_qa(7, Some(42), Some("qa-dados"), "parecer y"));
    put("nao_passa_do_qa/sem", nao_passa_do_qa(7, None, None, "parecer y"));
    put("parecer/primeira", parecer("revisor-dados", 3, 7, "titulo", "CARD #7 · t", None));
    put("parecer/reentrega", parecer("revisor-dados", 3, 7, "titulo", "CARD #7 · t", Some(99)));
    put("parecer_qa", parecer_qa("qa-dados", 3, 7, "titulo", "sandbox x", "CARD #7 · t"));
    // As REGRAS vão uma vez só no arquivo, para ele não repetir o bloco em cada prompt.
    for v in m.values_mut() {
        *v = v.replace(REGRAS, "{REGRAS}");
    }
    m.insert("const/REGRAS".into(), REGRAS.into());
    m
}

#[test]
fn prompts_golden_identicos_ao_antes_da_extracao() {
    let agora = matriz();
    if std::env::var("MAESTRO_GRAVAR_PROMPTS").is_ok() {
        let p = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/prompts-antes.json");
        std::fs::write(p, serde_json::to_string_pretty(&agora).unwrap() + "\n").unwrap();
        return;
    }
    let antes: BTreeMap<String, String> = serde_json::from_str(ANTES).unwrap();
    assert_eq!(antes.keys().collect::<Vec<_>>(), agora.keys().collect::<Vec<_>>(), "a matriz mudou");
    for (k, a) in &antes {
        assert_eq!(&agora[k], a, "{k}: o texto mudou; se foi de propósito, regrave (ver o topo do arquivo)");
    }
}

/// Card: a regra do código de agente vai na entrega do card de dev e de pesquisador e no parecer da
/// revisora (que não reprova só por ela), e em nenhum outro prompt montado.
#[test]
fn regra_do_codigo_de_agente_na_entrega_e_no_parecer() {
    for (k, p) in matriz() {
        let entrega = k.starts_with("trabalhador/");
        assert_eq!(p.contains(CODIGO_AGENTE_CADEIRA), entrega || k == "const/CODIGO_AGENTE_CADEIRA", "{k}");
        if k.starts_with("parecer/") {
            assert!(p.contains("CÓDIGO DE AGENTE (meta 60/40 do Patrick): no parecer") && p.contains("É observação: sozinha não reprova."), "{k}: {p}");
        }
    }
    for t in ["skills/<nome>/", ".claude/skills", "prompts/", "SDK ou claude -p", "arquivo próprio, fora de teste", "pasta própria",
        "Nunca LLM onde uma regra simples resolve, nem código só para contar."] {
        assert!(CODIGO_AGENTE_CADEIRA.contains(t), "falta \"{t}\"");
    }
    let dev = trabalhador("dev-dados", Some("revisor-dados"), "CARD #7 · a", "");
    let pesq = trabalhador("pesquisador-dados", Some("revisor-dados"), "CARD #8 · b", "");
    for p in [&dev, &pesq] {
        // Antes do checklist e do card, para a cadeira ler a regra antes de começar.
        let (r, c, b) = (p.find("CÓDIGO DE AGENTE").unwrap(), p.find("ANTES DE MOVER PARA REVISÃO").unwrap(), p.find("CARD #").unwrap());
        assert!(r < c && c < b, "{p}");
    }
}
