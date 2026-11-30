#!/usr/bin/env python3
"""retomar-limite-vps: cadeira da VPS parada no limite volta sozinha, sem a orquestradora.

A cada 10 min (plist), sem LLM, faz o roteiro que o Patrick fazia à mão (skill retomar-limite-vps):
  1. lê o maestro.db só para leitura com a mesma consulta do `vigia.py --json` (skills/vigia-cadeiras): itens
     `[limite]` cuja equipe roda na VPS (`equipes.host='vps'`). Sessão do Mac é ignorada e a conta do Mac nunca é
     trocada: o switcher só roda por ssh na VPS;
  2. `ssh vps-exemplo '~/.local/bin/switcher switch'`, uma vez por rodada (vale para todas as sessões de lá);
     com a troca recusada (pool sem folga), não mata nem manda nada e a rodada conta como tentativa;
  3. mata o `claude` velho daquela sessão na VPS (`pkill -f '^claude (--resume|--session-id) <sid>( |$)'`);
  4. manda "continue" pela rota das rotinas (`POST /api/rotina/continue`, token do Keychain `maestro-rotinas`, card
     #1200). O Maestro só aceita sessão de cadeira da VPS, sentada e parada: a que ele mesmo já reabriu depois da
     queda volta 409 "já voltou", e isso conta como retomada. Maestro sem a rota (404, app antigo): pede o continue à
     orquestradora por `POST /api/orquestradora/rotina`.
Teto: 3 tentativas por sessão em 1 h. Na 4ª rodada ainda em limite, avisa a orquestradora uma vez ("desisti"); o
carimbo do aviso só é gravado depois do aviso entregue, senão tenta avisar de novo na rodada seguinte.
Maestro fora do ar: não age (matar a sessão sem o Maestro para reabri-la a deixaria parada).

Estado em ~/.claude/rotinas/retomar-limite-vps.json ({"tentativas": {sid: [ts...]}, "desistiu": {sid: ts}}).
Saída: uma linha JSON por rodada (o .sh grava em ~/Library/Logs/retomar-limite-vps.log). Nunca escreve no maestro.db.

Uso: retomar_limite_vps.py            rodada da rotina
     retomar_limite_vps.py --listar   só lista as cadeiras da VPS no limite (não age, não grava estado)
Variáveis: MAESTRO_DB, VPS_HOST (padrão vps-exemplo), RETOMAR_LIMITE_ESTADO.
"""
from __future__ import annotations

import json
import os
import re
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

AQUI = Path(__file__).resolve().parent
sys.path.insert(0, str(AQUI.parent.parent / "skills/vigia-cadeiras/scripts"))
import vigia  # noqa: E402  (a mesma consulta do vigia.py --json)

HOST = os.environ.get("VPS_HOST") or "vps-exemplo"
DB = os.environ.get("MAESTRO_DB") or vigia.DB_PADRAO
ESTADO = Path(os.environ.get("RETOMAR_LIMITE_ESTADO") or Path.home() / ".claude/rotinas/retomar-limite-vps.json")
BASE = "http://127.0.0.1:47821"
URL_CONTINUE = BASE + "/api/rotina/continue"
URL_ROTINA = BASE + "/api/orquestradora/rotina"
KEYCHAIN = "maestro-rotinas"
ORIGEM = "retomar-limite-vps"
TETO = 3                 # tentativas por sessão
JANELA = 3600            # s: o teto vale por hora
ESPERA_KILL = 8          # s entre o kill e o continue: o Maestro vê o ssh cair (poll de 0,7 s) e encerra a sessão
SWITCHER = "~/.local/bin/switcher switch"
SID = re.compile(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")


def ssh_cmd(host: str, remoto: str) -> list[str]:
    # Conexão própria, como a vps-saude e o PTY das sessões (ControlPath=none).
    return ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ControlMaster=no",
            "-o", "ControlPath=none", host, remoto]


def comando_kill(sid: str) -> str:
    if not SID.match(sid):
        raise ValueError(f"sid inválido: {sid!r}")
    return f"pkill -f '^claude (--resume|--session-id) {sid}( |$)'"


# ---------- o que mexe no mundo (trocado por um falso nos testes) ----------

