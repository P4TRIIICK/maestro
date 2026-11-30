// Regras da mesa de papéis (src/Mesa.tsx) sem React: o papel lido da entrega, a prova em trechos, a pilha e o
// papel aberto. Rodam com `npm test`.
import { test } from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { aprovadosNoChat, caracteres, corteDaMesa, decididosPorEla, LIMITES, listaDeSuposicoes, NOTAS_DO_CHAT, papelAberto, papelDaEntrega, parecerCurto, parecerNaMesa, parecerParaOPatrick, pilhaDaMesa, rotuloDoParecer, trechosDaProva } from '../src/mesaRegras.ts'

test('papel da entrega: as três seções como o servidor lê (rótulo no começo da linha, sem caixa, com marcador)', () => {
  const t = 'Resumo: troquei a fonte da meta para a tabela nova.\nSuposições: assumi o fuso de Brasília porque o card não diz\n- assumi BR porque é o padrão\nProva: query rodou\nhttps://exemplo.dev/run/1'
  assert.deepEqual(papelDaEntrega(t), {
    resumo: 'troquei a fonte da meta para a tabela nova.',
    suposicoes: 'assumi o fuso de Brasília porque o card não diz\n- assumi BR porque é o padrão',
    prova: 'query rodou\nhttps://exemplo.dev/run/1',
  })
  assert.deepEqual(papelDaEntrega('## RESUMO: fiz\n* Suposicoes: nenhuma\n**Prova:** ok'), { resumo: 'fiz', suposicoes: 'nenhuma', prova: 'ok' })
  // Sem suposições, a seção fica vazia.
  assert.equal(papelDaEntrega('Resumo: a\nProva: b').suposicoes, '')
})

test('entrega sem as seções (de antes da fatia 09) vira o resumo inteiro, para o papel nunca abrir em branco', () => {
  assert.deepEqual(papelDaEntrega('  entreguei o hello.txt  '), { resumo: 'entreguei o hello.txt', suposicoes: '', prova: '' })
  assert.deepEqual(papelDaEntrega(''), { resumo: '', suposicoes: '', prova: '' })
})

test('suposições em lista: uma por linha, sem marcador nem linha vazia', () => {
  assert.deepEqual(listaDeSuposicoes('- assumi X porque Y\n\n* assumi Z porque W\n• outra\nsem marcador'), ['assumi X porque Y', 'assumi Z porque W', 'outra', 'sem marcador'])
  assert.deepEqual(listaDeSuposicoes('  '), [])
})

test('prova em trechos: links clicáveis, código cercado por ``` em bloco e o resto como texto', () => {
  const p = 'PR aberto: https://github.com/x/y/pull/7, confere.\n```sql\nSELECT 1;\n```\nfim'
  assert.deepEqual(trechosDaProva(p), [
    { tipo: 'texto', partes: [{ texto: 'PR aberto: ' }, { texto: 'https://github.com/x/y/pull/7', link: 'https://github.com/x/y/pull/7' }, { texto: ', confere.' }] },
    { tipo: 'codigo', texto: 'SELECT 1;' },
    { tipo: 'texto', partes: [{ texto: 'fim' }] },
  ])
  // Pontuação final não entra no link; parêntese do markdown também não.
  assert.deepEqual(trechosDaProva('veja (https://a.b/c).'), [{ tipo: 'texto', partes: [{ texto: 'veja (' }, { texto: 'https://a.b/c', link: 'https://a.b/c' }, { texto: ').' }] }])
  // Cerca sem fechar vira código até o fim; prova vazia, nenhum trecho.
  assert.deepEqual(trechosDaProva('```\nls -la'), [{ tipo: 'codigo', texto: 'ls -la' }])
  assert.deepEqual(trechosDaProva(''), [])
  // Só http(s) vira link: nada de javascript: ou file:.
  assert.deepEqual(trechosDaProva('javascript:alert(1) file:///etc'), [{ tipo: 'texto', partes: [{ texto: 'javascript:alert(1) file:///etc' }] }])
})

const card = (id: number, x: Record<string, unknown> = {}) => ({ id, title: `card ${id}`, cadeira: 'dev-dados', ...x }) as any
const nota = (id: number, kind: string, text: string) => ({ id, card_id: 0, ts: id, sid: 's', kind, text })

