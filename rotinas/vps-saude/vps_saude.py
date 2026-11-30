#!/usr/bin/env python3
"""vps-saude: vigia a VPS das cadeiras remotas e a religa pela Azure quando ela cai.

A cada 5 min (plist) o Mac confere, por regra simples e sem LLM:
  1. Tailscale: o peer `vps-exemplo` está online e responde ao `tailscale ping`.
  2. ssh com timeout em conexão própria (ControlPath=none, como o PTY das sessões): uptime, disco /, memória disponível e os processos `claude`.
  3. Sessões do Maestro que o maestro.db (só leitura) dá como vivas na VPS (trabalhando/ociosa, equipe com host vps,
     criadas há mais de 10 min) sem processo `claude` lá em 2 rodadas seguidas.

Casos e o que a rotina faz:
  ok            tudo responde; disco < 90% e memória disponível >= 5%; nenhuma sessão viva sem processo.
  degradada     ssh responde mas disco/memória no limite ou sessões vivas sem processo: só avisa (reabrir sessão é
                da orquestradora; a rotina não mexe nas cadeiras).
  tailscale_check  a conexão ssh nova esbarra no modo check do Tailscale SSH ("requires an additional check"): a VM
                está viva; não conta como queda, nunca age na Azure; avisa com a URL de login e `open -a Safari`
                (no máximo a cada 30 min; no log o link vira só `<link>`).
  sem_ssh       Tailscale responde mas o ssh não, 2 rodadas seguidas: só avisa, nunca reinicia (a VM está viva; a
                falha pode ser do Mac: chave, known_hosts). Também não conta como queda.
  fora          Tailscale não responde: depois de FALHAS_AGIR rodadas seguidas consulta a Azure (instanceView):
                  - deallocated/stopped por alguém (último evento de ligar/desligar nos 89 dias do log de atividade
                    é deallocate/powerOff com caller que não é a própria rotina, vazio incluído): avisa e NÃO religa
                    (de propósito); o autor fica guardado no estado até a VM dar sinal de vida (ok, check, sem_ssh);
                  - deallocated sem o deallocate no log (atraso do log ou mais de 89 dias): desalocar só acontece por
                    ação na Azure, e a rotina nunca desaloca; avisa e NÃO religa;
                  - stopped sem powerOff no log (desligou por dentro do SO) ou último evento é de ligar: start, mas só
                    30 min depois da queda, relendo o log a cada rodada (o powerOff pode estar atrasado no log);
                  - log de atividade ilegível (sem Reader, 403, timeout): avisa e NÃO religa (falha fechada);
                  - running mas fora do Tailscale por FALHAS_REINICIAR rodadas: 1º run-command
                    "systemctl restart tailscaled"; restart da VM só nas tentativas seguintes, se isso não resolveu;
                  - sem credencial Azure: avisa exatamente o que falta e não tenta nada.
Proteções: no máximo MAX_TENTATIVAS ações por queda; depois da tentativa n espera 15, 30 e 60 min (dobra); só depois
dos 60 min que seguem a 3ª tentativa avisa "desisti" e para de agir até a queda expirar. O Mac sem rede (Tailscale
local parado ou sem internet) não conta como queda da VPS. Avisos repetidos do mesmo problema: no máximo a cada 6h.
Tentativas e "desisti" são da queda e só expiram 2 h depois da última rodada "fora" que chegou a FALHAS_AGIR (blip
de uma rodada não renova), numa rodada em que a VM deu sinal de vida; o ok zera o "desisti" (a queda nova avisa de
novo), mas mantém as tentativas: oscilar entre fora e sem_ssh, ou voltar logo depois de cada ação e cair de novo, não reabre as 3
tentativas; depois de 2 h sem "fora" (ok, check ou sem_ssh), uma queda nova recomeça pelo tailscaled. No ok os
carimbos dos avisos de queda são limpos: uma queda nova depois da volta avisa de novo. Rodadas seguidas em fora ou sem_ssh (inalcançável) avisam a partir da 2ª, mesmo oscilando, sem tocar na
Azure; só rodadas "fora" seguidas contam para agir.

Credencial da Azure (nenhum segredo vai para log ou aviso), na ordem:
  a) service principal: ~/.config/vps-saude/azure.env (chmod 600) com AZURE_TENANT_ID e AZURE_CLIENT_ID, e o
     segredo no Keychain (serviço `vps-saude-azure`, conta = AZURE_CLIENT_ID);
  b) `az` CLI logado (`az account get-access-token`).
IDs da VM (lidos do IMDS da própria VPS em 24/11/2026; podem ser trocados no azure.env): assinatura
00000000-0000-0000-0000-000000000000, grupo RG-VPS-EXEMPLO, VM vps-exemplo.

Aviso: POST /api/orquestradora/rotina (como a fio-solto), origem `vps-saude`, token do Keychain `maestro-rotinas`.
Sem o Maestro no ar: fica no log; "voltou" e ações ficam pendentes no estado e são reenviados (até 24h); os demais
voltam sozinhos na próxima rodada em que o problema continuar.

Uso: vps_saude.py                  rodada da rotina
     vps_saude.py --diagnostico    só mede e imprime o diagnóstico (não age, não avisa, não grava estado)
Variáveis: VPS_HOST (padrão vps-exemplo), VPS_SAUDE_ESTADO (arquivo de estado), VPS_SAUDE_FALHAS_AGIR.
"""
from __future__ import annotations

