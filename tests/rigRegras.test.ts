// Regras da navegação e da tela Rig (src/Rig.tsx, src/App.tsx) sem React: rodam com `npm test`.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { aguardandoDoAssento, avatarDaCadeira, rotuloDaAbaDeLicoes, rotuloDaFila, terminalSoLeitura, chaveDoAssento, chaveDoTerminal, encerraEm, fimDoChat, filaMarcada, iniciais, loteAberto, mesaDoHash, minutosDesde, nomeCurto, rotuloDoAssento, rotuloDosLotes, situacaoDoAssento, viewDoHash } from '../src/rigRegras.ts'

const MIN = 60_000
const AGORA = 100 * MIN
const assento = (x: Record<string, unknown> = {}) => ({
  pessoal: false, sid: 's1', status: 'trabalhando', card_em_maos: null, pedido: 1, fila: [], reprovados: [],
  desde: null, em_maos_desde: null, ociosa_desde: null, ...x,
}) as any

test('o app abre no Chat: hash vazio, desconhecido ou de tela antiga cai em chat', () => {
  assert.equal(viewDoHash(''), 'chat')
  assert.equal(viewDoHash('#'), 'chat')
  for (const antiga of ['#cockpit', '#quadro', '#historico', '#conversa', '#nada']) assert.equal(viewDoHash(antiga), 'chat', antiga)
  assert.equal(viewDoHash('#rig'), 'rig')
  assert.equal(viewDoHash('mais'), 'mais')
})

test('fatia 10: o Feed sai da navegação e vira atalho para a mesa de papéis, na sala da orquestradora (tela Rig)', () => {
  assert.equal(viewDoHash('#feed'), 'rig')
  assert.equal(viewDoHash('#mesa'), 'rig')
  assert.equal(mesaDoHash('#feed'), true)
  assert.equal(mesaDoHash('#mesa'), true)
  for (const h of ['', '#rig', '#chat', '#mais', '#nada']) assert.equal(mesaDoHash(h), false, h)
})

test('minutos desde e "encerra em" nunca ficam negativos', () => {
  assert.equal(minutosDesde(AGORA - 7.9 * MIN, AGORA), 7)
  assert.equal(minutosDesde(AGORA + MIN, AGORA), 0)
  // Ociosa há 6 min com ociosidade de 15: encerra em 9.
  assert.equal(encerraEm(AGORA - 6 * MIN, 15, AGORA), 9)
  // Meio minuto antes do fim ainda mostra 1 (arredonda para cima); depois do fim, 0.
  assert.equal(encerraEm(AGORA - 14.5 * MIN, 15, AGORA), 1)
  assert.equal(encerraEm(AGORA - 20 * MIN, 15, AGORA), 0)
})

test('assento: card em mãos há N min, vazia encerra em N min, ninguém sentado e desligada', () => {
  assert.deepEqual(situacaoDoAssento(assento({ sid: null, status: 'vazia' }), 15, AGORA), { texto: 'ninguém sentado', tom: 'off' })
  assert.equal(situacaoDoAssento(assento({ card_em_maos: 42, em_maos_desde: AGORA - 12 * MIN }), 15, AGORA).texto, '#42 em mãos há 12 min')
  assert.equal(situacaoDoAssento(assento({ card_em_maos: 42 }), 15, AGORA).texto, '#42 em mãos', 'sem a hora da entrega, sem o "há"')
  assert.deepEqual(situacaoDoAssento(assento({ status: 'ociosa', ociosa_desde: AGORA - 5 * MIN }), 15, AGORA), { texto: 'vazia, encerra em 10 min', tom: 'idle' })
  assert.equal(situacaoDoAssento(assento({ status: 'hibernada' }), 15, AGORA).texto, 'desligada: volta quando chegar trabalho')
  assert.equal(situacaoDoAssento(assento({ status: 'encerrada' }), 15, AGORA).texto, 'desligada: volta quando chegar trabalho')
  assert.equal(situacaoDoAssento(assento({ status: 'aguardando_voce' }), 15, AGORA).tom, 'warn')
  assert.equal(situacaoDoAssento(assento({ status: 'erro' }), 15, AGORA).tom, 'bad')
  assert.equal(situacaoDoAssento(assento({ status: 'trabalhando' }), 15, AGORA, 'revisor').texto, 'dando parecer')
  // Card em mãos vale mais que a ociosidade (a sessão parou no meio do card, não está livre).
  assert.equal(situacaoDoAssento(assento({ status: 'ociosa', card_em_maos: 7, ociosa_desde: AGORA - MIN }), 15, AGORA).texto, '#7 em mãos')
})

