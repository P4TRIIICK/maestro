//! Prompts das cadeiras e da orquestradora. O texto vive em `src-tauri/prompts/*.md` (a parte de agente, card
//!); aqui fica só a carga (`include_str!`, embutido no binário) e a montagem. Os `.md` usam `{nome}` como
//! lacuna, preenchida por `preencher` numa passada só (o valor inserido nunca é relido como lacuna). Cuidado ao
//! editar: o arquivo é o texto exato, inclusive o fim (sem quebra de linha final, salvo onde já tem); o teste
//! `prompts_golden` compara cada prompt com o de antes da extração.

pub(crate) const REGRAS: &str = include_str!("../prompts/regras.md");

pub const AUTORIZACAO_WORKFLOW: &str = include_str!("../prompts/autorizacao-workflow.md");

/// Foco do Patrick (12/11): o critério Trf Int. do placar. Diz o que o coletor conta como tarefa interna e qual
/// trabalho real puxar enquanto ele está abaixo da meta. Vai no prompt da orquestradora e na cobrança das 9h/15h.
pub const TAREFAS_INTERNAS: &str = include_str!("../prompts/tarefas-internas.md");

/// Pedido do Patrick (16/11): do código escrito na semana, 60% sistema e 40% agente (critérios Código sist. e Código
/// agentes do placar). Diz o que o coletor conta como código de agente e qual trabalho real puxar enquanto está abaixo.
/// Vai no prompt da orquestradora e na cobrança do placar.
pub const CODIGO_60_40: &str = include_str!("../prompts/codigo-60-40.md");

/// Card (pedido do Patrick, 26/11): a versão curta do 60/40 para quem faz card (dev e pesquisador), na
/// entrega do card: a parte natural de agente vai onde o coletor conta. A revisora confere o mesmo no parecer.
pub const CODIGO_AGENTE_CADEIRA: &str = include_str!("../prompts/codigo-agente-cadeira.md");

/// Card: repo fora da pasta do pedido se mexe num worktree próprio, nunca no clone principal (o caso ff5b8df6).
/// Vai no card de quem faz card; a trava de código é o hook `PreToolUse` da sessão (`core::trava_do_clone`).
pub const REPO_FORA_DA_PASTA: &str = include_str!("../prompts/repo-fora-da-pasta.md");

/// Tarefa em modo pessoal: nada sai para sistemas da Acme.
pub const PESSOAL: &str = concat!("\n\n", include_str!("../prompts/pessoal.md"));

/// Card: checklist "antes de mover para revisão" no card de quem faz card (dev e pesquisador), tirado dos
/// motivos de "não passa" que mais se repetiram de 18 a 25/11 (contagem e lições no PR do card). O card
/// recontou 81 pareceres de 16 a 26/11: afinou os itens 1, 3, 4 e 5 e acrescentou o 7 (consumidores).
pub const CHECKLIST_ENTREGA: &str = include_str!("../prompts/dev-checklist.md");

/// Preenche as lacunas `{chave}` do template numa passada só: o valor inserido não é relido, e `{...}` que não é
/// uma das chaves fica como está.
fn preencher(t: &str, vars: &[(&str, &str)]) -> String {
    let mut s = String::with_capacity(t.len() + vars.iter().map(|(_, v)| v.len()).sum::<usize>());
    let mut resto = t;
    while let Some(i) = resto.find('{') {
        s.push_str(&resto[..i]);
        let depois = &resto[i + 1..];
        let achou = depois.find('}').and_then(|j| vars.iter().find(|(k, _)| *k == &depois[..j]).map(|(_, v)| (j, v)));
        match achou {
            Some((j, v)) => {
                s.push_str(v);
                resto = &depois[j + 1..];
            }
            None => {
                s.push('{');
                resto = depois;
            }
        }
    }
    s.push_str(resto);
    s
}

/// Prompt da orquestradora (substitui o do chefe por tarefa). Modo Acme, sem `PESSOAL` (R1). O teto das
/// equipes (`equipes_por_rig`/`equipes_total`) vem do rig.yaml vigente.
pub fn orquestradora(id: &str, pasta: &str, equipes_por_rig: u32, equipes_total: u32) -> String {
    preencher(
        include_str!("../prompts/orquestradora.md"),
        &[
            ("id", id),
            ("pasta", pasta),
            ("equipes_por_rig", &equipes_por_rig.to_string()),
            ("equipes_total", &equipes_total.to_string()),
            ("TAREFAS_INTERNAS", TAREFAS_INTERNAS),
            ("CODIGO_60_40", CODIGO_60_40),
            ("REGRAS", REGRAS),
        ],
    )
}

/// O lugar da cadeira no rig, para o prompt: o rig (sistema), a revisora dele, as cadeiras que só leem (a
/// quem a dev pede pesquisa) e se a cadeira escreve (a dev, líder do rig).
#[derive(Debug, Clone, PartialEq)]
pub struct NoRig {
    pub rig: String,
    pub revisora: Option<String>,
    pub leitoras: Vec<String>,
    pub escreve: bool,
}

impl NoRig {
    pub fn da(rig: &crate::rig::Rig, cadeira: &str) -> Option<NoRig> {
        let (r, c) = rig.cadeira(cadeira)?;
        Some(NoRig {
            rig: r.nome.clone(),
            revisora: rig.revisora_do_rig(&r.nome).map(|x| x.nome.clone()),
            leitoras: rig.leitoras_do_rig(&r.nome).iter().map(|x| x.nome.clone()).collect(),
            escreve: c.escreve,
        })
    }
}

/// "a revisora do seu rig (cadeira:revisor-<rig>)", ou só "a revisora do seu rig" sem nome.
pub fn revisora_do_rig(revisora: Option<&str>) -> String {
    match revisora {
        Some(r) => format!("a revisora do seu rig (cadeira:{r})"),
        None => "a revisora do seu rig".into(),
    }
}

