"""Monta a entrada do agente revisa-orquestradora, só leitura.

Junta, num texto só, com marcas que o agente cita como fonte:
  - o STATE.md da orquestradora                                  -> fonte "state"
  - as mensagens das últimas 24h de/para a orquestradora          -> fonte "msg:<id>"
    (as do Patrick e das cadeiras inteiras até um teto; os avisos do Maestro cortados; as de rotina ficam de fora,
    para o agente não repetir o fio-solto nem a si mesmo)
  - as entregas, os pareceres e as decisões da orquestradora nas notas das últimas 24h -> fonte "nota:<id>"
  - os cards criados nas últimas 24h e os abertos (não Feito)     -> fonte "card:<id>"
  - os avisos que esta rotina já mandou nas últimas 24h, para o agente não repetir o mesmo assunto (sem fonte)
O banco é aberto com sqlite `mode=ro`. Com T no passado (--em), o status dos cards é reconstruído pelas notas.
"""
from __future__ import annotations

import re
import sqlite3
from datetime import datetime
from pathlib import Path
from zoneinfo import ZoneInfo

BRT = ZoneInfo("America/Sao_Paulo")
H = 3600 * 1000
JANELA_MS = 24 * H
# teto de caracteres por texto, por origem
TETO_ORQ, TETO_PATRICK, TETO_CADEIRA, TETO_MAESTRO = 1500, 1500, 1000, 500
TETO_ENTREGA, TETO_PARECER, TETO_DECISAO = 1000, 500, 800
MOVIDO = re.compile(r"^movido de .+? para (A fazer|Fazendo|Revisão|Feito)")
STATUS_DE = {"A fazer": "a_fazer", "Fazendo": "fazendo", "Revisão": "revisao", "Feito": "feito"}
ROTINA = "rotina:revisa-orquestradora"  # os avisos que esta rotina já mandou
AVISADOS = "=== Já avisados por esta rotina nas últimas 24h: não repita o mesmo assunto (não é fonte) ==="
NOME_STATUS = {"a_fazer": "A fazer", "fazendo": "Fazendo", "revisao": "Revisão", "feito": "Feito"}


def abrir(db: Path) -> sqlite3.Connection:
    return sqlite3.connect(f"file:{db}?mode=ro", uri=True, timeout=10)


def hora(ms: int) -> str:
    return datetime.fromtimestamp(ms / 1000, BRT).strftime("%d/%m %H:%M")


def corta(txt: str | None, n: int) -> str:
    t = (txt or "").strip()
    return t if len(t) <= n else t[: n - 1] + "…"


def orquestradoras(con: sqlite3.Connection) -> set[str]:
    return {s for (s,) in con.execute("SELECT id FROM sessions WHERE role='orquestradora' OR cadeira='orquestradora'")}


def status_em(con: sqlite3.Connection, cid: int, status: str, done_at: int | None, T: int, ao_vivo: bool) -> str:
    """Status do card no instante T. Ao vivo é a coluna; no passado, a última marca das notas até T."""
    if done_at and done_at <= T:
        return "feito"
    if ao_vivo:
        return "revisao" if status == "feito" else status
    st = "a_fazer"
    for kind, texto in con.execute("SELECT kind,text FROM card_notes WHERE card_id=? AND ts<=? ORDER BY ts,id", (cid, T)):
        texto = texto or ""
        if kind == "entrega":
            st = "revisao"
        elif kind in ("parecer_nao_passa", "qa_nao_passa", "reprovado"):
            st = "a_fazer"
        elif kind == "doc" and MOVIDO.match(texto):
            st = STATUS_DE[MOVIDO.match(texto).group(1)]
    return "revisao" if st == "feito" else st  # Feito só vale com done_at <= T


