#!/usr/bin/env python3
"""Vigia de cadeiras do Maestro: lê o maestro.db só para leitura e imprime só o que pede ação.

Uso: vigia.py [--db CAMINHO] [--json] [--agora MS]
Sem nada a fazer, a saída é a linha "ok". Nunca escreve no banco (abre com mode=ro e query_only).

Esquema conferido com `pragma table_info` em 26/11/2026:
- sessions(id, name, role, status, card_id, lote_id, cadeira, transcript, created_at, ended_at)
  status: trabalhando | ociosa | limite | erro | aguardando_voce | pausada | hibernada | encerrada
- cards(id, tipo, status, title, lote_id, depende_de, risco, muda_comportamento, arquivado, updated_at)
- card_notes(card_id, ts, kind): entrega, parecer_passa, parecer_nao_passa, qa_passa, ...
- events(ts, kind, sid, text): kind limite, erro, retomada, ...
- equipes(rig, pedido, host): host 'vps' ou 'mac'
Todos os ts são epoch em milissegundos.
"""
import argparse
import json
import os
import sqlite3
import sys
import time
import urllib.parse

DB_PADRAO = os.path.expanduser("~/Library/Application Support/maestro/maestro.db")
H = 3_600_000
JANELA_PROBLEMA = 24 * H
REVISAO_SEM_REVISORA = 1 * H
TRABALHANDO_PARADA = 2 * H

# Sessão com processo (ou que volta sozinha): tudo menos hibernada (acorda com mensagem) e encerrada.
VIVAS = ("trabalhando", "ociosa", "limite", "erro", "aguardando_voce", "pausada")

# O mesmo critério do Maestro (board.rs, PREDECESSOR_PASSOU): Feito, ou Revisão com o "passa" depois da
# última entrega, fora o alto risco e o que muda comportamento, que só passam em Feito.
PREDECESSOR_PASSOU = """(a.status='feito' OR (a.status='revisao' AND a.arquivado IS NULL AND COALESCE(a.risco,'')!='alto'
    AND COALESCE(a.muda_comportamento,0)!=1 AND
    (SELECT p.kind FROM card_notes p WHERE p.card_id=a.id AND p.kind IN ('parecer_passa','parecer_nao_passa')
       AND p.id>(SELECT COALESCE(MAX(e.id),0) FROM card_notes e WHERE e.card_id=a.id AND e.kind='entrega')
     ORDER BY p.id DESC LIMIT 1)='parecer_passa'))"""


def abrir(caminho):
    if not os.path.exists(caminho):
        raise SystemExit(f"vigia: banco não encontrado: {caminho}")
    uri = "file:" + urllib.parse.quote(os.path.abspath(caminho)) + "?mode=ro"
    conn = sqlite3.connect(uri, uri=True, timeout=5)
    conn.row_factory = sqlite3.Row
    conn.execute("PRAGMA query_only=1")
    return conn


def _ph(seq):
    return ",".join("?" * len(seq))


def rig_da_cadeira(cadeira):
    """A cadeira é <papel>-<rig>, e o nome do rig pode ter hífen (rig.rs, nome_valido): dev-dados-aws → dados-aws."""
    return cadeira.split("-", 1)[1] if cadeira and "-" in cadeira else None


def hosts(conn):
    return {(r["rig"], r["pedido"]): r["host"] for r in conn.execute("SELECT rig, pedido, host FROM equipes")}


def host_da_sessao(s, hs):
    return hs.get((rig_da_cadeira(s["cadeira"]), s["lote_id"])) or "mac"


# Eventos gravados com o sid da sessão quando ela própria age: mexe em card (board.rs, `por`), manda no Slack
# (slack.rs:426) ou pergunta/pede MCP (mcp.rs:908-1012); mais a 'retomada' do switcher. Ficam de fora os que o
# Maestro grava SOBRE a sessão: vigia, ociosidade, troca, contexto, 'memoria' (mem_guard/revive, core.rs:1989-2077) e
# o 'slack' "resposta ... repassada a X" (slack.rs:561), que leva o sid da sessão destino.
# Só valem para quem já saiu do status limite/erro: a sessão ainda em 'limite'/'erro' alerta sempre (ver limite_erro).
EVENTOS_DE_ATIVIDADE = ("retomada", "card", "slack", "pergunta")
# A escrita do próprio erro no transcript sai junto do evento: só conta como volta o que vem depois desta folga.
FOLGA_TRANSCRIPT = 60_000


