#!/usr/bin/env python3
"""fio-solto: o que a orquestradora deixou sem próximo passo.

De hora em hora, das 8h às 22h de Brasília, lê o maestro.db em modo só leitura (sqlite `mode=ro`) e aponta:
  1. pedido parado: pedido aberto cujo último card foi a Feito há mais de 2h, sem card criado depois dele no pedido
     e sem card andando (Fazendo; A fazer sem bloqueio e sem depende_de pendente; Revisão que não está só esperando o
     ✓ do Patrick na mesa). É o caso do #556 (Feito 08:09 BRT de 17/11, próximos cards às 11:11).
  2. entrega ou parecer de card Feito (últimos 7 dias) com frase de trabalho seguinte ("card à parte", "sugestão de
     card", "fica para", "depois:", "próximo passo"), sem card criado depois dele no pedido. Cita a frase.
  3. pergunta ao Patrick respondida há mais de 2h (últimos 7 dias) sem nada depois que cite o card dela.
     Heurística: os números #N do texto da pergunta mais o card da sessão que perguntou. "Seguimento" é um card criado
     depois que cite #N, uma nota no card N (ou nota que cite #N) ou mensagem da orquestradora que cite #N.
     Limite: pergunta sem nenhum #N não é conferida (só contada no log, "sem_numero"); e qualquer citação do número
     conta como seguimento, mesmo que não trate da resposta.
  4. card em A fazer bloqueado há mais de 24h (desde a última nota de bloqueio), com a nota.
  5. mensagem de cadeira para a orquestradora (últimos 7 dias) com "fica para você", "encaminhar" ou "não respondi",
     sem card criado no pedido da cadeira nas 2h seguintes.

Só manda item novo: cada item avisado fica no estado (~/.claude/rotinas/fio-solto.json) e só volta depois de 24h.
Entrega: POST /api/orquestradora/rotina com {"origem": "fio-solto", "texto": ...} e o token do Keychain
`maestro-rotinas` no header (nunca impresso); chega à orquestradora como "[Maestro] Mensagem de fio-solto (rotina): ...".
Sem o Maestro no ar (ou recusado): grava no log, não marca como avisado e não falha.
As respostas das perguntas nunca são lidas para a saída (podem ter segredo).

Uso: fio_solto.py                         rodada da rotina (só age das 8h às 22h BRT; FORCAR=1 ignora o horário)
     fio_solto.py --listar                só imprime os itens, sem enviar nem gravar estado
     fio_solto.py --db COPIA --em "2026-11-17 10:30" --listar
                                          o estado do banco naquele instante (BRT), reconstruído pelo histórico
"""
from __future__ import annotations

import json
import os
import re
import sqlite3
import subprocess
import sys
import time
import urllib.error
import urllib.request
from datetime import datetime
from pathlib import Path
from zoneinfo import ZoneInfo

DB = Path.home() / "Library/Application Support/maestro/maestro.db"
ESTADO = Path(os.environ.get("FIO_SOLTO_ESTADO") or Path.home() / ".claude/rotinas/fio-solto.json")
BASE = "http://127.0.0.1:47821"
URL_ROTINA = BASE + "/api/orquestradora/rotina"
KEYCHAIN = "maestro-rotinas"
ORIGEM = "fio-solto"
BRT = ZoneInfo("America/Sao_Paulo")
HORA_INI, HORA_FIM = 8, 22
H = 3600 * 1000  # ms
PARADO_MS = 2 * H
BLOQUEIO_MS = 24 * H
REPETIR_MS = 24 * H
JANELA_MS = 7 * 24 * H

FRASES_SEGUINTE = ["card à parte", "card a parte", "sugestão de card", "sugestao de card", "fica para", "depois:",
                   "próximo passo", "proximo passo"]
FRASES_MSG = ["fica para você", "fica pra você", "fica para voce", "encaminhar", "não respondi", "nao respondi"]
NUM = re.compile(r"#(\d+)")
MOVIDO = re.compile(r"^movido de .+? para (A fazer|Fazendo|Revisão|Feito)")
STATUS_DE = {"A fazer": "a_fazer", "Fazendo": "fazendo", "Revisão": "revisao", "Feito": "feito"}


