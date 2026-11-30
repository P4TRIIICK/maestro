"""Resumo leigo do parecer em uma linha (card #1188): a única parte do Maestro que chama o LLM para o parecer.

O app (src-tauri/src/resumo.rs) roda `python3 -I resumo_parecer.py --claude <bin>` depois de gravar o parecer, com
`{"titulo", "resultado", "parecer"}` no stdin (o LLM recebe o texto de `montar_entrada`), e lê do stdout um JSON `{"resumo", "origem", "erro"}`:
- origem "llm": a linha que o Haiku escreveu (claude -p, sem ferramentas, sem MCP, sem sessão gravada);
- origem "veredito": o LLM falhou (sem rede, timeout, saída vazia ou estranha) e a linha é o "Veredito:" do
  parecer, como a mesa mostrava antes. O app só grava o resumo de origem "llm"; no resto a mesa segue no veredito.
O script sempre sai com 0 e nunca bloqueia: o pior caso é o timeout (`TIMEOUT_S`). O passa/não passa nunca vem
daqui: vem do tipo do parecer.
"""
from __future__ import annotations

import json
import os
import re
import subprocess
import sys
from pathlib import Path

PASTA = Path(__file__).resolve().parent
PROMPT = PASTA / "prompt.md"
# Sonnet: o Haiku deixou jargão (número de PR, "não passa") em 4 dos 10 pareceres reais do card #1188.
MODELO = os.environ.get("RESUMO_PARECER_MODELO", "sonnet")
TIMEOUT_S = 45
LIMITE = 200  # o mesmo LIMITE_VEREDITO do servidor: a linha cabe onde o veredito cabia
VEREDITO = re.compile(r"^[-*#\s]*veredito:[*\s]*(.*)$", re.I)
ROTULO = re.compile(r"^(resumo|veredito)\s*:\s*", re.I)
# Resposta que fala da própria tarefa (visto no Haiku com a entrada vazia): vira falha e a mesa segue no veredito.
META = re.compile(r"\b(não (é possível|consigo|posso)|preciso de mais|a tarefa é|o campo|o parecer (está|é)|`)", re.I)


def veredito(parecer: str) -> str:
    """A linha "Veredito: ..." do parecer (como parecerNaMesa); sem ela, o começo do texto cortado."""
    t = parecer.strip()
    primeira = t.split("\n", 1)[0].strip()
    m = VEREDITO.match(primeira)
    if m and m.group(1).strip():
        return m.group(1).strip()
    return corta(" ".join(t.split()))


def corta(t: str, limite: int = LIMITE) -> str:
    if len(t) <= limite:
        return t
    c = t[:limite]
    esp = c.rfind(" ")
    return (c[:esp] if esp > limite * 0.6 else c).rstrip(" ,;:") + "…"


def montar_entrada(titulo: str, resultado: str, parecer: str) -> str:
    """O texto que vai ao LLM: a tarefa, o resultado e o parecer entre marcas, e o pedido no fim (o Haiku segue
    melhor o pedido depois do texto longo do que um JSON solto)."""
    return (f"Tarefa: {titulo.strip() or 'sem título'}\nResultado (já decidido): {resultado or 'não informado'}\n\n"
            f"<parecer>\n{parecer.strip()}\n</parecer>\n\n"
            "Escreva agora a frase única, como pedido nas instruções.")


def chamar(entrada: str, claude: str) -> tuple[int, str, str]:
    """(returncode, stdout, stderr) do claude -p. O cwd é a pasta do script; timeout vira -1."""
    cmd = [claude, "-p", "--output-format", "json", "--model", MODELO, "--tools", "", "--strict-mcp-config",
           "--no-session-persistence", "--disable-slash-commands", "--setting-sources", "",
           "--system-prompt", PROMPT.read_text()]
    env = {**os.environ, "TTS_DISABLED": "1"}
    env.pop("MAESTRO_SID", None)  # a chamada não é uma sessão do Maestro
    try:
        r = subprocess.run(cmd, input=entrada, capture_output=True, text=True, timeout=TIMEOUT_S, cwd=PASTA, env=env)
    except subprocess.TimeoutExpired:
        return -1, "", f"timeout de {TIMEOUT_S}s"
    except OSError as e:
        return -1, "", f"claude não rodou: {e}"
    return r.returncode, r.stdout, r.stderr


def ler_saida(stdout: str) -> tuple[str | None, str | None]:
    """(linha, None) ou (None, erro). Valida o envelope do claude -p e deixa a resposta numa linha limpa."""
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
    linhas = [l.strip() for l in res.strip().strip("`").splitlines() if l.strip()]
    if not linhas:
        return None, "resposta vazia"
    if len(linhas) > 1:
        return None, f"resposta com {len(linhas)} linhas, não uma frase"
    linha = ROTULO.sub("", " ".join(linhas[0].split())).strip().strip("\"'“”").strip()
    if len(linha) < 10:
        return None, f"resposta curta demais: {linha!r}"
    if len(linha) > LIMITE:
        return None, f"resposta com {len(linha)} caracteres (limite {LIMITE})"
    if META.search(linha):
        return None, f"o LLM falou da tarefa em vez de resumir: {linha[:120]!r}"
    return linha, None


def resumir(titulo: str, resultado: str, parecer: str, claude: str = "claude",
            chamada=chamar) -> dict:
    """{"resumo", "origem", "erro"}: a linha do LLM ou, em qualquer falha, o veredito do parecer."""
    entrada = montar_entrada(titulo, resultado, parecer)
    rc, out, err = chamada(entrada, claude)
    if rc != 0:
        erro = (err.strip().splitlines() or [f"saiu com {rc}"])[-1][:200]
        # O envelope JSON de erro também vem no stdout com rc != 0: aproveita a mensagem dele.
        _, e2 = ler_saida(out) if out.strip() else (None, None)
        return {"resumo": veredito(parecer), "origem": "veredito", "erro": e2 or erro}
    linha, erro = ler_saida(out)
    if linha is None:
        return {"resumo": veredito(parecer), "origem": "veredito", "erro": erro}
    return {"resumo": linha, "origem": "llm", "erro": None}


def main(argv: list[str]) -> int:
    claude = "claude"
    if "--claude" in argv:
        i = argv.index("--claude")
        if i + 1 < len(argv):
            claude = argv[i + 1]
    try:
        dado = json.loads(sys.stdin.read())
        parecer = str(dado.get("parecer") or "")
        titulo, resultado = str(dado.get("titulo") or ""), str(dado.get("resultado") or "")
    except (ValueError, AttributeError) as e:
        print(json.dumps({"resumo": "", "origem": "veredito", "erro": f"entrada inválida: {e}"}, ensure_ascii=False))
        return 0
    print(json.dumps(resumir(titulo, resultado, parecer, claude), ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