test('fila na ordem do servidor, com o reprovado marcado', () => {
  assert.deepEqual(filaMarcada(assento({ fila: [9, 3, 4], reprovados: [9] })), [
    { id: 9, reprovado: true }, { id: 3, reprovado: false }, { id: 4, reprovado: false },
  ])
  assert.deepEqual(filaMarcada(assento({ fila: [], reprovados: undefined })), [])
})

test('o modo do assento só aparece na cadeira com mais de um', () => {
  assert.equal(rotuloDoAssento(assento({ pessoal: true }), true), 'pessoal')
  assert.equal(rotuloDoAssento(assento({ pessoal: false }), true), 'Acme')
  assert.equal(rotuloDoAssento(assento({ pessoal: true }), false), '')
})

test('reconectar o WebSocket remonta só o terminal: a chave muda com a conexão, o resto da tela não', () => {
  assert.notEqual(chaveDoTerminal('s1', 1), chaveDoTerminal('s1', 2), 'conexão nova: o terminal recarrega o scrollback')
  assert.equal(chaveDoTerminal('s1', 3), chaveDoTerminal('s1', 3))
  assert.notEqual(chaveDoTerminal('s1', 1), chaveDoTerminal('s2', 1), 'trocar de assento troca o terminal')
  assert.notEqual(chaveDoTerminal('s1', 12), chaveDoTerminal('s11', 2), 'sid e conexão não se confundem')
})

test('o Chat rola quando chega bolha nova mesmo com a janela cheia (o Snapshot traz só as últimas 200)', () => {
  const msgs = (de: number, ate: number) => Array.from({ length: ate - de + 1 }, (_, i) => ({ id: de + i, ts: (de + i) * 1000 }) as any)
  const antes = msgs(1, 200)
  const depois = msgs(2, 201)
  assert.equal(antes.length, depois.length)
  assert.notEqual(fimDoChat(antes), fimDoChat(depois), 'bolha 201 entrou e a 1 saiu: o fim mudou')
  assert.equal(fimDoChat(antes), fimDoChat(msgs(1, 200)), 'snapshot igual não rola de novo')
  assert.equal(fimDoChat([]), 0)
})

test('rig por sistema: o assento mostra "#B aguarda #A" de cada card que espera o predecessor', () => {
  assert.deepEqual(aguardandoDoAssento(assento()), [])
  assert.deepEqual(aguardandoDoAssento(assento({ aguardando: [{ card: 12, aguarda: 11 }, { card: 14, aguarda: 13 }] })), ['#12 aguarda #11', '#14 aguarda #13'])
})

const cadeira = (x: Record<string, unknown> = {}) => ({
  nome: 'dev-dados', papel: 'trabalhador', descricao: '', mcps: [], tem_skills: false, padrao: true, licoes: 0, escreve: true,
  assentos: [assento()], ...x,
}) as any

test('avatar: a cor segue o estado do assento (trabalhando, ociosa, esperando você, erro, desligada)', () => {
  const est = (a: Record<string, unknown>) => avatarDaCadeira(cadeira({ assentos: [assento(a)] }), 15, AGORA).estado
  assert.equal(est({ status: 'trabalhando' }), 'trabalhando')
  assert.equal(est({ status: 'ociosa', ociosa_desde: AGORA - MIN }), 'ociosa')
  assert.equal(est({ status: 'aguardando_voce' }), 'esperando')
  assert.equal(est({ status: 'erro' }), 'erro')
  assert.equal(est({ status: 'hibernada' }), 'desligada')
  assert.equal(est({ sid: null, status: 'vazia' }), 'desligada')
  // O texto do estado é o mesmo da linha do assento (a dica do avatar).
  assert.equal(avatarDaCadeira(cadeira({ assentos: [assento({ status: 'ociosa', ociosa_desde: AGORA - 5 * MIN })] }), 15, AGORA).texto, 'vazia, encerra em 10 min')
})

