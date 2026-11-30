"""Testes da revisa-orquestradora. Nenhum chama o LLM: o claude -p é trocado por um falso."""
from __future__ import annotations

import json
import sqlite3
import sys
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import agente  # noqa: E402
import entrada  # noqa: E402
import revisa_orquestradora as ro  # noqa: E402

H = 3600 * 1000
ORQ = "orq-1"


def envelope(resultado, **kw) -> str:
    return json.dumps({"type": "result", "subtype": "success", "is_error": False, "result": resultado, **kw})


def item(**kw) -> dict:
    base = {"citacao": "depois vêm os cards de migração e de desligamento", "fonte": "state",
            "porque": "o #556 foi a Feito e não há card novo", "cards": [556, 315]}
    return {**base, **kw}


# ---------- parser (agente.ler_saida) ----------

def test_parser_valido_ordena_cards():
    itens, erro = agente.ler_saida(envelope(json.dumps({"itens": [item(cards=[556, 315, 556])]})))
    assert erro is None and itens[0]["cards"] == [315, 556] and itens[0]["fonte"] == "state"


def test_parser_lista_vazia():
    assert agente.ler_saida(envelope('{"itens": []}')) == ([], None)


def test_parser_aceita_bloco_de_codigo():
    itens, erro = agente.ler_saida(envelope('```json\n{"itens": [' + json.dumps(item()) + ']}\n```'))
    assert erro is None and len(itens) == 1


@pytest.mark.parametrize("stdout,trecho", [
    ("isto não é json", "envelope"),
    ("[1, 2]", "não é objeto"),
    (json.dumps({"type": "result", "subtype": "error_max_turns", "is_error": True}), "com erro"),
    (json.dumps({"type": "result", "subtype": "success", "is_error": False}), "sem result"),
    (envelope("Aqui estão os itens: nenhum"), "não é JSON"),
    (envelope('{"items": []}'), "sem a lista itens"),
    (envelope('{"itens": ["texto"]}'), "não é objeto"),
    (envelope(json.dumps({"itens": [item(citacao="")]})), "sem citacao"),
    (envelope(json.dumps({"itens": [item(porque=None)]})), "sem citacao ou porque"),
    (envelope(json.dumps({"itens": [item(fonte="mensagem 12")]})), "fonte inválida"),
    (envelope(json.dumps({"itens": [item(fonte="msg:abc")]})), "fonte inválida"),
    (envelope(json.dumps({"itens": [item(cards=["556"])]})), "cards inválido"),
    (envelope(json.dumps({"itens": [item(cards=[True])]})), "cards inválido"),
])
def test_parser_rejeita_json_invalido(stdout, trecho):
    itens, erro = agente.ler_saida(stdout)
    assert itens is None and trecho in erro


def test_parser_corta_em_8_itens():
    itens, erro = agente.ler_saida(envelope(json.dumps({"itens": [item(fonte=f"msg:{i}") for i in range(12)]})))
    assert erro is None and len(itens) == agente.MAX_ITENS


def test_chamar_usa_a_pasta_da_rotina_e_json(monkeypatch):
    visto = {}

    def falso(cmd, **kw):
        visto.update(cmd=cmd, **kw)
        return type("R", (), {"returncode": 0, "stdout": envelope('{"itens": []}'), "stderr": ""})()
    monkeypatch.setattr(agente.subprocess, "run", falso)
    rc, out, _ = agente.chamar("entrada")
    assert rc == 0 and visto["cwd"] == agente.PASTA and visto["input"] == "entrada"
    cmd = visto["cmd"]
    assert cmd[cmd.index("--output-format") + 1] == "json" and cmd[cmd.index("--tools") + 1] == ""
    assert cmd[cmd.index("--system-prompt") + 1] == agente.PROMPT.read_text()


# ---------- conferência, chave e repetição ----------

TEXTO = ("=== STATE.md ===\nO **#556** faz o inventário; depois vêm os cards de migração e de desligamento.\n"
         "[msg:10] 17/11 08:00 orquestradora → patrick: Quando o inventário fechar, te mando o plano até o zero.\n")


