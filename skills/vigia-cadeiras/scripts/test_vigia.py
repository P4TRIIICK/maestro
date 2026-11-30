#!/usr/bin/env python3
"""Testes do vigia.py com um banco fixture (esquema copiado do maestro.db real em 26/11/2026).

Rodar: python3 skills/vigia-cadeiras/scripts/test_vigia.py
"""
import contextlib
import hashlib
import io
import json
import os
import sqlite3
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True  # não deixa __pycache__ na pasta da skill
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import vigia  # noqa: E402

ESQUEMA = """
CREATE TABLE sessions(
    id TEXT PRIMARY KEY, task_id TEXT, name TEXT, role TEXT, cwd TEXT, status TEXT,
    parent TEXT, created_at INTEGER, ended_at INTEGER, transcript TEXT,
    tokens_in INTEGER DEFAULT 0, tokens_out INTEGER DEFAULT 0, tokens_cache INTEGER DEFAULT 0, ctx INTEGER DEFAULT 0,
    card_id INTEGER, lote_id INTEGER, cadeira TEXT);
CREATE TABLE messages(
    id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER, task_id TEXT, from_sid TEXT,
    to_sid TEXT, text TEXT, delivered_at INTEGER);
CREATE TABLE events(
    id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER, kind TEXT, task_id TEXT, sid TEXT, text TEXT);
CREATE TABLE cards(
    id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT, title TEXT, description TEXT, criteria TEXT,
    status TEXT, assignee TEXT, reviewer TEXT, created_by TEXT, created_at INTEGER, updated_at INTEGER,
    done_at INTEGER, taskdex_synced INTEGER DEFAULT 0, delivered_by TEXT, tipo TEXT DEFAULT 'card', pai_id INTEGER,
    lote_id INTEGER, pasta TEXT, pessoal INTEGER DEFAULT 0, taskdex_url TEXT, origem TEXT, origem_ref TEXT,
    agenda_id INTEGER, arquivado TEXT, taskdex_dia TEXT, cadeira TEXT, depende_de INTEGER, risco TEXT,
    risco_motivo TEXT, bloqueio TEXT, muda_comportamento INTEGER);
CREATE TABLE card_notes(
    id INTEGER PRIMARY KEY AUTOINCREMENT, card_id INTEGER, ts INTEGER, sid TEXT, kind TEXT, text TEXT);
CREATE TABLE equipes(rig TEXT NOT NULL, pedido INTEGER NOT NULL, numero INTEGER, chegou INTEGER, subiu INTEGER,
    pasta_pedido TEXT, pasta_trabalho TEXT, branch TEXT, erro_worktree TEXT, erro_em INTEGER, host TEXT,
    PRIMARY KEY (rig, pedido));
"""

H = 3_600_000
AGORA = 1_800_000_000_000


