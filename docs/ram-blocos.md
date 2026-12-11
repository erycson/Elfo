# Arquivo em RAM: índice de segmentos

## Desenho

- O arquivo é um vetor de segmentos (`índice = offset / passo`). Posição vazia é buraco (zeros).
- Cada segmento é uma seção de paginação de `passo` bytes, só reservada (`SEC_RESERVE`), com uma view do loader. A memória é cobrada por commit, conforme o arquivo cresce.
- Crescer é commitar no segmento atual ou acrescentar um segmento. Nada é copiado.
- `mmap(MAP_SHARED)` reserva um placeholder do tamanho pedido e põe nele uma view de cada segmento, lado a lado. Os segmentos nunca mudam, então o ponteiro do convidado continua válido.
- Passo: `ELFO_CRESCE` = `kb:N`, `mb:N` ou `gb:N` (múltiplo de 64 KB; padrão `mb:2`).

## Devolução de memória

O commit de uma seção só volta quando ela é fechada, então a unidade de devolução é o segmento.

| O convidado faz | O loader faz |
|---|---|
| `unlink` + último `close`/`munmap` | fecha as seções |
| `munmap` com o arquivo ainda existindo | mantém os dados, como o tmpfs |
| `ftruncate` que encolhe | solta os segmentos além do fim, mesmo mapeados; o do corte é refeito só com o começo (cópia de até um passo) |
| arquivo volta a crescer | segmento novo no mesmo endereço, com o `mprotect`/`munmap` já pedido |
| `fallocate(PUNCH_HOLE)` | solta segmentos inteiros; nas bordas, zera e marca `MEM_RESET` |
| `madvise(DONTNEED)` em anônimo ou heap | devolve as páginas; a próxima leitura vê zeros |
| `madvise(FREE)` / `madvise(REMOVE)` | `MEM_RESET` / fura o arquivo em RAM |

Medido com arquivos e blocos de 256 MB: depois de cada uma dessas operações o working set do loader volta de 262 MB para 6 MB.

## Escolha do passo padrão

Build release, mediana de 5 rodadas (`mb:8` era o padrão anterior). Tempos em ms.

| Cenário | `kb:64` | `kb:256` | `mb:1` | `mb:2` | `mb:4` | `mb:8` | `mb:16` | `mb:64` |
|---|---|---|---|---|---|---|---|---|
| 2000 arquivos de 10 bytes | 22 | 24 | 27 | 28 | 28 | 27 | 28 | 29 |
| 500 arquivos de 300 KB | 57 | 54 | 53 | 55 | 54 | 54 | 53 | 53 |
| escrita de 256 MB em 4 KB | 182 | 153 | 147 | 147 | 144 | 144 | 142 | 144 |
| 64 MB escritos com `mmap` aberto | 158 | 74 | 54 | 48 | 46 | 45 | 44 | 44 |
| `ftruncate` + escrita pelo mapa, 128 MB | 40 | 32 | 30 | 29 | 30 | 29 | 29 | 29 |
| 200 ciclos de 3 MB e corte a 100 KB | 257 | 238 | 227 | 229 | 226 | 223 | 225 | 223 |
| 50 `mmap`/`munmap` de 256 MB | 754 | 177 | 45 | 23 | 12 | 6 | 4 | 1 |
| 2 milhões de leituras aleatórias no mapa | 65 | 60 | 58 | 56 | 55 | 55 | 54 | 54 |

O kernel cobra a estrutura de cada seção reservada, cerca de passo/256 por arquivo: 8 KB com `mb:2`, 32 KB com `mb:8`, 4 MB com `gb:1`.

**Padrão `mb:2`:** o menor passo em que a escrita e o crescimento ficam a até 10% do melhor. Só mapear um arquivo grande repetidamente ainda ganha com passo maior (uma view por segmento: 0,46 ms por `mmap` de 256 MB, contra 0,12 ms com `mb:8`); quem fizer isso pode subir o `ELFO_CRESCE`.

## Diferenças em relação ao Linux

Acesso além do fim do arquivo, a um trecho removido por `munmap` ou escrita em mapa só de leitura derruba o processo, como a falha de memória no Linux. O loader não entrega `SIGBUS`/`SIGSEGV` a um tratador do convidado.

- Depois de um corte, até 64 KB além do fim podem ser lidos como zeros em vez de `SIGBUS` (o commit é feito em grãos de 64 KB).
- A memória e o endereço de um trecho removido por `munmap` só são devolvidos quando o mapeamento inteiro sai.
- `madvise(DONTNEED)` em cópia privada de arquivo não faz nada (o Linux releria o arquivo).
- `fallocate(PUNCH_HOLE)` em arquivo do disco devolve `EOPNOTSUPP`.
- Limite de 4 milhões de segmentos por arquivo (8 TB com `mb:2`).

## Fora desta mudança

- `MAP_FIXED` compartilhado com escrita continua recusado.
- `mmap` de arquivo do disco continua limitado ao tamanho do arquivo no momento do mapeamento.
- `nanosleep` (syscall 35) não está implementada.
- Vários processos sobre o mesmo arquivo dependem dos degraus 9 e 11.