/// Prompt de sistema de quem não é a orquestradora (cadeira trabalhadora ou revisora).
pub fn agente(id: &str, name: &str, orquestradora: &str, papel: &str, cadeira: Option<&str>, no_rig: Option<&NoRig>) -> String {
    const LICOES: &str = include_str!("../prompts/agente-licoes.md");
    let do_rig = no_rig.map(|n| format!(" do rig {}", n.rig)).unwrap_or_default();
    let fila = match cadeira {
        Some(c) => {
            let t = match papel {
                "qa" => include_str!("../prompts/qa-fila.md"),
                "revisor" => include_str!("../prompts/revisora-fila.md"),
                _ => include_str!("../prompts/cadeira-fila.md"),
            };
            preencher(t, &[("cadeira", c), ("do_rig", &do_rig), ("LICOES", LICOES)])
        }
        None => String::new(),
    };
    let lider = match no_rig {
        Some(n) if n.escreve && papel == "trabalhador" => {
            let pesq = n.leitoras.first().map(|p| preencher(include_str!("../prompts/dev-lider-pesquisa.md"), &[("pesquisador", p)]))
                .unwrap_or_default();
            preencher(include_str!("../prompts/dev-lider.md"), &[("rig", &n.rig), ("pesquisa", &pesq)])
        }
        _ => String::new(),
    };
    // Fatia 09: quem faz card decide sozinha e registra a suposição no papel; pergunta só travada de verdade.
    let perguntas = if papel == "trabalhador" { PERGUNTAS_DO_TRABALHADOR } else { "" };
    let revisora = match (papel, no_rig) {
        ("revisor", _) | (_, None) => String::new(),
        (_, Some(n)) => format!(" e {}", revisora_do_rig(n.revisora.as_deref())),
    };
    preencher(
        include_str!("../prompts/agente.md"),
        &[
            ("name", name),
            ("id", id),
            ("orquestradora", orquestradora),
            ("fila", &fila),
            ("lider", &lider),
            ("perguntas", perguntas),
            ("revisora", &revisora),
            ("REGRAS", REGRAS),
        ],
    )
}

/// Regra de perguntas de quem faz card (design rig-por-sistema, "Menos perguntas").
pub const PERGUNTAS_DO_TRABALHADOR: &str = include_str!("../prompts/perguntas-trabalhador.md");

/// O card que a cadeira puxa da fila: card novo no prompt da sessão nova que senta (V2.4); o mesmo card que
/// volta ("não passa", insistir) como mensagem à sessão que o fez, se ela ainda está sentada. O card e só ele
/// (contexto em esteira). `revisora` = a cadeira revisora do rig da cadeira. Leva o checklist de entrega () e
/// a regra do código de agente () e a do repo fora da pasta ().
pub fn trabalhador(cadeira: &str, revisora: Option<&str>, brief: &str, missao: &str) -> String {
    let rev = capitalizar(&revisora_do_rig(revisora));
    let mut s = preencher(
        include_str!("../prompts/dev.md"),
        &[
            ("cadeira", cadeira),
            ("revisora", &rev),
            ("CODIGO_AGENTE", CODIGO_AGENTE_CADEIRA),
            ("REPO_FORA", REPO_FORA_DA_PASTA),
            ("CHECKLIST", CHECKLIST_ENTREGA),
            ("brief", brief),
        ],
    );
    if !missao.trim().is_empty() {
        s.push_str("\n\nOrientação da orquestradora: ");
        s.push_str(missao.trim());
    }
    s.push_str("\n\n");
    s.push_str(AUTORIZACAO_WORKFLOW);
    s
}