import json
import os
import re
import sqlite3
import stat
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

HOST = os.environ.get("VPS_HOST") or "vps-exemplo"
DB = Path.home() / "Library/Application Support/maestro/maestro.db"
ESTADO = Path(os.environ.get("VPS_SAUDE_ESTADO") or Path.home() / ".claude/rotinas/vps-saude.json")
AZURE_ENV = Path(os.environ.get("VPS_SAUDE_AZURE_ENV") or Path.home() / ".config/vps-saude/azure.env")
KEYCHAIN_AZURE = "vps-saude-azure"
URL_ROTINA = "http://127.0.0.1:47821/api/orquestradora/rotina"
KEYCHAIN = "maestro-rotinas"
ORIGEM = "vps-saude"
PADRAO_AZ = {"AZURE_SUBSCRIPTION_ID": "00000000-0000-0000-0000-000000000000",
             "AZURE_RESOURCE_GROUP": "RG-VPS-EXEMPLO", "AZURE_VM_NAME": "vps-exemplo"}
API = "2024-07-01"
FALHAS_AGIR = int(os.environ.get("VPS_SAUDE_FALHAS_AGIR") or 2)   # 2 rodadas = ~10 min fora antes de agir
FALHAS_REINICIAR = 3                                            # VM ligada mas inalcançável: ~15 min antes do restart
MAX_TENTATIVAS = 3
ESPERA_BASE = 15 * 60          # s de espera depois da tentativa n: 15, 30, 60 min (o último antes de desistir)
REPETIR_AVISO = 6 * 3600
REPETIR = {"tailscale_check": 30 * 60}   # o check traz link novo: no máximo a cada 30 min
VOLTA_TIMEOUT = 6 * 60         # s esperando a VPS voltar depois de start/restart
QUEDA_EXPIRA = 2 * 3600        # a queda (tentativas, "desisti") só se encerra 2 h depois da última rodada "fora"
LOG_DIAS = 89                  # janela do log de atividade da Azure (guarda 90; 89 não esbarra no limite da API)
LAG_LOG = 30 * 60              # o log de atividade atrasa minutos: stopped só vira start 30 min depois da queda
CHAVES_QUEDA = ("sem_credencial", "azure_erro", "log_atividade_erro", "de_proposito", "sem_autor", "inalcancavel",
                "sem_ssh", "desistiu")   # carimbos de aviso que o ok limpa: queda nova depois de uma volta avisa de novo
DISCO_MAX, MEM_MIN = 90, 5
UUID = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
PROBE = ("echo UP=$(cut -d. -f1 /proc/uptime); echo DISCO=$(df -P / | awk 'NR==2{print $5+0}'); "
         "echo MEM=$(awk '/MemTotal/{t=$2}/MemAvailable/{a=$2}END{print int(a*100/t)}' /proc/meminfo); "
         "echo LOAD=$(cut -d' ' -f1 /proc/loadavg); "
         "echo CLAUDE=$(pgrep -a claude | grep -oE '[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}' | sort -u | tr '\\n' ' ')")


def rodar(cmd: list[str], timeout: int, com_erro: bool = False):
    try:
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
        return (r.returncode, r.stdout, r.stderr) if com_erro else (r.returncode, r.stdout)
    except (subprocess.TimeoutExpired, OSError):
        return (124, "", "timeout") if com_erro else (124, "")


# ---------- medição ----------

def tailscale(host: str) -> dict:
    """{"local": bool (Tailscale do Mac rodando), "peer": bool|None (None = host não está na tailnet), "ping": bool}"""
    cod, out = rodar(["tailscale", "status", "--json"], 15)
    try:
        st = json.loads(out) if cod == 0 else {}
    except ValueError:
        st = {}
    local = st.get("BackendState") == "Running"
    peer = None
    for p in (st.get("Peer") or {}).values():
        if p.get("HostName") == host or (p.get("DNSName") or "").split(".")[0] == host:
            peer = bool(p.get("Online"))
    ping = False
    if local and peer is not None:
        ping = rodar(["tailscale", "ping", "-c", "1", "--timeout", "5s", host], 15)[0] == 0
    return {"local": local, "peer": peer, "ping": ping}


