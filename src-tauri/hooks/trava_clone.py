"""Trava do clone compartilhado (card): hook PreToolUse (Bash) das sessões de cadeira do Maestro.

Recusa `git commit`, `checkout`, `switch` e os outros comandos que mexem no HEAD, no índice ou nos arquivos quando o
repo alvo é o clone principal (não um worktree ligado) e não é a pasta da própria sessão. Caso real (26/11): os
duas equipes usaram o mesmo clone `acme-skills` na VPS; um trocou de branch e o commit do outro
entrou no PR errado. O caminho certo é um worktree próprio:
`git -C <clone> worktree add ../wt/<repo>-pedido-<id>-<rig> -b <branch>`.

Uso: `python3 trava_clone.py <raiz da sessão>` com o JSON do hook no stdin. Saída 2 com o motivo no stderr = recusa;
saída 0 = segue. O Maestro embute este arquivo no settings da sessão (`python3 -c`), igual no Mac e na VPS.
"""
import json
import os
import re
import shlex
import subprocess
import sys

# Mexem no HEAD, no índice ou nos arquivos do checkout: no clone compartilhado, atropelam a outra equipe.
BLOQUEADOS = {"commit", "checkout", "switch", "merge", "rebase", "reset", "cherry-pick", "revert", "am", "restore",
              "stash", "pull"}
# Opções globais do git que levam valor no argumento seguinte.
OPCOES_COM_VALOR = {"-C", "-c", "--git-dir", "--work-tree", "--namespace", "--exec-path", "--config-env"}
SEPARADORES = {"&&", "||", ";", "|", "&", "\n", "|&", ";;"}
OPERADORES = ("&&", "||", "|&", ";;", ">>", "<<", ">&", "<&", "&>", ";", "&", "|", "(", ")", "<", ">")
PREFIXOS = {"env", "command", "nohup", "time", "sudo", "exec", "builtin"}
SHELLS = {"sh", "bash", "zsh", "dash"}
VARS_GIT = ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY", "GIT_PREFIX")
DESCONHECIDA = None


def expandir(p, cwd):
    """Caminho absoluto de `p` a partir de `cwd`; `None` quando sobra variável ou substituição sem resolver."""
    if p is None or cwd is None:
        return DESCONHECIDA
    p = os.path.expandvars(os.path.expanduser(p))
    if "$" in p or "`" in p:
        return DESCONHECIDA
    return os.path.normpath(os.path.join(cwd, p))


def tokens(comando):
    lx = shlex.shlex(comando, posix=True, punctuation_chars=";&|()<>")
    lx.whitespace_split = True
    out = []
    for t in lx:
        # O shlex junta pontuação vizinha (`);`, `)&&`): separa nos operadores do shell.
        while t and set(t) <= set(";&|()<>"):
            op = next(o for o in OPERADORES if t.startswith(o))
            out.append(op)
            t = t[len(op):]
        if t:
            out.append(t)
    return out


def segmentos(comando):
    """Quebra o comando em comandos simples, com `(` e `)` como marcadores de subshell."""
    seg, out = [], []
    for t in tokens(comando.replace("\\\n", " ").replace("\n", " ; ")):
        if t in SEPARADORES or t in ("(", ")"):
            if seg:
                out.append(seg)
            seg = []
            if t in ("(", ")"):
                out.append([t])
        else:
            seg.append(t)
    if seg:
        out.append(seg)
    return out


def chamadas_git(comando, cwd):
    """(pasta onde o git roda, opções globais, env do prefixo, subcomando) de cada `git` do comando, seguindo `cd`."""
    achados, pilha = [], []
    for seg in segmentos(comando):
        if seg == ["("]:
            pilha.append(cwd)
            continue
        if seg == [")"]:
            cwd = pilha.pop() if pilha else cwd
            continue
        env = {}
        i = 0
        while i < len(seg) and (re.match(r"^[A-Za-z_][A-Za-z0-9_]*=", seg[i]) or seg[i] in PREFIXOS):
            if "=" in seg[i] and seg[i] not in PREFIXOS:
                k, v = seg[i].split("=", 1)
                env[k] = v
            i += 1
        resto = seg[i:]
        if not resto:
            continue
        prog = os.path.basename(resto[0])
        if prog in ("cd", "pushd"):
            alvo = resto[1] if len(resto) > 1 else "~"
            cwd = DESCONHECIDA if alvo == "-" else expandir(alvo, cwd)
        elif prog in SHELLS and "-c" in resto[1:-1]:
            interno = resto[resto.index("-c", 1) + 1]
            achados.extend(chamadas_git(interno, cwd))
        elif prog == "git":
            globais, j = [], 1
            while j < len(resto) and resto[j].startswith("-"):
                op = resto[j]
                if op in OPCOES_COM_VALOR and j + 1 < len(resto):
                    globais.append((op, resto[j + 1]))
                    j += 2
                else:
                    if "=" in op and op.split("=", 1)[0] in OPCOES_COM_VALOR:
                        globais.append(tuple(op.split("=", 1)))
                    j += 1
            sub = resto[j] if j < len(resto) else None
            achados.append((cwd, globais, env, sub))
    return achados


