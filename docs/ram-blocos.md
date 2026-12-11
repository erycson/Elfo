# Arquivo em RAM: índice de segmentos

## Desenho

- O arquivo é um vetor de segmentos (`índice = offset / passo`). Posição vazia é buraco (zeros).
- Cada segmento é uma seção de paginação de `passo` bytes, só reservada (`SEC_RESERVE`), com uma view do loader. A memória é cobrada por commit, conforme o arquivo cresce.
- Crescer é commitar no segmento atual ou acrescentar um segmento. Nada é copiado.
- `mmap(MAP_SHARED)` reserva um placeholder do tamanho pedido e põe nele uma view de cada segmento, lado a lado. Os segmentos nunca mudam, então o ponteiro do convidado continua válido.
- Passo: `ELFO_CRESCE` = `kb:N`, `mb:N` ou `gb:N` (múltiplo de 64 KB; padrão `mb:8`).

## Medidas

Máquina de desenvolvimento, build release. "HEAD" é o commit anterior a esta mudança (seção única que dobra).

| Medida | HEAD | `kb:64` | `mb:8` | `gb:1` |
|---|---|---|---|---|
| Escrita de 64 MB em blocos de 4 KB | 43 ms | 31 ms | 21 ms | 21 ms |
| 64 MB com `mmap` aberto (`pwrite` de 64 KB) | falha | 24 ms | 21 ms | 21 ms |
| Commit com 2000 arquivos de 10 bytes | 19 MB | 18 MB | 78 MB | 8017 MB |

Com `mb:64`, os 2000 arquivos custam 510 MB.

**Passo grande não deixa mais rápido** (a partir de `mb:1` o tempo não muda) **e custa memória por arquivo:** o kernel cobra a estrutura da seção reservada inteira, cerca de passo/256 por arquivo (4 MB por arquivo com `gb:1`). Passo grande só compensa com poucos arquivos grandes.

## Diferenças em relação ao Linux

Testado: acesso além do fim do arquivo, a um trecho removido por `munmap` ou de escrita em mapa só de leitura derruba o processo, como a falha de memória no Linux. O loader não entrega `SIGBUS`/`SIGSEGV` a um tratador do convidado.

Do desenho (não há teste que dependa delas):

- Depois de encolher um arquivo mapeado, a área além do novo tamanho pode ser lida como zeros, em vez de `SIGBUS`.
- Num trecho removido por `munmap` que ainda estava além do fim do arquivo, o acesso volta a funcionar se o arquivo crescer até lá.
- A memória e o endereço de um trecho removido só são devolvidos quando o mapeamento inteiro sai.
- `mprotect` além do fim do arquivo cobra memória pela faixa.
- Limite de 4 milhões de segmentos por arquivo (32 TB com `mb:8`).

## Fora desta mudança

- `MAP_FIXED` compartilhado com escrita continua recusado.
- `mmap` de arquivo do disco continua limitado ao tamanho do arquivo no momento do mapeamento.
- `nanosleep` (syscall 35) não está implementada.
- Vários processos sobre o mesmo arquivo dependem dos degraus 9 e 11.