def curto(txt: str | None, n: int = 90) -> str:
    t = " ".join((txt or "").split())
    return t if len(t) <= n else t[: n - 1] + "…"


def ha(ms: int) -> str:
    m = max(0, ms) // 60000
    d, r = divmod(m, 1440)
    h, mi = divmod(r, 60)
    if d:
        return f"{d}d{h}h" if h else f"{d}d"
    return f"{h}h{mi:02d}" if h else f"{mi}min"


def trecho(texto: str, frase: str, n: int = 120) -> str:
    """A frase em volta do achado (até n caracteres), para citar."""
    t = " ".join((texto or "").split())
    i = t.lower().find(frase)
    if i < 0:
        return ""
    ini = max(0, max(t.rfind(". ", 0, i), t.rfind("\n", 0, i)) + 1) if i else 0
    ini = max(ini, i - n // 2)
    return curto(t[ini:].strip(), n)


# ---------- carga: cards no instante T (agora, ou reconstruído pelo histórico) ----------

def cards_em(con: sqlite3.Connection, T: int, ao_vivo: bool) -> dict[int, dict]:
    """Cards (tipo card, não arquivados, criados até T) com status, bloqueio e se está na mesa, no instante T.

    Ao vivo, status e bloqueio vêm das colunas. No passado (--em), são reconstruídos pelas notas e sessões até T:
    entrega -> Revisão; "devolvido ... bloqueado" -> A fazer bloqueado; "movido de X para Y" -> Y (e solta);
    parecer/qa "não passa" e reprovado -> A fazer; aprovado -> Feito; sessão aberta no card -> Fazendo; done_at <= T -> Feito.
    O risco é o de hoje (o banco não guarda o histórico dele)."""
    cards = {}
    for cid, pai, st, bloq, dep, cr, dn, risco, titulo in con.execute(
            "SELECT id,pai_id,status,bloqueio,depende_de,created_at,done_at,risco,title FROM cards "
            "WHERE tipo='card' AND arquivado IS NULL AND created_at<=?", (T,)):
        cards[cid] = {"id": cid, "pedido": pai, "status": st, "bloqueio": bloq, "depende_de": dep, "criado": cr,
                      "feito_em": dn if (dn and dn <= T) else None, "risco": risco or "normal", "titulo": titulo,
                      "entrega": None, "parecer": None, "bloq_desde": None}
    eventos: dict[int, list] = {}
    for cid, ts, kind, texto in con.execute(
            "SELECT card_id,ts,kind,text FROM card_notes WHERE ts<=? ORDER BY ts,id", (T,)):
        if cid in cards:
            eventos.setdefault(cid, []).append((ts, kind, texto or ""))
    if not ao_vivo:
        for cid, ts in con.execute("SELECT card_id,created_at FROM sessions WHERE card_id IS NOT NULL AND created_at<=? "
                                   "AND (ended_at IS NULL OR ended_at>?)", (T, T)):  # só sessão aberta em T
            if cid in cards:
                eventos.setdefault(cid, []).append((ts, "_sessao", ""))
    for cid, c in cards.items():
        evs = sorted(eventos.get(cid, []), key=lambda e: e[0])
        st, bloq = "a_fazer", None
        for ts, kind, texto in evs:
            if kind == "entrega":
                st, bloq, c["entrega"], c["parecer"] = "revisao", None, texto, None
            elif kind in ("parecer_passa", "qa_passa", "qa_sem_ambiente"):
                c["parecer"] = (ts, kind, texto)
            elif kind in ("parecer_nao_passa", "qa_nao_passa", "reprovado"):
                st, c["parecer"] = "a_fazer", (ts, kind, texto)
            elif kind in ("aprovado", "aprovado_revisora"):
                st = "feito"
            elif kind == "bloqueio":
                c["bloq_desde"] = ts
                if texto.startswith("devolvido de") and "bloqueado" in texto[:80]:
                    st, bloq = "a_fazer", texto
            elif kind == "_sessao":
                if st == "a_fazer" and not bloq:
                    st = "fazendo"
            m = MOVIDO.match(texto) if kind == "doc" else None
            if m:
                st, bloq = STATUS_DE[m.group(1)], None
        if not ao_vivo:
            c["status"], c["bloqueio"] = st, bloq
        if c["feito_em"]:
            c["status"] = "feito"
        elif c["status"] == "feito":  # ao vivo sem done_at, ou reconstruído antes do done_at
            c["status"] = "revisao"
    return cards


def na_mesa(c: dict) -> bool:
    """Em Revisão, já com "passa" (ou QA) depois da entrega e risco alto: só espera o ✓ do Patrick."""
    return c["status"] == "revisao" and c["risco"] != "normal" and bool(c["parecer"]) \
        and c["parecer"][1] in ("parecer_passa", "qa_passa", "qa_sem_ambiente")


def andando(c: dict, cards: dict[int, dict]) -> bool:
    if c["status"] == "fazendo":
        return True
    if c["status"] == "a_fazer":
        dep = cards.get(c["depende_de"]) if c["depende_de"] else None
        return not c["bloqueio"] and (dep is None or dep["status"] == "feito")
    if c["status"] == "revisao":
        return not na_mesa(c)
    return False


def pedidos_abertos(con: sqlite3.Connection, T: int) -> dict[int, str]:
    return {pid: t for pid, t in con.execute(
        "SELECT id,title FROM cards WHERE tipo='pedido' AND arquivado IS NULL AND created_at<=? "
        "AND (status='aberto' OR (done_at IS NOT NULL AND done_at>?))", (T, T))}


# ---------- detectores ----------

def det_pedido_parado(cards: dict[int, dict], abertos: dict[int, str], T: int) -> list[dict]:
    itens = []
    por_pedido: dict[int, list[dict]] = {}
    for c in cards.values():
        if c["pedido"] in abertos:
            por_pedido.setdefault(c["pedido"], []).append(c)
    for pid, cs in por_pedido.items():
        feitos = [c for c in cs if c["status"] == "feito" and c["feito_em"]]
        if not feitos or any(andando(c, cards) for c in cs):
            continue
        ult = max(feitos, key=lambda c: c["feito_em"])
        if T - ult["feito_em"] < PARADO_MS or any(c["criado"] > ult["feito_em"] for c in cs):
            continue
        itens.append({"chave": f"parado:{pid}:{ult['id']}",
                      "texto": f"#{ult['id']} (pedido #{pid}) foi a Feito há {ha(T - ult['feito_em'])} e o pedido "
                               f"parou: nenhum card novo nem andando depois dele."})
    return itens


def det_entrega_sugere(cards: dict[int, dict], abertos: dict[int, str], T: int) -> list[dict]:
    itens = []
    for c in cards.values():
        if c["status"] != "feito" or c["pedido"] not in abertos or T - c["feito_em"] > JANELA_MS:
            continue
        if any(o["pedido"] == c["pedido"] and o["criado"] > c["feito_em"] for o in cards.values()):
            continue
        textos = [("a entrega", c["entrega"] or "")] + ([("o parecer", c["parecer"][2])] if c["parecer"] else [])
        achado = next(((onde, f, trecho(t, f)) for onde, t in textos for f in FRASES_SEGUINTE if f in t.lower()), None)
        if achado:
            onde, frase, cit = achado
            itens.append({"chave": f"sugere:{c['id']}",
                          "texto": f"#{c['id']} (pedido #{c['pedido']}) Feito há {ha(T - c['feito_em'])}; {onde} "
                                   f"sugere trabalho seguinte e não há card depois: \"{cit}\""})
    return itens


def det_pergunta_sem_seguimento(con: sqlite3.Connection, T: int, orq: set[str]) -> tuple[list[dict], int]:
    itens, sem_numero = [], 0
    for qid, kind, pergunta, resp_em, card in con.execute(
            "SELECT q.id,q.kind,q.question,q.answered_at,s.card_id FROM questions q LEFT JOIN sessions s ON s.id=q.sid "
            "WHERE q.answered_at IS NOT NULL AND q.answered_at<=? AND q.answered_at>=?", (T - PARADO_MS, T - JANELA_MS)):
        nums = {int(n) for n in NUM.findall(pergunta or "")} | ({card} if card else set())
        if not nums:
            sem_numero += 1
            continue
        if any(seguiu(con, n, resp_em, T, orq) for n in nums):
            continue
        refs = ", ".join(f"#{n}" for n in sorted(nums))
        itens.append({"chave": f"pergunta:{qid}",
                      "texto": f"pergunta {qid} [{kind}] ({refs}) respondida há {ha(T - resp_em)} sem card, nota ou "
                               f"mensagem da orquestradora depois que cite {refs}: \"{curto(pergunta, 80)}\""})
    return itens, sem_numero


def cita(texto: str | None, n: int) -> bool:
    """O texto cita o #n como número inteiro (#7 não casa com #70)."""
    return re.search(rf"#{n}(?!\d)", texto or "") is not None


def seguiu(con: sqlite3.Connection, n: int, desde: int, T: int, orq: set[str]) -> bool:
    pad = f"%#{n}%"  # pré-filtro no SQL; o limite do número é conferido por cita()
    for tit, desc in con.execute("SELECT title,description FROM cards WHERE created_at>? AND created_at<=? "
                                 "AND (title LIKE ? OR description LIKE ?)", (desde, T, pad, pad)):
        if cita(tit, n) or cita(desc, n):
            return True
    for cid, texto in con.execute("SELECT card_id,text FROM card_notes WHERE ts>? AND ts<=? AND (card_id=? OR text LIKE ?)",
                                  (desde, T, n, pad)):
        if cid == n or cita(texto, n):
            return True
    if orq:
        marcas = ",".join("?" * len(orq))
        for (texto,) in con.execute(f"SELECT text FROM messages WHERE ts>? AND ts<=? AND from_sid IN ({marcas}) "
                                    f"AND text LIKE ?", (desde, T, *orq, pad)):
            if cita(texto, n):
                return True
    return False


def det_bloqueado(cards: dict[int, dict], T: int) -> list[dict]:
    itens = []
    for c in cards.values():
        if c["status"] != "a_fazer" or not c["bloqueio"]:
            continue
        desde = c["bloq_desde"] or c["criado"]
        if T - desde < BLOQUEIO_MS:
            continue
        itens.append({"chave": f"bloqueado:{c['id']}",
                      "texto": f"#{c['id']} (pedido #{c['pedido']}) bloqueado em A fazer há {ha(T - desde)}: "
                               f"\"{curto(c['bloqueio'], 100)}\""})
    return itens


def det_mensagem_encaminhar(con: sqlite3.Connection, T: int, orq: set[str]) -> list[dict]:
    if not orq:
        return []
    itens = []
    marcas = ",".join("?" * len(orq))
    for mid, ts, texto, cadeira, lote, card in con.execute(
            f"SELECT m.id,m.ts,m.text,s.cadeira,s.lote_id,s.card_id FROM messages m JOIN sessions s ON s.id=m.from_sid "
            f"WHERE m.to_sid IN ({marcas}) AND s.cadeira IS NOT NULL AND s.cadeira!='orquestradora' "
            f"AND m.ts<=? AND m.ts>=?", (*orq, T - PARADO_MS, T - JANELA_MS)):
        baixo = (texto or "").lower()
        frase = next((f for f in FRASES_MSG if f in baixo), None)
        if not frase:
            continue
        q = "SELECT 1 FROM cards WHERE tipo='card' AND created_at>? AND created_at<=?"
        args: list = [ts, ts + PARADO_MS]
        pedido = lote or (con.execute("SELECT pai_id FROM cards WHERE id=?", (card,)).fetchone() or [None])[0]
        # sem pedido identificável, nenhum card conta como seguimento (um card de outro pedido não silencia)
        if pedido and con.execute(q + " AND (pai_id=? OR lote_id=?) LIMIT 1", args + [pedido, pedido]).fetchone():
            continue
        onde = f" (card #{card})" if card else ""
        itens.append({"chave": f"mensagem:{mid}",
                      "texto": f"mensagem {mid} de {cadeira}{onde} há {ha(T - ts)}, sem card nas 2h seguintes: "
                               f"\"{trecho(texto, frase, 110)}\""})
    return itens


def coletar(con: sqlite3.Connection, T: int, ao_vivo: bool) -> tuple[list[dict], dict]:
    cards = cards_em(con, T, ao_vivo)
    abertos = pedidos_abertos(con, T)
    orq = {s for (s,) in con.execute("SELECT id FROM sessions WHERE role='orquestradora' OR cadeira='orquestradora'")}
    perguntas, sem_numero = det_pergunta_sem_seguimento(con, T, orq)
    itens = (det_pedido_parado(cards, abertos, T) + det_entrega_sugere(cards, abertos, T) + perguntas
             + det_bloqueado(cards, T) + det_mensagem_encaminhar(con, T, orq))
    return itens, {"sem_numero": sem_numero}


# ---------- estado e entrega ----------

def novos(itens: list[dict], estado: dict, T: int) -> list[dict]:
    """Itens nunca avisados ou avisados há 24h ou mais."""
    return [i for i in itens if T - int(estado.get(i["chave"], 0)) >= REPETIR_MS]


def podar(estado: dict, T: int) -> dict:
    return {k: v for k, v in estado.items() if T - int(v) < 7 * 24 * H}


def mensagem(itens: list[dict]) -> str:
    return (f"Fio solto ({len(itens)}): o que ficou sem próximo passo.\n"
            + "\n".join(f"- {i['texto']}" for i in itens))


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
            return r.status, (str(mid) if mid is not None else None)
    except urllib.error.HTTPError as e:
        return e.code, None
    except (urllib.error.URLError, OSError, ValueError):
        return 0, None


def entregar(texto: str, tok: str | None) -> dict:
    """{"via": "orquestradora"|None, "id": ..., "http": código}; via None = não entregue (fica no log)."""
    if not tok:
        return {"via": None, "id": None, "erro": "sem token maestro-rotinas no Keychain"}
    cod, mid = post(URL_ROTINA, {"origem": ORIGEM, "texto": texto}, tok)
    if mid:
        return {"via": "orquestradora", "id": mid, "http": cod}
    return {"via": None, "id": None, "http": cod, "erro": "Maestro fora do ar" if cod == 0 else f"recusado ({cod})"}


def no_horario(T: int) -> bool:
    return HORA_INI <= datetime.fromtimestamp(T / 1000, BRT).hour <= HORA_FIM


def abrir(db: Path) -> sqlite3.Connection:
    return sqlite3.connect(f"file:{db}?mode=ro", uri=True, timeout=10)


def arg(nome: str) -> str | None:
    return sys.argv[sys.argv.index(nome) + 1] if nome in sys.argv[:-1] else None


def main() -> int:
    db = Path(arg("--db") or DB)
    em = arg("--em")
    T = int(datetime.strptime(em, "%Y-%m-%d %H:%M").replace(tzinfo=BRT).timestamp() * 1000) if em else int(time.time() * 1000)
    listar = "--listar" in sys.argv or em is not None
    if not listar and not no_horario(T) and os.environ.get("FORCAR") != "1":
        print(json.dumps({"acao": "fora_do_horario"}))
        return 0
    try:
        con = abrir(db)
        try:
            itens, info = coletar(con, T, ao_vivo=em is None)
        finally:
            con.close()
    except sqlite3.Error as e:
        print(json.dumps({"acao": "erro", "erro": f"maestro.db: {e}"}, ensure_ascii=False))
        return 0
    if listar:
        print(mensagem(itens) if itens else "Nenhum fio solto.")
        print(f"(perguntas sem #N, não conferidas: {info['sem_numero']})")
        return 0
    try:
        estado = json.loads(ESTADO.read_text())
    except (OSError, ValueError):
        estado = {}
    sel = novos(itens, estado, T)
    res: dict = {"acao": "nada_novo" if not sel else "enviar", "itens": len(itens), "novos": len(sel), **info}
    if sel:
        texto = mensagem(sel)
        ent = entregar(texto, token())
        res.update(ent)
        res["chaves"] = [i["chave"] for i in sel]
        if ent["via"]:
            estado.update({i["chave"]: T for i in sel})
            ESTADO.parent.mkdir(parents=True, exist_ok=True)
            ESTADO.write_text(json.dumps(podar(estado, T), ensure_ascii=False))
        else:
            res["texto"] = texto  # sem Maestro: fica no log e volta na próxima rodada
    print(json.dumps(res, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