def atividade_depois(conn, sids, desde):
    """sid -> ts da última atividade da sessão depois de `desde`: evento de atividade ou mensagem enviada por ela.

    O `events` não tem índice em sid/ts: uma varredura agrupada só, nunca subconsulta por sessão.
    """
    ult = {}
    if not sids:
        return ult
    for i in range(0, len(sids), 400):
        lote = sids[i:i + 400]
        for r in conn.execute(
            f"""SELECT sid, MAX(ts) AS t FROM events WHERE ts>=? AND sid IN ({_ph(lote)})
                  AND kind IN ({_ph(EVENTOS_DE_ATIVIDADE)})
                  AND NOT (kind='slack' AND text LIKE '%repassada%') GROUP BY sid""",
            (desde, *lote, *EVENTOS_DE_ATIVIDADE)):
            ult[r["sid"]] = max(ult.get(r["sid"], 0), r["t"] or 0)
        for r in conn.execute(
            f"SELECT from_sid AS sid, MAX(ts) AS t FROM messages WHERE ts>=? AND from_sid IN ({_ph(lote)}) GROUP BY 1",
            (desde, *lote)):
            ult[r["sid"]] = max(ult.get(r["sid"], 0), r["t"] or 0)
    return ult


def mtime_ms(caminho):
    try:
        return int(os.path.getmtime(caminho) * 1000) if caminho else None
    except OSError:
        return None


def limite_erro(conn, agora):
    """(a) Sessão com limite ou erro nas últimas 24h que não voltou a trabalhar depois dele.

    Status 'limite'/'erro' agora: alerta sempre. O status só sai de limite quando a sessão aceita um prompt
    (UserPromptSubmit → trabalhando, core.rs:2539-2542); a 'retomada' do switcher sai logo depois do send_prompt,
    sem esperar o aceite (switcher.rs:147-150), então não prova a volta.
    Já fora desse status (ociosa, pausada, aguardando_voce): volta = atividade da própria sessão depois do último
    limite/erro (EVENTOS_DE_ATIVIDADE, mensagem enviada por ela ou escrita no transcript com folga de 1 min). O
    "continue" manual da orquestradora não grava 'retomada' (vai por post_message).
    Fora: sessão encerrada ou trabalhando (já saiu do limite), hibernada (o card dela sai no (b) como
    [hibernada], ou no (c) se for revisora) e sessão cujo card não está mais em andamento.
    """
    desde = agora - JANELA_PROBLEMA
    ult = {}  # sid -> (ts, id, kind, text) do último limite/erro na janela
    for r in conn.execute(
        "SELECT sid, ts, id, kind, text FROM events WHERE kind IN ('limite','erro') AND ts>=? AND sid IS NOT NULL AND sid!=''",
        (desde,),
    ):
        k = (r["ts"], r["id"])
        if r["sid"] not in ult or k > ult[r["sid"]][:2]:
            ult[r["sid"]] = (r["ts"], r["id"], r["kind"], r["text"])
    sids = list(ult)
    linhas = []
    for i in range(0, len(sids), 500):
        lote = sids[i:i + 500]
        linhas += conn.execute(
            f"""SELECT s.id, s.name, s.status, s.card_id, s.lote_id, s.cadeira, s.transcript,
                       c.title AS card_titulo, c.status AS card_status
                FROM sessions s LEFT JOIN cards c ON c.id=s.card_id
                WHERE s.id IN ({_ph(lote)}) AND s.status NOT IN ('encerrada','trabalhando','hibernada')""", lote)
    linhas = [r for r in linhas if r["card_id"] is None or r["card_status"] in ("fazendo", "revisao")]
    ativ = atividade_depois(conn, [r["id"] for r in linhas if r["status"] not in ("limite", "erro")], desde)
    out = []
    for r in linhas:
        p = ult[r["id"]]
        if r["status"] not in ("limite", "erro"):
            if ativ.get(r["id"], -1) > p[0]:
                continue
            m = mtime_ms(r["transcript"])
            if m is not None and m > p[0] + FOLGA_TRANSCRIPT:
                continue
        out.append({
            "caso": r["status"] if r["status"] in ("limite", "erro") else p[2],
            "sid": r["id"], "sessao": r["name"], "status": r["status"], "cadeira": r["cadeira"],
            "pedido": r["lote_id"], "card": r["card_id"], "card_titulo": r["card_titulo"],
            "card_status": r["card_status"], "desde": p[0], "texto": p[3],
        })
    return out


