#!/usr/bin/env python3
"""Testes da rotina retomar-limite-vps com o banco fixture do vigia (esquema real do maestro.db, 26/11/2026).

Cobrem: [limite] na VPS faz switch, kill e continue uma vez; sessão do Mac é ignorada (e a conta do Mac nunca é
trocada); teto de 3 tentativas por hora e o "desisti" carimbado só depois do aviso entregue; switch
recusado não mata nem manda nada; Maestro fora do ar não age; rota ausente (404) pede o continue à orquestradora;
409 "já voltou" conta como retomada; o kill só aceita sid de UUID; o banco não muda.

Rodar: python3 rotinas/retomar-limite-vps/test_retomar_limite_vps.py
"""
import hashlib
import json
import os
import sqlite3
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
AQUI = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, AQUI)
sys.path.insert(0, os.path.join(AQUI, "../../skills/vigia-cadeiras/scripts"))
import retomar_limite_vps as r  # noqa: E402
from test_vigia import ESQUEMA  # noqa: E402

H = 3_600_000
AGORA_MS = 1_800_000_000_000
AGORA = AGORA_MS / 1000
VPS = "aaaaaaaa-1111-4222-8333-444444444444"
VPS2 = "bbbbbbbb-1111-4222-8333-444444444444"
MAC = "cccccccc-1111-4222-8333-444444444444"


class Falso:
    """Acoes de mentira: anota a ordem das chamadas."""

    def __init__(self, switch_ok=True, maestro=True, cont=None, aviso_ok=True):
        self.chamadas = []
        self.switch_ok, self.maestro, self.aviso_ok = switch_ok, maestro, aviso_ok
        self.cont = cont or (lambda sid: {"ok": True, "http": 200, "modo": "mensagem 1"})

    def maestro_no_ar(self):
        return self.maestro

    def switch(self):
        self.chamadas.append(("switch",))
        return self.switch_ok, "ok" if self.switch_ok else "nenhuma conta livre"

    def matar(self, sid):
        self.chamadas.append(("kill", sid))
        return "morto"

    def esperar(self, s):
        self.chamadas.append(("espera",))

    def continuar(self, sid):
        self.chamadas.append(("continue", sid))
        return self.cont(sid)

    def avisar(self, texto):
        self.chamadas.append(("aviso", texto))
        return {"ok": True, "http": 200, "id": 9} if self.aviso_ok else {"ok": False, "http": 0, "erro": "fora do ar"}

    def tipos(self):
        return [c[0] for c in self.chamadas]


