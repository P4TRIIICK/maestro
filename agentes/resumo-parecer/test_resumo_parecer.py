"""Testes do resumo do parecer (card #1188). Os de unidade trocam o claude -p por um falso; o `sem_rede` roda o
claude de verdade com o proxy apontando para uma porta fechada (sem rede) e confere que volta o Veredito."""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

import pytest

PASTA = Path(__file__).resolve().parent
sys.path.insert(0, str(PASTA))
import resumo_parecer as rp  # noqa: E402

PARECER = "Veredito: não passa: o desfazer não confere e falta a prova do run.\nComo conferi: li o diff e rodei git show."


def envelope(result, **kw):
    return json.dumps({"type": "result", "subtype": "success", "is_error": False, "result": result, **kw})


def falso(rc, out="", err=""):
    return lambda entrada, claude: (rc, out, err)


def test_llm_ok_vira_a_linha_do_resumo():
    r = rp.resumir("t", "não passa", PARECER, chamada=falso(0, envelope("O conserto do relatório ainda não pode ir: falta provar que roda.")))
    assert r == {"resumo": "O conserto do relatório ainda não pode ir: falta provar que roda.", "origem": "llm", "erro": None}


def test_rotulo_aspas_e_cerca_saem():
    r = rp.resumir("t", "passa", PARECER, chamada=falso(0, envelope('```\nResumo: "Os números da mesa agora batem com o Omni."\n```')))
    assert r["resumo"] == "Os números da mesa agora batem com o Omni." and r["origem"] == "llm"


def test_entrada_leva_tarefa_resultado_e_parecer_entre_marcas():
    vista = {}
    def chamada(entrada, claude):
        vista["e"] = entrada
        return 0, envelope("Os números batem; nada pendente."), ""
    rp.resumir("", "não passa", PARECER, chamada=chamada)
    assert "Tarefa: sem título" in vista["e"] and "Resultado (já decidido): não passa" in vista["e"]
    assert "<parecer>\n" + PARECER + "\n</parecer>" in vista["e"]


@pytest.mark.parametrize("rc,out,err,erro", [
    (-1, "", "timeout de 45s", "timeout de 45s"),
    (-1, "", "claude não rodou: [Errno 2] No such file", "claude não rodou"),
    (1, envelope("API Error: Connection error.", is_error=True), "", "claude -p com erro: API Error"),
    (0, "isto não é json", "", "envelope do claude -p não é JSON"),
    (0, envelope(""), "", "resposta vazia"),
    (0, envelope("ok"), "", "resposta curta demais"),
    (0, json.dumps({"subtype": "error_max_turns"}), "", "claude -p com erro"),
    (0, envelope("palavra " * 60), "", "caracteres (limite 200)"),
    (0, envelope("Primeira linha da resposta.\nSegunda linha da resposta."), "", "2 linhas"),
    (0, envelope("Não é possível gerar a frase pelo contexto recebido: o campo `titulo` está vazio."), "", "falou da tarefa"),
    (0, envelope("Não é preciso consultar nada: a tarefa é só escrever a frase."), "", "falou da tarefa"),
])
def test_qualquer_falha_volta_o_veredito(rc, out, err, erro):
    r = rp.resumir("t", "não passa", PARECER, chamada=falso(rc, out, err))
    assert r["origem"] == "veredito"
    assert r["resumo"] == "não passa: o desfazer não confere e falta a prova do run."
    assert erro in r["erro"]


def test_parecer_antigo_sem_veredito_volta_o_comeco_cortado():
    antigo = "Conferi tudo " + "x " * 200
    r = rp.resumir("t", "passa", antigo, chamada=falso(-1, "", "timeout"))
    assert r["origem"] == "veredito" and r["resumo"].startswith("Conferi tudo") and len(r["resumo"]) <= rp.LIMITE + 1


def test_cli_com_entrada_invalida_nao_quebra():
    p = subprocess.run([sys.executable, "-I", str(PASTA / "resumo_parecer.py")], input="{nada", capture_output=True, text=True, timeout=30)
    assert p.returncode == 0 and json.loads(p.stdout)["origem"] == "veredito"


def test_cli_com_claude_inexistente_volta_o_veredito():
    entrada = json.dumps({"titulo": "t", "resultado": "não passa", "parecer": PARECER})
    p = subprocess.run([sys.executable, "-I", str(PASTA / "resumo_parecer.py"), "--claude", "/nao/existe/claude"],
                       input=entrada, capture_output=True, text=True, timeout=30)
    r = json.loads(p.stdout)
    assert p.returncode == 0 and r["origem"] == "veredito" and r["resumo"].startswith("não passa: o desfazer")


@pytest.mark.skipif(not shutil.which("claude"), reason="sem o claude instalado")
def test_sem_rede_volta_o_veredito_dentro_do_timeout():
    """Sem rede de verdade: o proxy aponta para a porta 9 do localhost (fechada), o claude não chega à API."""
    entrada = json.dumps({"titulo": "t", "resultado": "não passa", "parecer": PARECER})
    env = {**os.environ, "HTTPS_PROXY": "http://127.0.0.1:9", "HTTP_PROXY": "http://127.0.0.1:9", "https_proxy": "http://127.0.0.1:9",
           "NO_PROXY": "", "no_proxy": ""}
    t0 = time.monotonic()
    p = subprocess.run([sys.executable, "-I", str(PASTA / "resumo_parecer.py")], input=entrada, capture_output=True, text=True,
                       timeout=rp.TIMEOUT_S + 15, env=env)
    r = json.loads(p.stdout)
    assert p.returncode == 0 and r["origem"] == "veredito", r
    assert r["resumo"] == "não passa: o desfazer não confere e falta a prova do run."
    assert time.monotonic() - t0 < rp.TIMEOUT_S + 10