class Acoes:
    def __init__(self, host: str = HOST):
        self.host = host
        self._tok = None

    def _rodar(self, cmd: list[str], timeout: int) -> tuple[int, str]:
        try:
            r = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
            return r.returncode, (r.stdout + r.stderr).strip()
        except (subprocess.TimeoutExpired, OSError) as e:
            return 124, f"timeout/erro: {type(e).__name__}"

    def maestro_no_ar(self) -> bool:
        try:
            with socket.create_connection(("127.0.0.1", 47821), timeout=3):
                return True
        except OSError:
            return False

    def switch(self) -> tuple[bool, str]:
        cod, out = self._rodar(ssh_cmd(self.host, SWITCHER), 120)
        return cod == 0, f"código {cod}: {out[-300:]}"

    def matar(self, sid: str) -> str:
        cod, out = self._rodar(ssh_cmd(self.host, comando_kill(sid)), 30)
        return {0: "morto", 1: "sem processo"}.get(cod, f"falhou (código {cod}: {out[-200:]})")

    def esperar(self, s: float) -> None:
        time.sleep(s)

    def token(self) -> str | None:
        if self._tok is None:
            cod, out = self._rodar(["/usr/bin/security", "find-generic-password", "-s", KEYCHAIN, "-a", "maestro", "-w"],
                                   10)
            self._tok = (out.strip() or "") if cod == 0 else ""
        return self._tok or None

    def _post(self, url: str, corpo: dict) -> dict:
        tok = self.token()
        if not tok:
            return {"ok": False, "http": 0, "erro": "sem token maestro-rotinas no Keychain"}
        req = urllib.request.Request(url, data=json.dumps(corpo).encode(),
                                     headers={"Content-Type": "application/json", "Authorization": f"Bearer {tok}"})
        try:
            with urllib.request.urlopen(req, timeout=15) as r:
                return {"ok": True, "http": r.status, **json.load(r)}
        except urllib.error.HTTPError as e:
            return {"ok": False, "http": e.code, "erro": e.read().decode(errors="replace")[:200]}
        except (urllib.error.URLError, OSError, ValueError) as e:
            return {"ok": False, "http": 0, "erro": f"Maestro fora do ar ({type(e).__name__})"}

    def continuar(self, sid: str) -> dict:
        return self._post(URL_CONTINUE, {"origem": ORIGEM, "sid": sid})

    def avisar(self, texto: str) -> dict:
        r = self._post(URL_ROTINA, {"origem": ORIGEM, "texto": texto})
        if r.get("ok") and r.get("id") is None:
            return {**r, "ok": False, "erro": "Maestro respondeu sem id"}
        return r


# ---------- leitura (só leitura no maestro.db) ----------

def no_limite(db: str, agora_ms: int) -> tuple[list[dict], list[dict]]:
    """(cadeiras da VPS no [limite], cadeiras do Mac no [limite]) com a consulta do vigia.py --json."""
    conn = vigia.abrir(db)
    try:
        hs = vigia.hosts(conn)
        itens = [i for i in vigia.limite_erro(conn, agora_ms) if i["caso"] == "limite"]
    finally:
        conn.close()
    vps, mac = [], []
    for i in itens:
        host = vigia.host_da_sessao({"cadeira": i["cadeira"], "lote_id": i["pedido"]}, hs)
        (vps if host == "vps" else mac).append({**i, "host": host})
    return vps, mac


# ---------- decisão ----------

def nome(i: dict) -> str:
    card = f"card #{i['card']}" if i.get("card") is not None else "sem card"
    return f"{i['cadeira']}#{i['pedido']} ({i['sid'][:8]}, {card})"