test('avatar: com card em mãos, a sessão que espera você, deu erro ou caiu não fica verde', () => {
  const av = (status: string) => avatarDaCadeira(cadeira({ assentos: [assento({ status, card_em_maos: 12 })] }), 15, AGORA)
  // A dev com o card #12 em fazendo caiu num prompt de permissão: é a cadeira que espera o Patrick.
  assert.equal(av('aguardando_voce').estado, 'esperando')
  assert.equal(av('aguardando_voce').texto, 'esperando você · #12 em mãos')
  assert.equal(av('limite').estado, 'esperando')
  assert.equal(av('pausada').estado, 'esperando')
  assert.equal(av('erro').estado, 'erro')
  assert.equal(av('encerrada').estado, 'desligada')
  assert.equal(av('hibernada').estado, 'desligada')
  // O card continua com a cadeira: o balão fica.
  assert.deepEqual(av('aguardando_voce').baloes, ['escrevendo #12'])
  // Trabalhando (ou ociosa no meio do card) segue verde, com o texto da linha do assento.
  assert.equal(av('trabalhando').estado, 'trabalhando')
  assert.equal(av('trabalhando').texto, '#12 em mãos')
  assert.equal(avatarDaCadeira(cadeira({ assentos: [assento({ status: 'ociosa', card_em_maos: 12, ociosa_desde: AGORA - MIN })] }), 15, AGORA).estado, 'trabalhando')
})

test('avatar: balão "escrevendo #N" só na cadeira que escreve; quem só lê está "lendo"; a revisora, "parecer"', () => {
  const b = (c: Record<string, unknown>, a: Record<string, unknown>) => avatarDaCadeira(cadeira({ ...c, assentos: [assento(a)] }), 15, AGORA).baloes
  assert.deepEqual(b({}, { card_em_maos: 12 }), ['escrevendo #12'])
  assert.deepEqual(b({ nome: 'pesquisador-dados', escreve: false }, { card_em_maos: 5 }), ['lendo #5'])
  assert.deepEqual(b({ nome: 'revisor-dados', papel: 'revisor', escreve: false }, { card_em_maos: 9 }), ['parecer #9'])
  assert.deepEqual(b({ nome: 'qa-dados', papel: 'qa', escreve: false }, { card_em_maos: 9 }), ['teste #9'])
  assert.deepEqual(b({}, {}), [])
  // "#B aguarda #A" depois do que está em mãos.
  assert.deepEqual(b({}, { card_em_maos: 11, aguardando: [{ card: 12, aguarda: 11 }] }), ['escrevendo #11', '#12 aguarda #11'])
  assert.deepEqual(b({}, { aguardando: [{ card: 12, aguarda: 11 }] }), ['#12 aguarda #11'])
})

test('avatar: fila conta o que espera a cadeira; vale o assento com gente sentada', () => {
  const c = cadeira({ assentos: [assento({ sid: null, status: 'vazia', fila: [] }), assento({ pessoal: true, sid: 's2', fila: [4, 5] })] })
  const a = avatarDaCadeira(c, 15, AGORA)
  assert.equal(a.fila, 2)
  assert.equal(a.estado, 'trabalhando')
  // Cadeira sem assento (catálogo recém-lido): desligada, sem fila.
  assert.deepEqual(avatarDaCadeira(cadeira({ assentos: [] }), 15, AGORA), { estado: 'desligada', texto: 'ninguém sentado', baloes: [], fila: 0 })
})

test('avatar da orquestradora: o estado vem da sessão dela (sempre viva; sem sessão, subindo)', () => {
  const orq = cadeira({ nome: 'orquestradora', papel: 'orquestradora', escreve: false, assentos: [] })
  assert.equal(avatarDaCadeira(orq, 15, AGORA, { sid: 'o1', status: 'trabalhando' }).estado, 'trabalhando')
  assert.equal(avatarDaCadeira(orq, 15, AGORA, { sid: 'o1', status: 'aguardando_voce' }).estado, 'esperando')
  assert.deepEqual(avatarDaCadeira(orq, 15, AGORA, null), { estado: 'desligada', texto: 'subindo…', baloes: [], fila: 0 })
})

