"""A chamada ao LLM da revisa-orquestradora: claude -p com o prompt.md e a entrada pelo stdin.

`chamar()` roda o claude na pasta da rotina (cwd), sem ferramentas, sem MCP e sem gravar sessão, com
--output-format json. `ler_saida()` é o parser: valida o envelope do claude -p e o JSON do agente, e devolve
(itens, erro). Com erro, a rotina grava no log e não manda nada. `ler_saida()` não chama o LLM e tem teste.
"""
from __future__ import annotations

import json
import os
import re
import subprocess
from pathlib import Path

PASTA = Path(__file__).resolve().parent
PROMPT = PASTA / "prompt.md"
MODELO = os.environ.get("REVISA_MODELO", "opus")
TIMEOUT_S = 900
FONTE = re.compile(r"^(state|(msg|nota|card):\d+)$")
MAX_ITENS = 8


def chamar(entrada: str, claude: str = "claude") -> tuple[int, str, str]:
    """(returncode, stdout, stderr) do claude -p. O cwd é sempre a pasta da rotina."""
    cmd = [claude, "-p", "--output-format", "json", "--model", MODELO, "--tools", "", "--strict-mcp-config",
           "--no-session-persistence", "--disable-slash-commands", "--system-prompt", PROMPT.read_text()]
    env = {**os.environ, "TTS_DISABLED": "1"}
    try:
        r = subprocess.run(cmd, input=entrada, capture_output=True, text=True, timeout=TIMEOUT_S, cwd=PASTA, env=env)
    except subprocess.TimeoutExpired:
        return -1, "", f"timeout de {TIMEOUT_S}s"
    except OSError as e:
        return -1, "", f"claude não rodou: {e}"
    return r.returncode, r.stdout, r.stderr


def _sem_cerca(txt: str) -> str:
    t = txt.strip()
    m = re.fullmatch(r"```(?:json)?\s*(.*?)\s*```", t, re.S)
    return m.group(1) if m else t


def ler_saida(stdout: str) -> tuple[list[dict] | None, str | None]:
    """Parser da saída do claude -p --output-format json. (itens, None) ou (None, erro)."""
    try:
        env = json.loads(stdout)
    except ValueError:
        return None, "envelope do claude -p não é JSON"
    if not isinstance(env, dict):
        return None, "envelope do claude -p não é objeto"
    if env.get("is_error") or env.get("subtype") not in (None, "success"):
        return None, f"claude -p com erro: {str(env.get('result') or env.get('subtype'))[:200]}"
    res = env.get("result")
    if not isinstance(res, str):
        return None, "envelope sem result"
    try:
        dado = json.loads(_sem_cerca(res))
    except ValueError:
        return None, f"resposta do agente não é JSON: {res[:200]}"
    if not isinstance(dado, dict) or not isinstance(dado.get("itens"), list):
        return None, "resposta do agente sem a lista itens"
    itens = []
    for i, it in enumerate(dado["itens"]):
        if not isinstance(it, dict):
            return None, f"item {i} não é objeto"
        cit, fonte, pq, cards = it.get("citacao"), it.get("fonte"), it.get("porque"), it.get("cards", [])
        if not (isinstance(cit, str) and cit.strip() and isinstance(pq, str) and pq.strip()):
            return None, f"item {i} sem citacao ou porque"
        if not (isinstance(fonte, str) and FONTE.match(fonte.strip())):
            return None, f"item {i} com fonte inválida: {str(fonte)[:40]}"
        if not (isinstance(cards, list) and all(isinstance(c, int) and not isinstance(c, bool) for c in cards)):
            return None, f"item {i} com cards inválido"
        itens.append({"citacao": cit.strip(), "fonte": fonte.strip(), "porque": pq.strip(), "cards": sorted(set(cards))})
    return itens[:MAX_ITENS], None