def test_citacao_confere_ignora_negrito_aspas_e_reticencias():
    tn = ro.normal(TEXTO)
    assert ro.citacao_confere("O #556 faz o inventário; depois vêm os cards de migração", tn)
    assert ro.citacao_confere("“Quando o inventário fechar… plano até o zero”", tn)
    assert not ro.citacao_confere("te mando o plano amanhã cedo, sem falta", tn)
    assert not ro.citacao_confere("o zero", tn)  # curta demais


def test_conferir_descarta_fonte_ou_citacao_inventada():
    ok, fora = ro.conferir([
        item(),
        item(fonte="msg:10", citacao="Quando o inventário fechar, te mando o plano"),
        item(fonte="msg:99", citacao="Quando o inventário fechar, te mando o plano"),  # msg que não está na entrada
        item(citacao="prometi criar o card de rotação de segredos"),  # citação que não está no texto
    ], TEXTO)
    assert [i["fonte"] for i in ok] == ["state", "msg:10"] and len(fora) == 2


def test_citacao_do_aviso_antigo_nao_vale():
    texto = TEXTO + entrada.AVISADOS + "\n17/11 10:00: - [state] \"prometo rotacionar as chaves do cofre hoje\""
    ok, fora = ro.conferir([item(citacao="prometo rotacionar as chaves do cofre hoje")], texto)
    assert not ok and len(fora) == 1


def test_chave_pelos_cards_e_sem_card_pela_fonte():
    assert ro.chave(item(cards=[315, 556])) == "cards:315,556"  # o parser já entrega os cards ordenados
    k = ro.chave(item(cards=[], fonte="msg:10"))
    assert k.startswith("msg:10:") and k == ro.chave(item(cards=[], fonte="msg:10", citacao=item()["citacao"].upper()))


def test_repete_so_depois_de_24h_e_sem_duplicata():
    T = 100 * H
    a, b = item(cards=[315, 556]), item(cards=[577], fonte="msg:10", citacao="te mando o plano até o zero")
    assert ro.novos([a, b, dict(a)], {}, T) == [a, b]
    estado = {k: T for k in ro.chaves(a)}
    assert ro.novos([a, b], estado, T + 23 * H) == [b]
    assert ro.novos([a, b], estado, T + 24 * H) == [a, b]
    # o mesmo trecho citado com outra lista de cards também não volta em 24h
    assert ro.novos([item(cards=[556])], estado, T + H) == []
    # e o mesmo par de cards com outro trecho também não
    assert ro.novos([item(cards=[315, 556], citacao="outro trecho sobre os mesmos cards")], estado, T + H) == []


def test_poda_estado_de_7_dias():
    T = 1000 * H
    assert ro.podar({"velho": T - 8 * 24 * H, "novo": T - H}, T) == {"novo": T - H}


# ---------- entrada (banco sintético) ----------

