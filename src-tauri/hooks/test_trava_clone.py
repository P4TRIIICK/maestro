"""Testes da trava do clone compartilhado (card). Rodar: `python3 -m unittest -v test_trava_clone` nesta pasta.

Montam num temporário o cenário do caso real de 26/11: o clone `acme-skills` que duas equipes usavam, trocado
para a branch da outra equipe, e o commit que entrou no PR errado.
"""
import json
import os
import subprocess
import sys
import tempfile
import unittest

AQUI = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, AQUI)
import trava_clone  # noqa: E402

MSG_COMMIT_ALHEIO = "fix(a): ajuste de exemplo"
ENV_GIT = {**{k: v for k, v in os.environ.items() if not k.startswith("GIT_")},
           "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"}


def git(cwd, *args):
    subprocess.run(["git", *args], cwd=cwd, env=ENV_GIT, check=True, capture_output=True)


class Cenario(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        base = os.path.realpath(self.tmp.name)
        self.acme = os.path.join(base, "dev", "acme")
        self.clone = os.path.join(self.acme, "acme-skills")
        os.makedirs(self.clone)
        git(self.clone, "init", "-q", "-b", "main")
        with open(os.path.join(self.clone, "README.md"), "w") as f:
            f.write("x\n")
        git(self.clone, "add", ".")
        git(self.clone, "commit", "-q", "-m", "inicial")
        # A dev-aws trocou o clone compartilhado para a branch dela.
        git(self.clone, "checkout", "-q", "-b", "feat/dados/paridade-meta-aws-gcp")
        # Pasta de trabalho do rig dados (pedido com pasta = ~/dev/acme, que não é repo).
        self.raiz_dados = os.path.join(self.acme, "maestro-dados")
        os.makedirs(self.raiz_dados)
        # O caminho certo: worktree próprio da equipe.
        self.wt = os.path.join(self.acme, "wt", "acme-skills-pedido-1170-dados")
        git(self.clone, "worktree", "add", "-q", self.wt, "-b", "fix/exemplo-b", "main")

    def tearDown(self):
        self.tmp.cleanup()

    def decide(self, comando, cwd=None, raiz=None, tool="Bash"):
        payload = {"tool_name": tool, "tool_input": {"command": comando}, "cwd": cwd or self.raiz_dados}
        return trava_clone.decidir(payload, raiz or self.raiz_dados)

    # ---- o caso real
    def test_abc12345_commit_no_clone_compartilhado_e_recusado(self):
        m = self.decide(f'cd {self.clone} && git add -A && git commit -m "{MSG_COMMIT_ALHEIO}"')
        self.assertIsNotNone(m)
        self.assertIn("abc12345", m)
        self.assertIn(f"git -C {self.clone} worktree add ../wt/acme-skills-pedido-<id>-dados -b <branch>", m)

    def test_abc12345_mesmo_commit_no_worktree_proprio_passa(self):
        self.assertIsNone(self.decide(f'cd {self.wt} && git add -A && git commit -m "{MSG_COMMIT_ALHEIO}"'))

    def test_trocar_a_branch_do_clone_e_recusado(self):
        for c in (f"git -C {self.clone} switch feat/dados/paridade-meta-aws-gcp",
                  f"git -C {self.clone} checkout -b feat/dados/paridade-meta-aws-gcp",
                  f"cd {self.clone}; git checkout main",
                  f"cd {self.clone} && git stash && git pull"):
            self.assertIsNotNone(self.decide(c), c)

    def test_sugestao_usa_o_pedido_e_o_rig_da_raiz(self):
        raiz = os.path.join(self.acme, "wt", "maestro-pedido-1173-aws")
        os.makedirs(raiz)
        m = self.decide(f"git -C {self.clone} commit -m x", raiz=raiz, cwd=raiz)
        self.assertIn("../wt/acme-skills-pedido-1173-aws -b <branch>", m)

    # ---- o que segue livre
    def test_leitura_e_worktree_add_no_clone_passam(self):
        for c in ("git status", "git log --oneline -3", "git diff main", "git fetch origin",
                  "git worktree add ../wt/acme-skills-pedido-1170-dados -b x", "git branch -a"):
            self.assertIsNone(self.decide(f"cd {self.clone} && {c}"), c)

    def test_clone_que_e_a_propria_pasta_do_pedido_passa(self):
        self.assertIsNone(self.decide("git commit -m x", cwd=self.clone, raiz=self.clone))
        sub = os.path.join(self.clone, "sub")
        os.makedirs(sub)
        self.assertIsNone(self.decide("git commit -m x", cwd=sub, raiz=self.clone))

    def test_fora_de_repo_e_repo_sem_commit_passam(self):
        self.assertIsNone(self.decide("git commit -m x", cwd=self.raiz_dados))
        novo = os.path.join(self.acme, "repo-novo")
        os.makedirs(novo)
        git(novo, "init", "-q")
        self.assertIsNone(self.decide(f"cd {novo} && git add . && git commit -m inicial"))

    def test_outra_ferramenta_e_comando_sem_git_passam(self):
        self.assertIsNone(self.decide("git commit -m x", cwd=self.clone, tool="Read"))
        self.assertIsNone(self.decide("ls -la", cwd=self.clone))

    # ---- formas do comando
    def test_subshell_nao_vaza_o_cd(self):
        self.assertIsNotNone(self.decide(f"(cd {self.wt} && git status); git commit -m x", cwd=self.clone))
        self.assertIsNone(self.decide(f"(cd {self.clone} && git status); git commit -m x", cwd=self.wt))

    def test_bash_c_e_prefixos(self):
        self.assertIsNotNone(self.decide(f"bash -c 'cd {self.clone} && git commit -m x'"))
        self.assertIsNotNone(self.decide(f"env FOO=1 git -C {self.clone} commit -m x"))
        self.assertIsNotNone(self.decide(f"git --no-pager -C {self.clone} -c user.name=x commit -m x"))
        self.assertIsNotNone(self.decide(f"git --git-dir={self.clone}/.git --work-tree={self.clone} commit -m x"))

    def test_heredoc_e_continuacao_de_linha(self):
        heredoc = f"git commit -m \"$(cat <<'EOF'\n{MSG_COMMIT_ALHEIO}\n\nCo-Authored-By: x\nEOF\n)\""
        self.assertIsNotNone(self.decide(heredoc, cwd=self.clone))
        self.assertIsNone(self.decide(heredoc, cwd=self.wt))
        self.assertIsNotNone(self.decide(f"git -C {self.clone} \\\n  commit -m x"))

    # ---- caminhos de falha
    def test_pasta_que_nao_se_resolve_recusa_com_motivo(self):
        m = self.decide("cd $PASTA_QUE_NAO_EXISTE_1181 && git commit -m x")
        self.assertIn("não consegui resolver", m)
        self.assertIn("não consegui resolver", self.decide("cd - && git commit -m x"))

    def test_aspas_sem_fechar_julga_na_pasta_atual(self):
        self.assertIsNotNone(self.decide('git commit -m "sem fechar', cwd=self.clone))
        self.assertIsNone(self.decide('git commit -m "sem fechar', cwd=self.wt))

    def test_main_ponta_a_ponta(self):
        def rodar(payload, env=None):
            return subprocess.run([sys.executable, os.path.join(AQUI, "trava_clone.py"), self.raiz_dados],
                                  input=payload, capture_output=True, text=True, env=env)
        r = rodar(json.dumps({"tool_name": "Bash", "cwd": self.clone, "tool_input": {"command": "git commit -m x"}}))
        self.assertEqual(r.returncode, 2)
        self.assertIn("worktree add", r.stderr)
        r = rodar(json.dumps({"tool_name": "Bash", "cwd": self.wt, "tool_input": {"command": "git commit -m x"}}))
        self.assertEqual((r.returncode, r.stderr), (0, ""))
        self.assertEqual(rodar("isto não é json").returncode, 0)
        # Sem git no PATH: não recusa às cegas, mas avisa no stderr.
        r = rodar(json.dumps({"tool_name": "Bash", "cwd": self.clone, "tool_input": {"command": "git commit -m x"}}),
                  env={"PATH": "/nao-existe"})
        self.assertEqual(r.returncode, 0)
        self.assertIn("checagem não rodou", r.stderr)


if __name__ == "__main__":
    unittest.main()