class Base(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.db = os.path.join(self.dir.name, "maestro db.sqlite")  # com espaço, como o caminho real
        c = sqlite3.connect(self.db)
        c.executescript(ESQUEMA)
        c.commit()
        c.close()

    def tearDown(self):
        self.dir.cleanup()

    def exe(self, sql, *args):
        c = sqlite3.connect(self.db)
        c.execute(sql, args)
        c.commit()
        c.close()

    def card(self, id, status, lote=500, depende=None, arquivado=None, risco="normal", muda=0, upd=AGORA - 3 * H,
             tipo="card", cadeira="dev-pessoal"):
        self.exe("INSERT INTO cards(id,title,status,tipo,lote_id,depende_de,arquivado,risco,muda_comportamento,"
                 "updated_at,cadeira) VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                 id, f"card {id}", status, tipo, lote, depende, arquivado, risco, muda, upd, cadeira)

    def sessao(self, sid, status, role="trabalhador", card=None, lote=500, cadeira="dev-pessoal", criada=AGORA - 3 * H,
               transcript=None):
        self.exe("INSERT INTO sessions(id,name,role,status,card_id,lote_id,cadeira,created_at,transcript) "
                 "VALUES(?,?,?,?,?,?,?,?,?)", sid, cadeira, role, status, card, lote, cadeira, criada, transcript)

    def evento(self, sid, kind, ts, text="x"):
        self.exe("INSERT INTO events(ts,kind,sid,text) VALUES(?,?,?,?)", ts, kind, sid, text)

    def nota(self, card, kind, ts):
        self.exe("INSERT INTO card_notes(card_id,ts,kind) VALUES(?,?,?)", card, ts, kind)

    def rodar(self, *args):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            vigia.main(["--db", self.db, "--agora", str(AGORA), *args])
        return out.getvalue()

    def json(self):
        return json.loads(self.rodar("--json"))


class TestOk(Base):
    def test_banco_vazio_e_ok(self):
        self.assertEqual(self.rodar(), "ok\n")
        self.assertTrue(self.json()["ok"])

    def test_tudo_saudavel_e_ok(self):
        self.card(1, "fazendo")
        self.sessao("s1", "trabalhando", card=1, criada=AGORA - 10 * 60_000)
        self.card(2, "revisao")
        self.nota(2, "entrega", AGORA - 3 * H)
        self.sessao("r1", "ociosa", role="revisor", cadeira="revisor-pessoal")
        self.card(3, "feito")
        self.assertEqual(self.rodar(), "ok\n")

    def test_card_antigo_fora_de_lote_nao_alerta(self):
        # Como #204, #314 e #988: Fazendo, arquivados e sem lote.
        self.card(204, "fazendo", lote=None, arquivado="arquivado")
        self.card(988, "fazendo", lote=None, arquivado="consolidado")
        self.card(300, "fazendo", lote=None)
        self.assertEqual(self.rodar(), "ok\n")

    def test_so_espera_predecessor_e_ok(self):
        self.card(10, "fazendo")
        self.card(11, "fazendo", depende=10)
        self.sessao("s10", "trabalhando", card=10, criada=AGORA - 60_000)
        self.assertEqual(self.rodar(), "ok\n")
        j = self.json()
        self.assertTrue(j["ok"])
        self.assertEqual(j["fazendo_sem_sessao"][0]["caso"], "espera_predecessor")
        self.assertFalse(j["fazendo_sem_sessao"][0]["acao"])


class TestLimiteErro(Base):
    def test_sessao_em_limite_aparece_com_o_card(self):
        self.card(20, "fazendo")
        self.sessao("lim-0001", "limite", card=20)
        self.evento("lim-0001", "limite", AGORA - 30 * 60_000, "dev-pessoal bateu o limite (hook StopFailure)")
        out = self.rodar()
        self.assertIn("[limite]", out)
        self.assertIn("card #20", out)
        self.assertIn("bateu o limite", out)

    def test_limite_com_retomada_depois_some(self):
        self.card(21, "fazendo")
        self.sessao("s21", "ociosa", card=21)
        self.evento("s21", "limite", AGORA - 2 * H)
        self.evento("s21", "retomada", AGORA - 2 * H + 5000)
        self.assertEqual(self.rodar(), "ok\n")

    def test_limite_sem_retomada_em_sessao_ociosa_aparece(self):
        self.card(22, "fazendo")
        self.sessao("s22", "ociosa", card=22)
        self.evento("s22", "retomada", AGORA - 3 * H)
        self.evento("s22", "limite", AGORA - 2 * H)
        j = self.json()
        self.assertEqual([i["card"] for i in j["limite_erro"]], [22])
        self.assertEqual(j["limite_erro"][0]["caso"], "limite")

    def test_erro_aparece(self):
        self.card(23, "fazendo")
        self.sessao("s23", "erro", card=23)
        self.evento("s23", "erro", AGORA - H, "não consegui reabrir")
        j = self.json()
        self.assertEqual(j["limite_erro"][0]["caso"], "erro")
        self.assertIn("[erro]", self.rodar())

    def test_limite_fora_das_24h_some(self):
        self.card(24, "fazendo")
        self.sessao("s24", "ociosa", card=24)
        self.evento("s24", "limite", AGORA - 25 * H)
        self.assertEqual(self.rodar(), "ok\n")

    def test_hibernada_com_card_devolvido_some(self):
        self.card(25, "a_fazer")
        self.sessao("s25", "hibernada", card=25)
        self.evento("s25", "limite", AGORA - H)
        self.assertEqual(self.json()["limite_erro"], [])

    def test_continue_manual_com_mensagem_da_sessao_depois_some(self):
        # Parecer #1135: o "continue" vai por post_message e não grava 'retomada'; a sessão volta a 'ociosa'.
        self.card(70, "fazendo")
        self.sessao("s70", "ociosa", card=70)
        self.evento("s70", "limite", AGORA - 3 * H)
        self.exe("INSERT INTO messages(ts,from_sid,to_sid,text) VALUES(?,?,?,?)", AGORA - 2 * H, "s70", "orq", "feito")
        self.assertEqual(self.rodar(), "ok\n")

    def test_continue_manual_com_evento_de_card_depois_some(self):
        self.card(71, "fazendo")
        self.sessao("s71", "ociosa", card=71)
        self.evento("s71", "limite", AGORA - 3 * H)
        self.evento("s71", "card", AGORA - 2 * H, "card #71 → Revisão")
        self.assertEqual(self.rodar(), "ok\n")

    def test_continue_manual_com_transcript_escrito_depois_some(self):
        t = os.path.join(self.dir.name, "s72.jsonl")
        open(t, "w").close()
        os.utime(t, ((AGORA - 2 * H) / 1000, (AGORA - 2 * H) / 1000))
        self.card(72, "fazendo")
        self.sessao("s72", "ociosa", card=72, transcript=t)
        self.evento("s72", "limite", AGORA - 3 * H)
        self.assertEqual(self.rodar(), "ok\n")

    def test_transcript_escrito_junto_do_limite_nao_conta_como_volta(self):
        t = os.path.join(self.dir.name, "s73.jsonl")
        open(t, "w").close()
        os.utime(t, ((AGORA - 3 * H + 5000) / 1000, (AGORA - 3 * H + 5000) / 1000))
        self.card(73, "fazendo")
        self.sessao("s73", "ociosa", card=73, transcript=t)
        self.evento("s73", "limite", AGORA - 3 * H)
        self.assertEqual([i["card"] for i in self.json()["limite_erro"]], [73])

    def test_evento_do_maestro_sobre_a_sessao_parada_nao_e_volta(self):
        self.card(74, "fazendo")
        self.sessao("s74", "ociosa", card=74)
        self.evento("s74", "limite", AGORA - 3 * H)
        self.evento("s74", "vigia", AGORA - 2 * H, "dev-pessoal: parado há 3 min sem concluir o turno")
        self.evento("s74", "troca", AGORA - 2 * H, "conta trocada")
        self.assertEqual([i["card"] for i in self.json()["limite_erro"]], [74])

    def test_retomada_ms_antes_do_limite_e_atividade_depois_some(self):
        # Corrida do banco real (ded46e43): retomada 10:01:05, limite 10:01:58.
        self.card(75, "fazendo")
        self.sessao("s75", "ociosa", card=75)
        self.evento("s75", "retomada", AGORA - 3 * H - 53_000)
        self.evento("s75", "limite", AGORA - 3 * H)
        self.exe("INSERT INTO messages(ts,from_sid,to_sid,text) VALUES(?,?,?,?)", AGORA - H, "s75", "orq", "x")
        self.assertEqual(self.rodar(), "ok\n")

    def test_status_limite_com_retomada_do_switcher_continua(self):
        # Parecer #1135 (2): a 'retomada' sai logo depois do send_prompt, sem esperar o aceite.
        self.card(90, "fazendo")
        self.sessao("s90", "limite", card=90)
        self.evento("s90", "limite", AGORA - 2 * H)
        self.evento("s90", "retomada", AGORA - 2 * H + 30_000, "dev-pessoal retomou com a conta nova")
        self.assertIn("[limite] dev-pessoal s90 (limite, há 2h00) card #90", self.rodar())

    def test_status_limite_com_slack_repassado_continua(self):
        self.card(91, "fazendo")
        self.sessao("s91", "limite", card=91)
        self.evento("s91", "limite", AGORA - 2 * H)
        self.evento("s91", "slack", AGORA - H, "resposta no Slack (Fulano) repassada a dev-pessoal")
        self.assertIn("[limite] dev-pessoal s91", self.rodar())

    def test_status_erro_com_mensagem_e_transcript_depois_continua(self):
        t = os.path.join(self.dir.name, "s92.jsonl")
        open(t, "w").close()
        self.card(92, "fazendo")
        self.sessao("s92", "erro", card=92, transcript=t)
        self.evento("s92", "erro", AGORA - 2 * H)
        self.exe("INSERT INTO messages(ts,from_sid,to_sid,text) VALUES(?,?,?,?)", AGORA - H, "s92", "orq", "x")
        self.assertEqual([i["card"] for i in self.json()["limite_erro"]], [92])

    def test_ociosa_com_slack_repassado_ou_memoria_depois_continua(self):
        self.card(93, "fazendo")
        self.sessao("s93", "ociosa", card=93)
        self.evento("s93", "limite", AGORA - 2 * H)
        self.evento("s93", "slack", AGORA - H, "resposta no Slack (Fulano) repassada a dev-pessoal")
        self.evento("s93", "memoria", AGORA - H, "revive")
        self.assertEqual([i["card"] for i in self.json()["limite_erro"]], [93])

    def test_ociosa_que_mandou_no_slack_depois_some(self):
        self.card(94, "fazendo")
        self.sessao("s94", "ociosa", card=94)
        self.evento("s94", "limite", AGORA - 2 * H)
        self.evento("s94", "slack", AGORA - H, "dev-pessoal mandou no Slack (Fulano)")
        self.assertEqual(self.rodar(), "ok\n")

    def test_retomada_ms_antes_do_limite_e_nada_depois_continua(self):
        # O outro lado da corrida da ded46e43: retomada 53 s antes do limite e nada depois.
        self.card(95, "fazendo")
        self.sessao("s95", "ociosa", card=95)
        self.evento("s95", "retomada", AGORA - 3 * H - 53_000)
        self.evento("s95", "limite", AGORA - 3 * H)
        self.assertEqual([i["card"] for i in self.json()["limite_erro"]], [95])

    def test_status_erro_antigo_fora_da_janela_some(self):
        self.card(76, "fazendo")
        self.sessao("s76", "erro", card=76)
        self.evento("s76", "erro", AGORA - 30 * H)
        self.assertEqual(self.json()["limite_erro"], [])
        self.assertNotIn("há ?", self.rodar())

    def test_status_limite_com_card_devolvido_some(self):
        self.card(77, "a_fazer")
        self.sessao("s77", "limite", card=77)
        self.evento("s77", "limite", AGORA - H)
        self.assertEqual(self.rodar(), "ok\n")

    def test_hibernada_com_limite_e_card_em_fazendo_sai_uma_vez_so(self):
        self.card(78, "fazendo")
        self.sessao("hib-0078", "hibernada", card=78)
        self.evento("hib-0078", "limite", AGORA - H)
        j = self.json()
        self.assertEqual(j["limite_erro"], [])
        self.assertEqual([(i["card"], i["caso"]) for i in j["fazendo_sem_sessao"]], [(78, "hibernada")])
        self.assertEqual(self.rodar().count("#78"), 1)


class TestFazendoSemSessao(Base):
    def test_orfao_sem_predecessor(self):
        self.card(30, "fazendo")
        self.sessao("s30", "encerrada", card=30)
        out = self.rodar()
        self.assertIn("[orfao] card #30", out)

    def test_predecessor_aberto_separado_de_orfao(self):
        self.card(31, "fazendo")
        self.card(32, "fazendo", depende=31)  # espera o #31
        self.card(33, "fazendo")  # órfão
        j = self.json()
        por_card = {i["card"]: i for i in j["fazendo_sem_sessao"]}
        self.assertEqual(por_card[32]["caso"], "espera_predecessor")
        self.assertEqual(por_card[32]["predecessor"], 31)
        self.assertEqual(por_card[32]["predecessor_status"], "fazendo")
        self.assertEqual(por_card[33]["caso"], "orfao")
        self.assertEqual(por_card[31]["caso"], "orfao")
        out = self.rodar()
        self.assertIn("espera predecessor #31 (fazendo)", out)
        self.assertIn("[orfao] card #33", out)

    def test_predecessor_feito_vira_orfao(self):
        self.card(34, "feito")
        self.card(35, "fazendo", depende=34)
        self.assertEqual(self.json()["fazendo_sem_sessao"][0]["caso"], "orfao")

    def test_predecessor_em_revisao_com_passa_vira_orfao(self):
        self.card(36, "revisao")
        self.nota(36, "entrega", AGORA - 2 * H)
        self.nota(36, "parecer_passa", AGORA - H)
        self.sessao("r36", "ociosa", role="revisor", cadeira="revisor-pessoal")
        self.card(37, "fazendo", depende=36)
        self.assertEqual(self.json()["fazendo_sem_sessao"][0]["caso"], "orfao")

    def test_hibernada_com_card_em_fazendo(self):
        self.card(38, "fazendo")
        self.sessao("hib-0038", "hibernada", card=38)
        self.assertEqual(self.json()["fazendo_sem_sessao"][0]["caso"], "hibernada")
        self.assertIn("[hibernada] card #38", self.rodar())

    def test_sessao_ociosa_conta_como_viva(self):
        self.card(39, "fazendo")
        self.sessao("s39", "ociosa", card=39)
        self.assertEqual(self.rodar(), "ok\n")


class TestRevisaoSemRevisora(Base):
    def test_revisao_sem_revisora_ha_mais_de_1h(self):
        self.card(40, "revisao")
        self.nota(40, "entrega", AGORA - 2 * H)
        self.sessao("r40", "hibernada", role="revisor", cadeira="revisor-pessoal")
        out = self.rodar()
        self.assertIn("[revisao_sem_revisor] card #40", out)
        self.assertIn("há 2h00", out)

    def test_revisao_recente_nao_alerta(self):
        self.card(41, "revisao")
        self.nota(41, "entrega", AGORA - 30 * 60_000)
        self.assertEqual(self.rodar(), "ok\n")

    def test_revisora_viva_de_outro_lote_nao_conta(self):
        self.card(42, "revisao", lote=500)
        self.nota(42, "entrega", AGORA - 2 * H)
        self.sessao("r42", "ociosa", role="revisor", lote=999, cadeira="revisor-pessoal")
        self.assertEqual([i["card"] for i in self.json()["revisao_sem_revisora"]], [42])

    def test_revisora_viva_de_outro_rig_no_mesmo_pedido_nao_conta(self):
        # Parecer #1135: o pedido #1061 tem dev-aws e dev-dados, com revisor-aws e revisor-dados.
        self.card(46, "revisao", lote=1061, cadeira="dev-aws")
        self.nota(46, "entrega", AGORA - 3 * H)
        self.sessao("rn", "ociosa", role="revisor", lote=1061, cadeira="revisor-dados")
        self.sessao("ra", "hibernada", role="revisor", lote=1061, cadeira="revisor-aws")
        out = self.rodar()
        self.assertIn("[revisao_sem_revisor] card #46", out)
        self.assertIn("sem revisor-aws viva", out)

    def test_revisora_viva_do_rig_certo_conta(self):
        self.card(47, "revisao", lote=1061, cadeira="dev-aws")
        self.nota(47, "entrega", AGORA - 3 * H)
        self.sessao("ra", "ociosa", role="revisor", lote=1061, cadeira="revisor-aws")
        self.sessao("rn", "hibernada", role="revisor", lote=1061, cadeira="revisor-dados")
        self.assertEqual(self.rodar(), "ok\n")

    def test_rig_com_hifen_procura_a_revisora_do_rig_inteiro(self):
        self.card(49, "revisao", lote=1200, cadeira="dev-dados-aws")
        self.nota(49, "entrega", AGORA - 3 * H)
        self.sessao("raws", "ociosa", role="revisor", lote=1200, cadeira="revisor-aws")
        self.assertIn("sem revisor-dados-aws viva", self.rodar())
        self.sessao("rda", "ociosa", role="revisor", lote=1200, cadeira="revisor-dados-aws")
        self.assertEqual(self.rodar(), "ok\n")

    def test_qa_de_outro_rig_nao_conta(self):
        self.card(48, "revisao", lote=1061, cadeira="dev-aws", muda=1)
        self.nota(48, "entrega", AGORA - 3 * H)
        self.nota(48, "parecer_passa", AGORA - 2 * H)
        self.sessao("qn", "ociosa", role="qa", lote=1061, cadeira="qa-dados")
        self.assertIn("sem qa-aws viva", self.rodar())

    def test_alto_risco_com_passa_esta_na_mesa(self):
        self.card(43, "revisao", risco="alto", muda=None)
        self.nota(43, "entrega", AGORA - 3 * H)
        self.nota(43, "parecer_passa", AGORA - 2 * H)
        self.assertEqual(self.rodar(), "ok\n")

    def test_passa_que_precisa_de_qa_sem_qa_viva(self):
        self.card(44, "revisao", muda=1)
        self.nota(44, "entrega", AGORA - 3 * H)
        self.nota(44, "parecer_passa", AGORA - 2 * H)
        j = self.json()
        self.assertEqual(j["revisao_sem_revisora"][0]["caso"], "revisao_sem_qa")

    def test_reentrega_depois_do_passa_volta_a_esperar_revisora(self):
        self.card(45, "revisao")
        self.nota(45, "entrega", AGORA - 5 * H)
        self.nota(45, "parecer_passa", AGORA - 4 * H)
        self.nota(45, "entrega", AGORA - 2 * H)
        self.assertEqual([i["card"] for i in self.json()["revisao_sem_revisora"]], [45])


class TestTrabalhandoParada(Base):
    def test_trabalhando_sem_atividade_ha_3h(self):
        self.exe("INSERT INTO equipes(rig,pedido,host) VALUES('dados',500,'vps')")
        self.card(50, "fazendo")
        self.sessao("par-0050", "trabalhando", card=50, cadeira="dev-dados", criada=AGORA - 5 * H)
        self.evento("par-0050", "card", AGORA - 3 * H)
        out = self.rodar()
        self.assertIn("[parada] dev-dados par-0050 [vps]", out)

    def test_mensagem_recente_conta_como_atividade(self):
        self.card(51, "fazendo")
        self.sessao("s51", "trabalhando", card=51, criada=AGORA - 5 * H)
        self.exe("INSERT INTO messages(ts,from_sid,to_sid,text) VALUES(?,?,?,?)", AGORA - 10 * 60_000, "s51", "orq", "x")
        self.assertEqual(self.rodar(), "ok\n")

    def test_transcript_recente_conta_como_atividade(self):
        t = os.path.join(self.dir.name, "t.jsonl")
        open(t, "w").close()
        os.utime(t, (AGORA / 1000 - 60, AGORA / 1000 - 60))
        self.card(52, "fazendo")
        self.sessao("s52", "trabalhando", card=52, criada=AGORA - 5 * H, transcript=t)
        self.assertEqual(self.rodar(), "ok\n")


class TestSoLeitura(Base):
    def hash(self):
        with open(self.db, "rb") as f:
            return hashlib.sha256(f.read()).hexdigest()

    def test_nao_escreve_no_banco(self):
        self.card(60, "fazendo")
        self.sessao("s60", "limite", card=60)
        self.evento("s60", "limite", AGORA - H)
        antes = self.hash()
        mtime = os.path.getmtime(self.db)
        self.rodar()
        self.rodar("--json")
        self.assertEqual(self.hash(), antes)
        self.assertEqual(os.path.getmtime(self.db), mtime)

    def test_conexao_recusa_escrita(self):
        conn = vigia.abrir(self.db)
        with self.assertRaises(sqlite3.OperationalError):
            conn.execute("INSERT INTO events(ts,kind) VALUES(1,'x')")
        conn.close()


if __name__ == "__main__":
    unittest.main(verbosity=2)