test('pilha da mesa: só o "passa" e o travado, com o resumo de uma linha, quem fez e o parecer da tela', () => {
  const itens = [
    { card: card(1), entrega: nota(10, 'entrega', 'Resumo: fiz a coisa\ncom detalhe\nProva: ok'), parecer: nota(11, 'parecer_passa', 'confere'), travado: false },
    { card: card(2), entrega: nota(12, 'entrega', 'Resumo: tentei\nProva: x'), parecer: nota(13, 'parecer_nao_passa', 'faltou'), travado: false },
    { card: card(3, { cadeira: 'dev-gcp' }), entrega: nota(14, 'entrega', 'Resumo: travou\nProva: y'), parecer: nota(15, 'parecer_nao_passa', 'de novo não'), travado: true },
    { card: card(4), entrega: nota(16, 'entrega', 'Resumo: sem parecer\nProva: z'), parecer: null, travado: false },
  ]
  const p = pilhaDaMesa(itens)
  assert.deepEqual(p.map((x) => [x.id, x.travado, x.parecer, x.cadeira]), [[1, false, 11, 'dev-dados'], [3, true, 15, 'dev-gcp']])
  assert.equal(p[0].resumo, 'fiz a coisa')
  // Resumo comprido é cortado com reticências.
  const longo = 'a'.repeat(200)
  assert.equal(pilhaDaMesa([{ ...itens[0], entrega: nota(1, 'entrega', `Resumo: ${longo}\nProva: p`) }])[0].resumo.length, 121)
})

test('papel aberto: segue o card enquanto ele está na pilha; se sair sem o Patrick agir, avisa para conferir', () => {
  const pilha = [{ id: 1 }, { id: 3 }] as any
  assert.deepEqual(papelAberto(3, pilha, null), { id: 3, aviso: null, erro: false })
  assert.deepEqual(papelAberto(null, pilha, null), { id: null, aviso: null, erro: false })
  // Saiu porque o Patrick aprovou ou jogou no lixo: só volta à pilha.
  assert.deepEqual(papelAberto(2, pilha, 2), { id: null, aviso: null, erro: false })
  // Saiu sozinho (outra tela, outro aparelho, a revisora mudou de ideia): volta à pilha com aviso.
  assert.deepEqual(papelAberto(2, pilha, null), { id: null, aviso: '#2 saiu da mesa — confira', erro: true })
})