def repo_do_alvo(cwd, globais, env):
    """`(git_dir absoluto, topo, é worktree ligado, tem commit)` do repo em que o git rodaria; `None` = não é repo."""
    pasta = cwd
    args = ["git"]
    for op, v in globais:
        if op == "-C":
            pasta = expandir(v, pasta)
        elif op in ("--git-dir", "--work-tree"):
            ab = expandir(v, pasta)
            if ab is DESCONHECIDA:
                return DESCONHECIDA
            args.append(f"{op}={ab}")
    if pasta is DESCONHECIDA:
        return DESCONHECIDA
    if not os.path.isdir(pasta):
        return "nao-repo"
    e = {k: v for k, v in os.environ.items() if k not in VARS_GIT}
    for k, v in env.items():
        if k in VARS_GIT:
            e[k] = expandir(v, pasta) or v
    r = subprocess.run(args + ["rev-parse", "--absolute-git-dir", "--show-toplevel"], cwd=pasta, env=e,
                       capture_output=True, text=True, timeout=10)
    if r.returncode != 0:
        return "nao-repo"  # fora de repo, ou repo bare: não há checkout para atropelar
    git_dir, topo = r.stdout.strip().split("\n")[:2]
    ligado = os.path.isfile(os.path.join(git_dir, "commondir"))
    tem_commit = subprocess.run(args + ["rev-parse", "--verify", "-q", "HEAD"], cwd=pasta, env=e,
                                capture_output=True, timeout=10).returncode == 0
    return os.path.realpath(git_dir), os.path.realpath(topo), ligado, tem_commit


def topo_da_raiz(raiz):
    try:
        r = subprocess.run(["git", "rev-parse", "--show-toplevel"], cwd=raiz, capture_output=True, text=True,
                           timeout=10, env={k: v for k, v in os.environ.items() if k not in VARS_GIT})
    except (OSError, subprocess.SubprocessError):
        return None
    return os.path.realpath(r.stdout.strip()) if r.returncode == 0 else None


def sugestao(topo, raiz):
    repo = os.path.basename(topo)
    m = re.search(r"-pedido-(\d+)-([a-z0-9]+)$", os.path.basename(raiz.rstrip("/")))
    pedido, rig = (m.group(1), m.group(2)) if m else ("<id>", "<rig>")
    m2 = re.search(r"/maestro-([a-z0-9]+)$", raiz.rstrip("/"))
    if not m and m2:
        rig = m2.group(1)
    wt = f"../wt/{repo}-pedido-{pedido}-{rig}"
    return f"git -C {shlex.quote(topo)} worktree add {wt} -b <branch>"


def decidir(payload, raiz):
    """`None` = segue; texto = o motivo da recusa."""
    if payload.get("tool_name") != "Bash":
        return None
    comando = (payload.get("tool_input") or {}).get("command") or ""
    if "git" not in comando:
        return None
    cwd = payload.get("cwd") or raiz
    try:
        chamadas = chamadas_git(comando, cwd)
    except ValueError:
        # Aspas sem fechar: sem como seguir os `cd`, julga cada git bloqueado na pasta atual.
        chamadas = [(cwd, [], {}, m.group(1)) for m in re.finditer(r"\bgit\s+(?:-\S+\s+)*([a-z-]+)", comando)]
    raiz_topo = None
    for cwd_git, globais, env, sub in chamadas:
        if sub not in BLOQUEADOS:
            continue
        info = repo_do_alvo(cwd_git, globais, env)
        if info is DESCONHECIDA:
            return (f"trava do clone compartilhado: não consegui resolver em que pasta o `git {sub}` roda (variável ou "
                    "`cd -`). Repita com o caminho absoluto do worktree da equipe.")
        if info == "nao-repo":
            continue
        _git_dir, topo, ligado, tem_commit = info
        if ligado or not tem_commit:
            continue
        if raiz_topo is None:
            raiz_topo = topo_da_raiz(raiz) or ""
        if topo == raiz_topo:
            continue  # a pasta da própria equipe (pedido sem worktree): o Maestro escolheu este checkout
        return (f"trava do clone compartilhado: `git {sub}` no clone principal {topo}, fora da pasta do pedido "
                f"({raiz}). Outras equipes usam este mesmo checkout: no caso de 26/11, uma trocou de "
                f"branch e o commit abc12345 da outra entrou no PR errado. Trabalhe num worktree próprio: "
                f"{sugestao(topo, raiz)} e faça o {sub} lá. Ler (status, log, diff, fetch) no clone segue livre.")
    return None


def main():
    raiz = os.path.realpath(sys.argv[1]) if len(sys.argv) > 1 else os.getcwd()
    try:
        payload = json.load(sys.stdin)
    except ValueError:
        return 0
    try:
        motivo = decidir(payload, raiz)
    except (OSError, subprocess.SubprocessError) as e:
        # O git não rodou: a trava não sabe o alvo e deixa seguir, mas diz por quê (fica no transcript).
        print(f"trava do clone compartilhado: checagem não rodou ({e}); comando liberado", file=sys.stderr)
        return 0
    if motivo:
        print(motivo, file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
