# In-RAM file: segment index

## Design

- The file is a vector of segments (`index = offset / step`). An empty slot is a hole (zeros).
- Each segment is a paging section of `step` bytes, only reserved (`SEC_RESERVE`), with one loader view. Memory is charged by commit as the file grows.
- Growing means committing in the current segment or appending a segment. Nothing is copied.
- `mmap(MAP_SHARED)` reserves a placeholder of the requested size and places one view of each segment in it, side by side. Segments never move, so the guest pointer stays valid.
- Step: `ELFO_CRESCE` = `kb:N`, `mb:N` or `gb:N` (multiple of 64 KB; default `mb:2`).

## Giving memory back

A section's commit is only returned when it is closed, so the unit of release is the segment.

| The guest does | The loader does |
|---|---|
| `unlink` + last `close`/`munmap` | closes the sections |
| `munmap` while the file still exists | keeps the data, like tmpfs |
| `ftruncate` that shrinks | drops the segments past the end, even if mapped; the cut segment is rebuilt with only its beginning (a copy of up to one step) |
| file grows again | new segment at the same address, with the `mprotect`/`munmap` already requested |
| `fallocate(PUNCH_HOLE)` | drops whole segments; at the edges, zeroes and marks `MEM_RESET` |
| `madvise(DONTNEED)` on anonymous memory or heap | returns the pages; the next read sees zeros |
| `madvise(FREE)` / `madvise(REMOVE)` | `MEM_RESET` / punches a hole in the in-RAM file |

Measured with 256 MB files and blocks: after each of these operations the loader's working set drops from 262 MB back to 6 MB.

## Choosing the default step

Release build, median of 5 runs (`mb:8` was the previous default). Times in ms.

| Scenario | `kb:64` | `kb:256` | `mb:1` | `mb:2` | `mb:4` | `mb:8` | `mb:16` | `mb:64` |
|---|---|---|---|---|---|---|---|---|
| 2000 files of 10 bytes | 22 | 24 | 27 | 28 | 28 | 27 | 28 | 29 |
| 500 files of 300 KB | 57 | 54 | 53 | 55 | 54 | 54 | 53 | 53 |
| 256 MB written in 4 KB chunks | 182 | 153 | 147 | 147 | 144 | 144 | 142 | 144 |
| 64 MB written with `mmap` open | 158 | 74 | 54 | 48 | 46 | 45 | 44 | 44 |
| `ftruncate` + write through the map, 128 MB | 40 | 32 | 30 | 29 | 30 | 29 | 29 | 29 |
| 200 cycles of 3 MB and a cut at 100 KB | 257 | 238 | 227 | 229 | 226 | 223 | 225 | 223 |
| 50 `mmap`/`munmap` of 256 MB | 754 | 177 | 45 | 23 | 12 | 6 | 4 | 1 |
| 2 million random reads through the map | 65 | 60 | 58 | 56 | 55 | 55 | 54 | 54 |

The kernel charges for the structure of each reserved section, about step/256 per file: 8 KB with `mb:2`, 32 KB with `mb:8`, 4 MB with `gb:1`.

**Default `mb:2`:** the smallest step at which writing and growing stay within 10% of the best. Only repeatedly mapping a large file still gains from a larger step (one view per segment: 0.46 ms per 256 MB `mmap`, against 0.12 ms with `mb:8`); anyone doing that can raise `ELFO_CRESCE`.

## Differences from Linux

Access past the end of the file, to a range removed by `munmap`, or a write to a read-only mapping kills the process, like a memory fault on Linux. The loader does not deliver `SIGBUS`/`SIGSEGV` to a guest handler.

- `munmap` of part of the mapping releases the address page by page; the data stays in the file, like tmpfs.
- Limit of 4 million segments per file (8 TB with `mb:2`).

## Out of scope for this change

- Several processes over the same file depend on steps 9 and 11.