fn capitalizar(t: &str) -> String {
    let mut c = t.chars();
    c.next().map(|p| p.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// Abertura da mensagem do card reprovado com `insistir` quando ele volta da fila (proposta V2 §5): cita a
/// lição, porque a sessão sentada só relê o `lessons.md` da cadeira no próximo compact ou na próxima sessão.
pub fn insistir(card: i64, licao: i64, motivo: &str) -> String {
    preencher(include_str!("../prompts/dev-insistir.md"), &[("card", &card.to_string()), ("licao", &licao.to_string()), ("motivo", motivo)])
}

/// Card reprovado com outro destino que o `insistir` (tirado do lote e posto em lote novo): cita a lição
/// sem dizer "com insistir".
pub fn reprovado_antes(licao: i64, motivo: &str) -> String {
    preencher(include_str!("../prompts/dev-reprovado-antes.md"), &[("licao", &licao.to_string()), ("motivo", motivo)])
}

/// Abertura da mensagem do card que volta à dev com "não passa" da revisora (fatia 09): sem passar pelo
/// Patrick, com o parecer e a lição citados (a sessão sentada só relê o `lessons.md` no próximo compact).
pub fn nao_passa(card: i64, licao: Option<i64>, revisora: Option<&str>, parecer: &str) -> String {
    let quem = capitalizar(&revisora_do_rig(revisora));
    let k = licao.map(|k| format!(" (lição #{k})")).unwrap_or_default();
    preencher(include_str!("../prompts/dev-nao-passa.md"), &[("quem", &quem), ("card", &card.to_string()), ("licao", &k), ("parecer", parecer)])
}

/// Fatia 03 (ADR 008): o "não passa" do QA, como o da revisora; a correção volta ao revisor e depois ao QA.
pub fn nao_passa_do_qa(card: i64, licao: Option<i64>, qa: Option<&str>, parecer: &str) -> String {
    let quem = qa.map(|q| format!("O QA do seu rig (cadeira:{q})")).unwrap_or_else(|| "O QA do seu rig".into());
    let k = licao.map(|k| format!(" (lição #{k})")).unwrap_or_default();
    preencher(include_str!("../prompts/dev-nao-passa-do-qa.md"), &[("quem", &quem), ("card", &card.to_string()), ("licao", &k), ("parecer", parecer)])
}

/// Pedido do Patrick (12/11): a revisora dá o parecer de cada card com entrega de código ou dado com um workflow
/// próprio de três frentes. O coletor conta um workflow por script diferente, por isso o script é deste card.
pub const PARECER_COM_WORKFLOW: &str = include_str!("../prompts/revisora-parecer-com-workflow.md");

/// Card: as 5 causas de "não passa" que mais se repetiram (81 pareceres de 16 a 26/11, contagem no card),
/// conferidas item a item no parecer. É o espelho do `CHECKLIST_ENTREGA` que a dev recebe antes de entregar.
pub const CHECKLIST_PARECER: &str = include_str!("../prompts/revisora-checklist.md");

/// Pedido de parecer de um card à revisora (proposta V2 §3): card novo no prompt da sessão nova que senta (V2.4);
/// a reentrega do mesmo card como mensagem à sessão que já o revisou, se ela ainda está sentada. Um card por
/// vez, na ordem de entrega. `anterior` = a nota da entrega anterior, na reentrega (fatia 04, ADR 008): o revisor
/// olha só o diff desde ela.
pub fn parecer(cadeira: &str, lote: i64, card: i64, titulo: &str, brief: &str, anterior: Option<i64>) -> String {
    let reentrega = anterior
        .map(|e| preencher(include_str!("../prompts/revisora-reentrega.md"), &[("entrega", &e.to_string())]))
        .unwrap_or_default();
    preencher(
        include_str!("../prompts/revisora.md"),
        &[
            ("card", &card.to_string()),
            ("titulo", titulo),
            ("cadeira", cadeira),
            ("lote", &lote.to_string()),
            ("reentrega", &reentrega),
            ("PARECER_COM_WORKFLOW", PARECER_COM_WORKFLOW),
            ("CHECKLIST_PARECER", CHECKLIST_PARECER),
            ("brief", brief),
            ("AUTORIZACAO_WORKFLOW", AUTORIZACAO_WORKFLOW),
        ],
    )
}

/// Pedido de teste de um card ao QA da equipe (fatia 04, ADR 008): o card entrou na etapa QA (o "passa" do
/// revisor), card novo no prompt da sessão nova que senta; a volta do mesmo card como mensagem. `teste` = o
/// ambiente da cadeira no `rig.yaml`.
pub fn parecer_qa(cadeira: &str, lote: i64, card: i64, titulo: &str, teste: &str, brief: &str) -> String {
    preencher(
        include_str!("../prompts/qa.md"),
        &[
            ("card", &card.to_string()),
            ("titulo", titulo),
            ("cadeira", cadeira),
            ("lote", &lote.to_string()),
            ("teste", teste),
            ("brief", brief),
            ("AUTORIZACAO_WORKFLOW", AUTORIZACAO_WORKFLOW),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// V2.4 (pedido do Patrick, 12/11): nenhum prompt diz que o próximo card chega por mensagem na mesma sessão;
    /// card novo abre sessão nova, e só o mesmo card que volta chega por mensagem.
    #[test]
    fn prompts_dizem_sessao_nova_por_card_e_por_parecer() {
        let nr = NoRig { rig: "dados".into(), escreve: true, leitoras: vec![], revisora: Some("revisor-dados".into()) };
        let t = trabalhador("dev-dados", Some("revisor-dados"), "CARD #7 · a", "");
        let r = parecer("revisor-dados", 3, 7, "a", "CARD #7 · a", None);
        let c = agente("sid-2", "dev-dados", "orq-1", "trabalhador", Some("dev-dados"), Some(&nr));
        let q = agente("sid-3", "revisor-dados", "orq-1", "revisor", Some("revisor-dados"), Some(&nr));
        for p in [&t, &r, &c, &q] {
            assert!(!p.contains("o próximo chega por mensagem") && !p.contains("próximo card da fila chega por mensagem")
                && !p.contains("próximo card entregue chega por mensagem") && !p.contains("chega de novo como mensagem"), "{p}");
            assert!(p.contains("sessão nova"), "{p}");
        }
        assert!(t.contains("o próximo card da fila vai para uma sessão nova da cadeira; só este card, se voltar, chega a você por mensagem"), "{t}");
        assert!(r.contains("O próximo card entregue abre uma sessão nova da revisora; só a reentrega deste mesmo card pode chegar a você por mensagem"), "{r}");
        assert!(c.contains("só este mesmo card pode voltar a você por mensagem"), "{c}");
        assert!(q.contains("só a reentrega deste mesmo card pode voltar a você por mensagem"), "{q}");
        let o = orquestradora("x", "/tmp/orq", 3, 9);
        assert!(o.contains("cada card numa sessão nova"), "{o}");
        assert!(!o.contains("volta com o histórico quando chega trabalho") && o.contains("card novo abre uma sessão nova"), "{o}");
    }

    /// Os textos que os agentes leem (prompts, descrições e erros das ferramentas, mensagens do Maestro)
    /// chamam a revisora pelo nome da cadeira, não pelo "revisor do lote" da V1.
    #[test]
    fn textos_dos_agentes_nao_falam_do_revisor_do_lote() {
        for (arq, src) in [("prompts.rs", include_str!("prompts.rs")), ("mcp.rs", include_str!("mcp.rs")), ("board.rs", include_str!("board.rs"))] {
            let fora_dos_testes = src.split("#[cfg(test)]").next().unwrap();
            assert!(!fora_dos_testes.contains("revisor do lote"), "{arq} ainda fala do revisor do lote");
        }
        // Card: o texto saiu para prompts/*.md; confere todos os prompts montados.
        for (k, p) in crate::prompts_golden::matriz() {
            assert!(!p.contains("revisor do lote"), "{k} ainda fala do revisor do lote");
        }
    }

    /// ADR 007 (fatias 17 e 18): produção de baixo risco é livre e o [estilo] também vem da revisora; nenhum
    /// trecho do prompt pode pedir OK para toda produção nem chamar todo [estilo] de aprovação do Patrick.
    #[test]
    fn prompts_nao_contradizem_o_adr_007() {
        let o = orquestradora("o", "/p", 2, 4);
        for velho in ["produção sem OK", "portão de produção", "As lições [estilo] do LESSONS.md são cards que o Patrick aprovou de primeira: o estilo dele."] {
            assert!(!o.contains(velho), "o prompt da orquestradora ainda diz \"{velho}\"");
        }
        assert!(o.contains("produção de alto risco sem o ✓ do Patrick") && o.contains("que passou de primeira na revisora"), "{o}");
        assert!(!PERGUNTAS_DO_TRABALHADOR.contains("exemplos [estilo], cards que o Patrick aprovou de primeira)"));
        assert!(PERGUNTAS_DO_TRABALHADOR.contains("passou de primeira na revisora"));
    }

    #[test]
    fn prompt_da_orquestradora_cobre_o_papel_dela() {
        let p = orquestradora("sid-123", "/x/orquestradora", 3, 6);
        for trecho in [
            "sid-123",
            "ORQUESTRADORA",
            "responder_ao_patrick",
            "canal único",
            "abrir_lote",
            "fila dela",
            "cadeira:<nome>",
            "sob demanda",
            "/x/orquestradora/STATE.md",
            "LESSONS.md",
            "6.000 caracteres",
            "lição #K",
            "só pelo número",
            "admin do quadro",
            "produção",
            "negócio",
            "compra",
            "ambíguo",
            "escrever_daily",
        ] {
            assert!(p.contains(trecho), "prompt da orquestradora sem \"{trecho}\"");
        }
        // Modo Acme (R1): nada do modo pessoal, e sem o vocabulário do modelo antigo.
        assert!(!p.contains("MODO PESSOAL"));
        assert!(!p.contains("AGENTE CHEFE"));
        assert!(!p.contains("concluir_tarefa"));
        // Regra de aprovação nova (fatia 04): só o Patrick aprova, depois do parecer do revisor.
        assert!(!p.contains("verificação independente de outra sessão"), "regra antiga de aprovação");
        // Fatia 17 (ADR 007): o normal a revisora aprova; o alto só o Patrick.
        assert!(p.contains("o de alto risco só o Patrick aprova, na mesa de papéis da tela Rig, depois do parecer do revisor"));
        // Fatia 10: a fila Você e o Feed saíram; a aprovação é na mesa de papéis.
        assert!(!p.contains("fila Você") && !p.contains("Feed"), "tela que não existe mais");
    }

    ///: o pedido vira poucos cards grandes (alvo de 1 a 8, teto de 20), a task do Taskdex também, a pesquisa
    /// fica dentro do card, um preparar cobre o lote de mudanças do mesmo tipo, e consolidar_cards junta cards.
    #[test]
    fn prompt_da_orquestradora_pede_poucos_cards_grandes() {
        let p = orquestradora("sid-123", "/x/orquestradora", 3, 6);
        for trecho in ["POUCOS cards grandes", "de ponta a ponta numa sessão", "é 1 card, não 12", "de 1 a 8 cards por pedido", "o teto é 20",
                       "recusa o 21º", "A task do Taskdex vira 1 pedido com poucos cards", "Pesquisa só vira card separado",
                       "Um preparar cobre o lote inteiro de mudanças do mesmo tipo", "consolidar_cards", "\"consolidado\""] {
            assert!(p.contains(trecho), "prompt da orquestradora sem \"{trecho}\"");
        }
        assert!(!p.contains("cards-filhos pequenos"), "regra antiga dos cards pequenos");
    }

    /// Fatia 08: o bloco RIGS diz que rig = sistema, que a cadeira se escolhe pelo sistema em que o card
    /// escreve, que o pedido de dois sistemas vira um card por sistema com depende_de, e nunca um card que
    /// escreve em dois sistemas.
    #[test]
    fn prompt_da_orquestradora_tem_o_bloco_rigs() {
        let p = orquestradora("sid-123", "/x/orquestradora", 3, 6);
        for trecho in ["RIGS (rig = sistema", "pelo sistema em que o card escreve", "dev-dados", "dev-gcp", "dev-aws", "dev-pessoal",
                       "um card por sistema", "depende_de", "passa na revisão", "Nunca crie um card que escreve em dois sistemas",
                       "pesquisador-<rig>", "revisor-<rig>", "reenderecar_card", "à revisora do rig dele"] {
            assert!(p.contains(trecho), "prompt da orquestradora sem \"{trecho}\"");
        }
        assert!(!p.contains("revisor-QA,") && !p.contains("à revisor-QA"), "a revisora é por rig: {p}");
    }

    /// Fatia 14 (ADR 006): cada pedido é o próprio lote e ganha uma equipe em cada rig (até 3 por rig e 6 no
    /// total, acima disso aguarda equipe); sai o lote único; a orquestradora encadeia com depende_de os pedidos
    /// que mexem no mesmo recurso e fala com a cadeira de uma equipe por cadeira:<nome>#<pedido>.
    #[test]
    fn prompt_da_orquestradora_tem_as_equipes_por_pedido() {
        let p = orquestradora("sid-123", "/x/orquestradora", 3, 6);
        for trecho in ["Cada pedido é o próprio lote", "a sua equipe", "até 3 por rig e 6 no total", "aguarda equipe",
                       "mesmo recurso", "depende_de com o card do primeiro pedido", "cadeira:<nome>#<pedido>"] {
            assert!(p.contains(trecho), "prompt da orquestradora sem \"{trecho}\"");
        }
        assert!(!p.contains("um lote aberto por vez"), "o lote único saiu: {p}");
    }

    /// O teto das equipes no prompt vem do rig.yaml (achado A3 da revisão da integração).
    #[test]
    fn prompt_da_orquestradora_le_o_teto_de_equipes_do_rig_yaml() {
        let p = orquestradora("sid-123", "/x/orquestradora", 2, 4);
        assert!(p.contains("até 2 por rig e 4 no total") && !p.contains("até 3 por rig"), "{p}");
    }

    /// Fatia 13: o "FERRAMENTAS SÓ QUANDO AJUDAM" virou "MÉTRICAS POR TRABALHO REAL". A orquestradora recebe o
    /// placar às 9h e 15h de Brasília e puxa trabalho real, na ordem do refinamento, para fechar a cota; nunca
    /// fabrica; skill e cron fora da cobrança; o caminho da skill é o da versão mais alta (a v1 foi apagada em 11/11; a v2 virou v3 em 16/11).
    #[test]
    fn prompt_da_orquestradora_tem_as_metricas_por_trabalho_real() {
        let p = orquestradora("sid-123", "/x/orquestradora", 3, 6);
        for trecho in [
            "MÉTRICAS POR TRABALHO REAL",
            "COBRANÇA DIÁRIA DAS MÉTRICAS",
            "A cada 2h, das 8h às 22h de Brasília, todos os dias",
            "A meta é a Marrom",
            "(5) esgotadas as quatro, melhorias internas reais",
            "python3 -I ~/.claude/skills/minhas-faixas-uso-ia-v<N>/scripts/faixas.py --meta, da versão mais alta da skill",
            "não rode o coletor nem o faixas.py",
            "cota de hoje",
            "(1) cards abertos do Maestro",
            "(2) tasks do Patrick no Taskdex, time Dados, colunas A fazer e Em progresso, só leitura",
            "criar card ou comentar no Taskdex só com o OK dele",
            "leia o ledger (listar_cards)",
            "pedido do dia da agenda \"Trabalho do dia\"",
            "não vira card de novo",
            "(3) suportes em aberto",
            "(4) débitos já registrados nos repos",
            "Nunca tarefa inventada, card alheio ou produção de alto risco sem o ✓ do Patrick",
            "só para contar",
            "workflow escrito para o problema",
            "por cima do alto risco",
            "aprovação do Patrick",
            "avise o Patrick uma vez",
            "Skills novas e cron jobs entram na cobrança",
        ] {
            assert!(p.contains(trecho), "prompt da orquestradora sem \"{trecho}\"");
        }
        assert!(!p.contains("minhas-faixas-uso-ia/"), "caminho da skill v1 (apagada em 11/11)");
        assert!(!p.contains("minhas-faixas-uso-ia-v2/"), "caminho da skill v2 (trocada pela v3)");
        assert!(!p.contains("FERRAMENTAS SÓ QUANDO AJUDAM"), "bloco antigo");
    }

    /// Fatia 13: a regra do workflow por padrão vale para a dev e o pesquisador; a cobrança diária (puxar
    /// tasks do Taskdex, cota) é só da orquestradora.
    #[test]
    fn cadeiras_tem_o_workflow_por_padrao_sem_a_cobranca() {
        let dev = agente("sid", "dev-dados", "orq", "trabalhador", Some("dev-dados"), Some(&no_rig("dados", true)));
        let pesq = agente("sid", "pesquisador-dados", "orq", "trabalhador", Some("pesquisador-dados"), Some(&no_rig("dados", false)));
        for p in [&dev, &pesq] {
            for trecho in ["MÉTRICAS POR TRABALHO REAL", "WORKFLOW POR PADRÃO (dev e pesquisador)",
                           "investigação em paralelo, revisão em várias frentes ou a mesma checagem numa lista",
                           "script escrito para esse problema", "conta uma vez", "só para contar",
                           "SKILL (só quando ajuda)", "ROTINA (só quando ajuda)"] {
                assert!(p.contains(trecho), "prompt da cadeira sem \"{trecho}\"");
            }
            assert!(!p.contains("COBRANÇA DIÁRIA"), "a cobrança é só da orquestradora: {p}");
            assert!(!p.contains("minhas-faixas-uso-ia/") && !p.contains("FERRAMENTAS SÓ QUANDO AJUDAM"));
        }
    }

    fn no_rig(rig: &str, escreve: bool) -> NoRig {
        NoRig { rig: rig.into(), revisora: Some(format!("revisor-{rig}")), leitoras: vec![format!("pesquisador-{rig}")], escreve }
    }

    /// Fatia 08: "a revisora do seu rig (`cadeira:revisor-<rig>`)" nos textos fixos, e a dev é a líder do
    /// rig, que pode pedir pesquisa ao pesquisador do rig dela. O pesquisador não ganha o texto de líder.
    #[test]
    fn prompts_falam_da_revisora_do_rig_e_a_dev_lidera() {
        let dev = agente("sid", "dev-gcp", "orq", "trabalhador", Some("dev-gcp"), Some(&no_rig("gcp", true)));
        for trecho in ["Cadeira: dev-gcp do rig gcp", "líder do rig gcp", "única cadeira que escreve no sistema gcp",
                       "criar_sessao sem card, cadeira pesquisador-gcp", "a revisora do seu rig (cadeira:revisor-gcp)"] {
            assert!(dev.contains(trecho), "prompt da dev sem \"{trecho}\": {dev}");
        }
        let pesq = agente("sid", "pesquisador-gcp", "orq", "trabalhador", Some("pesquisador-gcp"), Some(&no_rig("gcp", false)));
        assert!(!pesq.contains("líder") && pesq.contains("a revisora do seu rig (cadeira:revisor-gcp)"), "{pesq}");
        let rev = agente("sid", "revisor-gcp", "orq", "revisor", Some("revisor-gcp"), Some(&no_rig("gcp", false)));
        assert!(rev.contains("Cadeira: revisor-gcp do rig gcp") && rev.contains("cadeiras do seu rig"), "{rev}");
        let t = trabalhador("dev-gcp", Some("revisor-gcp"), "CARD #7", "");
        assert!(t.contains("A revisora do seu rig (cadeira:revisor-gcp) confere a prova e escreve o parecer"), "{t}");
        for p in [&dev, &pesq, &rev, &t] {
            assert!(!p.contains("cadeira:revisor-QA)") && !p.contains("cadeira:revisor-QA "), "endereço antigo da revisora: {p}");
        }
    }

    /// Pedido do Patrick (18/11): Slack com pessoa nova só com o OK dele, pela orquestradora.
    #[test]
    fn prompts_dizem_slack_com_pessoa_nova_so_com_o_ok_do_patrick() {
        let o = orquestradora("o", "/p", 2, 4);
        let c = agente("s", "dev-dados", "o", "Você é a dev.", Some("dev-dados"), None);
        for p in [&o, &c] {
            for trecho in ["Pessoa nova só com o OK do Patrick", "já está nas conversas do trabalho ou citado no card",
                           "passa à orquestradora quem é, o porquê e o texto", "confirma com o Patrick (perguntar_ao_patrick) antes de enviar"] {
                assert!(p.contains(trecho), "prompt sem \"{trecho}\"");
            }
        }
        // A AUTONOMIA da orquestradora diz que o Slack é livre: tem de trazer a exceção da pessoa nova (lição).
        let livre = o.lines().find(|l| l.contains("Slack é livre")).expect("orquestradora sem a linha do Slack livre");
        assert!(livre.contains("menos pessoa nova") && livre.contains("perguntar_ao_patrick"), "Slack livre sem a exceção: {livre}");
        let t = trabalhador("dev-dados", Some("revisor-dados"), "CARD #7", "");
        let sem_licenca = t.lines().find(|l| l.contains("sem pedir licença")).expect("trabalhador sem a linha do Slack");
        assert!(sem_licenca.contains("pessoa nova") && sem_licenca.contains("só pela orquestradora"), "{sem_licenca}");
    }

    #[test]
    fn prompts_do_trabalhador_e_do_revisor() {
        let t = trabalhador("dev-dados", Some("revisor-dados"), "CARD #7 · hello", "use a data de hoje");
        for trecho in ["Cadeira: dev-dados", "CARD #7 · hello", "'revisao'", "prova", "não aprova", "o de alto risco chega ao Patrick, que aprova",
                       "use a data de hoje", "frente da sua fila"] {
            assert!(t.contains(trecho), "prompt do trabalhador sem \"{trecho}\"");
        }
        assert!(!trabalhador("dev-dados", Some("revisor-dados"), "CARD #7", "  ").contains("Orientação"));
        let i = insistir(7, 3, "faltou a data no arquivo");
        assert!(i.starts_with("O Patrick reprovou o card #7 com insistir (lição #3): faltou a data no arquivo\n"), "{i}");
        assert!(i.contains("mover_card") && i.contains("'revisao'") && i.contains("lessons.md da sua cadeira"), "{i}");
        // E3: reprovado com outro destino (tirar_do_lote) e posto em lote novo não diz "com insistir".
        let a = reprovado_antes(3, "faltou a data no arquivo");
        assert!(a.starts_with("Este card foi reprovado antes (lição #3): faltou a data no arquivo\n"), "{a}");
        assert!(!a.contains("insistir") && a.contains("mover_card") && a.contains("'revisao'"), "{a}");
        let r = parecer("revisor-dados", 3, 7, "a", "CARD #7 · a", None);
        assert!(r.starts_with("Card #7 \"a\" está em Revisão e pede o seu parecer"), "{r}");
        for trecho in ["lote 3", "CARD #7 · a", "parecer_passa", "parecer_nao_passa", "40 bytes", "não move card", "Um card por vez", "encerre o turno"] {
            assert!(r.contains(trecho), "pedido de parecer sem \"{trecho}\"");
        }
        let a = agente("sid-1", "trabalhador-7", "orq-1", "trabalhador", None, None);
        assert!(a.contains("orq-1") && a.contains("orquestradora"));
        assert!(!a.contains("Cadeira:"), "sessão sem cadeira (da V1)");
        let c = agente("sid-2", "dev-dados", "orq-1", "trabalhador", Some("dev-dados"), Some(&no_rig("dados", true)));
        assert!(c.contains("Cadeira: dev-dados") && c.contains("cada sessão sua faz um card só") && c.contains("o próximo da fila abre uma sessão nova da cadeira"), "{c}");
        let q = agente("sid-3", "revisor-pessoal", "orq-1", "revisor", Some("revisor-pessoal"), Some(&no_rig("pessoal", false)));
        assert!(q.contains("Cadeira: revisor-pessoal") && q.contains("cada sessão sua dá o parecer de um card só") && q.contains("o próximo card abre uma sessão nova da cadeira"), "{q}");
        // §5: a cadeira sabe que o lessons.md dela volta pelo hook e que é gerado pelo código.
        for p in [&c, &q] {
            assert!(p.contains("lessons.md da sua cadeira") && p.contains("não edite"), "{p}");
        }
        assert!(!a.contains("lessons.md"), "sessão sem cadeira não tem lessons.md");
        // A revisora tem nome e endereço: a cadeira revisor-dados (não mais "o revisor do lote" da V1).
        for p in [&t, &c] {
            assert!(p.contains("revisor-dados") && p.contains("cadeira:revisor-dados"), "{p}");
        }
        for p in [t, r, a, c, q] {
            assert!(!p.to_lowercase().contains("chefe"), "vocabulário antigo: {p}");
        }
    }

    /// Fatia 17 (ADR 007): só o alto risco passa pela mesa antes de aplicar; o baixo risco é livre com o comando
    /// de desfazer; merge no repo do próprio time com CI verde e "passa" é livre. A orquestradora marca o risco e
    /// cria o par preparar→aplicar; a revisora confere o risco e só sobe; ninguém pergunta "producao".
    /// Fatia 03 (ADR 008): a seção RISCO DO CARD explica a marca "muda comportamento" e o caminho até o QA.
    #[test]
    fn orquestradora_sabe_da_marca_e_do_qa() {
        let o = orquestradora("sid", "/x", 3, 6);
        for trecho in ["muda_comportamento", "o QA", "em QA", "qa_sem_ambiente", "reenderecar_card", "mesa do Patrick depois dos dois \"passa\""] {
            assert!(o.contains(trecho), "prompt da orquestradora sem \"{trecho}\"");
        }
    }

    #[test]
    fn prompts_do_risco_do_adr_007() {
        for trecho in ["PRODUÇÃO (só o alto risco passa pela mesa antes de aplicar)", "comando de desfazer no papel",
                       "Merge no repo do próprio time com CI verde e \"passa\" é livre", "repo de outro time é alto risco"] {
            assert!(REGRAS.contains(trecho), "REGRAS sem \"{trecho}\"");
        }
        assert!(!REGRAS.contains("tipo \"producao\"") && !REGRAS.contains("Mudança em produção só depois do OK do Patrick"), "portão antigo de produção");
        let o = orquestradora("sid", "/x", 3, 6);
        for trecho in ["RISCO DO CARD", "criar_card com risco", "risco_motivo", "\"preparar\"", "\"aplicar\"", "depende_de do preparar",
                       "a revisora aprova sozinha", "decididos por ela"] {
            assert!(o.contains(trecho), "prompt da orquestradora sem \"{trecho}\"");
        }
        assert!(!o.contains("só em quatro casos: mudança em produção"), "produção não é mais pergunta");
        let r = parecer("revisor-dados", 3, 7, "a", "CARD #7 · a", None);
        for trecho in ["Confira o risco", "risco_alto", "nunca baixa", "risco normal vai a Feito"] {
            assert!(r.contains(trecho), "pedido de parecer sem \"{trecho}\": {r}");
        }
        let dev = agente("sid", "dev-dados", "orq", "trabalhador", Some("dev-dados"), Some(&no_rig("dados", true)));
        assert!(!dev.contains("tipo producao") && dev.contains("alto risco"), "{dev}");
        let t = trabalhador("dev-dados", Some("revisor-dados"), "CARD #7", "");
        assert!(t.contains("o de alto risco chega ao Patrick") && t.contains("comando de desfazer"), "{t}");
    }

    /// Fatia 09: a dev entrega o papel (resumo humano, suposições, prova); a revisora confere a prova e o "não
    /// passa" volta à dev sem passar pelo Patrick; quem faz card só pergunta travada de verdade; a orquestradora
    /// lê os exemplos [estilo].
    #[test]
    fn prompts_do_papel_e_do_aprendizado_do_estilo() {
        let t = trabalhador("dev-dados", Some("revisor-dados"), "CARD #7", "");
        for trecho in ["papel da entrega", "resumo", "linguagem humana", "sem jargão de terminal", "suposicoes", "assumi X porque Y",
                       "prova", "links, ids, números e uma linha de resultado", "Sem resumo e prova, ou acima dos limites, a entrega é recusada",
                       "400 caracteres", "500 caracteres", "600 caracteres", "comentar_card tipo evidencia ou doc", "o que o Patrick está aprovando", "confere a prova",
                       "\"não passa\" volta o card à frente da sua fila", "o \"passa\" aprova o card de risco normal", "Decida sozinha"] {
            assert!(t.contains(trecho), "prompt do trabalhador sem \"{trecho}\": {t}");
        }
        let r = parecer("revisor-dados", 3, 7, "a", "CARD #7 · a", None);
        for trecho in ["Confira a prova antes de tudo", "não comprova é \"não passa\"", "suposições se sustentam",
                       "volta sozinho à frente da fila da dev", "sem passar pelo Patrick", "o de alto risco com \"passa\" chega ao Patrick",
                       "A primeira linha é \"Veredito: ...\", com até 200 caracteres", "Nas linhas de baixo vai o detalhe"] {
            assert!(r.contains(trecho), "pedido de parecer sem \"{trecho}\": {r}");
        }
        // V2.4: a prova do papel é curta; a saída fica nas notas do card, que a revisora confere com ver_card.
        for trecho in ["links, ids, números e uma linha de resultado", "ver_card", "notas evidencia e doc",
                       "a prova que só aponta para o card, sem link, id ou número verificável", "Prova curta com a evidência no card não é motivo de \"não passa\""] {
            assert!(r.contains(trecho), "pedido de parecer sem \"{trecho}\": {r}");
        }
        assert!(!r.contains("saída de query, link do PR, run, print"), "{r}");
        let n = nao_passa(7, Some(4), Some("revisor-dados"), "faltou o print do run");
        assert!(n.starts_with("A revisora do seu rig (cadeira:revisor-dados) deu \"não passa\" no card #7 (lição #4): faltou o print do run\n"), "{n}");
        assert!(n.contains("sem passar pelo Patrick") && n.contains("mover_card") && n.contains("lessons.md da sua cadeira"), "{n}");
        assert!(nao_passa(7, None, None, "x").starts_with("A revisora do seu rig deu \"não passa\" no card #7: x"));
        // Fatia 03: o "não passa" do QA diz que foi o QA e que a correção passa de novo pelo revisor e pelo QA.
        let q = nao_passa_do_qa(7, Some(5), Some("qa-dados"), "no sandbox a coluna vem nula");
        assert!(q.starts_with("O QA do seu rig (cadeira:qa-dados) deu \"não passa\" no card #7 (lição #5): no sandbox a coluna vem nula\n"), "{q}");
        assert!(q.contains("pelo revisor e pelo QA") && q.contains("mover_card") && q.contains("lessons.md da sua cadeira"), "{q}");
        // Perguntas: quem faz card decide e registra a suposição; só pergunta travada de verdade.
        let dev = agente("sid", "dev-dados", "orq", "trabalhador", Some("dev-dados"), Some(&NoRig { rig: "dados".into(), revisora: None, leitoras: vec![], escreve: true }));
        for trecho in ["PERGUNTAS: você decide sozinha", "[estilo]", "assumi X porque Y", "travada de verdade", "tipo credencial", "não é pergunta", "Decisão comum não é pergunta"] {
            assert!(dev.contains(trecho), "prompt da dev sem \"{trecho}\"");
        }
        let rev = agente("sid", "revisor-dados", "orq", "revisor", Some("revisor-dados"), None);
        assert!(!rev.contains("PERGUNTAS:"), "a revisora não pergunta ao Patrick");
        // As regras comuns não mandam mais toda decisão sem registro ao Patrick.
        assert!(!REGRAS.contains("tipo \\\"negocio\\\"") && !REGRAS.contains("use perguntar_ao_patrick com tipo \"negocio\""), "REGRAS ainda manda decisão ao Patrick");
        assert!(PESSOAL.contains("decida com base nas lições e registre a suposição") && !PESSOAL.contains("Decisões sem registro vão para perguntar_ao_patrick"));
        let o = orquestradora("sid", "/x", 3, 6);
        for trecho in ["As lições [estilo]", "aprovados de primeira", "só o card de alto risco com parecer \"passa\" chega a ele".to_lowercase().as_str(), "volta sozinho à frente da fila da dev do rig"] {
            assert!(o.to_lowercase().contains(&trecho.to_lowercase()), "prompt da orquestradora sem \"{trecho}\"");
        }
    }

    /// Fatia 20: a ferramenta Workflow só sai quando o USUÁRIO pede orquestração multiagente; o prompt de
    /// sistema não conta. A autorização do Patrick vai, em primeira pessoa, nas mensagens que o Maestro manda
    /// (turno do usuário): o card, o parecer, o placar, a daily e a abertura da orquestradora.
    #[test]
    fn autorizacao_do_workflow_vai_na_mensagem_do_card_e_do_parecer() {
        for trecho in ["Patrick (pedido explícito, vale para este trabalho)", "ferramenta Workflow", "orquestração multiagente",
                       "investigação em paralelo, revisão em várias frentes ou a mesma checagem numa lista",
                       "script escrito para este problema", "nome próprio", "até 10 agentes", "tarefa de um passo", "só para contar"] {
            assert!(AUTORIZACAO_WORKFLOW.contains(trecho), "autorização sem \"{trecho}\"");
        }
        let t = trabalhador("dev-dados", Some("revisor-dados"), "CARD #7 · a", "missão");
        assert!(t.contains(AUTORIZACAO_WORKFLOW), "{t}");
        let ps = trabalhador("dev-pessoal", Some("revisor-pessoal"), "CARD #8 · lista", "");
        assert!(ps.contains(AUTORIZACAO_WORKFLOW), "card pessoal também: {ps}");
        let r = parecer("revisor-dados", 3, 7, "a", "CARD #7 · a", None);
        assert!(r.contains(AUTORIZACAO_WORKFLOW), "{r}");
    }

    /// Fatia 20: o prompt de sistema das cadeiras e da orquestradora diz que a autorização da mensagem vale,
    /// sem repeti-la (ela só conta no turno do usuário) e mantendo o "nunca só para contar".
    #[test]
    fn prompts_dizem_que_a_autorizacao_da_mensagem_vale() {
        let dev = agente("sid", "dev-dados", "orq", "trabalhador", Some("dev-dados"), Some(&no_rig("dados", true)));
        let o = orquestradora("o", "/p", 2, 4);
        for p in [&dev, &o] {
            assert!(p.contains("A autorização do Patrick para a ferramenta Workflow"), "{p}");
            assert!(p.contains("vale: use-a"), "{p}");
            assert!(p.contains("só para contar"), "{p}");
            assert!(!p.contains(AUTORIZACAO_WORKFLOW), "a autorização vai na mensagem, não no prompt de sistema");
        }
        assert!(o.contains("boot, placar e daily"), "{o}");
    }

    /// Fatia 21: a aprovação do Patrick no Chat vira aprovar_pelo_chat (com a frase dele), em vez de deixar o
    /// papel duplicado na mesa; reprovar continua só pela mesa.
    #[test]
    fn prompt_da_orquestradora_aprova_pelo_chat() {
        let o = orquestradora("o", "/p", 2, 4);
        for trecho in ["aprovar_pelo_chat", "frase dele", "reprovação continua só pela mesa", "copie do erro a frase dele", "citar #N"] {
            assert!(o.contains(trecho), "prompt da orquestradora sem \"{trecho}\"");
        }
    }

    #[test]
    fn parecer_pede_workflow_proprio_do_card() {
        let p = parecer("revisor-dados", 1, 42, "t", "brief", None);
        assert!(p.contains("PARECER COM WORKFLOW") && p.contains("parecer-<N>") && p.contains("sem SQL novo na plataforma de dados"), "{p}");
    }

    /// Fatia 04 (ADR 008): na reentrega o revisor olha só o diff desde a entrega anterior (a correção); na
    /// primeira entrega, o card inteiro.
    #[test]
    fn parecer_da_reentrega_pede_so_o_diff_desde_a_entrega_anterior() {
        let primeira = parecer("revisor-dados", 3, 7, "a", "CARD #7 · a", None);
        assert!(!primeira.contains("diff desde a entrega anterior"), "{primeira}");
        let r = parecer("revisor-dados", 3, 7, "a", "CARD #7 · a", Some(41));
        assert!(r.contains("reentrega") && r.contains("só o diff desde a entrega anterior") && r.contains("nota entrega #41"), "{r}");
    }

    /// Fatia 04 (ADR 008): o pedido de teste ao QA traz o ambiente da cadeira (`teste`), só dev/sandbox, e o
    /// formato do parecer (Veredito, Ambiente, matriz de cenários, o que não deu para testar), com qa_passa e
    /// qa_nao_passa; um card por sessão.
    #[test]
    fn parecer_do_qa_traz_o_ambiente_e_o_formato() {
        let q = parecer_qa("qa-pessoal", 3, 7, "a", "local, no worktree da equipe", "CARD #7 · a");
        for trecho in ["Card #7 \"a\"", "cadeira qa-pessoal", "Ambiente de teste da cadeira: local, no worktree da equipe", "dev/sandbox",
                       "nunca escreve em produção", "Veredito:", "Ambiente:", "cenário → como testou → esperado → obtido",
                       "caminho feliz, bordas e regressão", "não deu para testar", "qa_passa", "qa_nao_passa", "qa_sem_ambiente",
                       "não faz commit", "sessão nova", "CARD #7 · a", AUTORIZACAO_WORKFLOW] {
            assert!(q.contains(trecho), "prompt do QA sem \"{trecho}\": {q}");
        }
        let qa = agente("sid-4", "qa-pessoal", "orq-1", "qa", Some("qa-pessoal"), None);
        assert!(qa.contains("depois do \"passa\" do revisor") && qa.contains("sessão nova"), "{qa}");
    }

    /// Card: o pedido de parecer (primeira entrega e reentrega) traz as 5 checagens da revisora, depois da
    /// regra do workflow; o card de quem faz card, o QA e a orquestradora não as levam.
    #[test]
    fn parecer_traz_as_5_reprovacoes_que_mais_se_repetem() {
        let itens = CHECKLIST_PARECER.lines().filter(|l| l.chars().next().is_some_and(|c| c.is_ascii_digit()) && l.contains(". ")).count();
        assert_eq!(itens, 5, "{CHECKLIST_PARECER}");
        for chave in ["Critério a critério", "Fatos:", "Caminho de falha", "Desfazer:", "Consumidores:", "não passa"] {
            assert!(CHECKLIST_PARECER.contains(chave), "falta \"{chave}\"");
        }
        for p in [parecer("revisor-dados", 3, 7, "a", "CARD #7 · a", None), parecer("revisor-dados", 3, 7, "a", "CARD #7 · a", Some(9))] {
            let (w, c) = (p.find(PARECER_COM_WORKFLOW).unwrap(), p.find(CHECKLIST_PARECER).expect("sem checklist do parecer"));
            assert!(w < c, "{p}");
        }
        for p in [trabalhador("dev-dados", Some("revisor-dados"), "CARD #7 · a", ""), orquestradora("o", "/p", 3, 6),
                  parecer_qa("qa-dados", 3, 7, "a", "sandbox", "CARD #7 · a")] {
            assert!(!p.contains(CHECKLIST_PARECER), "{p}");
        }
    }

    /// Card: o card de quem faz card (dev e pesquisador) traz o checklist "antes de mover para revisão",
    /// de 4 a 7 itens numerados (: 7), antes do card; o prompt do revisor, do QA e da orquestradora não o levam.
    #[test]
    fn card_da_dev_traz_o_checklist_de_entrega() {
        let itens = CHECKLIST_ENTREGA.lines().filter(|l| l.chars().next().is_some_and(|c| c.is_ascii_digit()) && l.contains(". ")).count();
        assert!((4..=7).contains(&itens), "checklist com {itens} itens:\n{CHECKLIST_ENTREGA}");
        assert!(CHECKLIST_ENTREGA.starts_with("ANTES DE MOVER PARA REVISÃO"));
        for chave in ["Um critério = uma prova", "id ou o link do run feito depois do deploy", "Desfazer conferido", "Caminho de falha", "Fatos conferidos", "Sem bastidor", "Consumidores contados"] {
            assert!(CHECKLIST_ENTREGA.contains(chave), "falta \"{chave}\" no checklist");
        }
        for t in [trabalhador("dev-dados", Some("revisor-dados"), "CARD #7 · a", ""), trabalhador("pesquisador-gcp", None, "CARD #8 · b", "m")] {
            let (c, b) = (t.find(CHECKLIST_ENTREGA).expect("sem checklist"), t.find("CARD #").unwrap());
            assert!(c < b, "o checklist vem antes do card: {t}");
            //: entre os itens e o checklist vão a regra do código de agente e () a do repo fora da pasta.
            let r = t[..c].strip_suffix(REPO_FORA_DA_PASTA).expect("a regra do repo fora da pasta vem logo antes do checklist");
            let r = r.strip_suffix(CODIGO_AGENTE_CADEIRA).expect("a regra do código de agente vem antes dela");
            assert!(r.ends_with("numa sessão nova.\n"), "{t}");
        }
        let nr = NoRig { rig: "dados".into(), escreve: true, leitoras: vec![], revisora: Some("revisor-dados".into()) };
        for p in [
            orquestradora("o", "/p", 3, 6),
            parecer("revisor-dados", 3, 7, "a", "CARD #7 · a", None),
            parecer_qa("qa-dados", 3, 7, "a", "sandbox", "CARD #7 · a"),
            agente("s", "revisor-dados", "o", "revisor", Some("revisor-dados"), Some(&nr)),
            agente("s", "qa-dados", "o", "qa", Some("qa-dados"), Some(&nr)),
        ] {
            assert!(!p.contains("ANTES DE MOVER PARA REVISÃO"), "{p}");
        }
    }

}