def banco(tmp_path: Path) -> Path:
    db = tmp_path / "m.db"
    con = sqlite3.connect(db)
    con.executescript("""
    CREATE TABLE sessions(id TEXT PRIMARY KEY, role TEXT, cadeira TEXT);
    CREATE TABLE messages(id INTEGER PRIMARY KEY, ts INTEGER, from_sid TEXT, to_sid TEXT, text TEXT);
    CREATE TABLE card_notes(id INTEGER PRIMARY KEY, card_id INTEGER, ts INTEGER, sid TEXT, kind TEXT, text TEXT);
    CREATE TABLE cards(id INTEGER PRIMARY KEY, tipo TEXT, pai_id INTEGER, status TEXT, done_at INTEGER,
      created_at INTEGER, bloqueio TEXT, depende_de INTEGER, title TEXT, arquivado TEXT);
    """)
    T = 1000 * H
    con.executemany("INSERT INTO sessions VALUES (?,?,?)",
                    [(ORQ, "orquestradora", None), ("dev-1", "worker", "dev-gcp"), ("rev-1", "worker", "revisor-gcp")])
    con.executemany("INSERT INTO messages VALUES (?,?,?,?,?)", [
        (1, T - 2 * H, ORQ, "patrick", "Quando o inventário fechar, te mando o plano até o zero."),
        (2, T - H, "patrick", ORQ, "manda o plano"),
        (3, T - H, "rotina:fio-solto", ORQ, "Fio solto (1): ..."),
        (4, T - 30 * H, ORQ, "patrick", "mensagem velha"),
        (5, T - H, "maestro", "dev-1", "boot da cadeira"),
        (6, T + H, ORQ, "patrick", "depois de T"),
        (7, T - 3 * H, "rotina:revisa-orquestradora", ORQ, "Revisa-orquestradora (1): aviso antigo sobre o #556"),
        (8, T - 25 * H, "rotina:revisa-orquestradora", ORQ, "Revisa-orquestradora (1): aviso de anteontem"),
    ])
    con.executemany("INSERT INTO cards VALUES (?,?,?,?,?,?,?,?,?,?)", [
        (315, "pedido", None, "aberto", None, T - 100 * H, None, None, "Migração GCP", None),
        (556, "card", 315, "feito", T - 3 * H, T - 4 * H, None, None, "Inventário", None),
        (100, "card", 315, "feito", T - 50 * H, T - 60 * H, None, None, "Velho feito", None),
        (101, "card", 315, "feito", T + 5 * H, T - 60 * H, None, None, "Feito depois de T", None),
        (102, "card", 315, "a_fazer", None, T - 60 * H, "esperando PR", None, "Bloqueado", None),
        (103, "card", 315, "a_fazer", None, T + H, None, None, "Criado depois de T", None),
    ])
    con.executemany("INSERT INTO card_notes VALUES (?,?,?,?,?,?)", [
        (1, 556, T - 3 * H - 60000, "dev-1", "entrega", "Inventário pronto; card de alto risco à parte para os segredos"),
        (2, 556, T - 3 * H, "rev-1", "parecer_passa", "Veredito: passa."),
        (3, 556, T - 3 * H, "dev-1", "evidencia", "saída longa"),
        (4, 101, T - 2 * H, "dev-1", "entrega", "entreguei o 101"),
    ])
    con.commit()
    con.close()
    return db


def test_entrada_recorta_24h_e_marca_fontes(tmp_path):
    con = entrada.abrir(banco(tmp_path))
    T = 1000 * H
    txt = entrada.montar(con, T, "## STATE\n#556 depois vêm os cards", ao_vivo=False)
    assert "[msg:1]" in txt and "[msg:2]" in txt and "Patrick → orquestradora: manda o plano" in txt
    for fora in ("[msg:3]", "[msg:4]", "[msg:5]", "[msg:6]", "[nota:3]", "[card:100]", "[card:103]"):
        assert fora not in txt, fora
    assert "[nota:1]" in txt and "[nota:2]" in txt and "#556 depois vêm os cards" in txt
    assert "[card:556] Feito" in txt and "[card:101] Revisão" in txt  # no passado: entregue, Feito só depois de T
    assert "[card:102] A fazer" in txt
    # os avisos desta rotina de 24h vão no fim, sem marca de fonte; o de antes da janela não
    av = txt.split(entrada.AVISADOS)[1]
    assert "aviso antigo sobre o #556" in av and "anteontem" not in txt and "[msg:7]" not in txt


def test_entrada_ao_vivo_mostra_bloqueio(tmp_path):
    con = entrada.abrir(banco(tmp_path))
    txt = entrada.montar(con, 1000 * H, None, ao_vivo=True)
    assert "bloqueado: esperando PR" in txt and "(sem STATE.md)" in txt


def test_entrada_abre_so_leitura(tmp_path):
    con = entrada.abrir(banco(tmp_path))
    with pytest.raises(sqlite3.OperationalError):
        con.execute("INSERT INTO messages VALUES (99,0,'a','b','c')")


# ---------- rodada (main) com o claude falso ----------