def fazendo_sem_sessao(conn):
    """(b) Card de lote em Fazendo sem sessão viva: espera predecessor, hibernada ou órfão."""
    out = []
    linhas = conn.execute(
        f"""SELECT c.id, c.title, c.cadeira, c.lote_id, c.depende_de, c.updated_at,
                   a.status AS dep_status, a.arquivado AS dep_arquivado,
                   (SELECT {PREDECESSOR_PASSOU} FROM cards a WHERE a.id=c.depende_de) AS dep_passou,
                   (SELECT s.id FROM sessions s WHERE s.card_id=c.id AND s.status='hibernada'
                      ORDER BY s.created_at DESC LIMIT 1) AS sid_hibernada
            FROM cards c LEFT JOIN cards a ON a.id=c.depende_de
            WHERE COALESCE(c.tipo,'card')='card' AND c.status='fazendo' AND c.lote_id IS NOT NULL
              AND c.arquivado IS NULL
              AND NOT EXISTS(SELECT 1 FROM sessions s WHERE s.card_id=c.id AND s.status IN ({_ph(VIVAS)}))
            ORDER BY c.id""",
        VIVAS,
    )
    for r in linhas:
        item = {"card": r["id"], "titulo": r["title"], "cadeira": r["cadeira"], "pedido": r["lote_id"],
                "desde": r["updated_at"]}
        if r["depende_de"] is not None and not r["dep_passou"] and r["dep_arquivado"] is None and r["dep_status"]:
            item.update(caso="espera_predecessor", predecessor=r["depende_de"], predecessor_status=r["dep_status"])
        elif r["sid_hibernada"]:
            item.update(caso="hibernada", sid=r["sid_hibernada"])
        else:
            item.update(caso="orfao")
        out.append(item)
    return out


def revisao_sem_revisora(conn, agora):
    """(c) Card em Revisão há mais de 1h (desde a última entrega, ou desde o "passa" quando espera o QA) sem sessão
    viva da revisora (ou QA) do rig do card no pedido."""
    out = []
    linhas = conn.execute(
        """SELECT c.id, c.title, c.cadeira, c.lote_id, c.risco, c.muda_comportamento, c.updated_at,
                  (SELECT MAX(e.id) FROM card_notes e WHERE e.card_id=c.id AND e.kind='entrega') AS ent_id,
                  (SELECT MAX(e.ts) FROM card_notes e WHERE e.card_id=c.id AND e.kind='entrega') AS ent_ts
           FROM cards c
           WHERE COALESCE(c.tipo,'card')='card' AND c.status='revisao' AND c.lote_id IS NOT NULL
             AND c.arquivado IS NULL
           ORDER BY c.id"""
    )
    for r in linhas:
        ult = conn.execute(
            """SELECT kind, ts FROM card_notes WHERE card_id=? AND id>?
                 AND kind IN ('parecer_passa','parecer_nao_passa','qa_passa','qa_nao_passa','qa_sem_ambiente')
               ORDER BY id DESC LIMIT 1""",
            (r["id"], r["ent_id"] or 0),
        ).fetchone()
        precisa_qa = r["muda_comportamento"] == 1 or (r["muda_comportamento"] is not None and r["risco"] == "alto")
        if ult is None:
            papel, desde = "revisor", r["ent_ts"] or r["updated_at"]
        elif ult["kind"] == "parecer_passa" and precisa_qa:
            papel, desde = "qa", ult["ts"]
        else:
            continue  # na mesa do Patrick (alto risco) ou já com parecer: não é com a revisora
        # A revisora certa é a do rig do card (revisor-<rig>/qa-<rig>): o mesmo pedido pode ter dois rigs.
        rig = rig_da_cadeira(r["cadeira"])
        if rig:
            viva = conn.execute(
                f"SELECT 1 FROM sessions WHERE cadeira=? AND lote_id=? AND status IN ({_ph(VIVAS)}) LIMIT 1",
                (f"{papel}-{rig}", r["lote_id"], *VIVAS),
            ).fetchone()
        else:
            viva = conn.execute(
                f"SELECT 1 FROM sessions WHERE role=? AND lote_id=? AND status IN ({_ph(VIVAS)}) LIMIT 1",
                (papel, r["lote_id"], *VIVAS),
            ).fetchone()
        if viva or desde is None or agora - desde <= REVISAO_SEM_REVISORA:
            continue
        out.append({"caso": "revisao_sem_" + papel, "card": r["id"], "titulo": r["title"], "pedido": r["lote_id"],
                    "papel": papel, "rig": rig, "desde": desde})
    return out


