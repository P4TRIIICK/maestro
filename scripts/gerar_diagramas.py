#!/usr/bin/env python3
"""Gera os diagramas SVG de docs/img/. Uso: python3 scripts/gerar_diagramas.py (sem dependências)."""
from pathlib import Path
from xml.sax.saxutils import escape

OUT = Path(__file__).resolve().parent.parent / "docs" / "img"
FONT = "font-family='-apple-system,Segoe UI,Helvetica,Arial,sans-serif'"


class Svg:
    def __init__(self, w, h, titulo):
        self.w, self.h, self.p = w, h, []
        self.titulo = titulo

    def box(self, x, y, w, h, fill="#ffffff", stroke="#334155", rx=10, dash=False):
        d = " stroke-dasharray='6 4'" if dash else ""
        self.p.append(f"<rect x='{x}' y='{y}' width='{w}' height='{h}' rx='{rx}' fill='{fill}' stroke='{stroke}' stroke-width='1.5'{d}/>")

    def text(self, x, y, s, size=13, weight="normal", fill="#0f172a", anchor="middle"):
        self.p.append(f"<text x='{x}' y='{y}' font-size='{size}' font-weight='{weight}' fill='{fill}' text-anchor='{anchor}' {FONT}>{escape(s)}</text>")

    def node(self, x, y, w, h, titulo, linhas=(), fill="#ffffff", stroke="#334155"):
        self.box(x, y, w, h, fill, stroke)
        self.text(x + w / 2, y + 22, titulo, 14, "bold")
        for i, l in enumerate(linhas):
            self.text(x + w / 2, y + 42 + i * 17, l, 12, fill="#334155")

    def arrow(self, x1, y1, x2, y2, rotulo="", cor="#475569", dx=0, dy=-6):
        self.p.append(f"<line x1='{x1}' y1='{y1}' x2='{x2}' y2='{y2}' stroke='{cor}' stroke-width='1.8' marker-end='url(#a)'/>")
        if rotulo:
            self.text((x1 + x2) / 2 + dx, (y1 + y2) / 2 + dy, rotulo, 11, fill="#475569")

    def save(self, nome):
        head = (f"<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 {self.w} {self.h}' width='{self.w}' height='{self.h}' role='img' aria-label='{escape(self.titulo)}'>"
                "<defs><marker id='a' viewBox='0 0 10 10' refX='9' refY='5' markerWidth='7' markerHeight='7' orient='auto-start-reverse'>"
                "<path d='M0,0 L10,5 L0,10 z' fill='#475569'/></marker></defs>"
                f"<rect width='{self.w}' height='{self.h}' fill='#ffffff'/>")
        (OUT / nome).write_text(head + "".join(self.p) + "</svg>\n", encoding="utf-8")


def arquitetura():
    s = Svg(1120, 700, "Arquitetura do Maestro")
    s.text(560, 30, "Arquitetura do Maestro", 20, "bold")
    s.node(20, 55, 250, 70, "Patrick", ["janela do app, ou celular", "(QR de uso único, Wi-Fi ou Tailscale)"], "#fef9c3", "#a16207")
    s.box(310, 50, 520, 400, "#f1f5f9", "#0f172a", 14)
    s.text(570, 76, "Maestro.app (Tauri 2, um processo)", 15, "bold")
    s.node(330, 95, 230, 90, "Front React + TypeScript", ["Chat, Mapa, Mesa, Quadro,", "Rig, Daily, Agenda, Slack", "xterm.js por sessão"], "#e0f2fe", "#0369a1")
    s.node(580, 95, 230, 90, "Servidor axum (Rust)", ["/api  /ws  /mcp  /hook", "127.0.0.1, LAN ou Tailscale", "token da UI, chave por sessão"], "#e0f2fe", "#0369a1")
    s.node(330, 215, 230, 110, "Núcleo Rust", ["core: sessões, limite, vigias", "board: cards, risco, lotes", "rig: catálogo de cadeiras", "troca, switcher, login, daily"], "#dcfce7", "#15803d")
    s.node(580, 215, 230, 110, "Ledger SQLite", ["maestro.db: pedidos e cards,", "notas, lições, equipes,", "assentos, sessões, mensagens,", "agendas, Slack"], "#fae8ff", "#a21caf")
    s.node(330, 350, 480, 80, "Servidor MCP \"maestro\" (JSON-RPC em /mcp)", ["criar_card, mover_card, comentar_card, abrir_lote,", "criar_sessao, enviar_mensagem, perguntar_ao_patrick..."], "#ffedd5", "#c2410c")
    s.arrow(270, 90, 330, 120, "")
    s.arrow(445, 185, 445, 215, "")
    s.arrow(695, 185, 695, 215, "")
    s.arrow(560, 270, 580, 270, "")
    s.arrow(445, 325, 445, 350, "")
    # sessões
    s.node(880, 55, 220, 150, "Sessões Claude Code (Mac)", ["uma por cadeira (PTY)", "dev, pesquisador, revisor, QA", "orquestradora duradoura", "hooks por curl no Maestro"], "#ffffff", "#334155")
    s.node(880, 240, 220, 110, "Sessões na VPS", ["cadeiras com host: vps", "ssh -tt no mesmo PTY", "worktree na VPS, fetch de volta"], "#ffffff", "#334155")
    s.node(880, 385, 220, 65, "Worktrees por equipe", ["wt/repo-pedido-id-rig"], "#ffffff", "#334155")
    s.arrow(810, 140, 880, 140, "")
    s.text(845, 164, "MCP, hooks,", 11, fill="#475569")
    s.text(845, 178, "spawn, input", 11, fill="#475569")
    s.arrow(990, 205, 990, 240, "")
    s.arrow(990, 350, 990, 385, "")
    # base
    s.box(20, 480, 1080, 190, "#f8fafc", "#94a3b8", 14, dash=True)
    s.text(560, 505, "Ao redor do app", 14, "bold")
    s.node(40, 520, 240, 130, "Rotinas launchd", ["fio-solto, vps-saude,", "revisa-orquestradora,", "retomar-limite-vps", "avisam por /api com token do Keychain"], "#ffffff", "#334155")
    s.node(300, 520, 240, 130, "Contas Claude", ["switcher: troca preventiva", "(90%) e no limite;", "sessões retomam com", "--resume e \"continue\""], "#ffffff", "#334155")
    s.node(560, 520, 240, 130, "Integrações opcionais", ["Slack (token no Keychain)", "TaskDex (comentário diário)", "AWS SSO (login sozinho)", "MCPs fixos e da conta"], "#ffffff", "#334155")
    s.node(820, 520, 260, 130, "Arquivos de apoio", ["STATE.md e LESSONS.md", "da orquestradora (troca diária)", "lessons.md por cadeira", "rig.yaml (recarrega a cada 5 s)"], "#ffffff", "#334155")
    s.arrow(160, 520, 400, 450, "", dy=0)
    s.arrow(420, 520, 500, 450, "", dy=0)
    s.arrow(680, 520, 600, 450, "", dy=0)
    s.arrow(900, 520, 790, 450, "", dy=0)
    s.save("arquitetura.svg")