class Rota(BaseHTTPRequestHandler):
    recebidos: list = []
    resposta = (200, {"id": 4242})

    def do_POST(self):
        corpo = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        Rota.recebidos.append((self.path, self.headers["Authorization"], corpo))
        cod, js = Rota.resposta
        self.send_response(cod)
        self.end_headers()
        self.wfile.write(json.dumps(js).encode())

    def log_message(self, *a):
        pass


@pytest.fixture
def rodada(tmp_path, monkeypatch):
    srv = HTTPServer(("127.0.0.1", 0), Rota)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    Rota.recebidos, Rota.resposta = [], (200, {"id": 4242})
    db = banco(tmp_path)
    state = tmp_path / "STATE.md"
    state.write_text("O #556 faz o inventário; depois vêm os cards de migração e de desligamento.")
    monkeypatch.setattr(ro, "URL_ROTINA", f"http://127.0.0.1:{srv.server_port}/api/orquestradora/rotina")
    monkeypatch.setattr(ro, "ESTADO", tmp_path / "estado.json")
    monkeypatch.setattr(ro, "token", lambda: "tok-falso")
    monkeypatch.setenv("FORCAR", "1")
    monkeypatch.setattr(sys, "argv", ["revisa_orquestradora.py", "--db", str(db), "--state", str(state)])
    resposta = {"stdout": envelope(json.dumps({"itens": [item()]}))}
    monkeypatch.setattr(agente, "chamar", lambda txt: (0, resposta["stdout"], ""))
    yield tmp_path, resposta
    srv.shutdown()


def rodar(capsys) -> dict:
    assert ro.main() == 0
    return json.loads(capsys.readouterr().out.strip().splitlines()[-1])


def test_envia_pela_rota_e_nao_repete(rodada, capsys):
    tmp, _ = rodada
    res = rodar(capsys)
    assert res["acao"] == "enviar" and res["id"] == "4242" and res["chaves"] == ["cards:315,556"]
    caminho, auth, corpo = Rota.recebidos[0]
    assert caminho == "/api/orquestradora/rotina" and auth == "Bearer tok-falso"
    assert corpo["origem"] == "revisa-orquestradora" and "depois vêm os cards" in corpo["texto"]
    assert "tok-falso" not in json.dumps(res)
    assert rodar(capsys)["acao"] == "nada_novo" and len(Rota.recebidos) == 1


def test_json_invalido_vai_ao_log_e_nao_manda(rodada, capsys):
    tmp, resposta = rodada
    resposta["stdout"] = envelope("Não achei nada de relevante hoje.")
    res = rodar(capsys)
    assert res["acao"] == "json_invalido" and "não é JSON" in res["erro"] and not Rota.recebidos
    assert not (tmp / "estado.json").exists()


def test_sem_item_nao_manda(rodada, capsys):
    _, resposta = rodada
    resposta["stdout"] = envelope('{"itens": []}')
    assert rodar(capsys)["acao"] == "nada_novo" and not Rota.recebidos


def test_citacao_inventada_nao_manda(rodada, capsys):
    _, resposta = rodada
    resposta["stdout"] = envelope(json.dumps({"itens": [item(citacao="prometo rotacionar as chaves hoje à noite")]}))
    res = rodar(capsys)
    assert res["acao"] == "nada_novo" and len(res["descartados"]) == 1 and not Rota.recebidos


def test_maestro_recusa_nao_grava_estado(rodada, capsys):
    tmp, _ = rodada
    Rota.resposta = (401, {"erro": "token"})
    res = rodar(capsys)
    assert res["via"] is None and res["erro"] == "recusado (401)" and "texto" in res
    assert not (tmp / "estado.json").exists()


def test_fora_do_horario(rodada, capsys, monkeypatch):
    monkeypatch.delenv("FORCAR")
    monkeypatch.setattr(ro, "no_horario", lambda T: False)
    assert rodar(capsys) == {"acao": "fora_do_horario"} and not Rota.recebidos


def test_horas_brt():
    from datetime import datetime
    def ms(h):
        return int(datetime(2026, 11, 17, h, 15, tzinfo=entrada.BRT).timestamp() * 1000)
    assert [h for h in range(24) if ro.no_horario(ms(h))] == [10, 15, 20]
