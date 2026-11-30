"""Testes da rotina fio-solto: os 5 detectores no schema real do Maestro (banco em memória), a reconstrução do estado
num instante passado, a regra de repetição (24h), o horário e a entrega (rota das rotinas, recusa, Maestro fora do ar).

Com FIO_SOLTO_DB_COPIA=<cópia do maestro.db de 17/11> roda também o caso real do #556."""
import json
import os
import sqlite3
from datetime import datetime
from pathlib import Path
from unittest import mock

import pytest

import fio_solto as f

H = f.H
SCHEMA = """
CREATE TABLE cards(id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT, title TEXT, description TEXT, criteria TEXT,
  status TEXT, assignee TEXT, reviewer TEXT, created_by TEXT, created_at INTEGER, updated_at INTEGER, done_at INTEGER,
  taskdex_synced INTEGER DEFAULT 0, delivered_by TEXT, tipo TEXT DEFAULT 'card', pai_id INTEGER, lote_id INTEGER,
  pasta TEXT, pessoal INTEGER DEFAULT 0, taskdex_url TEXT, origem TEXT, origem_ref TEXT, agenda_id INTEGER,
  arquivado TEXT, taskdex_dia TEXT, cadeira TEXT, depende_de INTEGER, risco TEXT, risco_motivo TEXT, bloqueio TEXT,
  muda_comportamento INTEGER);
CREATE TABLE card_notes(id INTEGER PRIMARY KEY AUTOINCREMENT, card_id INTEGER, ts INTEGER, sid TEXT, kind TEXT, text TEXT);
CREATE TABLE questions(id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER, task_id TEXT, sid TEXT, kind TEXT,
  question TEXT, answer TEXT, answered_at INTEGER, meta TEXT);
CREATE TABLE messages(id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER, task_id TEXT, from_sid TEXT, to_sid TEXT,
  text TEXT, delivered_at INTEGER);
CREATE TABLE sessions(id TEXT PRIMARY KEY, task_id TEXT, name TEXT, role TEXT, cwd TEXT, status TEXT, parent TEXT,
  created_at INTEGER, ended_at INTEGER, transcript TEXT, tokens_in INTEGER DEFAULT 0, tokens_out INTEGER DEFAULT 0,
  tokens_cache INTEGER DEFAULT 0, ctx INTEGER DEFAULT 0, card_id INTEGER, lote_id INTEGER, cadeira TEXT);
"""
T = 1_000 * H  # "agora" dos testes


def banco():
    con = sqlite3.connect(":memory:")
    con.executescript(SCHEMA)
    con.execute("INSERT INTO sessions(id,role,cadeira) VALUES ('orq','orquestradora',NULL)")
    return con


def pedido(con, pid, status="aberto"):
    con.execute("INSERT INTO cards(id,tipo,status,title,created_at) VALUES (?,?,?,?,?)", (pid, "pedido", status, "p", 0))


def card(con, cid, pid, status, criado, feito=None, **kw):
    cols = {"id": cid, "pai_id": pid, "lote_id": pid, "status": status, "created_at": criado, "done_at": feito,
            "title": kw.pop("title", f"card {cid}"), **kw}
    con.execute(f"INSERT INTO cards({','.join(cols)}) VALUES ({','.join('?' * len(cols))})", tuple(cols.values()))


def nota(con, cid, ts, kind, texto):
    con.execute("INSERT INTO card_notes(card_id,ts,kind,text) VALUES (?,?,?,?)", (cid, ts, kind, texto))


def chaves(itens):
    return {i["chave"] for i in itens}


def rodar(con, t=T, ao_vivo=True):
    return chaves(f.coletar(con, t, ao_vivo)[0])


# 1. pedido parado
def test_pedido_parado_acusa_feito_ha_mais_de_2h_sem_nada_depois():
    con = banco()
    pedido(con, 10)
    card(con, 1, 10, "feito", 0, T - 3 * H)
    card(con, 2, 10, "a_fazer", 0, bloqueio="esperando o PR")  # bloqueado não conta como andando
    assert "parado:10:1" in rodar(con)


def test_pedido_parado_nao_acusa_com_menos_de_2h_card_novo_ou_andando():
    con = banco()
    pedido(con, 10)
    card(con, 1, 10, "feito", 0, T - 1 * H)
    assert not {k for k in rodar(con) if k.startswith("parado")}
    con.execute("UPDATE cards SET done_at=? WHERE id=1", (T - 3 * H,))
    card(con, 2, 10, "a_fazer", T - 2 * H)  # card criado depois do Feito
    assert not {k for k in rodar(con) if k.startswith("parado")}
    con.execute("DELETE FROM cards WHERE id=2")
    card(con, 3, 10, "fazendo", 0)
    assert not {k for k in rodar(con) if k.startswith("parado")}


