"""Testes da rotina vps-saude: classificação dos casos, a decisão (sem credencial, desligada de propósito, start,
log de atividade ilegível, sem_ssh só avisa, tailscaled antes do restart, esperas 15/30/60 em rodadas de 5 min,
aviso pendente e id) e a consulta de sessões vivas
no schema real do Maestro."""
import sqlite3
import sys
import time
import urllib.parse
from unittest import mock

import vps_saude as v

TS_OK = {"local": True, "peer": True, "ping": True}
TS_FORA = {"local": True, "peer": False, "ping": False}
SSH = {"uptime_s": 100, "disco": 50, "mem_livre": 60, "load": "1", "claude": ["aaaaaaaa-0000-0000-0000-000000000001"]}
VIVA = {"id": "aaaaaaaa-0000-0000-0000-000000000001", "cadeira": "dev-dados", "card": 7}
ORFA = {"id": "bbbbbbbb-0000-0000-0000-000000000002", "cadeira": "dev-gcp", "card": 8}
CONF = {**v.PADRAO_AZ, "token": "t", "via": "service principal", "AZURE_CLIENT_ID": "minha-sp"}
LIGOU = {"op": "start", "caller": "p@x", "quando": "2026-11-01T10:00:00Z"}   # último evento: alguém ligou


def ev(op, caller):
    return {"op": op, "caller": caller, "quando": "2026-11-20T10:00:00Z"}


PROPRIA = ev("deallocate", "minha-sp")   # a última parada no log é da própria rotina: o único deallocated que religa


def test_classifica_ok_degradada_sem_ssh_fora():
    assert v.classificar(TS_OK, SSH, [VIVA])["caso"] == "ok"
    d = v.classificar(TS_OK, {**SSH, "disco": 95}, [VIVA, ORFA])
    assert d["caso"] == "degradada" and "disco / em 95%" in d["problemas"][0] and "dev-gcp (card #8" in d["problemas"][1]
    assert v.classificar(TS_OK, None, [])["caso"] == "sem_ssh"
    assert v.classificar(TS_FORA, None, [])["caso"] == "fora"
    assert "não está na tailnet" in v.classificar({"local": True, "peer": None, "ping": False}, None, [])["problemas"][0]


def fora():
    return v.classificar(TS_FORA, None, [])


def test_uma_falha_nao_age():
    est = {}
    assert v.decidir(est, fora(), 1000, azure=lambda: (CONF, "")) == ([], None)
    assert est["falhas"] == 1


def test_sem_credencial_avisa_o_que_falta():
    est = {"falhas": 1}
    av, acao = v.decidir(est, fora(), 1000, azure=lambda: (None, "não há credencial Azure no Mac"))
    assert acao is None and av[0][0] == "sem_credencial" and "credencial Azure" in av[0][1]


def test_desligada_de_proposito_nao_religa():
    est = {"falhas": 1}
    with mock.patch.object(v, "estado_vm", return_value="deallocated"), \
         mock.patch.object(v, "quem_desligou", return_value=(True, ev("deallocate", "alguem@exemplo.com"))):
        av, acao = v.decidir(est, fora(), 1000, azure=lambda: (CONF, ""))
    assert acao is None and av[0][0] == "de_proposito" and "alguem@exemplo.com" in av[0][1]
    assert est["de_proposito"]["autor"] == "alguem@exemplo.com"