def rodada(est: dict, itens: list[dict], agora: float, ac) -> dict:
    """Uma rodada sobre as cadeiras da VPS no limite. Muda `est` (tentativas e carimbo do "desisti")."""
    tent = {sid: [t for t in ts if agora - t < JANELA] for sid, ts in (est.get("tentativas") or {}).items()}
    tent = {sid: ts for sid, ts in tent.items() if ts}
    desistiu = dict(est.get("desistiu") or {})
    sids = {i["sid"] for i in itens}
    # Saiu do limite: o "desisti" dela se encerra (um limite novo depois avisa de novo).
    desistiu = {sid: ts for sid, ts in desistiu.items() if sid in sids}
    out = {"vps_no_limite": [nome(i) for i in itens], "acoes": [], "avisos": []}

    agir, esgotadas = [], []
    for i in itens:
        if not SID.match(i["sid"]):
            out["acoes"].append({"sessao": nome(i), "erro": "sid inválido, ignorada"})
        elif len(tent.get(i["sid"], [])) >= TETO:
            esgotadas.append(i)
        else:
            agir.append(i)

    for i in esgotadas:
        if i["sid"] in desistiu:
            continue
        texto = (f"retomar-limite-vps: desisti de {nome(i)} depois de {TETO} tentativas em 1 h (switch na VPS, kill "
                 "do claude velho e continue). Ela segue no limite: confira o pool com `ssh vps-exemplo "
                 "'~/.local/bin/switcher list'` e a skill retomar-limite-vps. Tento de novo quando a hora vencer.")
        r = ac.avisar(texto)
        out["avisos"].append({"sessao": nome(i), "desisti": True, "entregue": bool(r.get("ok")), "id": r.get("id"),
                              "erro": r.get("erro")})
        if r.get("ok"):          # o carimbo só depois do aviso entregue
            desistiu[i["sid"]] = agora

    if agir:
        if not ac.maestro_no_ar():
            out["switch"] = {"feito": False, "motivo": "Maestro fora do ar: não mato sessão que ninguém reabre"}
            agir = []
        else:
            ok, saida = ac.switch()
            out["switch"] = {"feito": ok, "saida": saida}
            for i in agir:
                if not tent.get(i["sid"]):   # janela nova: um novo "desisti" pode ser avisado
                    desistiu.pop(i["sid"], None)
                tent.setdefault(i["sid"], []).append(agora)
            if not ok:
                for i in agir:
                    out["acoes"].append({"sessao": nome(i), "tentativa": len(tent[i["sid"]]),
                                         "resultado": "switch recusado: não matei nem mandei continue"})
                agir = []
    if agir:
        mortes = {i["sid"]: ac.matar(i["sid"]) for i in agir}
        ac.esperar(ESPERA_KILL)
        for i in agir:
            r = ac.continuar(i["sid"])
            acao = {"sessao": nome(i), "tentativa": len(tent[i["sid"]]), "kill": mortes[i["sid"]], "http": r.get("http")}
            if r.get("ok"):
                acao["continue"] = f"enviado ({r.get('modo')})"
            elif r.get("http") == 409:
                acao["continue"] = f"não precisou: {r.get('erro')}"
            elif r.get("http") == 404:
                av = ac.avisar(f"retomar-limite-vps: troquei a conta da VPS e matei o claude velho de {nome(i)}, mas este "
                               f"Maestro não tem a rota do continue. Mande \"continue\" para "
                               f"cadeira:{i['cadeira']}#{i['pedido']}.")
                acao["continue"] = "rota ausente (404): pedido à orquestradora " + (
                    f"entregue (id {av.get('id')})" if av.get("ok") else f"falhou: {av.get('erro')}")
            else:
                acao["continue"] = f"falhou: {r.get('erro')}"
            out["acoes"].append(acao)

    est["tentativas"] = tent
    est["desistiu"] = desistiu
    return out


def ler_estado() -> dict:
    try:
        return json.loads(ESTADO.read_text())
    except (OSError, ValueError):
        return {}


def gravar_estado(est: dict) -> None:
    ESTADO.parent.mkdir(parents=True, exist_ok=True)
    tmp = ESTADO.with_suffix(".tmp")
    tmp.write_text(json.dumps(est))
    tmp.replace(ESTADO)


def main(argv: list[str]) -> int:
    agora = time.time()
    try:
        vps, mac = no_limite(DB, int(agora * 1000))
    except (SystemExit, Exception) as e:  # banco ausente ou travado: registra e sai sem agir
        print(json.dumps({"erro": f"leitura do maestro.db: {e}"}, ensure_ascii=False))
        return 0
    if "--listar" in argv:
        print(json.dumps({"vps": vps, "mac_ignoradas": mac}, ensure_ascii=False, indent=1))
        return 0
    est = ler_estado()
    if not vps and not est.get("tentativas") and not est.get("desistiu"):
        print(json.dumps({"ok": "nenhuma cadeira da VPS no limite", "mac_ignoradas": [nome(i) for i in mac]},
                         ensure_ascii=False))
        return 0
    out = rodada(est, vps, agora, Acoes())
    out["mac_ignoradas"] = [nome(i) for i in mac]
    gravar_estado(est)
    print(json.dumps(out, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
