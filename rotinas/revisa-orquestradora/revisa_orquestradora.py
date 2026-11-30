#!/usr/bin/env python3
"""revisa-orquestradora: o que a orquestradora prometeu ou combinou e não virou card.

Cobre o que o fio-solto não pega: a promessa em texto livre. Às 10h, 15h e 20h de Brasília (o plist roda de
hora em hora no minuto 15 e o script só age nessas horas, para não depender do horário de verão de Lisboa):
  1. monta a entrada em Python, só leitura (entrada.py): STATE.md, mensagens, entregas/pareceres e cards de 24h;
  2. chama o agente (agente.py: claude -p --output-format json, prompt em prompt.md, cwd na pasta da rotina);
  3. confere cada item: a fonte tem de existir na entrada e a citação tem de estar no texto (senão é descartado);
  4. manda os itens novos pela rota de rotinas (POST /api/orquestradora/rotina, origem "revisa-orquestradora",
     token do Keychain `maestro-rotinas`, nunca impresso). Só manda quando há item; um item só volta depois de 24h.
JSON inválido do agente: grava no log e não manda nada. Sem o Maestro no ar: grava no log e não marca o estado.

Uso: revisa_orquestradora.py                    rodada da rotina (FORCAR=1 ignora o horário)
     revisa_orquestradora.py --listar           chama o agente e só imprime, sem enviar nem gravar estado
     revisa_orquestradora.py --entrada          só imprime a entrada montada (não chama o agente)
     revisa_orquestradora.py --db COPIA --em "2026-11-17 10:30" --state STATE.md --listar
                                                o banco naquele instante (BRT), com o STATE.md daquela hora
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from datetime import datetime
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))  # com python3 -I a pasta do script não entra no sys.path
import agente  # noqa: E402
import entrada  # noqa: E402

DB = Path.home() / "Library/Application Support/maestro/maestro.db"
STATE = Path.home() / "Library/Application Support/maestro/orquestradora/STATE.md"
ESTADO = Path(os.environ.get("REVISA_ESTADO") or Path.home() / ".claude/rotinas/revisa-orquestradora.json")
URL_ROTINA = "http://127.0.0.1:47821/api/orquestradora/rotina"
KEYCHAIN = "maestro-rotinas"
ORIGEM = "revisa-orquestradora"
HORAS_BRT = {10, 15, 20}
H = 3600 * 1000
REPETIR_MS = 24 * H


# ---------- conferência dos itens ----------

def normal(txt: str) -> str:
    t = (txt or "").lower()
    t = t.translate(str.maketrans({"“": '"', "”": '"', "‘": "'", "’": "'", "*": None, "`": None}))
    return " ".join(t.split())


def citacao_confere(cit: str, texto_normal: str) -> bool:
    """Cada pedaço da citação (cortada por "…" ou "...") com 8+ caracteres está no texto, e há um com 15+."""
    pedacos = [p.strip(" \"'.,;:") for p in re.split(r"…|\.\.\.", normal(cit))]
    pedacos = [p for p in pedacos if len(p) >= 8]
    return bool(pedacos) and any(len(p) >= 15 for p in pedacos) and all(p in texto_normal for p in pedacos)


def conferir(itens: list[dict], texto: str) -> tuple[list[dict], list[dict]]:
    """(aceitos, descartados): a fonte tem de estar marcada na entrada e a citação tem de estar no texto."""
    texto = texto.split(entrada.AVISADOS)[0]  # citar o próprio aviso antigo não vale
    tn = normal(texto)
    ok, fora = [], []
    for it in itens:
        fonte_ok = it["fonte"] == "state" or f"[{it['fonte']}]" in texto
        (ok if fonte_ok and citacao_confere(it["citacao"], tn) else fora).append(it)
    return ok, fora


def chave(it: dict) -> str:
    """Chave principal: pelos cards citados (estável entre rodadas, mesmo se a fonte mudar); sem card, fonte e citação."""
    if it["cards"]:
        return "cards:" + ",".join(str(c) for c in it["cards"])
    return f"{it['fonte']}:" + hashlib.sha1(normal(it["citacao"]).encode()).hexdigest()[:10]


def chaves(it: dict) -> list[str]:
    """Todas as chaves do item: a principal e a da citação (o mesmo trecho com outra lista de cards não volta)."""
    return [chave(it), "cit:" + hashlib.sha1(normal(it["citacao"]).encode()).hexdigest()[:10]]


def novos(itens: list[dict], estado: dict, T: int) -> list[dict]:
    """Itens sem nenhuma chave avisada nas últimas 24h, sem duplicata na mesma rodada."""
    vistos: set[str] = set()
    sel = []
    for it in itens:
        ks = chaves(it)
        if not any(k in vistos or T - int(estado.get(k, 0)) < REPETIR_MS for k in ks):
            sel.append(it)
        vistos.update(ks)
    return sel


def podar(estado: dict, T: int) -> dict:
    return {k: v for k, v in estado.items() if T - int(v) < 7 * 24 * H}


def mensagem(itens: list[dict]) -> str:
    linhas = [f"Revisa-orquestradora ({len(itens)}): prometido ou combinado que ficou sem card, mensagem ou ação."]
    for it in itens:
        linhas.append(f"- [{it['fonte']}] \"{it['citacao']}\" Porque: {it['porque']}")
    return "\n".join(linhas)


# ---------- entrega (rota de rotinas, como o fio-solto) ----------

def token() -> str | None:
    out = subprocess.run(["/usr/bin/security", "find-generic-password", "-s", KEYCHAIN, "-a", "maestro", "-w"],
                         capture_output=True, text=True)
    return (out.stdout.strip() or None) if out.returncode == 0 else None


def post(url: str, corpo: dict, tok: str) -> tuple[int, str | None]:
    req = urllib.request.Request(url, data=json.dumps(corpo).encode(),
                                 headers={"Content-Type": "application/json", "Authorization": f"Bearer {tok}"})
    try:
        with urllib.request.urlopen(req, timeout=10) as r:
            mid = json.load(r).get("id")
            return r.status, (str(mid) if mid else None)
    except urllib.error.HTTPError as e:
        return e.code, None
    except (urllib.error.URLError, OSError, ValueError):
        return 0, None


def entregar(texto: str, tok: str | None) -> dict:
    if not tok:
        return {"via": None, "id": None, "erro": "sem token maestro-rotinas no Keychain"}
    cod, mid = post(URL_ROTINA, {"origem": ORIGEM, "texto": texto}, tok)
    if mid:
        return {"via": "orquestradora", "id": mid, "http": cod}
    return {"via": None, "id": None, "http": cod, "erro": "Maestro fora do ar" if cod == 0 else f"recusado ({cod})"}


# ---------- rodada ----------

def no_horario(T: int) -> bool:
    return datetime.fromtimestamp(T / 1000, entrada.BRT).hour in HORAS_BRT


def arg(nome: str) -> str | None:
    return sys.argv[sys.argv.index(nome) + 1] if nome in sys.argv[:-1] else None


def saida(res: dict) -> int:
    print(json.dumps(res, ensure_ascii=False))
    return 0


def main() -> int:
    db = Path(arg("--db") or DB)
    em = arg("--em")
    T = int(datetime.strptime(em, "%Y-%m-%d %H:%M").replace(tzinfo=entrada.BRT).timestamp() * 1000) if em \
        else int(time.time() * 1000)
    so_entrada = "--entrada" in sys.argv
    listar = "--listar" in sys.argv or em is not None
    if not (listar or so_entrada) and not no_horario(T) and os.environ.get("FORCAR") != "1":
        return saida({"acao": "fora_do_horario"})
    try:
        state = Path(arg("--state") or STATE).read_text()
    except OSError as e:
        state = None
        print(f"aviso: sem STATE.md ({e})", file=sys.stderr)
    try:
        con = entrada.abrir(db)
        try:
            texto = entrada.montar(con, T, state, ao_vivo=em is None)
        finally:
            con.close()
    except Exception as e:  # sqlite3.Error e afins: fica no log, a rotina não falha
        return saida({"acao": "erro", "erro": f"entrada: {e}"})
    if so_entrada:
        print(texto)
        return 0

    t0 = time.time()
    rc, out, err = agente.chamar(texto)
    itens, erro = agente.ler_saida(out) if rc == 0 else (None, f"claude -p saiu com {rc}: {err.strip()[:300]}")
    res: dict = {"entrada_chars": len(texto), "segundos": round(time.time() - t0)}
    if erro:
        res.update({"acao": "json_invalido", "erro": erro, "stdout": out[:2000]})
        return saida(res)  # nada é enviado
    aceitos, fora = conferir(itens, texto)
    res.update({"itens": len(aceitos), "descartados": [f"{i['fonte']}: {i['citacao'][:80]}" for i in fora]})
    if listar:
        res["acao"] = "listar"
        print(mensagem(aceitos) if aceitos else "Nada prometido sem card.")
        return saida(res)

    try:
        estado = json.loads(ESTADO.read_text())
    except (OSError, ValueError):
        estado = {}
    sel = novos(aceitos, estado, T)
    res.update({"acao": "enviar" if sel else "nada_novo", "novos": len(sel)})
    if sel:
        msg = mensagem(sel)
        ent = entregar(msg, token())
        res.update(ent)
        res["chaves"] = [chave(i) for i in sel]
        if ent["via"]:
            estado.update({k: T for i in sel for k in chaves(i)})
            ESTADO.parent.mkdir(parents=True, exist_ok=True)
            ESTADO.write_text(json.dumps(podar(estado, T), ensure_ascii=False))
        else:
            res["texto"] = msg  # sem Maestro: fica no log e volta na próxima rodada
    return saida(res)


if __name__ == "__main__":
    sys.exit(main())