def test_quem_parou_decide_start_ou_aviso():
    """Parecer da reentrega 4, bloqueantes 2 e 3: caller vazio é de propósito; deallocated sem o deallocate no log
    (atraso do log) não religa; stopped só religa 30 min depois da queda, relendo o log."""
    casos = [  # (pw, último evento, minutos desde a queda, esperado)
        ("deallocated", ev("deallocate", None), 60, "de_proposito"),
        ("deallocated", ev("deallocate", ""), 60, "de_proposito"),
        ("stopped", ev("powerOff", None), 60, "de_proposito"),
        ("deallocated", LIGOU, 60, "sem_autor"),            # deallocate ainda fora do log
        ("deallocated", PROPRIA, 0, "start"),
        ("stopped", None, 10, None),                        # espera o log
        ("stopped", LIGOU, 25, None),
        ("stopped", None, 30, "start"),
        ("stopped", ev("start", "p@x"), 45, "start"),
    ]
    for pw, ult, desde, esperado in casos:
        est = {"falhas": 1, "caiu_em": 10_000 - desde * 60}
        with mock.patch.object(v, "estado_vm", return_value=pw), \
             mock.patch.object(v, "quem_desligou", return_value=(True, ult)):
            av, acao = v.decidir(est, fora(), 10_000, azure=lambda: (CONF, ""))
        obtido = acao or (av[0][0] if av else None)
        assert obtido == esperado, (pw, ult, desde, obtido)
        if esperado == "de_proposito":
            assert est["de_proposito"]["autor"] and "sem nome" in av[0][1] if not (ult or {}).get("caller") else True


def test_stopped_com_poweroff_atrasado_no_log_nao_religa():
    """O powerOff entra no log 15 min depois: nas rodadas antes dos 30 min nada acontece; depois, de_proposito."""
    t0, est, acoes = 100_000, {}, []
    for r in range(12):
        t = t0 + r * 300
        ult = ev("powerOff", "alguem@x") if r >= 3 else LIGOU
        with mock.patch.object(v, "estado_vm", return_value="stopped"), \
             mock.patch.object(v, "quem_desligou", return_value=(True, ult)):
            av, acao = v.decidir(est, fora(), t, azure=lambda: (CONF, ""))
        acoes += [acao] if acao else []
    assert acoes == [] and est["de_proposito"]["autor"] == "alguem@x"


def test_desalocada_sem_evento_nos_90_dias_nao_religa():
    est = {"falhas": 1}
    with mock.patch.object(v, "estado_vm", return_value="deallocated"), \
         mock.patch.object(v, "quem_desligou", return_value=(True, None)):
        av, acao = v.decidir(est, fora(), 1000, azure=lambda: (CONF, ""))
    assert acao is None and av[0][0] == "sem_autor" and not est.get("tentativas")


def test_desligada_de_proposito_8_dias_depois_continua_sem_start():
    """Parecer da reentrega 3, bloqueante 1: com a janela de 7 dias, a VM desalocada de propósito era ligada no 8º dia.
    Simula 8 dias de rodadas de 5 min com o log de atividade (arm falso): o filtro pede 90 dias; e mesmo que o log
    perca o evento, o autor guardado no estado segura."""
    t0 = 1_800_000_000
    evento = {"status": {"value": "Succeeded"}, "caller": "alguem@exemplo.com",
              "eventTimestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(t0 - 600)),
              "operationName": {"value": "Microsoft.Compute/virtualMachines/deallocate/action"}}
    arm = mock.Mock(return_value=(200, {"value": [evento]}))
    est, acoes, chaves = {}, [], set()
    with mock.patch.object(v, "estado_vm", return_value="deallocated"), mock.patch.object(v, "arm", arm):
        for r in range(8 * 288):
            if r == 288:
                arm.return_value = (200, {"value": []})   # o evento sumiu do log: o estado continua valendo
            av, acao = v.decidir(est, fora(), t0 + r * 300, azure=lambda: (CONF, ""))
            acoes += [acao] if acao else []
            chaves |= {a[0] for a in av}
    assert acoes == [] and chaves == {"de_proposito"} and est["de_proposito"]["autor"] == "alguem@exemplo.com"
    desde = urllib.parse.unquote(arm.call_args_list[0].args[2]).split("eventTimestamp ge '")[1][:10]
    assert desde == time.strftime("%Y-%m-%d", time.gmtime(t0 - 89 * 86400))
    v.decidir(est, v.classificar(TS_OK, SSH, [VIVA]), t0 + 9 * 86400)
    assert est["de_proposito"] is None   # alguém religou: a marca sai