def montar(con: sqlite3.Connection, T: int, state: str | None, ao_vivo: bool = True) -> str:
    desde = T - JANELA_MS
    orq = orquestradoras(con)
    nomes = {sid: (cad or role or "?") for sid, cad, role in con.execute("SELECT id,cadeira,role FROM sessions")}
    partes = [f"Agora: {hora(T)} (Brasília). Janela: as últimas 24h, desde {hora(desde)}.", ""]

    partes += ["=== STATE.md da orquestradora [fonte: state] ===", (state or "(sem STATE.md)").strip(), ""]

    partes.append("=== Mensagens das últimas 24h de e para a orquestradora [fonte: msg:<id>] ===")
    n_msg = 0
    if orq:
        marcas = ",".join("?" * len(orq))
        for mid, ts, de, para, texto in con.execute(
                f"SELECT id,ts,from_sid,to_sid,text FROM messages WHERE ts>? AND ts<=? "
                f"AND (from_sid IN ({marcas}) OR to_sid IN ({marcas})) ORDER BY ts,id", (desde, T, *orq, *orq)):
            de = de or "?"
            if de.startswith("rotina:"):
                continue
            if de in orq:
                quem, teto = f"orquestradora → {nomes.get(para, para)}", TETO_ORQ
            elif de == "patrick":
                quem, teto = "Patrick → orquestradora", TETO_PATRICK
            elif de == "maestro":
                quem, teto = "Maestro (aviso automático) → orquestradora", TETO_MAESTRO
            else:
                quem, teto = f"{nomes.get(de, de)} → orquestradora", TETO_CADEIRA
            partes.append(f"[msg:{mid}] {hora(ts)} {quem}: {corta(texto, teto)}")
            n_msg += 1
    if not n_msg:
        partes.append("(nenhuma)")
    partes.append("")

    partes.append("=== Entregas, pareceres e decisões da orquestradora nas últimas 24h [fonte: nota:<id>] ===")
    n_nota = 0
    for nid, cid, ts, sid, kind, texto in con.execute(
            "SELECT id,card_id,ts,sid,kind,text FROM card_notes WHERE ts>? AND ts<=? ORDER BY ts,id", (desde, T)):
        if kind == "entrega":
            teto = TETO_ENTREGA
        elif kind.startswith("parecer_") or kind.startswith("qa_"):
            teto = TETO_PARECER
        elif kind == "decisao" and sid in orq:
            teto = TETO_DECISAO
        else:
            continue
        partes.append(f"[nota:{nid}] {hora(ts)} #{cid} {kind} ({nomes.get(sid, sid or '?')}): {corta(texto, teto)}")
        n_nota += 1
    if not n_nota:
        partes.append("(nenhuma)")
    partes.append("")

    pedidos = {pid: t for pid, t in con.execute("SELECT id,title FROM cards WHERE tipo='pedido'")}
    partes.append("=== Cards criados ou levados a Feito nas últimas 24h e cards abertos [fonte: card:<id>] ===")
    n_card = 0
    for cid, pai, st, dn, cr, bloq, dep, titulo in con.execute(
            "SELECT id,pai_id,status,done_at,created_at,bloqueio,depende_de,title FROM cards "
            "WHERE tipo='card' AND arquivado IS NULL AND created_at<=? ORDER BY id", (T,)):
        s = status_em(con, cid, st, dn, T, ao_vivo)
        if s == "feito" and cr <= desde and dn <= desde:  # Feito antes da janela: fica de fora
            continue
        extra = f", depende de #{dep}" if dep else ""
        if bloq and ao_vivo and s == "a_fazer":
            extra += f", bloqueado: {corta(bloq, 160)}"
        feito = f", Feito {hora(dn)}" if s == "feito" else ""
        partes.append(f"[card:{cid}] {NOME_STATUS.get(s, s)} · pedido #{pai} {corta(pedidos.get(pai, ''), 60)} · "
                      f"criado {hora(cr)}{feito}{extra} · {corta(titulo, 160)}")
        n_card += 1
    if not n_card:
        partes.append("(nenhum)")

    partes += ["", AVISADOS]
    n_av = 0
    for ts, texto in con.execute("SELECT ts,text FROM messages WHERE from_sid=? AND ts>? AND ts<=? ORDER BY ts,id",
                                 (ROTINA, desde, T)):
        partes.append(f"{hora(ts)}: {corta(texto, 3000)}")
        n_av += 1
    if not n_av:
        partes.append("(nenhum)")
    return "\n".join(partes) + "\n"