def internet() -> bool:
    """O Mac tem rede? (HEAD num endpoint público da Microsoft; qualquer resposta HTTP serve)."""
    try:
        urllib.request.urlopen(urllib.request.Request("https://login.microsoftonline.com/", method="HEAD"), timeout=8)
        return True
    except urllib.error.HTTPError:
        return True
    except (urllib.error.URLError, OSError, ValueError):
        return False


CHECK = "Tailscale SSH requires an additional check"
URL_CHECK = re.compile(r"https://login\.tailscale\.com/\S+")


def ssh_sonda_cmd(host: str) -> list[str]:
    # Conexão própria, como o ssh do PTY das sessões (src-tauri/src/remoto.rs, argv_do_pty: ControlPath=none): é a
    # conexão nova que o modo check do Tailscale SSH barra; a mestre do ~/.ssh/config esconderia o problema.
    return ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ControlMaster=no",
            "-o", "ControlPath=none", host, PROBE]


def sonda_ssh_motivo(host: str, limite: float = 25, cmd: list[str] | None = None) -> tuple[dict | None, str, str]:
    """(medidas, motivo, url). Lê o stderr enquanto o ssh roda: no modo check o Tailscale imprime o aviso com a URL de
    login e fica esperando; a sonda pega a URL e mata o ssh na hora, sem esperar o limite. motivo: "" (ok),
    "tailscale_check", "timeout" ou "ssh saiu com N"; o stderr inteiro nunca vai para a saída."""
    import selectors
    try:
        p = subprocess.Popen(cmd or ssh_sonda_cmd(host), stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                             stderr=subprocess.PIPE)
    except OSError as e:
        return None, f"ssh não abriu ({e.__class__.__name__})", ""
    sel = selectors.DefaultSelector()
    try:
        sel.register(p.stdout, selectors.EVENT_READ, "out")
        sel.register(p.stderr, selectors.EVENT_READ, "err")
        buf = {"out": b"", "err": b""}
        fim = time.time() + limite
        viu_check = None
        abertos = 2
        while abertos and time.time() < fim:
            for k, _ in sel.select(timeout=0.5):
                dado = os.read(k.fileobj.fileno(), 65536)
                if not dado:
                    sel.unregister(k.fileobj)
                    abertos -= 1
                buf[k.data] += dado
            err = buf["err"].decode(errors="replace")
            if CHECK in err:
                viu_check = viu_check or time.time()
                url = URL_CHECK.search(err)
                if url or time.time() - viu_check > 3:
                    return None, "tailscale_check", url.group(0) if url else ""
        if abertos:
            return None, "timeout", ""
        cod = p.wait()
        out = buf["out"].decode(errors="replace")
        if cod != 0 or "UP=" not in out:
            return None, f"ssh saiu com {cod}", ""
        return parse_sonda(out), "", ""
    finally:
        if p.poll() is None:
            p.kill()
        p.wait()
        sel.close()
        p.stdout.close()
        p.stderr.close()


def sonda_ssh(host: str) -> dict | None:
    return sonda_ssh_motivo(host)[0]


def parse_sonda(out: str) -> dict:
    kv = dict(l.split("=", 1) for l in out.splitlines() if "=" in l)
    num = lambda k: int(float(kv.get(k) or 0))  # noqa: E731
    return {"uptime_s": num("UP"), "disco": num("DISCO"), "mem_livre": num("MEM"), "load": kv.get("LOAD", ""),
            "claude": sorted(set(UUID.findall(kv.get("CLAUDE", ""))))}


def sessoes_vivas_vps(db: Path = DB, idade_min_s: int = 600) -> list[dict]:
    """Sessões que o Maestro dá como vivas (trabalhando/ociosa) numa equipe com host vps, criadas há mais de
    idade_min_s (a sessão recém-criada ainda está subindo e não tem processo: não é órfã)."""
    try:
        con = sqlite3.connect(f"file:{db}?mode=ro", uri=True, timeout=10)
        try:
            rows = con.execute(
                "SELECT s.id, s.cadeira, s.card_id FROM sessions s JOIN equipes e ON e.pedido = s.lote_id "
                "AND e.rig = substr(s.cadeira, instr(s.cadeira, '-') + 1) "
                "WHERE e.host = 'vps' AND s.status IN ('trabalhando', 'ociosa') AND s.created_at < ?",
                (int((time.time() - idade_min_s) * 1000),)).fetchall()
        finally:
            con.close()
    except sqlite3.Error:
        return []
    return [{"id": r[0], "cadeira": r[1], "card": r[2]} for r in rows]