test('nome curto sem o sufixo do rig, e as iniciais do avatar', () => {
  assert.equal(nomeCurto('dev-dados', 'dados'), 'dev')
  assert.equal(nomeCurto('revisor-gcp', 'gcp'), 'revisor')
  assert.equal(nomeCurto('qa-gcp', 'gcp'), 'qa')
  assert.equal(nomeCurto('orquestradora', 'comando'), 'orquestradora')
  assert.equal(nomeCurto('dados', 'dados'), 'dados')
  assert.equal(iniciais('dev'), 'D')
  assert.equal(iniciais('revisor'), 'R')
  assert.equal(iniciais('qa'), 'Q')
  assert.equal(iniciais('pesquisador'), 'P')
  assert.equal(iniciais('a-b-c'), 'AB')
})

// Fatia 14: um assento por equipe (o pedido) e um lote por pedido; a aba do painel diz a equipe.
test('assento por equipe: rótulo e chave da aba', () => {
  assert.equal(rotuloDoAssento(assento({ pessoal: false, equipe: 340, numero: 2 }), true), 'Acme · equipe 2 · #340')
  assert.equal(rotuloDoAssento(assento({ pessoal: false, equipe: 0 }), true), 'Acme · avulsa')
  assert.equal(rotuloDoAssento(assento({ pessoal: true, equipe: 12, numero: null }), true), 'pessoal · #12')
  assert.equal(rotuloDoAssento(assento({ pessoal: false, equipe: 340, numero: 2 }), false), '')
  assert.notEqual(chaveDoAssento(assento({ pessoal: false, equipe: 1 })), chaveDoAssento(assento({ pessoal: false, equipe: 2 })))
  assert.equal(chaveDoAssento(assento({ pessoal: true, equipe: null })), 'p-x')
})

test('lotes abertos: um por pedido', () => {
  assert.equal(rotuloDosLotes(undefined), null)
  assert.equal(rotuloDosLotes([]), null)
  assert.equal(rotuloDosLotes([315]), 'lote 315 aberto')
  assert.equal(rotuloDosLotes([315, 316]), '2 lotes abertos')
  assert.equal(loteAberto([315, 316], 316), true)
  assert.equal(loteAberto([315], 316), false)
  assert.equal(loteAberto([315], null), false)
  assert.equal(loteAberto(undefined, 315), false)
})

test('ADR 008: o assento do QA diz "testando" e a fila dele é a de testes; a do revisor, a de pareceres', () => {
  assert.deepEqual(situacaoDoAssento(assento({ status: 'trabalhando' }), 15, AGORA, 'qa'), { texto: 'testando', tom: 'ok' })
  assert.deepEqual(situacaoDoAssento(assento({ status: 'trabalhando' }), 15, AGORA, 'revisor'), { texto: 'dando parecer', tom: 'ok' })
  assert.deepEqual(situacaoDoAssento(assento({ status: 'trabalhando' }), 15, AGORA, 'trabalhador'), { texto: 'trabalhando', tom: 'ok' })
  assert.equal(rotuloDaFila('qa'), 'Fila de testes')
  assert.equal(rotuloDaFila('revisor'), 'Fila de pareceres')
  assert.equal(rotuloDaFila('trabalhador'), 'Fila')
})

// Débito da revisão (ADR 008): o QA não tem lessons.md; a aba não herda o nome do arquivo da dev ou da revisora.
test('aba de lições: o arquivo do modo na cadeira que tem lessons.md; o QA e a orquestradora, "Lições"', () => {
  assert.equal(rotuloDaAbaDeLicoes('dev', false, false), 'lessons.md')
  assert.equal(rotuloDaAbaDeLicoes('revisor', false, true), 'lessons-pessoal.md')
  assert.equal(rotuloDaAbaDeLicoes('qa', false, true), 'Lições')
  assert.equal(rotuloDaAbaDeLicoes('qa', false, false), 'Lições')
  assert.equal(rotuloDaAbaDeLicoes('orquestradora', true, false), 'Lições')
})

test('terminal só leitura (I6): a cadeira de trabalho não aceita digitação, a orquestradora aceita', () => {
  assert.equal(terminalSoLeitura('orquestradora'), false)
  for (const papel of ['trabalhador', 'revisor', 'qa']) assert.equal(terminalSoLeitura(papel), true)
})
