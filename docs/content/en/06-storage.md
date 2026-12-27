---
title: Storage
section: Concepts
---

# Storage

Elfo has two worlds of data: the guest's own file system (in RAM for a container) and the host disk (volumes and bind mounts). This page explains how each works and how they connect.

## Principles

- Guest memory is application memory. An in-RAM file and a `mmap` over it live in the loader's memory and disappear when the process ends. None of it goes to a host file, except the writable layer of a container, saved so that `stop` and `start` keep it.
- A write to a guest file that lives on disk writes to the real disk, with the behavior of a real file.
- Operations that map 1:1 to Windows go straight to Windows. Only what Windows lacks is simulated.

## Standalone mode

With `loader <program>`, the guest root is the program's folder, or the folder in `ELFO_ROOT`. Everything is on disk unless you ask otherwise with `ELFO_TMPFS`, a comma-separated list of guest path prefixes kept in RAM:

```powershell
$env:ELFO_TMPFS = "/tmp,/run"
elfo fixtures\alpine-dyn\busybox sh -c "echo x > /tmp/a"
```

A value of `/` puts everything in RAM. If `ELFO_TMPFS` is absent, everything is on disk.

## Container mode

In `elfo run <image>` the image's file system is loaded into the loader's memory. A container with a record (`run` with options, `create`, Compose) saves what it changes as a writable layer (`layer.tar` and `layer.changes`), so `stop` and `start` keep it; `rm` and `--rm` discard it. The short form `elfo run <image>` keeps nothing. Until then the changes take Windows page file space, not the memory of `-m`: a container can write files larger than its limit, as long as Windows has room for them (RAM plus page file). To share data or keep it after `rm`, mount a volume or a bind mount.

### Volumes

| Kind | Syntax | Host location |
| --- | --- | --- |
| Named volume | `name:/path` | `ELFO_HOME\volumes\<name>` |
| Bind mount | `D:\data:/path`, or long form `type: bind` | The given host folder |
| Anonymous volume | image `VOLUME`, or `-v /path` | `ELFO_HOME\volumes\<64-hex name>` |
| tmpfs | `tmpfs: /path`, `--tmpfs /path` | RAM only |

Rules:

- A named volume's name must not be empty, must not contain `/`, `\` or `:`, and must not start with a dot. In short syntax, a source with no slash or drive letter is a named volume; a drive letter such as `D:\data` is a path.
- An anonymous volume is an ordinary volume with a 64-hex name, listed by `volume ls`. It requires a named container. `rm` keeps it; `rm -v` or `--rm` removes it.
- An image `VOLUME` becomes an anonymous volume unless something is already mounted there.
- tmpfs mounts are directories in RAM, mode 1777 by default. The `size`, `mode`, `uid` and `gid` options are applied; the other mount flags change nothing. Their content is not part of the writable layer.
- Read-only mounts are enforced.
- The mounts show as on Docker in `/proc/mounts`, `/proc/self/mountinfo`, `df`, `statfs` and `st_dev`: the overlay root, `/proc`, `/dev`, `/sys`, the cgroup, `/dev/shm` with its size, the volumes and bind mounts, `/etc/hosts`, `/etc/hostname`, `/etc/resolv.conf` and each tmpfs (half of the memory when it has no `size`).

### Copy-up

When a named or anonymous volume (under `ELFO_HOME\volumes`) is empty, not read-only and has no cache, Elfo fills it with the image's content for that mount point, as Docker does. Bind mounts and read-only volumes are never touched.

Containers that run at the same time and mount the same volume or folder meet there as on Linux: FIFOs, Unix sockets (including `SO_PEERCRED` and descriptors passed with `SCM_RIGHTS`, an epoll with what it watches among them), `inotify` watches, and the mode and owner set with `chmod` and `chown`. An abstract socket name belongs to the network namespace, so only containers that share one reach it. `memfd`, `eventfd`, `timerfd`, `inotify` and POSIX message queue descriptors pass too: whoever receives one shares the same content, mapping, counter, watches or queue, even after the sender ends. A file of a container's own in-memory file system (a `tmpfs` or `/dev/shm` it does not share) passes too: from then on both containers have the same file, mappings and position included, while its name stays in the sender's. So do a file of an NFS volume and a sound device, also to a container that has neither. As on Linux, an epoll that several processes have, after `fork` or over `SCM_RIGHTS`, is one set: what one of them registers, changes, removes or takes as a one-shot counts for all.

What a program on Windows changes in a bind mount (an editor saving a file, `git checkout`, a build) raises `inotify` events in the containers that watch it, so file watchers and hot reload work: `IN_CREATE`, `IN_MODIFY`, `IN_CLOSE_WRITE`, `IN_ATTRIB`, `IN_DELETE`, `IN_MOVED_FROM` and `IN_MOVED_TO`. Windows does not say when a file is opened or closed, so for these changes `IN_OPEN` comes with the first write and `IN_CLOSE_WRITE` after the file has been quiet for 100 ms; a change of the times alone that leaves them equal is reported as a write. When a program on Windows puts another folder in the place of one that a container was using, the modes of the new one hold after a tenth of a second at the latest.