def test_pedido_parado_card_na_mesa_ou_dependente_nao_contam_como_andando():
    con = banco()
    pedido(con, 10)
    card(con, 1, 10, "feito", 0, T - 3 * H)
    card(con, 2, 10, "revisao", 0, risco="alto")
    nota(con, 2, 5, "entrega", "Resumo: x")
    nota(con, 2, 6, "parecer_passa", "Veredito: passa")
    card(con, 3, 10, "a_fazer", 0, depende_de=2)
    assert "parado:10:1" in rodar(con)
    con.execute("UPDATE cards SET risco='normal' WHERE id=2")  # normal em revisão: esperando a revisora/QA
    assert "parado:10:1" not in rodar(con)


def test_pedido_fechado_nao_acusa():
    con = banco()
    pedido(con, 10, status="concluido")
    card(con, 1, 10, "feito", 0, T - 3 * H)
    assert not rodar(con)


# 2. entrega sugere trabalho seguinte
def test_entrega_sugere_seguinte_cita_a_frase():
    con = banco()
    pedido(con, 10)
    card(con, 1, 10, "feito", 0, T - 1 * H)
    nota(con, 1, T - 2 * H, "entrega", "Resumo: feito. Suposições: o ajuste do README fica para um card à parte.")
    itens, _ = f.coletar(con, T, True)
    it = [i for i in itens if i["chave"] == "sugere:1"]
    assert it and "fica para um card à parte" in it[0]["texto"]