def classificar(ts: dict, ssh: dict | None, vivas: list[dict], motivo_ssh: str = "", url: str = "") -> dict:
    if ssh is not None:
        prob = []
        if ssh["disco"] >= DISCO_MAX:
            prob.append(f"disco / em {ssh['disco']}%")
        if ssh["mem_livre"] < MEM_MIN:
            prob.append(f"memória disponível em {ssh['mem_livre']}%")
        orfas = [s for s in vivas if s["id"] not in ssh["claude"]]
        if orfas:
            prob.append("sessões dadas como vivas sem processo na VPS: " + ", ".join(
                f"{s['cadeira']} (card #{s['card']}, {s['id'][:8]})" for s in orfas))
        return {"caso": "degradada" if prob else "ok", "problemas": prob, "orfas": [s["id"] for s in orfas]}
    if motivo_ssh == "tailscale_check":
        # o tailscaled da VPS respondeu pedindo login: a VM está viva; não é queda
        return {"caso": "tailscale_check", "url": url,
                "problemas": ["o Tailscale SSH pede autenticação no navegador para conexão nova (modo check)"]}
    if ts["ping"]:
        return {"caso": "sem_ssh", "problemas": ["Tailscale responde, mas o ssh não"
                                                 + (f" ({motivo_ssh})" if motivo_ssh else "")]}
    if ts["peer"] is None:
        return {"caso": "fora", "problemas": [f"o host {HOST} não está na tailnet"]}
    return {"caso": "fora", "problemas": ["a VPS não responde no Tailscale" + ("" if ts["peer"] else " (peer offline)")]}


# ---------- Azure ----------

def ler_env(p: Path) -> dict:
    out = {}
    for l in p.read_text().splitlines():
        l = l.strip()
        if l and not l.startswith("#") and "=" in l:
            k, v = l.split("=", 1)
            out[k.strip().removeprefix("export ").strip()] = v.strip().strip('"\'')
    return out


def credencial() -> tuple[dict | None, str]:
    """(conf com token, "") ou (None, o que falta). Nunca devolve o segredo em texto de saída."""
    conf = dict(PADRAO_AZ)
    falta = []
    if AZURE_ENV.exists():
        if AZURE_ENV.stat().st_mode & (stat.S_IRWXG | stat.S_IRWXO):
            return None, f"{AZURE_ENV} legível por outros usuários (rode chmod 600)"
        conf.update(ler_env(AZURE_ENV))
        if conf.get("AZURE_TENANT_ID") and conf.get("AZURE_CLIENT_ID"):
            cod, seg = rodar(["/usr/bin/security", "find-generic-password", "-s", KEYCHAIN_AZURE,
                              "-a", conf["AZURE_CLIENT_ID"], "-w"], 10)
            if cod == 0 and seg.strip():
                tok = token_sp(conf["AZURE_TENANT_ID"], conf["AZURE_CLIENT_ID"], seg.strip())
                if tok:
                    return {**conf, "token": tok, "via": "service principal"}, ""
                falta.append("o service principal não conseguiu token (segredo vencido ou errado?)")
            else:
                falta.append(f"segredo do service principal no Keychain ({KEYCHAIN_AZURE})")
        else:
            falta.append(f"AZURE_TENANT_ID e AZURE_CLIENT_ID em {AZURE_ENV}")
    cod, out = rodar(["az", "account", "get-access-token", "--resource", "https://management.azure.com/",
                      "--query", "accessToken", "-o", "tsv"], 30)
    if cod == 0 and out.strip():
        return {**conf, "token": out.strip(), "via": "az CLI"}, ""
    if not falta:
        falta.append("não há credencial Azure no Mac (nem ~/.config/vps-saude/azure.env com service principal, "
                     "nem az CLI logado)")
    return None, "; ".join(falta)


def token_sp(tenant: str, client: str, segredo: str) -> str | None:
    corpo = urllib.parse.urlencode({"grant_type": "client_credentials", "client_id": client, "client_secret": segredo,
                                    "scope": "https://management.azure.com/.default"}).encode()
    try:
        with urllib.request.urlopen(f"https://login.microsoftonline.com/{tenant}/oauth2/v2.0/token", corpo,
                                    timeout=20) as r:
            return json.load(r).get("access_token")
    except (urllib.error.URLError, OSError, ValueError):
        return None


def vm_uri(c: dict) -> str:
    return (f"/subscriptions/{c['AZURE_SUBSCRIPTION_ID']}/resourceGroups/{c['AZURE_RESOURCE_GROUP']}"
            f"/providers/Microsoft.Compute/virtualMachines/{c['AZURE_VM_NAME']}")