def fluxo():
    s = Svg(1120, 550, "Fluxo de um card no Maestro")
    s.text(560, 30, "Fluxo de um pedido e de um card", 20, "bold")
    s.node(20, 60, 150, 70, "Pedido", ["mensagem, agenda,", "Slack ou TaskDex"], "#fef9c3", "#a16207")
    s.node(210, 60, 170, 70, "Orquestradora", ["quebra em cards", "define risco e cadeira"], "#dcfce7", "#15803d")
    s.node(420, 60, 170, 70, "Lote (1 a 6 cards)", ["abrir_lote; equipe do", "pedido sobe por rig"], "#ffedd5", "#c2410c")
    s.node(630, 60, 200, 70, "A fazer", ["fila da cadeira dev,", "um card escrevendo por rig"], "#e0f2fe", "#0369a1")
    s.node(870, 60, 230, 70, "Fazendo", ["dev no worktree da equipe;", "pede pesquisa ao pesquisador"], "#e0f2fe", "#0369a1")
    s.arrow(170, 95, 210, 95); s.arrow(380, 95, 420, 95); s.arrow(590, 95, 630, 95); s.arrow(830, 95, 870, 95)
    s.node(870, 190, 230, 70, "Revisão", ["entrega: resumo, suposições,", "prova (mover_card)"], "#e0f2fe", "#0369a1")
    s.arrow(985, 130, 985, 190)
    s.node(590, 190, 230, 70, "Parecer do revisor", ["código: diff, segurança,", "escopo, prova por critério"], "#dcfce7", "#15803d")
    s.arrow(870, 225, 820, 225)
    s.node(330, 190, 230, 70, "QA (condicional)", ["só se muda comportamento", "ou é alto risco; só em dev/sandbox"], "#dcfce7", "#15803d")
    s.arrow(590, 225, 560, 225)
    s.node(330, 330, 230, 70, "Feito", ["risco normal: o passa", "do revisor (e do QA) aprova"], "#bbf7d0", "#166534")
    s.node(620, 330, 250, 70, "Mesa do Patrick", ["alto risco: ele aprova ou", "reprova com motivo"], "#fef9c3", "#a16207")
    s.arrow(445, 260, 445, 330, "normal", dx=26, dy=0)
    s.arrow(560, 245, 650, 330, "alto", dx=14, dy=-4)
    s.arrow(620, 365, 560, 365, "aprova")
    s.node(20, 330, 270, 110, "Não passa", ["volta a A fazer, na frente da fila;", "vira lição da cadeira (peso normal);", "3 seguidas travam o card", "para o Patrick"], "#fee2e2", "#b91c1c")
    s.arrow(700, 260, 200, 330, "não passa (revisor ou QA)", dx=-90, dy=-4, cor="#b91c1c")
    s.node(620, 450, 250, 80, "Reprovado pelo Patrick", ["lição de peso alto, volta a dev:", "insistir, tirar do lote, replanejar"], "#fee2e2", "#b91c1c")
    s.arrow(745, 400, 745, 450, "reprova", dx=30, dy=0, cor="#b91c1c")
    s.node(900, 330, 200, 110, "Produção de alto risco", ["card \"preparar\" (alto) e", "card \"aplicar\" depende_de:", "só anda após o ✓ do Patrick"], "#ffffff", "#334155")
    s.node(330, 450, 230, 70, "Fecha o lote", ["todos em Feito: equipe e", "worktree são desmontados"], "#ffedd5", "#c2410c")
    s.arrow(445, 400, 445, 450)
    s.save("fluxo-card.svg")


if __name__ == "__main__":
    OUT.mkdir(parents=True, exist_ok=True)
    arquitetura()
    fluxo()
    print("ok:", *(p.name for p in sorted(OUT.glob("*.svg"))))
