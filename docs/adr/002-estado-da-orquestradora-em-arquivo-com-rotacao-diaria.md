# 002, Estado da orquestradora em arquivo, com troca diária de sessão

A orquestradora não é uma conversa infinita. O estado dela mora em `STATE.md` e `LESSONS.md`, que os hooks reinjetam toda vez que ela nasce, retoma ou compacta. Uma vez por dia, de madrugada e sem lote aberto, ela fecha a conversa e abre uma sessão nova a partir desses arquivos.

O motivo: no Claude Code, a sessão é um histórico em disco que fica cada vez mais caro de retomar, e a compactação perde o que estava só na conversa. Além disso, um prompt novo do Maestro só chega a uma sessão retomada depois de compactar. O custo é perder, a cada dia, o que não foi escrito no `STATE.md`.