def test_log_de_atividade_ilegivel_nao_religa():
    """Bloqueante do parecer: sem Reader (403) a rotina não pode tratar como "ninguém desligou"."""
    est = {"falhas": 1}
    with mock.patch.object(v, "estado_vm", return_value="deallocated"), \
         mock.patch.object(v, "arm", return_value=(403, {})):
        av, acao = v.decidir(est, fora(), 1000, azure=lambda: (CONF, ""))
    assert acao is None and av[0][0] == "log_atividade_erro" and est.get("tentativas") is None


def test_quem_desligou_separa_erro_de_nenhum_evento_e_pega_o_ultimo_com_paginas():
    with mock.patch.object(v, "arm", return_value=(403, {})):
        assert v.quem_desligou(CONF, 1000) == (False, None)
    with mock.patch.object(v, "arm", return_value=(200, {"value": []})):
        assert v.quem_desligou(CONF, 1000) == (True, None)
    def e(op, ts, caller="p@x", st="Succeeded"):
        return {"status": {"value": st}, "eventTimestamp": ts, "caller": caller,
                "operationName": {"value": f"Microsoft.Compute/virtualMachines/{op}/action"}}
    pag1 = {"value": [e("deallocate", "2026-10-01T10:00:00Z")],
            "nextLink": "https://management.azure.com/subscriptions/x/pagina2?skipToken=1"}
    pag2 = {"value": [e("start", "2026-10-20T10:00:00Z", "q@x"), e("powerOff", "2026-11-01T10:00:00Z", "r@x", "Failed")]}
    arm = mock.Mock(side_effect=[(200, pag1), (200, pag2)])
    with mock.patch.object(v, "arm", arm):
        assert v.quem_desligou(CONF, 1000) == (True, {"op": "start", "caller": "q@x", "quando": "2026-10-20T10:00:00Z"})
    assert arm.call_args_list[1].args[2] == "/subscriptions/x/pagina2?skipToken=1"
    with mock.patch.object(v, "arm", side_effect=[(200, pag1), (500, {})]):
        assert v.quem_desligou(CONF, 1000) == (False, None)   # página 2 falhou: na dúvida, não religa


def test_sem_ssh_so_avisa_nunca_reinicia_nem_consulta_azure():
    azure = mock.Mock(return_value=(CONF, ""))
    est = {}
    sem_ssh = v.classificar(TS_OK, None, [])
    for r in range(10):
        av, acao = v.decidir(est, sem_ssh, r * 300, azure=azure)
        assert acao is None
    assert av[0][0] == "sem_ssh" and not azure.called


def test_ligada_e_inalcancavel_tailscaled_antes_do_restart():
    with mock.patch.object(v, "estado_vm", return_value="running"):
        est = {"falhas": 1}
        assert v.decidir(est, fora(), 0, azure=lambda: (CONF, ""))[1] is None              # 2ª rodada
        assert v.decidir(est, fora(), 300, azure=lambda: (CONF, ""))[1] == "tailscaled"    # 3ª rodada
        assert v.decidir(est, fora(), 600, azure=lambda: (CONF, ""))[1] is None            # esperando 15 min
        assert v.decidir(est, fora(), 300 + 15 * 60, azure=lambda: (CONF, ""))[1] == "restart"