def arm(c: dict, metodo: str, caminho: str, corpo: dict | None = None) -> tuple[int, dict]:
    req = urllib.request.Request("https://management.azure.com" + caminho, method=metodo,
                                 data=(json.dumps(corpo).encode() if corpo is not None else b"") if metodo == "POST" else None,
                                 headers={"Authorization": f"Bearer {c['token']}", "Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            txt = r.read()
            return r.status, (json.loads(txt) if txt else {})
    except urllib.error.HTTPError as e:
        return e.code, {}
    except (urllib.error.URLError, OSError, ValueError):
        return 0, {}


def estado_vm(c: dict) -> str | None:
    cod, d = arm(c, "GET", vm_uri(c) + f"/instanceView?api-version={API}")
    for s in d.get("statuses", []) if cod == 200 else []:
        if s.get("code", "").startswith("PowerState/"):
            return s["code"].split("/", 1)[1]
    return None


def quem_desligou(c: dict, agora: float) -> tuple[bool, dict | None]:
    """(consultou, último): o último evento de ligar/desligar a VM (start, restart, deallocate, powerOff) com sucesso
    nos LOG_DIAS dias do log de atividade (a janela inteira que a Azure guarda), como {"op", "caller", "quando"}, ou
    None se não houve nenhum. consultou=False quando o log não respondeu (sem papel Reader, 403, timeout) em alguma
    página: aí ninguém religa."""
    desde = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(agora - LOG_DIAS * 86400))
    filtro = f"eventTimestamp ge '{desde}' and resourceUri eq '{vm_uri(c)}'"
    caminho = (f"/subscriptions/{c['AZURE_SUBSCRIPTION_ID']}/providers/Microsoft.Insights/eventtypes/management/"
               f"values?api-version=2015-04-01&$filter={urllib.parse.quote(filtro)}")
    evs = []
    for _ in range(50):   # paginação (nextLink); 50 páginas cobrem com folga 90 dias de uma VM
        cod, d = arm(c, "GET", caminho)
        if cod != 200:
            return False, None
        for e in d.get("value", []):
            m = re.search(r"virtualMachines/(deallocate|powerOff|start|restart)/action",
                          (e.get("operationName") or {}).get("value", ""), re.I)
            if m and (e.get("status") or {}).get("value") == "Succeeded":
                evs.append({"op": m.group(1).lower(), "caller": e.get("caller"), "quando": e.get("eventTimestamp", "")})
        prox = d.get("nextLink")
        if not prox:
            break
        caminho = prox.split("management.azure.com", 1)[-1]
    else:
        return False, None   # páginas demais: não dá para afirmar quem foi o último
    evs.sort(key=lambda e: e["quando"])
    return True, (evs[-1] if evs else None)


# ---------- aviso ----------

def token_maestro() -> str | None:
    cod, out = rodar(["/usr/bin/security", "find-generic-password", "-s", KEYCHAIN, "-a", "maestro", "-w"], 10)
    return (out.strip() or None) if cod == 0 else None


def avisar(texto: str) -> dict:
    tok = token_maestro()
    if not tok:
        return {"via": None, "erro": "sem token maestro-rotinas no Keychain"}
    req = urllib.request.Request(URL_ROTINA, data=json.dumps({"origem": ORIGEM, "texto": texto}).encode(),
                                 headers={"Content-Type": "application/json", "Authorization": f"Bearer {tok}"})
    try:
        with urllib.request.urlopen(req, timeout=10) as r:
            mid = json.load(r).get("id")
            if mid is None:
                return {"via": None, "http": r.status, "erro": "Maestro respondeu sem id"}
            return {"via": "orquestradora", "id": mid, "http": r.status}
    except urllib.error.HTTPError as e:
        return {"via": None, "http": e.code, "erro": f"recusado ({e.code})"}
    except (urllib.error.URLError, OSError, ValueError):
        return {"via": None, "http": 0, "erro": "Maestro fora do ar"}


# ---------- decisão ----------

def esperar_voltar(host: str, limite: int = VOLTA_TIMEOUT) -> bool:
    fim = time.time() + limite
    while time.time() < fim:
        time.sleep(20)
        ssh, motivo, _ = sonda_ssh_motivo(host)
        if ssh is not None or motivo == "tailscale_check":
            return True
    return False


def pode_tentar(est: dict, agora: float) -> str:
    """"sim" | "esperar" | "desistir". Depois da tentativa n espera ESPERA_BASE*2^(n-1) (15, 30, 60 min); só depois
    da espera de 60 min que segue a 3ª tentativa é que desiste."""
    t = est.get("tentativas", [])
    if t and agora - t[-1] < ESPERA_BASE * 2 ** (len(t) - 1):
        return "esperar"
    return "desistir" if len(t) >= MAX_TENTATIVAS else "sim"


def expirar_queda(est: dict, agora: float) -> None:
    """Encerra a queda em curso (tentativas e "desisti") quando a última rodada "fora" ficou há mais de QUEDA_EXPIRA.
    Só é chamada nas rodadas em que a VM deu sinal de vida (ok, degradada, check, sem_ssh). Cada "fora" renova o
    prazo: a VPS que volta e cai de novo, ou oscila, continua na mesma queda (no máximo MAX_TENTATIVAS ações)."""
    t = est.get("tentativas") or []
    if not t and not est.get("desistiu"):
        return
    ref = est.get("ultimo_fora") or (t[-1] if t else 0)
    if agora - ref >= QUEDA_EXPIRA:
        est.update(tentativas=[], desistiu=False)
        est.get("avisos", {}).pop("desistiu", None)


def decidir(est: dict, cl: dict, agora: float, azure=credencial) -> tuple[list[tuple[str, str]], str | None]:
    """Devolve (avisos [(chave, texto)], ação "start"|"tailscaled"|"restart"|None). Atualiza `est`."""
    caso = cl["caso"]
    avisos: list[tuple[str, str]] = []
    if caso in ("ok", "degradada"):
        if est.get("ssh_problema"):
            avisos.append(("ssh_ok", f"VPS {HOST}: o ssh voltou a aceitar conexão nova."))
        est["ssh_problema"] = False
        est["inalcancavel_n"] = 0
        if est.get("caiu_em"):
            avisos.append(("voltou", f"VPS {HOST} de volta: ssh respondendo"
                           + (f" (fora desde {time.strftime('%H:%M', time.localtime(est['caiu_em']))})" if est.get("caiu_em") else "")
                           + "."))
        # a VM está de pé: quem a ligou não a quer desligada; o "desligada de propósito" guardado deixa de valer
        # desistiu zera (a queda nova avisa de novo); as tentativas ficam até expirar_queda: volta-e-cai não reabre as 3
        est.update(falhas=0, caiu_em=None, de_proposito=None, desistiu=False)
        expirar_queda(est, agora)
        for k in CHAVES_QUEDA:   # queda nova depois desta volta avisa de novo, sem esperar as 6 h do último aviso
            est.get("avisos", {}).pop(k, None)
        orfas = cl.get("orfas", [])
        confirmadas = sorted(set(orfas) & set(est.get("orfas_antes", [])))   # órfã em 2 rodadas seguidas
        est["orfas_antes"] = orfas
        prob = [p for p in cl["problemas"] if not p.startswith("sessões dadas como vivas")]
        if confirmadas:
            prob.append(next(p for p in cl["problemas"] if p.startswith("sessões dadas como vivas")))
        if prob:
            avisos.append(("degradada:" + "|".join(confirmadas) + str(len(prob)),
                           f"VPS {HOST} no ar, mas: " + "; ".join(prob) + "."))
        return avisos, None
    # Daqui em diante a VPS não está ok. tentativas e desistiu são da queda em curso: só expiram 2 h depois da última
    # rodada "fora" (expirar_queda): oscilar entre fora e sem_ssh, ou voltar e cair de novo, não reabre as 3 tentativas.
    if caso == "tailscale_check":
        # o tailscaled respondeu pedindo login: a VM está viva. Não é queda nem rodada inalcançável; nunca age na
        # Azure (run-command ou restart do tailscaled derrubariam as sessões abertas e não resolvem o login).
        est.update(falhas=0, inalcancavel_n=0, ssh_problema=True, de_proposito=None)   # VM ligada de novo
        expirar_queda(est, agora)
        url = cl.get("url") or ""
        abrir = f"`open -a Safari '{url}'` (no Safari, nunca no Chrome)" if url else \
            "rode `ssh vps-exemplo` no Mac e abra no Safari (nunca no Chrome) o link que ele mostrar"
        return [("tailscale_check", f"VPS {HOST} no ar, mas o Tailscale SSH está em modo check: sessão nova "
                                    f"das cadeiras na VPS não entra até o Patrick autenticar. Para liberar: {abrir}. "
                                    "Não reinicio nada (não resolve).")], None
    # fora ou sem_ssh: a VPS está inalcançável para sessão nova. inalcancavel_n conta as rodadas seguidas nesses
    # dois casos (só para avisar); falhas conta só as rodadas "fora" seguidas (para agir na Azure).
    est["inalcancavel_n"] = est.get("inalcancavel_n", 0) + 1
    est["ssh_problema"] = True
    n = est["inalcancavel_n"]
    if caso == "sem_ssh":
        est["falhas"] = 0   # o Tailscale respondeu: a VM está viva; não soma para agir
        est["de_proposito"] = None   # VM ligada de novo: a próxima parada consulta o log outra vez
        expirar_queda(est, agora)
        if n < FALHAS_AGIR:
            return [], None
        return [("sem_ssh", f"VPS {HOST} inalcançável para sessão nova há {n} rodadas seguidas; agora responde no "
                            f"Tailscale mas o ssh falha ({'; '.join(cl['problemas'])}). Não reinicio (a VM está viva; "
                            "pode ser do lado do Mac): veja a skill vps-saude.")], None
    est["falhas"] = est.get("falhas", 0) + 1
    if est["falhas"] >= FALHAS_AGIR:   # só queda de verdade renova o prazo; uma rodada fora solta (blip) não
        est["ultimo_fora"] = agora
    if est["falhas"] < FALHAS_AGIR:
        if n >= FALHAS_AGIR:   # oscilando entre fora e sem_ssh: avisa sem tocar na Azure
            return [("inalcancavel", f"VPS {HOST} inalcançável há {n} rodadas seguidas, oscilando entre sem resposta "
                                     "no Tailscale e ssh falhando. Ainda não ajo na Azure (só depois de "
                                     f"{FALHAS_AGIR} rodadas seguidas fora do Tailscale): veja a skill vps-saude.")], None
        return [], None
    est["caiu_em"] = est.get("caiu_em") or agora
    motivo = "; ".join(cl["problemas"])
    if est.get("desistiu"):
        return [("desistiu", f"VPS {HOST} fora ({motivo}); já desisti de religar sozinha nesta queda "
                             f"({MAX_TENTATIVAS} tentativas), precisa de alguém.")], None
    conf, falta = azure()
    if conf is None:
        return [("sem_credencial", f"VPS {HOST} fora há {est['falhas']} rodada(s) de 5 min ({motivo}). Não consigo "
                                   f"religar sozinha: {falta}. Veja a skill vps-saude.")], None
    pw = estado_vm(conf)
    if pw is None:
        return [("azure_erro", f"VPS {HOST} fora ({motivo}) e a Azure não respondeu o estado da VM "
                               f"(credencial via {conf['via']} sem permissão de leitura?).")], None
    if pw in ("deallocated", "stopped"):
        dp = est.get("de_proposito")
        if dp:   # já se viu nesta parada quem desligou: vale até a VM voltar, mesmo que o evento saia do log
            return [("de_proposito", f"VPS {HOST} está {pw} na Azure, desligada por {dp['autor']}. "
                                     "Parece de propósito: não religo. Para ligar: skill vps-saude.")], None
        consultou, ult = quem_desligou(conf, agora)
        if not consultou:
            return [("log_atividade_erro", f"VPS {HOST} está {pw} na Azure e não consegui ler o log de atividade "
                                           "para saber quem a desligou (falta o papel Reader?). Por segurança não "
                                           "religo; para ligar: skill vps-saude.")], None
        if ult and ult["op"].lower() in ("deallocate", "poweroff") and ult["caller"] != conf.get("AZURE_CLIENT_ID"):
            # qualquer autor que não seja a própria rotina conta como de propósito, inclusive caller vazio
            autor = ult["caller"] or "alguém sem nome no log de atividade"
            est["de_proposito"] = {"autor": autor, "em": agora}
            return [("de_proposito", f"VPS {HOST} está {pw} na Azure, desligada por {autor}. "
                                     "Parece de propósito: não religo. Para ligar: skill vps-saude.")], None
        própria = bool(ult and ult["op"].lower() in ("deallocate", "poweroff"))   # desligada pela própria rotina
        if pw == "deallocated" and not própria:
            # desalocar só acontece por uma ação na Azure (a rotina nunca desaloca): sem o deallocate visível, ou ele
            # ainda não entrou no log (atraso de minutos) ou é de mais de 89 dias. Nos dois casos é de alguém.
            return [("sem_autor", f"VPS {HOST} está deallocated na Azure e o log de atividade (últimos {LOG_DIAS} "
                                  "dias) não mostra quem a desalocou; desalocar só acontece por ação na Azure, então "
                                  "trato como de propósito e não religo. Para ligar: skill vps-saude.")], None
        if pw == "stopped" and not própria and agora - est["caiu_em"] < LAG_LOG:
            return [], None   # pode ser um powerOff que ainda não entrou no log: relê nas próximas rodadas
        acao = "start"
    elif pw in ("starting", "deallocating", "stopping"):
        return [], None  # em transição: espera a próxima rodada
    elif pw == "running" and est["falhas"] >= FALHAS_REINICIAR:
        # 1ª tentativa: só reinicia o tailscaled pelo run-command; restart da VM só se isso não resolver
        acao = "tailscaled" if not est.get("tentativas") else "restart"
    else:
        return [], None
    pode = pode_tentar(est, agora)
    if pode == "desistir":
        est["desistiu"] = True
        return [("desistiu", f"VPS {HOST} fora de novo ({pw} na Azure) depois de {MAX_TENTATIVAS} tentativas nesta "
                             "queda (não voltou ou voltou e caiu); "
                             "parei de tentar até ela voltar. Precisa de alguém (skill vps-saude).")], None
    if pode == "esperar":
        return [], None
    est.setdefault("tentativas", []).append(agora)
    est["_conf"] = conf
    est["_pw"] = pw
    return [], acao


def main() -> int:
    agora = time.time()
    ts = tailscale(HOST)
    ssh, motivo_ssh, url = sonda_ssh_motivo(HOST) if ts["ping"] or ts["peer"] is not None else (None, "", "")
    vivas = sessoes_vivas_vps()
    cl = classificar(ts, ssh, vivas, motivo_ssh, url)
    res = {"host": HOST, "caso": cl["caso"], "tailscale": ts, "ssh": {k: v for k, v in (ssh or {}).items() if k != "claude"},
           "claude_vps": len((ssh or {}).get("claude", [])), "sessoes_vivas_db": len(vivas), "problemas": cl["problemas"]}
    if "--diagnostico" in sys.argv:
        print(json.dumps(res, ensure_ascii=False, indent=1))
        return 0
    if url:
        res["url_check"] = "<link>"   # link de login de uso único: nunca no log
    if cl["caso"] in ("fora", "sem_ssh") and (not ts["local"] or not internet()):
        res["acao"] = "mac_sem_rede"   # o problema é do Mac: não conta como queda
        print(json.dumps(res, ensure_ascii=False))
        return 0
    try:
        est = json.loads(ESTADO.read_text())
    except (OSError, ValueError):
        est = {}
    avisos, acao = decidir(est, cl, agora)
    conf = est.pop("_conf", None)
    pw = est.pop("_pw", None)
    if acao:
        if acao == "tailscaled":
            cod, _ = arm(conf, "POST", vm_uri(conf) + f"/runCommand?api-version={API}",
                         {"commandId": "RunShellScript", "script": ["systemctl restart tailscaled"]})
        else:
            cod, _ = arm(conf, "POST", vm_uri(conf) + f"/{acao}?api-version={API}")
        n = len(est["tentativas"])
        if cod in (200, 202):
            voltou = esperar_voltar(HOST)
            res["voltou"] = voltou
            nota = (" A VM estava stopped sem powerOff no log: desligada por dentro do SO; se foi de propósito, "
                    "desaloque pelo portal." if acao == "start" and pw == "stopped" else "")
            avisos.append((f"acao{n}", f"VPS {HOST} estava fora ({pw} na Azure); fiz {acao} (tentativa {n}/{MAX_TENTATIVAS}, "
                                       f"via {conf['via']}): " + ("voltou, ssh ok." if voltou else
                                       "ainda não voltou em 6 min; tento de novo mais tarde.") + nota))
            if voltou:   # a queda continua aberta (tentativas) até 2 h sem "fora": volta-e-cai não reabre as 3
                est.update(falhas=0, caiu_em=None, ssh_problema=False, inalcancavel_n=0)
        else:
            avisos.append((f"acao{n}", f"VPS {HOST} fora; o {acao} na Azure falhou (HTTP {cod}, via {conf['via']}). "
                                       "A credencial precisa do papel Virtual Machine Contributor na VM."))
        res["acao"] = {"tipo": acao, "http": cod}
    # avisos: o mesmo assunto no máximo a cada 6h. O "voltou" e as ações sempre vão; se o Maestro estiver fora, ficam
    # em "pendentes" no estado e são reenviados nas rodadas seguintes (até 24h).
    ultimos = est.setdefault("avisos", {})
    pendentes = [p for p in est.get("pendentes", []) if agora - p[2] < 86400]
    fila = [(c, t, agora, False) for c, t in avisos] + [(c, t, desde, True) for c, t, desde in pendentes]
    enviados, novos_pend = [], []
    for chave, texto, desde, sempre in fila:
        sempre = sempre or chave in ("voltou", "ssh_ok") or chave.startswith("acao")
        if not sempre and agora - ultimos.get(chave, 0) < REPETIR.get(chave, REPETIR_AVISO):
            continue
        ent = avisar(texto)
        enviados.append({"chave": chave, **ent, **({} if ent.get("via") else {"texto": URL_CHECK.sub("<link>", texto)})})
        if ent.get("via"):
            ultimos[chave] = agora
        elif sempre:
            novos_pend.append([chave, texto, desde])
    est["pendentes"] = novos_pend
    est["avisos"] = {k: v for k, v in ultimos.items() if agora - v < 7 * 86400}
    res["estado"] = {k: est.get(k) for k in ("falhas", "tentativas", "desistiu")}
    res["avisos"] = enviados
    ESTADO.parent.mkdir(parents=True, exist_ok=True)
    ESTADO.write_text(json.dumps(est, ensure_ascii=False))
    print(json.dumps(res, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