def test_parecer_sugere_e_card_depois_silencia():
    con = banco()
    pedido(con, 10)
    card(con, 1, 10, "feito", 0, T - 1 * H)
    nota(con, 1, T - 3 * H, "entrega", "Resumo: ok")
    nota(con, 1, T - 2 * H, "parecer_passa", "Veredito: passa. Sugestão de card: limpar o teste.")
    assert "sugere:1" in rodar(con)
    card(con, 2, 10, "a_fazer", T - H // 2)
    assert "sugere:1" not in rodar(con)


# 3. pergunta respondida sem seguimento
def test_pergunta_respondida_sem_seguimento_e_com_seguimento():
    con = banco()
    pedido(con, 10)
    card(con, 7, 10, "feito", 0, 1)
    con.execute("INSERT INTO questions(id,ts,sid,kind,question,answer,answered_at) VALUES "
                "(1,0,'x','negocio','Card #7: posso seguir?','SEGREDO',?), (2,0,'x','negocio','sem número',NULL,?)",
                (T - 3 * H, T - 3 * H))
    itens, info = f.coletar(con, T, True)
    assert "pergunta:1" in chaves(itens) and info["sem_numero"] == 1
    assert all("SEGREDO" not in i["texto"] for i in itens), "a resposta nunca vai para a saída"
    con.execute("INSERT INTO messages(ts,from_sid,to_sid,text) VALUES (?,?,?,?)", (T - H, "orq", "s", "sobre o #7: ok"))
    assert "pergunta:1" not in rodar(con)


def test_pergunta_seguimento_por_nota_no_card():
    con = banco()
    con.execute("INSERT INTO questions(id,ts,sid,kind,question,answered_at) VALUES (1,0,'x','credencial','#8 token',?)",
                (T - 3 * H,))
    assert "pergunta:1" in rodar(con)
    nota(con, 8, T - 2 * H, "evidencia", "gravei")
    assert "pergunta:1" not in rodar(con)


# 4. bloqueado há mais de 24h
def test_bloqueado_ha_mais_de_24h():
    con = banco()
    pedido(con, 10)
    card(con, 1, 10, "a_fazer", 0, bloqueio="esperando o approve do PR #9")
    nota(con, 1, T - 25 * H, "bloqueio", "devolvido de Fazendo para A fazer, bloqueado: esperando o approve do PR #9")
    card(con, 2, 10, "a_fazer", 0, bloqueio="recente")
    nota(con, 2, T - 2 * H, "bloqueio", "recente")
    itens, _ = f.coletar(con, T, True)
    assert {"bloqueado:1"} == {k for k in chaves(itens) if k.startswith("bloqueado")}
    assert "approve do PR #9" in next(i["texto"] for i in itens if i["chave"] == "bloqueado:1")


# 5. mensagem "fica para você" sem card em 2h
def test_mensagem_encaminhar_sem_card():
    con = banco()
    con.execute("INSERT INTO sessions(id,cadeira,lote_id,card_id) VALUES ('dev','dev-gcp',10,5)")
    con.execute("INSERT INTO messages(id,ts,from_sid,to_sid,text) VALUES (1,?,?,?,?), (2,?,?,?,?)",
                (T - 5 * H, "dev", "orq", "#5: o aviso ao time fica para você.",
                 T - 5 * H, "dev", "orq", "#5 entregue."))
    assert {"mensagem:1"} == {k for k in rodar(con) if k.startswith("mensagem")}
    card(con, 9, 10, "a_fazer", T - 4 * H)  # card criado 1h depois, no mesmo pedido
    assert not {k for k in rodar(con) if k.startswith("mensagem")}


def test_mensagem_recente_espera_as_2h():
    con = banco()
    con.execute("INSERT INTO sessions(id,cadeira,lote_id) VALUES ('dev','dev-gcp',10)")
    con.execute("INSERT INTO messages(id,ts,from_sid,to_sid,text) VALUES (1,?,?,?,?)", (T - H, "dev", "orq", "não respondi"))
    assert not rodar(con)


# reconstrução no passado (--em)
def test_estado_no_passado_pelas_notas():
    con = banco()
    pedido(con, 10)
    card(con, 1, 10, "feito", 0, T - 3 * H)
    # hoje está em Revisão sem parecer (andando), mas às T-1h estava bloqueado em A fazer
    card(con, 2, 10, "revisao", 0)
    nota(con, 2, T - 10 * H, "bloqueio", "devolvido de Fazendo para A fazer, bloqueado: espera")
    nota(con, 2, T + H, "entrega", "Resumo: x")
    assert "parado:10:1" not in rodar(con, T + 2 * H, ao_vivo=False)
    assert "parado:10:1" in rodar(con, T, ao_vivo=False)
    # card criado depois de T não existe em T
    card(con, 3, 10, "a_fazer", T + H)
    assert "parado:10:1" in rodar(con, T, ao_vivo=False)


# estado, horário e entrega
def test_repete_so_depois_de_24h():
    itens = [{"chave": "a", "texto": "x"}, {"chave": "b", "texto": "y"}]
    estado = {"a": T - 23 * H, "b": T - 24 * H}
    assert [i["chave"] for i in f.novos(itens, estado, T)] == ["b"]
    assert f.podar({"velho": T - 8 * 24 * H, "a": T}, T) == {"a": T}


def ms(s):
    return int(datetime.strptime(s, "%Y-%m-%d %H:%M").replace(tzinfo=f.BRT).timestamp() * 1000)


def test_horario_8_as_22_brt():
    assert f.no_horario(ms("2026-11-17 08:05")) and f.no_horario(ms("2026-11-17 22:05"))
    assert not f.no_horario(ms("2026-11-17 07:05")) and not f.no_horario(ms("2026-11-17 23:05"))


def test_entrega_pela_rota_das_rotinas_e_fora_do_ar():
    with mock.patch.object(f, "post", side_effect=[(200, "11")]) as p:
        r = f.entregar("t", "k")
        assert (r["via"], r["id"]) == ("orquestradora", "11")
        assert p.call_args.args[0].endswith("/api/orquestradora/rotina")
        assert p.call_args.args[1] == {"origem": "fio-solto", "texto": "t"}
    with mock.patch.object(f, "post", side_effect=[(401, None)]):
        r = f.entregar("t", "k")
        assert r["via"] is None and r["erro"] == "recusado (401)"
    with mock.patch.object(f, "post", side_effect=[(0, None)]):
        assert f.entregar("t", "k")["erro"] == "Maestro fora do ar"
    assert f.entregar("t", None)["via"] is None


def test_main_sem_maestro_nao_grava_estado_e_nao_falha(tmp_path, monkeypatch, capsys):
    db = tmp_path / "m.db"
    con = sqlite3.connect(db)
    con.executescript(SCHEMA)
    con.execute("INSERT INTO cards(id,tipo,status,title,created_at) VALUES (10,'pedido','aberto','p',0)")
    con.execute("INSERT INTO cards(id,pai_id,status,created_at,done_at,title) VALUES (1,10,'feito',0,1,'c')")
    con.commit()
    con.close()
    antes = db.read_bytes()
    monkeypatch.setattr(f, "ESTADO", tmp_path / "estado.json")
    monkeypatch.setattr(f, "token", lambda: "k")
    monkeypatch.setattr(f, "post", lambda *a: (0, None))
    monkeypatch.setenv("FORCAR", "1")
    monkeypatch.setattr("sys.argv", ["fio_solto.py", "--db", str(db)])
    assert f.main() == 0
    out = json.loads(capsys.readouterr().out)
    assert out["via"] is None and out["erro"] == "Maestro fora do ar" and "parado:10:1" in out["chaves"]
    assert not (tmp_path / "estado.json").exists()
    assert db.read_bytes() == antes, "o banco não muda"
    monkeypatch.setattr(f, "post", lambda *a: (200, "77"))
    assert f.main() == 0
    assert json.loads(capsys.readouterr().out)["id"] == "77"
    assert "parado:10:1" in json.loads((tmp_path / "estado.json").read_text())
    assert f.main() == 0
    assert json.loads(capsys.readouterr().out)["acao"] == "nada_novo"


def test_abre_so_leitura(tmp_path):
    db = tmp_path / "m.db"
    sqlite3.connect(db).executescript(SCHEMA)
    con = f.abrir(db)
    with pytest.raises(sqlite3.OperationalError):
        con.execute("INSERT INTO cards(title) VALUES ('x')")


COPIA = os.environ.get("FIO_SOLTO_DB_COPIA")


@pytest.mark.skipif(not COPIA, reason="FIO_SOLTO_DB_COPIA não definido (cópia do maestro.db de 17/11)")
def test_caso_real_556_na_copia():
    con = f.abrir(Path(COPIA))
    vistos = {h: rodar(con, ms(f"2026-11-17 {h}"), ao_vivo=False) for h in ("09:00", "10:30", "11:00", "12:00", "16:00")}
    assert "parado:315:556" not in vistos["09:00"], "Feito às 08:09: menos de 2h"
    assert "parado:315:556" in vistos["10:30"] and "parado:315:556" in vistos["11:00"]
    assert "parado:315:556" not in vistos["12:00"], "cards #565-#567 criados às 11:11"


# pontos do revisor
def test_citacao_de_outro_numero_nao_e_seguimento():
    con = banco()
    con.execute("INSERT INTO questions(id,ts,sid,kind,question,answered_at) VALUES (1,0,'x','negocio','#7 posso?',?)",
                (T - 3 * H,))
    con.execute("INSERT INTO messages(ts,from_sid,to_sid,text) VALUES (?,?,?,?)", (T - H, "orq", "s", "sobre o #70"))
    nota(con, 99, T - H, "doc", "ver #71")
    assert "pergunta:1" in rodar(con)
    assert f.cita("o #7, ok", 7) and not f.cita("#70", 7)


def test_sessao_encerrada_antes_de_T_nao_vira_fazendo():
    con = banco()
    pedido(con, 10)
    card(con, 1, 10, "feito", 0, T - 3 * H)
    card(con, 2, 10, "a_fazer", 0, depende_de=None)
    nota(con, 2, T - 10 * H, "bloqueio", "devolvido de Fazendo para A fazer, bloqueado: x")
    con.execute("INSERT INTO sessions(id,card_id,created_at,ended_at) VALUES ('s',2,?,?)", (T - 9 * H, T - 8 * H))
    assert "parado:10:1" in rodar(con, T, ao_vivo=False)


def test_mensagem_sem_lote_usa_o_pedido_do_card_e_nao_qualquer_card():
    con = banco()
    pedido(con, 10)
    pedido(con, 20)
    card(con, 5, 10, "fazendo", 0)
    con.execute("INSERT INTO sessions(id,cadeira,lote_id,card_id) VALUES ('dev','dev-gcp',NULL,5)")
    con.execute("INSERT INTO messages(id,ts,from_sid,to_sid,text) VALUES (1,?,?,?,?)", (T - 5 * H, "dev", "orq", "fica para você"))
    card(con, 9, 20, "a_fazer", T - 4 * H)  # card de outro pedido não silencia
    assert "mensagem:1" in rodar(con)
    card(con, 8, 10, "a_fazer", T - 4 * H)
    assert "mensagem:1" not in rodar(con)
    con.execute("UPDATE sessions SET card_id=NULL")  # sem pedido identificável: nada silencia
    assert "mensagem:1" in rodar(con)