def test_rodadas_de_5_min_esperam_15_30_60_e_so_entao_desistem():
    acoes, desistiu_em = [], None
    with mock.patch.object(v, "estado_vm", return_value="deallocated"), \
         mock.patch.object(v, "quem_desligou", return_value=(True, PROPRIA)):
        est = {"falhas": 1}
        for r in range(40):
            t = r * 300
            av, acao = v.decidir(est, fora(), t, azure=lambda: (CONF, ""))
            if acao:
                acoes.append(t // 60)
            if av and av[0][0] == "desistiu" and desistiu_em is None:
                desistiu_em = t // 60
    assert acoes == [0, 15, 45]          # esperas de 15 e 30 min entre as tentativas
    assert desistiu_em == 105            # 60 min depois da 3ª


def test_voltou_avisa_e_a_queda_so_expira_2h_depois_do_ultimo_fora():
    est = {"falhas": 4, "tentativas": [1, 2], "caiu_em": 1000, "desistiu": True, "ultimo_fora": 4700}
    av, acao = v.decidir(est, v.classificar(TS_OK, SSH, [VIVA]), 5000)
    assert acao is None and av[0][0] == "voltou"
    assert est["falhas"] == 0 and est["caiu_em"] is None and est["tentativas"] == [1, 2] and not est["desistiu"]
    assert v.decidir(est, v.classificar(TS_OK, SSH, [VIVA]), 4700 + 2 * 3600) == ([], None)
    assert est["tentativas"] == []


def test_sessoes_vivas_so_da_equipe_vps(tmp_path):
    db = tmp_path / "m.db"
    con = sqlite3.connect(db)
    con.executescript("""
      CREATE TABLE sessions(id TEXT PRIMARY KEY, status TEXT, card_id INTEGER, lote_id INTEGER, cadeira TEXT,
        created_at INTEGER DEFAULT 0);
      CREATE TABLE equipes(rig TEXT, pedido INTEGER, host TEXT);
      INSERT INTO equipes VALUES ('dados', 10, 'vps'), ('pessoal', 11, 'mac');
      INSERT INTO sessions(id,status,card_id,lote_id,cadeira) VALUES ('s1','ociosa',1,10,'dev-dados'), ('s2','hibernada',2,10,'dev-dados'),
        ('s3','trabalhando',3,11,'dev-pessoal'), ('s4','trabalhando',4,10,'revisor-dados');
      INSERT INTO sessions VALUES ('s5','trabalhando',5,10,'dev-dados', strftime('%s','now') * 1000);""")
    con.commit()
    con.close()
    assert sorted(s["id"] for s in v.sessoes_vivas_vps(db)) == ["s1", "s4"]


def test_aviso_sem_id_nao_conta_como_entregue():
    class R:
        status = 200
        def read(self): return b"{}"
        def __enter__(self): return self
        def __exit__(self, *a): return False
    with mock.patch.object(v, "token_maestro", return_value="x"), \
         mock.patch.object(v.urllib.request, "urlopen", return_value=R()):
        assert v.avisar("oi")["via"] is None


def test_voltou_fica_pendente_se_o_maestro_esta_fora(tmp_path, monkeypatch):
    monkeypatch.setattr(v, "ESTADO", tmp_path / "e.json")
    monkeypatch.setattr(v, "tailscale", lambda h: TS_OK)
    monkeypatch.setattr(v, "sonda_ssh_motivo", lambda h: (SSH, "", ""))
    monkeypatch.setattr(v, "sessoes_vivas_vps", lambda: [VIVA])
    monkeypatch.setattr(v.sys, "argv", ["x"])
    (tmp_path / "e.json").write_text('{"falhas": 3, "caiu_em": 1000}')
    monkeypatch.setattr(v, "avisar", lambda t: {"via": None, "erro": "Maestro fora do ar"})
    v.main()
    import json as _j
    est = _j.loads((tmp_path / "e.json").read_text())
    assert [p[0] for p in est["pendentes"]] == ["voltou"]
    enviados = []
    monkeypatch.setattr(v, "avisar", lambda t: enviados.append(t) or {"via": "orquestradora", "id": 1})
    v.main()
    assert len(enviados) == 1 and "de volta" in enviados[0]
    assert _j.loads((tmp_path / "e.json").read_text())["pendentes"] == []


def _fake(codigo):
    return [sys.executable, "-c", codigo]


URL = "https://login.tailscale.com/a/abc123"


def test_sonda_check_com_ssh_travado_mata_e_devolve_a_url_na_hora():
    """O ssh em modo check imprime o aviso e fica esperando (não sai com 255): a sonda tem de ver e matar."""
    cod = ("import sys,time; sys.stderr.write('# Tailscale SSH requires an additional check.\\n# To authenticate, "
           f"visit: {URL}\\n'); sys.stderr.flush(); time.sleep(60)")
    t0 = time.time()
    ssh, motivo, url = v.sonda_ssh_motivo("h", limite=25, cmd=_fake(cod))
    assert (ssh, motivo, url) == (None, "tailscale_check", URL) and time.time() - t0 < 5


def test_sonda_check_sem_url_desiste_em_3s():
    cod = "import sys,time; sys.stderr.write('# Tailscale SSH requires an additional check.\\n'); sys.stderr.flush(); time.sleep(60)"
    t0 = time.time()
    assert v.sonda_ssh_motivo("h", limite=25, cmd=_fake(cod))[1] == "tailscale_check" and time.time() - t0 < 6


def test_sonda_ok_e_travada_sem_check():
    ok = _fake("print('UP=5'); print('DISCO=61'); print('MEM=70'); print('LOAD=1'); print('CLAUDE=" + VIVA["id"] + "')")
    ssh, motivo, _ = v.sonda_ssh_motivo("h", cmd=ok)
    assert motivo == "" and ssh["disco"] == 61 and ssh["claude"] == [VIVA["id"]]
    assert v.sonda_ssh_motivo("h", limite=2, cmd=_fake("import time; time.sleep(60)"))[1] == "timeout"
    assert v.sonda_ssh_motivo("h", cmd=_fake("import sys; sys.exit(255)"))[1] == "ssh saiu com 255"


def test_sonda_usa_conexao_propria_como_o_pty():
    cmd = v.ssh_sonda_cmd("vps")
    assert "ControlPath=none" in cmd and "BatchMode=yes" in cmd


def test_check_avisa_com_url_e_safari_sem_contar_queda_nem_tocar_a_azure():
    azure = mock.Mock()
    cl = v.classificar(TS_OK, None, [], "tailscale_check", URL)
    assert cl["caso"] == "tailscale_check"
    est = {"falhas": 1}                                  # 1 rodada fora, sem queda declarada
    av, acao = v.decidir(est, cl, 0, azure=azure)
    assert acao is None and not azure.called and est["falhas"] == 0 and est.get("caiu_em") is None
    assert av[0][0] == "tailscale_check" and f"open -a Safari '{URL}'" in av[0][1] and "nunca no Chrome" in av[0][1]
    assert v.REPETIR["tailscale_check"] == 1800
    av, _ = v.decidir(est, v.classificar(TS_OK, SSH, [VIVA]), 300)
    assert [a[0] for a in av] == ["ssh_ok"]          # sem falso "voltou (fora desde...)"


def test_check_ou_sem_ssh_n_vezes_e_depois_fora_uma_vez_nao_age():
    azure = mock.Mock(return_value=(CONF, ""))
    for caso_ssh in [("tailscale_check", URL), ("timeout", "")]:
        est = {}
        for r in range(12):
            v.decidir(est, v.classificar(TS_OK, None, [], *caso_ssh), r * 300, azure=azure)
        av, acao = v.decidir(est, fora(), 12 * 300, azure=azure)
        assert acao is None and est["falhas"] == 1
        assert [x[0] for x in av] == ([] if caso_ssh[0] == "tailscale_check" else ["inalcancavel"])
    assert not azure.called


def test_orfa_so_avisa_na_segunda_rodada_seguida():
    est = {}
    cl = v.classificar(TS_OK, SSH, [VIVA, ORFA])
    assert v.decidir(est, cl, 0) == ([], None)                      # 1ª vez: pode estar subindo
    av, _ = v.decidir(est, cl, 300)
    assert av and "dev-gcp (card #8" in av[0][1]
    est2 = {}
    v.decidir(est2, cl, 0)
    assert v.decidir(est2, v.classificar(TS_OK, SSH, [VIVA]), 300) == ([], None)   # sumiu: nada


def _simular(padrao, rodadas, pw, azure):
    """Roda decidir com um padrão de casos repetido, rodadas de 5 min; devolve (ações em min, chaves de aviso)."""
    est, acoes, avisos = {}, [], []
    casos = {"fora": fora(), "sem_ssh": v.classificar(TS_OK, None, [], "timeout")}
    with mock.patch.object(v, "estado_vm", return_value=pw), \
         mock.patch.object(v, "quem_desligou", return_value=(True, PROPRIA)):
        for r in range(rodadas):
            av, acao = v.decidir(est, casos[padrao[r % len(padrao)]], r * 300, azure=azure)
            if acao:
                acoes.append(r * 5)
            avisos += [a[0] for a in av]
    return acoes, avisos, est


def test_oscilar_fora_e_sem_ssh_por_horas_nao_passa_de_3_acoes_e_desiste():
    """Parecer da reentrega 2: fora, fora, fora, sem_ssh por 4 h dava 12 restarts do tailscaled."""
    for pw in ("running", "deallocated"):
        acoes, avisos, est = _simular(["fora", "fora", "fora", "sem_ssh"], 48, pw, lambda: (CONF, ""))
        assert len(acoes) <= v.MAX_TENTATIVAS, (pw, acoes)
        assert "desistiu" in avisos and est["desistiu"], (pw, avisos)


def test_oscilar_1_para_1_avisa_sem_chamar_a_azure():
    azure = mock.Mock(return_value=(CONF, ""))
    acoes, avisos, est = _simular(["fora", "sem_ssh"], 24, "running", azure)
    assert acoes == [] and not azure.called
    assert "inalcancavel" in avisos and "sem_ssh" in avisos and est["inalcancavel_n"] == 24


def test_sem_ssh_e_check_nao_zeram_a_queda_em_curso_o_ok_encerra():
    est = {"tentativas": [1, 2], "desistiu": True, "caiu_em": 1, "falhas": 3, "ultimo_fora": 700}
    v.decidir(est, v.classificar(TS_OK, None, [], "timeout"), 1000, azure=mock.Mock())
    assert est["tentativas"] == [1, 2] and est["desistiu"] and est["caiu_em"] == 1 and est["falhas"] == 0
    v.decidir(est, v.classificar(TS_OK, None, [], "tailscale_check", URL), 1300, azure=mock.Mock())
    assert est["tentativas"] == [1, 2] and est["desistiu"] and est["inalcancavel_n"] == 0
    av, _ = v.decidir(est, v.classificar(TS_OK, SSH, [VIVA]), 1600)
    assert est["caiu_em"] is None and {"voltou", "ssh_ok"} <= {a[0] for a in av}
    v.decidir(est, v.classificar(TS_OK, SSH, [VIVA]), 700 + 2 * 3600)
    assert est["tentativas"] == [] and not est["desistiu"]


def _rodar(est, caso, t, pw="running"):
    with mock.patch.object(v, "estado_vm", return_value=pw), \
         mock.patch.object(v, "quem_desligou", return_value=(True, PROPRIA)):
        return v.decidir(est, caso, t, azure=lambda: (CONF, ""))


def test_queda_expira_depois_de_2h_viva_em_check_ou_sem_ssh_e_recomeca_pelo_tailscaled():
    """Parecer da reentrega 3, bloqueante 2: (F) desistiu → 48 h em check → queda nova ficava muda;
    (G) 1 tailscaled → 48 h em check → queda nova ia direto ao restart."""
    check = v.classificar(TS_OK, None, [], "tailscale_check", URL)
    sem_ssh = v.classificar(TS_OK, None, [], "timeout")
    for pw, viva in (("deallocated", check), ("running", check), ("running", sem_ssh)):
        est, t = {}, 0
        for _ in range(40):   # queda até desistir
            _rodar(est, fora(), t, pw); t += 300
        assert est["desistiu"], pw
        for _ in range(48 * 12):   # 48 h viva sem sessão nova
            _rodar(est, viva, t, pw); t += 300
        assert est["tentativas"] == [] and not est["desistiu"]
        acoes = []
        for _ in range(4):
            av, acao = _rodar(est, fora(), t, pw); t += 300
            acoes += [acao] if acao else []
            assert "desistiu" not in [a[0] for a in av]
        assert acoes == ["start" if pw == "deallocated" else "tailscaled"], (pw, acoes)
    est, t = {}, 0   # (G) com 1 tailscaled só
    for _ in range(3):
        _rodar(est, fora(), t); t += 300
    assert est["tentativas"]
    for _ in range(48 * 12):
        _rodar(est, check, t); t += 300
    acoes = [a for a in (_rodar(est, fora(), t + i * 300)[1] for i in range(4)) if a]
    assert acoes == ["tailscaled"]


def test_volta_depois_de_cada_acao_e_cai_de_novo_por_4h_no_maximo_3_acoes():
    """Parecer da reentrega 3, bloqueante 3: tailscaled → volta → cai, um a cada ~21 min, zerava as tentativas
    no "voltou" do main e dava 11 tailscaled em 4 h. Simula o main (decidir + o que ele faz quando voltou)."""
    est, acoes, ok = {}, [], v.classificar(TS_OK, SSH, [VIVA])
    t = 0
    while t < 4 * 3600:
        av, acao = _rodar(est, fora(), t)
        if acao:
            acoes.append(acao)
            est.update(falhas=0, caiu_em=None, ssh_problema=False, inalcancavel_n=0)   # main: voltou=True
            t += 300
            _rodar(est, ok, t)   # uma rodada ok e cai de novo
        t += 300
    assert acoes == ["tailscaled", "restart", "restart"] and est["desistiu"], acoes


def test_ok_limpa_os_carimbos_dos_avisos_de_queda():
    est = {"avisos": {"sem_credencial": 100, "inalcancavel": 100, "tailscale_check": 100, "degradada:1": 100}}
    v.decidir(est, v.classificar(TS_OK, SSH, [VIVA]), 200)
    assert set(est["avisos"]) == {"tailscale_check", "degradada:1"}


def test_sonda_fecha_os_descritores(recwarn):
    import gc
    import warnings
    warnings.simplefilter("always", ResourceWarning)
    for cod in ("print('UP=1')", "import time; time.sleep(60)"):
        v.sonda_ssh_motivo("h", limite=1, cmd=_fake(cod))
    gc.collect()
    assert not [w for w in recwarn if issubclass(w.category, ResourceWarning)]


def test_desistiu_ok_e_queda_nova_avisa_sem_reabrir_as_tentativas():
    """Parecer da reentrega 4, bloqueante 1: desistiu → 30 min ok → queda nova de 5 h ficava muda (carimbo de 6 h)."""
    est, t = {}, 0
    for _ in range(40):
        _rodar(est, fora(), t, "deallocated"); t += 300
    assert est["desistiu"]
    est["avisos"] = {"desistiu": t - 300}   # o main carimbou o aviso
    for _ in range(6):
        _rodar(est, v.classificar(TS_OK, SSH, [VIVA]), t); t += 300
    assert "desistiu" not in est["avisos"] and not est["desistiu"] and len(est["tentativas"]) == 3
    chaves, acoes = [], []
    for _ in range(60):
        av, acao = _rodar(est, fora(), t, "deallocated"); t += 300
        chaves += [a[0] for a in av]; acoes += [acao] if acao else []
    assert acoes == [] and "desistiu" in chaves


def test_blip_de_uma_rodada_fora_nao_segura_a_expiracao():
    """Parecer da reentrega 4, bloqueante 4: 1 rodada fora a cada 100 min mantinha as tentativas para sempre."""
    est, t = {}, 0
    for _ in range(3):
        _rodar(est, fora(), t); t += 300
    assert est["tentativas"]
    ok = v.classificar(TS_OK, SSH, [VIVA])
    for r in range(12 * 6):   # 6 h: ok com 1 rodada fora a cada 100 min
        _rodar(est, fora() if r % 20 == 19 else ok, t); t += 300
    assert est["tentativas"] == []
    acoes = [a for a in (_rodar(est, fora(), t + i * 300)[1] for i in range(4)) if a]
    assert acoes == ["tailscaled"]


def test_check_ou_sem_ssh_esquece_quem_desligou():
    for viva in (v.classificar(TS_OK, None, [], "tailscale_check", URL), v.classificar(TS_OK, None, [], "timeout")):
        est = {"de_proposito": {"autor": "a@x", "em": 1}}
        v.decidir(est, viva, 1000, azure=mock.Mock())
        assert est["de_proposito"] is None