class Base(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.db = os.path.join(self.dir.name, "maestro db.sqlite")
        c = sqlite3.connect(self.db)
        c.executescript(ESQUEMA)
        # Pedido 1184 do rig dados e 1033 do rig aws na VPS; pedido 900 do rig pessoal no Mac.
        c.executemany("INSERT INTO equipes(rig,pedido,host) VALUES(?,?,?)",
                      [("dados", 1184, "vps"), ("aws", 1033, "vps"), ("pessoal", 900, "mac")])
        c.executemany("INSERT INTO cards(id,title,status,lote_id,cadeira) VALUES(?,?,?,?,?)",
                      [(1186, "card dados", "fazendo", 1184, "dev-dados"), (1034, "card aws", "fazendo", 1033, "dev-aws"),
                       (901, "card mac", "fazendo", 900, "dev-pessoal")])
        for sid, cad, card, lote in [(VPS, "dev-dados", 1186, 1184), (VPS2, "dev-aws", 1034, 1033),
                                     (MAC, "dev-pessoal", 901, 900)]:
            c.execute("INSERT INTO sessions(id,name,role,status,card_id,lote_id,cadeira,created_at) VALUES(?,?,?,?,?,?,?,?)",
                      (sid, cad, "trabalhador", "trabalhando", card, lote, cad, AGORA_MS - 3 * H))
        c.commit()
        c.close()

    def tearDown(self):
        self.dir.cleanup()

    def limite(self, sid, ha_min=20):
        c = sqlite3.connect(self.db)
        c.execute("UPDATE sessions SET status='limite' WHERE id=?", (sid,))
        c.execute("INSERT INTO events(ts,kind,sid,text) VALUES(?,?,?,?)",
                  (AGORA_MS - ha_min * 60_000, "limite", sid, "You've hit your 5-hour limit"))
        c.commit()
        c.close()

    def itens(self):
        return r.no_limite(self.db, AGORA_MS)

    def hash_db(self):
        with open(self.db, "rb") as f:
            return hashlib.sha256(f.read()).hexdigest()


class TestLeitura(Base):
    def test_so_a_vps_entra_e_o_mac_e_ignorado(self):
        self.limite(VPS)
        self.limite(MAC)
        vps, mac = self.itens()
        self.assertEqual([i["sid"] for i in vps], [VPS])
        self.assertEqual([i["sid"] for i in mac], [MAC])
        self.assertEqual(vps[0]["cadeira"], "dev-dados")

    def test_sem_limite_nada(self):
        self.assertEqual(self.itens(), ([], []))

    def test_erro_nao_e_limite(self):
        c = sqlite3.connect(self.db)
        c.execute("UPDATE sessions SET status='erro' WHERE id=?", (VPS,))
        c.execute("INSERT INTO events(ts,kind,sid,text) VALUES(?,?,?,?)", (AGORA_MS - 60_000, "erro", VPS, "x"))
        c.commit()
        c.close()
        self.assertEqual(self.itens(), ([], []))

    def test_banco_nao_muda(self):
        self.limite(VPS)
        antes = self.hash_db()
        self.itens()
        self.assertEqual(self.hash_db(), antes)


class TestRodada(Base):
    def test_limite_na_vps_faz_switch_kill_e_continue_uma_vez(self):
        self.limite(VPS)
        self.limite(MAC)
        vps, mac = self.itens()
        est, ac = {}, Falso()
        out = r.rodada(est, vps, AGORA, ac)
        self.assertEqual(ac.chamadas, [("switch",), ("kill", VPS), ("espera",), ("continue", VPS)])
        self.assertNotIn(MAC, json.dumps(ac.chamadas), "sessão do Mac nunca é tocada")
        self.assertEqual(est["tentativas"], {VPS: [AGORA]})
        self.assertEqual(out["acoes"][0]["continue"], "enviado (mensagem 1)")

    def test_um_switch_por_rodada_com_duas_sessoes(self):
        self.limite(VPS)
        self.limite(VPS2)
        vps, _ = self.itens()
        ac = Falso()
        r.rodada({}, vps, AGORA, ac)
        self.assertEqual(ac.tipos().count("switch"), 1)
        self.assertEqual(sorted(c[1] for c in ac.chamadas if c[0] == "kill"), sorted([VPS, VPS2]))
        self.assertEqual(ac.tipos().count("continue"), 2)

    def test_teto_de_3_por_hora_e_desisti_depois_do_aviso(self):
        self.limite(VPS)
        vps, _ = self.itens()
        est = {}
        for n in range(3):                       # rodadas de 10 em 10 min
            ac = Falso()
            r.rodada(est, vps, AGORA + n * 600, ac)
            self.assertIn("switch", ac.tipos())
        self.assertEqual(len(est["tentativas"][VPS]), 3)
        # 4ª rodada: teto atingido. Aviso falha: nada de carimbo, nada de switch.
        ac = Falso(aviso_ok=False)
        out = r.rodada(est, vps, AGORA + 1800, ac)
        self.assertEqual(ac.tipos(), ["aviso"])
        self.assertNotIn(VPS, est["desistiu"], "sem aviso entregue, sem carimbo")
        self.assertFalse(out["avisos"][0]["entregue"])
        # 5ª: o aviso sai e carimba.
        ac = Falso()
        r.rodada(est, vps, AGORA + 2400, ac)
        self.assertEqual(ac.tipos(), ["aviso"])
        self.assertIn("desisti de dev-dados#1184", ac.chamadas[0][1])
        self.assertEqual(est["desistiu"][VPS], AGORA + 2400)
        # 6ª: já avisado, ainda no teto: nada.
        ac = Falso()
        r.rodada(est, vps, AGORA + 3000, ac)
        self.assertEqual(ac.chamadas, [])
        # Depois de 1 h da 1ª tentativa, a janela libera uma nova tentativa (e um novo "desisti" futuro).
        ac = Falso()
        r.rodada(est, vps, AGORA + 3601, ac)
        self.assertEqual(ac.tipos(), ["switch", "kill", "espera", "continue"])
        self.assertEqual(len(est["tentativas"][VPS]), 3, "a 1ª saiu da janela, a nova entrou")

    def test_switch_recusado_nao_mata_nem_manda_e_conta(self):
        self.limite(VPS)
        vps, _ = self.itens()
        est, ac = {}, Falso(switch_ok=False)
        out = r.rodada(est, vps, AGORA, ac)
        self.assertEqual(ac.tipos(), ["switch"])
        self.assertEqual(len(est["tentativas"][VPS]), 1)
        self.assertIn("switch recusado", out["acoes"][0]["resultado"])

    def test_maestro_fora_do_ar_nao_age(self):
        self.limite(VPS)
        vps, _ = self.itens()
        est, ac = {}, Falso(maestro=False)
        out = r.rodada(est, vps, AGORA, ac)
        self.assertEqual(ac.chamadas, [])
        self.assertFalse(out["switch"]["feito"])
        self.assertEqual(est["tentativas"], {})

    def test_rota_ausente_pede_o_continue_a_orquestradora(self):
        self.limite(VPS)
        vps, _ = self.itens()
        ac = Falso(cont=lambda sid: {"ok": False, "http": 404, "erro": "not found"})
        out = r.rodada({}, vps, AGORA, ac)
        self.assertEqual(ac.tipos(), ["switch", "kill", "espera", "continue", "aviso"])
        self.assertIn("cadeira:dev-dados#1184", ac.chamadas[-1][1])
        self.assertIn("entregue (id 9)", out["acoes"][0]["continue"])

    def test_409_ja_voltou_nao_e_falha(self):
        self.limite(VPS)
        vps, _ = self.itens()
        ac = Falso(cont=lambda sid: {"ok": False, "http": 409, "erro": "status trabalhando: a sessão já voltou"})
        out = r.rodada({}, vps, AGORA, ac)
        self.assertNotIn("aviso", ac.tipos())
        self.assertIn("não precisou", out["acoes"][0]["continue"])

    def test_saiu_do_limite_limpa_o_desisti(self):
        est = {"tentativas": {VPS: [AGORA - 100]}, "desistiu": {VPS: AGORA - 50}}
        r.rodada(est, [], AGORA, Falso())
        self.assertEqual(est["desistiu"], {})
        r.rodada(est, [], AGORA + 3600, Falso())
        self.assertEqual(est["tentativas"], {}, "tentativas vencidas saem do estado")


class TestComandos(unittest.TestCase):
    def test_kill_so_aceita_uuid(self):
        self.assertEqual(r.comando_kill(VPS), f"pkill -f '^claude (--resume|--session-id) {VPS}( |$)'")
        for ruim in ["x", VPS + "'; rm -rf ~", "", VPS.upper()]:
            with self.assertRaises(ValueError):
                r.comando_kill(ruim)

    def test_kill_pega_resume_e_session_id_e_nada_mais(self):
        # O padrão do pkill testado com o pgrep -f do sistema contra processos de mentira.
        padrao = r.comando_kill(VPS).split("'")[1]
        import re
        self.assertTrue(re.search(padrao, f"claude --resume {VPS} --dangerously-skip-permissions -n dev-dados"))
        self.assertTrue(re.search(padrao, f"claude --session-id {VPS} -n dev-dados"))
        self.assertFalse(re.search(padrao, f"claude --resume {VPS2} -n dev-aws"))
        self.assertFalse(re.search(padrao, f"/bin/bash -c tail -f {VPS}.jsonl"))
        self.assertFalse(re.search(padrao, f"ssh vps claude --resume {VPS}"))

    def test_ssh_e_so_para_a_vps(self):
        cmd = r.ssh_cmd("vps-exemplo", r.SWITCHER)
        self.assertEqual(cmd[0], "ssh")
        self.assertEqual(cmd[-2:], ["vps-exemplo", "~/.local/bin/switcher switch"])
        self.assertIn("ControlPath=none", cmd)


class TestInstalacao(unittest.TestCase):
    def test_plist_roda_na_pasta_propria_a_cada_10_min(self):
        import plistlib
        with open(os.path.join(AQUI, "com.patrick.retomar-limite-vps.plist"), "rb") as f:
            p = plistlib.load(f)
        self.assertEqual(p["Label"], "com.patrick.retomar-limite-vps")
        self.assertEqual(p["WorkingDirectory"], "__DIR__")
        self.assertEqual(p["ProgramArguments"], ["/bin/zsh", "__DIR__/retomar-limite-vps.sh"])
        self.assertEqual(p["StartInterval"], 600)

    def test_instalar_recusa_home_e_raiz_e_tem_o_desfazer(self):
        with open(os.path.join(AQUI, "instalar.sh")) as f:
            s = f.read()
        self.assertIn('"$DIR" == "$HOME" || "$DIR" == "/"', s)
        self.assertIn("--remover", s)
        self.assertIn('cd "$DIR"', open(os.path.join(AQUI, "retomar-limite-vps.sh")).read())


class TestMain(Base):
    def test_listar_nao_age_nem_grava(self):
        self.limite(VPS)
        estado = os.path.join(self.dir.name, "estado.json")
        env = {**os.environ, "MAESTRO_DB": self.db, "RETOMAR_LIMITE_ESTADO": estado}
        p = subprocess.run([sys.executable, "-I", os.path.join(AQUI, "retomar_limite_vps.py"), "--listar"],
                           capture_output=True, text=True, env=env, timeout=30)
        self.assertEqual(p.returncode, 0, p.stderr)
        saida = json.loads(p.stdout)
        self.assertEqual([i["sid"] for i in saida["vps"]], [VPS])
        self.assertEqual(saida["mac_ignoradas"], [])
        self.assertFalse(os.path.exists(estado), "listar não grava estado")

    def test_banco_ausente_nao_quebra(self):
        env = {**os.environ, "MAESTRO_DB": os.path.join(self.dir.name, "nao-existe.db"),
               "RETOMAR_LIMITE_ESTADO": os.path.join(self.dir.name, "e.json")}
        p = subprocess.run([sys.executable, "-I", os.path.join(AQUI, "retomar_limite_vps.py")],
                           capture_output=True, text=True, env=env, timeout=30)
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertIn("banco não encontrado", json.loads(p.stdout)["erro"])


if __name__ == "__main__":
    unittest.main(verbosity=1)