def trabalhando_parada(conn, agora, hs):
    """(d) Sessão em 'trabalhando' sem atividade há mais de 2h (último evento, mensagem ou escrita no transcript)."""
    out = []
    linhas = list(conn.execute(
        "SELECT id, name, cadeira, card_id, lote_id, transcript, created_at FROM sessions WHERE status='trabalhando'"))
    if not linhas:
        return out
    sids = [r["id"] for r in linhas]
    ult = {r["sid"]: r["t"] for r in conn.execute(
        f"SELECT sid, MAX(ts) AS t FROM events WHERE sid IN ({_ph(sids)}) GROUP BY sid", sids)}
    for r in conn.execute(
        f"""SELECT sid, MAX(t) AS t FROM (
              SELECT from_sid AS sid, ts AS t FROM messages WHERE from_sid IN ({_ph(sids)})
              UNION ALL SELECT to_sid, ts FROM messages WHERE to_sid IN ({_ph(sids)})) GROUP BY sid""", sids + sids):
        ult[r["sid"]] = max(ult.get(r["sid"]) or 0, r["t"] or 0)
    for r in linhas:
        marcas = [r["created_at"], ult.get(r["id"])]
        t = r["transcript"]
        if t and os.path.exists(t):
            marcas.append(int(os.path.getmtime(t) * 1000))
        u = max((m for m in marcas if m is not None), default=None)
        if u is None or agora - u <= TRABALHANDO_PARADA:
            continue
        out.append({"caso": "trabalhando_parada", "sid": r["id"], "sessao": r["name"], "cadeira": r["cadeira"],
                    "card": r["card_id"], "pedido": r["lote_id"], "host": host_da_sessao(r, hs), "desde": u})
    return out


def vigiar(conn, agora):
    hs = hosts(conn)
    res = {
        "limite_erro": limite_erro(conn, agora),
        "fazendo_sem_sessao": fazendo_sem_sessao(conn),
        "revisao_sem_revisora": revisao_sem_revisora(conn, agora),
        "trabalhando_parada": trabalhando_parada(conn, agora, hs),
    }
    for v in res.values():
        for i in v:
            i["acao"] = pede_acao(i)
    return res


def _ha(agora, ts):
    if ts is None:
        return "?"
    m = max(0, (agora - ts) // 60_000)
    return f"{m // 60}h{m % 60:02d}" if m >= 60 else f"{m} min"


def _card(n, titulo=None):
    if n is None:
        return "sem card"
    return f"#{n}" + (f" ({titulo[:60]})" if titulo else "")


def pede_acao(item):
    """O card que espera o predecessor não é problema: só sai junto de outro alerta, nunca sozinho."""
    return item.get("caso") != "espera_predecessor"


def n_acoes(res):
    return sum(1 for v in res.values() for i in v if pede_acao(i))


def texto(res, agora):
    if n_acoes(res) == 0:
        return "ok"
    linhas, espera = [], []
    for i in res["limite_erro"]:
        linhas.append(f"[{i['caso']}] {i['sessao']} {i['sid'][:8]} ({i['status']}, há {_ha(agora, i['desde'])}) "
                      f"card {_card(i['card'], i['card_titulo'])}: {(i['texto'] or '')[:120]}")
    for i in res["fazendo_sem_sessao"]:
        base = f"card {_card(i['card'], i['titulo'])} {i['cadeira']} pedido #{i['pedido']}"
        if i["caso"] == "espera_predecessor":
            espera.append(f"[espera] {base}: espera predecessor #{i['predecessor']} ({i['predecessor_status']}), "
                          "sem ação")
        elif i["caso"] == "hibernada":
            linhas.append(f"[hibernada] {base}: sessão {i['sid'][:8]} hibernada com o card em Fazendo")
        else:
            linhas.append(f"[orfao] {base}: em Fazendo sem sessão e sem predecessor aberto")
    for i in res["revisao_sem_revisora"]:
        linhas.append(f"[{i['caso']}] card {_card(i['card'], i['titulo'])} pedido #{i['pedido']}: "
                      f"esperando {i['papel']} há {_ha(agora, i['desde'])}, sem "
                      f"{i['papel'] + '-' + i['rig'] if i['rig'] else i['papel']} viva no pedido")
    for i in res["trabalhando_parada"]:
        linhas.append(f"[parada] {i['sessao']} {i['sid'][:8]} [{i['host']}] card {_card(i['card'])}: "
                      f"trabalhando sem atividade há {_ha(agora, i['desde'])}")
    return "\n".join(linhas + espera)


def main(argv=None):
    ap = argparse.ArgumentParser(description="Vigia de cadeiras: só o que pede ação no maestro.db (só leitura).")
    ap.add_argument("--db", default=os.environ.get("MAESTRO_DB", DB_PADRAO))
    ap.add_argument("--json", action="store_true", help="saída em JSON")
    ap.add_argument("--agora", type=int, default=None, help="epoch em ms (testes)")
    a = ap.parse_args(argv)
    agora = a.agora if a.agora is not None else int(time.time() * 1000)
    conn = abrir(a.db)
    try:
        res = vigiar(conn, agora)
    finally:
        conn.close()
    if a.json:
        print(json.dumps({"ok": n_acoes(res) == 0, "agora": agora, **res}, ensure_ascii=False, indent=1))
    else:
        print(texto(res, agora))
    return 0


if __name__ == "__main__":
    sys.exit(main())