### Volume driver options

`docker volume create --opt` and Compose `driver_opts` take what the `local` driver of Docker takes:

| Options | Mount |
| --- | --- |
| `type=tmpfs`, `o=size=,mode=,uid=,gid=` | Memory, shared by the containers that mount the volume at the same time (the first fills it with what its image has there); gone when the last one stops |
| `type=none`, `o=bind`, `device=<folder>` | The folder of the host |
| `type=cifs`, `device=//server/share[/dir]`, `o=username=,password=,domain=,addr=,vers=,port=` | The Windows share, through the Windows SMB client; without `username`, the credentials of your session. A `port` other than 445 needs Windows 11 24H2 or Server 2025. Windows negotiates the newest dialect both sides have: a `vers` newer than the server's fails the mount |
| `type=nfs` or `nfs4`, `device=:/export`, `o=addr=,vers=,port=,mountport=,ro,soft,nolock` | The export of the server, through Elfo's own NFS client (no Windows feature or administrator needed) |

An option the driver does not know is refused at creation.

#### NFS

Elfo speaks NFSv3 (with the mount protocol and, for locks, NLM) and NFSv4.0, 4.1 and 4.2, over TCP (NFSv3 also over UDP, `proto=udp`) and over IPv4 or IPv6 (`addr=fd00::1`, `proto=tcp6`), with `AUTH_SYS`; without `vers` it tries version 4 first and then 3. A mount is `hard` unless `soft` is given. The guest sees the server's files as they are at each lookup, listing and read, so what other clients change shows at once; an empty export receives the image's files of the mount point (unless `nocopy`); a file removed while open is kept under a `.nfs…` name until its last close; `fcntl` and `flock` locks are also taken on the server. What a program writes through a shared mapping reaches the server at `msync`, `munmap`, `close` and exit, and every 5 seconds. When the server restarts, the locks held are taken back during its grace period (`CLAIM_PREVIOUS` and reclaim locks in version 4, NLM reclaim in version 3, noticed by the changed write verifier). With version 4, a server that names owners instead of numbering them (`root@domain`) has `root` shown as 0; other names, which the client has no table for, show as 65534. As on Linux, version 4 over UDP is refused.

##### Kerberos

With `o=sec=krb5`, `krb5i` (messages signed) or `krb5p` (messages encrypted), requests use `RPCSEC_GSS`; a list such as `sec=krb5p:krb5i` takes the first. Elfo has its own Kerberos client, so the computer does not need to be in a domain, and reads from `ELFO_HOME` (default `%USERPROFILE%\.elfo`) the files a Linux host that runs Docker keeps in `/etc` and `/tmp`:

| File | What it is |
|---|---|
| `krb5.conf` | `default_realm`, the `kdc` of each realm (without one, the realm's `_kerberos._tcp` records in DNS), `[domain_realm]`, `permitted_enctypes` and `dns_lookup_kdc` |
| `krb5.keytab` | The keys of the machine, which requests of `root` use: the principal `NAME$`, `root/…`, `nfs/…` or `host/…`, as `rpc.gssd` picks it |
| `krb5cc_<uid>` | A credential cache (`kinit -c`) for the requests of the user `<uid>`; a user without one is denied access |

The server's principal is `nfs/<name>`, where the name is that of `device` when it is a domain name (`device=nfs.example.com:/export`), else the one DNS has for the address. The enctypes are `aes256-cts-hmac-sha1-96`, `aes128-cts-hmac-sha1-96`, `aes256-cts-hmac-sha384-192`, `aes128-cts-hmac-sha256-128`, `camellia256-cts-cmac` and `camellia128-cts-cmac`. A KDC that refers the client to another realm is followed, and so are the intermediate realms of a cross-realm trust.

The machine can also prove who it is with a certificate (PKINIT), as the Kerberos library of `rpc.gssd` does: `pkinit_identities` (`FILE:certificate,key` or `DIR:folder`, in PEM, or `PKCS12:file`, with an RSA or ECDSA key; a PKCS#12 file is opened with an empty password, as there is no one to ask) and `pkinit_anchors`, in `[libdefaults]` or in the realm, with `pkinit_kdc_hostname` and `pkinit_dh_min_bits` when needed; relative paths are in `ELFO_HOME`. It is used when the KDC offers it; the principal still comes from `krb5.keytab`.

## MAP_SHARED and write-back

A writable `MAP_SHARED` mapping of a disk file is written back to the file on `munmap`, `msync` and process exit. Private mappings never write back.

## RAM files

Files in `ELFO_TMPFS` and the container's own file system are RAM files. A RAM file is a list of segments. Each segment is a paging section of `step` bytes, reserved up front with `SEC_RESERVE` and committed as the file grows. Segments never move, so a shared mapping places one view per segment.

A file that comes from the image is not copied into these segments: it is read from the mapped image until something changes it.

`ELFO_GROWS` sets the segment size:

| Value | Meaning |
| --- | --- |
| `kb:N`, `mb:N`, `gb:N` | Segment size, rounded up to a multiple of 64 KB |
| unset | `mb:2` |

An invalid value prints `[loader] ELFO_GROWS invalid (<value>); using mb:2`.

How memory is returned:

- Unlinking a file and closing its last descriptor or mapping closes its sections.
- `ftruncate` that shrinks drops whole segments.
- `fallocate` with `PUNCH_HOLE` drops whole segments.
- `madvise(DONTNEED)` returns pages; `MADV_FREE` and `MADV_REMOVE` map to `MEM_RESET` and a hole punch.

In a measurement recorded in the project notes, the working set dropped from 262 MB to 6 MB after file operations on 256 MB. The kernel charges about `step/256` per file (8 KB with `mb:2`). A file may have up to 4 million segments (8 TB with `mb:2`). The default of `mb:2` was the smallest step within 10% of the best result in those measurements; repeatedly mapping very large files gains from a larger step.

RAM file state lives in memory shared by the process tree and is inherited by `fork` at the same address, so the processes of one container see the same RAM files. The sections that hold the content belong to one process per container, which has no thread and never runs; the others take them when they open a file.

!!! note "Upgrading with containers running"
    Containers started by versions of Elfo that keep different structures in memory do not share IPC or `tmpfs` volumes, and their Unix sockets do not meet: to one, nobody listens at the path or at the abstract name of the other (`ECONNREFUSED`), so no descriptors pass with `SCM_RIGHTS` either. File locks on the disk, published ports and the addresses of the networks are shared by all versions since 0.2.3. A `tmpfs` volume that a running container of another version mounts is refused with a message, instead of appearing empty. Restart the older containers after the update; see [Containers](08-containers.md#containers-of-another-version).

## The cache extension

The `cache` key is an Elfo extension for bind mounts. It adds a write-back cache in front of a host folder, so many small writes reach the disk in batches. It is accepted only in the long volume syntax:

```yaml
services:
  app:
    image: app.tar
    volumes:
      - type: bind
        source: D:\data
        target: /data
        cache: 8MB
```

| Form | Meaning |
| --- | --- |
| `cache: direct` | No caching |
| `cache: 8MB` (or `1gb`, etc.) | Cache of that size, log on disk |
| `cache: {size: 8MB, storage: file, path: ...}` | Map form. `size` is required. `storage` is `file` or `ram`. `path` overrides the log location. Unknown keys are an error. |

How it behaves:

- The write-back log is `<volume>\.elfo\cache.bin` by default (magic `ELFOCAC1`) and is hidden from directory listings.
- A write is acknowledged once it is logged. Data drains to the file in coalesced batches when idle (200 ms), when a record is older than 1 s, when the cache is full, on `fsync` and at exit.
- Log capacity is `max(size * 2, 256 KB)`.
- If the loader dies, the next mount replays the valid records and prints a warning.
- With `storage: ram` the log lives in memory, so there is no recovery after a crash.
- Mapping a file with `mmap` turns the cache off for that file, in every process of the container. Hard links and passing descriptors with `SCM_RIGHTS` write everything out and turn the cache off.
- Processes see each other's writes, as on Linux. One process at a time holds pending data; another one that is about to read the volume asks it to write first. `fork` writes everything out, and the next process that writes takes the turn. While several processes keep using the volume at once, they write directly.
- A process killed or stopped by a signal loses nothing that it wrote. Only the death of the whole container leaves data for recovery.

!!! note "Not power-loss protection"
    The log makes recovery possible after the loader dies. It does not protect against power loss.

### Naming layer

On a cached volume, a file created by `open(O_CREAT)` is born only in RAM. It reaches the disk after 1 s, when the cache fills, on `fsync`, `mmap`, at exit, or on a path-based operation. A temporary file that is deleted first never touches NTFS.

## ELFO_HOME layout

`ELFO_HOME` defaults to `%USERPROFILE%\.elfo`.

| Path | Content |
| --- | --- |
| `images\<name:tag>.tar` | Stored images. Characters unsafe in file names are written as `+`. Next to each tar: `.name` and `.meta` (cached ID and size). `<name:tag>.flat` is the unpacked copy made when the image is run. |
| `volumes\<name>` | Named volume data |
| `meta\volumes\<name>.json`, `meta\networks\<name>.json` | Volume and network metadata |
| `containers\<name>\` | `spec`, `state`, `log` (and `log.times`), `compose.json`, `layer.tar` and `layer.changes` (the writable layer), `anon-volumes` (the list of its anonymous volumes) |
| `layers\` | what running containers have written and is not yet in their records (outside the AppContainer, where it is in the container's own temporary folder) |
| `run\<pid>` | Registry of running containers |
| `projects\<project>\...` | Files that Compose materializes for configs and secrets given as `content` or `environment` |
| `events.jsonl` | Event log |
| `auth.json` | Registry credentials |
| `tmp\` | Scratch space for builds |