test('os rótulos do papel são os mesmos que o servidor valida (board::ROTULOS)', () => {
  const rs = readFileSync(new URL('../src-tauri/src/board.rs', import.meta.url), 'utf8')
  const m = rs.match(/const ROTULOS: \[\(&str, usize\); \d+\] = \[([^\n]*)\];/)
  assert.ok(m, 'board::ROTULOS')
  const rotulos = [...m![1].matchAll(/\("([^"]*)", (\d)\)/g)].map((x) => [x[1], Number(x[2])] as const)
  const secao = ['resumo', 'suposicoes', 'prova'] as const
  for (const [r, i] of rotulos) assert.equal(papelDaEntrega(`${r} x`)[secao[i]], 'x', r)
})

test('papel no celular: todo texto do papel quebra token longo (título, pedido, suposição), sem rolagem horizontal na mesa', () => {
  // Achado da revisão (390x844): só `.papel p` e `.papel a` quebravam; o h2 com nome de notebook e a suposição com
  // caminho de arquivo passavam da borda e o `.mesa-corpo` ganhava rolagem horizontal. A quebra fica no `.papel`
  // (herdada por h2, li, a linha do pedido e o que vier); o bloco de código mantém a rolagem própria dele.
  const css = readFileSync(new URL('../src/styles.css', import.meta.url), 'utf8')
  const regra = (sel: string) => css.match(new RegExp('(^|\\n)' + sel.replace(/[.*+?^${}()|[\]\\]/g, '\\$&') + '\\s*\\{([^}]*)\\}'))?.[2] ?? ''
  assert.match(regra('.papel'), /overflow-wrap:\s*anywhere/)
  assert.match(regra('.papel-codigo'), /overflow-x:\s*auto/)
  assert.match(regra('.papel-codigo'), /white-space:\s*pre/)
})

test('fatia 21: o papel aprovado pelo Patrick no Chat sai da mesa com o aviso de que foi aprovado lá', () => {
  const pilha = [{ id: 1 }] as any
  const notas = [{ id: 9, card_id: 2, kind: 'aprovado_no_chat' }, { id: 8, card_id: 5, kind: 'ok_do_patrick' }, { id: 7, card_id: 1, kind: 'aprovado' }] as any
  assert.deepEqual(aprovadosNoChat(notas), [2])
  assert.deepEqual(papelAberto(2, pilha, null, aprovadosNoChat(notas)), { id: null, aviso: '#2 aprovado por você no Chat', erro: false })
  assert.deepEqual(papelAberto(3, pilha, null, aprovadosNoChat(notas)), { id: null, aviso: '#3 saiu da mesa — confira', erro: true })
})

test('fatia 21: o histórico do card rotula as notas do Chat com os tipos que o servidor grava', () => {
  const rs = readFileSync(new URL('../src-tauri/src/board.rs', import.meta.url), 'utf8')
  for (const [constante, rotulo] of [['NOTA_APROVADO_NO_CHAT', 'aprovado no Chat'], ['NOTA_OK_DO_PATRICK', 'OK do Patrick no Chat']]) {
    const m = rs.match(new RegExp(`pub const ${constante}: &str = "([^"]+)";`))
    assert.ok(m, constante)
    assert.ok(NOTAS_DO_CHAT[m![1]]?.includes(rotulo), `${m![1]}: ${NOTAS_DO_CHAT[m![1]]}`)
  }
})

test('fatia 21 (achado 5): aprovado no Chat que voltou à mesa e saiu de novo por outro motivo pede para conferir', () => {
  const pilha = [] as any
  // #2: aprovado no Chat, depois o Patrick insistiu, nova entrega e parecer; saiu da mesa de novo.
  const notas = [{ id: 1, card_id: 2, kind: 'aprovado' }, { id: 2, card_id: 2, kind: 'aprovado_no_chat' }, { id: 3, card_id: 2, kind: 'reprovado' },
    { id: 4, card_id: 2, kind: 'entrega' }, { id: 5, card_id: 2, kind: 'parecer_passa' }, { id: 6, card_id: 2, kind: 'doc' },
    // #4: aprovado no Chat agora (as notas de contexto depois não mudam isso).
    { id: 7, card_id: 4, kind: 'aprovado' }, { id: 8, card_id: 4, kind: 'aprovado_no_chat' }, { id: 9, card_id: 4, kind: 'doc' }] as any
  assert.deepEqual(aprovadosNoChat(notas), [4])
  assert.deepEqual(papelAberto(2, pilha, null, aprovadosNoChat(notas)), { id: null, aviso: '#2 saiu da mesa — confira', erro: true })
  assert.deepEqual(papelAberto(4, pilha, null, aprovadosNoChat(notas)), { id: null, aviso: '#4 aprovado por você no Chat', erro: false })
})

test('fatia 21 (achado 5): a mesa mostra o aviso com o estilo que papelAberto devolve, não sempre como erro', () => {
  const tsx = readFileSync(new URL('../src/Mesa.tsx', import.meta.url), 'utf8')
  assert.match(tsx, /setMsg\(\{ t: pa\.aviso, erro: pa\.erro \}\)/)
})

test('V2.4: limites da mesa iguais aos do servidor (mcp::LIMITE_*)', () => {
  const mcp = readFileSync(new URL('../src-tauri/src/mcp.rs', import.meta.url), 'utf8')
  const lim = (n: string) => Number(new RegExp(`pub const LIMITE_${n}: usize = (\\d+);`).exec(mcp)?.[1])
  assert.deepEqual(LIMITES, { resumo: lim('RESUMO'), suposicoes: lim('SUPOSICOES'), prova: lim('PROVA'), veredito: lim('VEREDITO') })
})

test('V2.4: corte da mesa: no limite fica inteiro; acima, corta com reticências e marca o "ver mais"', () => {
  assert.deepEqual(corteDaMesa('a'.repeat(400), 400), { texto: 'a'.repeat(400), cortado: false })
  const c = corteDaMesa('a'.repeat(401), 400)
  assert.equal(c.cortado, true)
  assert.equal(c.texto, 'a'.repeat(400) + '…')
  // Conta caracteres, não unidades UTF-16: emoji e acento valem um.
  assert.equal(caracteres('é🙂'), 2)
  assert.deepEqual(corteDaMesa('🙂'.repeat(3), 3), { texto: '🙂🙂🙂', cortado: false })
  assert.equal(corteDaMesa('🙂'.repeat(5), 3).texto, '🙂🙂🙂…')
  // O corte termina numa palavra quando o espaço cai no fim do trecho.
  const frase = 'palavra '.repeat(60)
  const f = corteDaMesa(frase, 400)
  assert.ok(f.texto.endsWith('palavra…') && caracteres(f.texto) <= 401, f.texto)
  // Limite 0: tudo atrás do "ver detalhe".
  assert.deepEqual(corteDaMesa('detalhe', 0), { texto: '', cortado: true })
  assert.deepEqual(corteDaMesa('', 0), { texto: '', cortado: false })
})

test('V2.4: o papel antigo (gigante) aparece cortado em cada seção; o novo, no limite, inteiro', () => {
  const antigo = papelDaEntrega(`Resumo: ${'r'.repeat(3000)}\nSuposições: ${'s'.repeat(900)}\nProva: ${'p'.repeat(4000)}`)
  assert.ok(corteDaMesa(antigo.resumo, LIMITES.resumo).cortado)
  assert.ok(corteDaMesa(antigo.suposicoes, LIMITES.suposicoes).cortado)
  assert.ok(corteDaMesa(antigo.prova, LIMITES.prova).cortado)
  const novo = papelDaEntrega(`Resumo: ${'r'.repeat(400)}\nProva: ${'p'.repeat(600)}`)
  assert.ok(!corteDaMesa(novo.resumo, LIMITES.resumo).cortado && !corteDaMesa(novo.prova, LIMITES.prova).cortado)
  // A prova cortada no meio de um bloco de código continua legível (a cerca aberta vai até o fim).
  const prova = trechosDaProva(corteDaMesa('ok\n```\n' + 'linha\n'.repeat(200), LIMITES.prova).texto)
  assert.equal(prova[1].tipo, 'codigo')
})

test('V2.4: o parecer separa o veredito (primeira linha) do detalhe; o antigo fica sem veredito', () => {
  assert.deepEqual(parecerNaMesa('Veredito: conferi a query e bateu 42 linhas; passa\n$ select count(*)\n42'),
    { veredito: 'conferi a query e bateu 42 linhas; passa', detalhe: '$ select count(*)\n42' })
  assert.deepEqual(parecerNaMesa('**Veredito:** passa, o PR #7 tem os testes verdes'), { veredito: 'passa, o PR #7 tem os testes verdes', detalhe: '' })
  assert.deepEqual(parecerNaMesa('  veredito: ok\n\n detalhe  '), { veredito: 'ok', detalhe: 'detalhe' })
  // Sem a linha (parecer de antes da V2.4) ou com o veredito vazio: tudo é detalhe.
  assert.deepEqual(parecerNaMesa('conferi tudo\nVeredito: passa'), { veredito: '', detalhe: 'conferi tudo\nVeredito: passa' })
  assert.deepEqual(parecerNaMesa('Veredito:\nconferi'), { veredito: '', detalhe: 'Veredito:\nconferi' })
  // Na lista (decididos por ela), o veredito; no antigo longo, o começo cortado no limite do veredito.
  assert.equal(parecerCurto('Veredito: passa\ndetalhe longo'), 'passa')
  const velho = parecerCurto('x'.repeat(2200))
  assert.equal(velho, 'x'.repeat(LIMITES.veredito) + '…')
  const d = decididosPorEla({ cards: [card(5)], notes: [{ ...nota(1, 'parecer_passa', 'Veredito: conferi e passa\n' + 'd'.repeat(2000)), card_id: 5 }], decididos_por_ela: [5] } as any)
  assert.equal(d[0].parecer, 'conferi e passa')
})

test('com o resumo do LLM, ele é a linha e o parecer inteiro vai ao detalhe; sem ele (falhou), vale o veredito', () => {
  const texto = 'Veredito: conferi o diff e o run 123; passa\ndetalhe técnico'
  assert.deepEqual(parecerParaOPatrick(texto, 'Os números da mesa agora batem; nada falta.'),
    { veredito: 'Os números da mesa agora batem; nada falta.', detalhe: texto })
  // Resumo ausente, null ou em branco (o LLM falhou ou ainda não voltou): igual ao parecerNaMesa de antes.
  for (const r of [undefined, null, '', '   ']) assert.deepEqual(parecerParaOPatrick(texto, r), parecerNaMesa(texto))
  assert.equal(parecerCurto(texto, 'Pronto para usar.'), 'Pronto para usar.')
  assert.equal(parecerCurto(texto, null), 'conferi o diff e o run 123; passa')
  const notas = [{ ...nota(1, 'parecer_passa', texto), card_id: 5, resumo: 'A mesa mostra o resumo leigo.' }]
  assert.equal(decididosPorEla({ cards: [card(5)], notes: notas, decididos_por_ela: [5] } as any)[0].parecer, 'A mesa mostra o resumo leigo.')
  const semResumo = [{ ...nota(1, 'parecer_passa', texto), card_id: 5, resumo: null }]
  assert.equal(decididosPorEla({ cards: [card(5)], notes: semResumo, decididos_por_ela: [5] } as any)[0].parecer, 'conferi o diff e o run 123; passa')
})

test('corte da mesa: não corta no meio de um link (o href não leva o "…" nem a URL quebrada)', () => {
  const url = 'https://console.cloud.google.com/logs/query;query='.padEnd(200, 'a')
  assert.equal(url.length, 200)
  const prova = 'x '.repeat(225) + url + ' fim'
  assert.equal(prova.indexOf('https'), 450)
  const c = corteDaMesa(prova, LIMITES.prova)
  assert.ok(c.cortado)
  const links = trechosDaProva(c.texto).flatMap((t) => (t.tipo === 'texto' ? t.partes : [])).filter((p) => p.link)
  assert.deepEqual(links, [], 'o link cortado não fica clicável')
  assert.ok(!c.texto.includes('https'), c.texto)
  // Texto sem espaço antes do link (uma URL só, longa): o "…" do corte não entra no href.
  const so = corteDaMesa('https://a.b/' + 'c'.repeat(700), LIMITES.prova)
  const l = trechosDaProva(so.texto).flatMap((t) => (t.tipo === 'texto' ? t.partes : [])).find((p) => p.link)
  assert.ok(l && !l.link!.includes('…'), JSON.stringify(l))
})

// Fatia 03 (ADR 008): com QA, o papel da mesa leva o parecer do QA (o id que o ✓ manda ao servidor).
test('pilha da mesa: o qa_passa e o qa_sem_ambiente entram com o parecer do QA; o qa_nao_passa não', () => {
  const itens = [
    { card: card(1, { risco: 'alto', risco_motivo: 'deploy' }), entrega: nota(10, 'entrega', 'Resumo: fiz\nProva: ok'), parecer: nota(12, 'qa_passa', 'testei'), travado: false },
    { card: card(2), entrega: nota(13, 'entrega', 'Resumo: fiz\nProva: ok'), parecer: nota(15, 'qa_sem_ambiente', 'sem ambiente'), travado: false },
    { card: card(3), entrega: nota(16, 'entrega', 'Resumo: fiz\nProva: ok'), parecer: nota(18, 'qa_nao_passa', 'falhou'), travado: false },
  ]
  assert.deepEqual(pilhaDaMesa(itens).map((x) => [x.id, x.parecer]), [[1, 12], [2, 15]])
  // A aprovação do QA conta como destino do card (aprovado no Chat depois dela não se confunde).
  assert.deepEqual(aprovadosNoChat([{ id: 1, card_id: 7, kind: 'aprovado_no_chat' }, { id: 2, card_id: 7, kind: 'qa_passa' }]), [])
})

// Revisão (ADR 008): o papel da mesa diz de quem é o parecer que mostra (o do QA quando há QA).
test('rótulo do parecer na mesa: do QA nos qa_*, da revisora no resto', () => {
  assert.equal(rotuloDoParecer('qa_passa'), 'Parecer do QA · passa')
  assert.equal(rotuloDoParecer('qa_sem_ambiente'), 'Parecer do QA · sem ambiente de teste')
  assert.equal(rotuloDoParecer('qa_nao_passa'), 'Parecer do QA · não passa')
  assert.equal(rotuloDoParecer('parecer_passa'), 'Parecer da revisora · passa')
  assert.equal(rotuloDoParecer('parecer_nao_passa'), 'Parecer da revisora · não passa')
})
