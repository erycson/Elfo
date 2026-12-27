# Changelog

All notable changes to this project are written here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- A foreground `run` is a client of its container also without `-t`: others attach to it and pass input, and the container
  goes on when the client is gone. Only with `-i` does the container get the input of the command. With a restart policy
  `run` ends with the first run of the program, as in Docker.
- With `ELFO_SANDBOX=0` and `ELFO_SANDBOX=1`, `attach`, `run -it`, `start -ai` and the API work as in the sandbox: the input
  is passed on, and the log tells the streams and the times apart.
- A container started with `run -it` or `start -ai` goes on when its client is gone, as with Docker: its terminal belongs
  to the launcher, and not to the window. Closing the window sends the `SIGHUP` that `run` passes on to the first process, and
  not to every process of the terminal.
- The development page no longer asks for a green run on GitHub before a tag: the suite runs on the machine of who releases, and a tag builds the release.
- The threads of one process no longer wait for each other to open, read, write, look up and close files: only
  the table of descriptors is locked, not the way to the disk. 8 threads reading the files of a named volume went
  from 3,960 files per second to 18,361, and 16 from 4,008 to 20,589.
- Finding a file in a container's memory asks for the lock of all its processes once per path, and no longer
  once or twice per folder. 8 threads that open, read and close the files of the root went from 21,407 to
  74,967 files per second, and 16 processes of a user that is not root from 28,445 to 49,039.
- A user that is not root opens the files of a named volume without asking Windows again about each folder on the
  way: a folder it went through is looked at again only after a mode or an owner was given or a folder renamed. An
  open went from 204 us to 135, and 16 processes from 10,919 files per second to 32,191.
- The same in a bind mount, and for a name in a folder that is not there: asking each folder on the way whether the user
  may search it cost a user that is not root more than the call itself. A `stat` in a bind mount went from 51 us to 19, of
  a name that is not there from 67 to 25, and in a missing folder of a named volume from 153 to 52. What a guest does to a
  folder is seen by the next call; when a program of Windows puts another folder in the place of one the user was going
  through, the modes of the new one hold after a tenth of a second at the latest. A file that is
  made, or given a mode, no longer makes every user look at the folders again.
- A call that is given a buffer no longer waits for another thread of the program that is mapping
  a file, when the buffer can already be used. With four threads that map files of a volume beside
  four that read them, the readers went from 8,400 to 12,500 files per second, and `fstat` beside
  seven other mapping threads from 170 us to 8.
- A file of the image goes on being read from the image after a program maps it without writing to it, and what
  a program writes in memory is opened before the lock all the processes of the container share, which who waits
  for no longer sleeps at once. 16 processes that open, read and close files mapped before went from 16,542
  files per second to 86,503, files they wrote from 16,574 to 40,241, and writing files anew from 7,943 to 13,703.
- Only the files somebody watches with inotify pay for it. While a program watched 2,000 folders, every open, read
  and close in all the containers looked through them one by one: an open in memory went from 48 us to 5, a
  read from 45 to 3, a close from 42 to under 1, and a new file from 250 to 85.
- A volume that a program no longer watches is no longer followed: Windows went on telling of each change to it for
  as long as the program lived, and a new file there took 876 us instead of 326 after a single watch had come and gone.
- Two versions of Elfo that run at the same time are told apart by the structures they keep in shared
  memory, worked out when Elfo is compiled, and no longer by a number raised by hand: one that was
  forgotten made two builds write over each other. What every version shares (file locks, ports,
  addresses) keeps the format of 0.2.4, and a change to it fails the build.
- A new file in a bind mount or in a named volume costs the same however many were made there before, and a container that
  mounts folders with a long past starts without holding up the others: part of the table of modes and owners was moved
  with each file, under a lock of all the containers. Beside 700,000 records of old files a new one took 1.57 ms, and
  now 0.28.
- The processes of a container fork at the same time: only what the child is listed in is changed under the
  lock they share, and no longer the clone made. 8 processes that fork at once went from 265 forks per second to 893,
  and 16 from 252 to 1,149.
- A name that is not there costs what it did in 0.2.4 again: Elfo looks for what a process killed in the middle of a rename
  left once per folder, and no longer for each name. A `stat` of one in a named volume went from 47 us to 32, in a folder
  that is not there either from 102 to 61, and a process that reads the files of a volume from 3,864 files per second to 4,148.

### Added

- `compose run` passes its input to the container (`--interactive=false` does not), gives it a terminal when the output
  goes to one, and passes the signals on.
- `attach` takes input, as in Docker: it passes the keys to a container created with `-i`, with the terminal in raw mode,
  and has `--no-stdin`, `--sig-proxy` and `--detach-keys`. The API has the same, for several clients at once, with
  standard error apart, `StdinOnce` and the websocket (`/containers/{id}/attach/ws`).
- `ctrl-p,ctrl-q`, or the keys of `--detach-keys`, leave the container or the command running in `run -it`, `start -ai`,
  `attach` and `exec -it`.
- `personality`, and `/proc/<pid>/personality`: it answered `ENOSYS`, which debuggers warn about. After `ADDR_NO_RANDOMIZE` the next program is at the same addresses in every run.
- `ptrace`: `PTRACE_TRACEME`, `ATTACH`, `SEIZE`, `INTERRUPT`, `LISTEN`, `CONT`, `DETACH`, `KILL`, `GETSIGINFO` and `SETSIGINFO`; `wait4` and `waitid` tell the tracer of the stops, also of a process that is not its child.
- `ptrace`: the registers and the memory of a stopped thread (`PEEKTEXT`, `POKETEXT`, `PEEKUSER`, `POKEUSER`, `GETREGS`, `GETFPREGS`, `GETREGSET` and the ones that write), and `/proc/<pid>/mem`. The tracer sees the code as the program has it.
- `ptrace`: `PTRACE_SYSCALL`, `SYSEMU`, `GET_SYSCALL_INFO` and `PTRACE_O_TRACESYSGOOD`: a thread stops at the start and at the end of its system calls, and its tracer may change the call and its result.
- `ptrace`: `PTRACE_SINGLESTEP`, breakpoints written in the code, and the debug registers, for hardware breakpoints and watchpoints.
- `ptrace`: the events of `PTRACE_SETOPTIONS` (`fork`, `vfork`, `clone`, `execve`, exit), and threads and children that are traced from birth.
- `ptrace`: `nanosleep`, `clock_nanosleep`, `poll`, `futex` and the other waits that a tracer cuts go on until their end, through `restart_syscall` as on Linux.
- `/proc/thread-self`, and `VmLck` and `VmPTE` in `/proc/<pid>/status`.
- `mlock`, `mlock2`, `mlockall` and `MAP_LOCKED` keep what they lock: it is in `VmLck` and in `Locked` and
  `VmFlags` of `smaps`, and they answer `EPERM`, `ENOMEM`, `EAGAIN` and `EINVAL` as Linux does.
- `RLIMIT_SIGPENDING` holds the signals queued, with the default Linux derives from the memory and `EAGAIN` past it; `kernel.threads-max` follows the memory too.
- `sched_rr_get_interval`; `sched_setaffinity` and `sched_getaffinity` on another process, and `setpriority` and `getpriority` by process group and by user, as Linux answers them.
- `SCHED_DEADLINE` through `sched_setattr`, with the admission errors of Linux; on Windows the thread runs at the priority of the real-time ones.

### Fixed

- `memory.current`, `memory.peak`, `memory.stat` and `stats` no longer count the code of Elfo and the libraries of Windows,
  8 to 9 MB for a container, which are in memory once for all of them. A small container shows 2 to 7 MB instead of 10 to
  15.
- `Cpus_allowed` in `/proc/<pid>/status` has a digit for each four processors of the machine, with a comma every 32, as in
  Linux. It had only those up to the last processor allowed.
- With `ELFO_SANDBOX=0` the other processes of a container end with its first one also when that is killed from outside,
  as in Docker and in the other modes. They went on, beside those of the next run, until they ended by themselves.
- `inspect` and the API tell in `RestartCount` how many times the restart policy started the container again since it was
  last started by hand. It was always 0.
- A container whose loader is killed from outside (`taskkill`, the Task Manager) ends with 137 and `OOMKilled` false, as
  in Docker after a `SIGKILL`: in `ps`, `inspect`, `wait`, the `die` event, the API and the status of a foreground `run`.
  It ended with 1, the code that Windows leaves, and one killed with the code 0 was no failure for `--restart
  on-failure`. With `ELFO_SANDBOX=0` its `die` event was missing.
- `inspect` no longer says `OOMKilled` of a container that a restart policy started again after the OOM killer ended it.
- What a container just wrote is kept when its loader is killed by force also where the processors are limited: with
  `--cpuset-cpus`, and with `ELFO_SANDBOX=0` when Elfo is started right inside a Job with an affinity limit, as by the
  runner of a CI or a service manager. Windows refused the process that keeps the files there.
- A command run by `exec`, a health check or a hook hung for ever, now and then, when it started while the first process
  was replacing its program (`execve`, as a shell does with its last command): a `poststart` hook then failed the start
  with "hook ran past specified timeout". It waits for the new program to be in place.
- With `ELFO_SANDBOX=1` the hooks of a CDI device that run on Windows failed every start, with an empty message.
- A foreground `run` of a container that could not start (a program that is not there, a hook that failed) said so only
  10 seconds later. It does at once.
- With `ELFO_SANDBOX=0`, a container with `--pid container:` or `--pid host` that looked right after its start did not
  see the processes of the others.
- `State.Pid` of `inspect` and of the API is the process that runs the first program of the container, as in Docker, and
  no longer its launcher: ending that one by force lost what the container had just written. It is 0 between two runs of
  a restart policy. With a policy, `stats` counted the tasks of the wrong process and the memory of the launcher with that
  of the container.
- The position of an open folder and of a file of `/proc` belongs to the open file description, as in Linux: a duplicate
  (`dup`), the child of a `fork` and a process that is sent the descriptor go on from where the other was. Each had its
  own, so a folder that a shell and its child read together came out twice.
- Root without `CAP_DAC_OVERRIDE` (`--cap-drop DAC_OVERRIDE`, `--cap-drop ALL`, or a program that lets go of it) obeys the
  permissions of files and folders, as in Docker: it went on reading and writing the files of others. With
  `CAP_DAC_READ_SEARCH` it reads all of them. `chown` takes `CAP_CHOWN`, and `chmod` and the times of a file of another
  user take `CAP_FOWNER`, as does removing one from a folder like `/tmp`: they went by `CAP_DAC_OVERRIDE`. A file that root
  makes in a volume with another group (`-u 0:1000`) has that group, and no longer 0.
- `pause` and `stats` no longer take in a program of Windows that is not of the container: one whose parent had ended,
  when Windows gave the number of that parent to a process of the container. `pause` stopped it.
- Reading the `/proc` or the memory of a process that was just killed no longer waits for Windows to take it down, which
  took more than a second with the processors busy.
- An `exec` whose command ends the container answers with the code of the command and all of its output, not with 137 now
  and then: a process that has begun to end keeps its code when the end of the first process kills the others, as on
  Linux, and the answer stays until whoever asked has read it. So do `cp` and the execs of the Engine API.
- `stat`, `access`, `readlink`, `chdir`, `exec`, `connect` and the rest of the calls that name a file give `EACCES` to a
  user other than root below a folder that they may not search, as `open` did, also on the way to a link or a `..`. A path
  that starts at the current folder or at a descriptor asks nothing of the folders above it: `open` did. `truncate`
  needs the permission to write the file.
- Processes that share an open file on disk, by a `fork` or a descriptor sent in a message, share its position as on
  Linux: a `pread` or `pwrite` of one made a `read`, `write` or `lseek` of another take the wrong place, and lose data. A
  `readv` or `writev` too large for one buffer takes its part of the file whole, in memory too.
- Several processes or threads that read one `SOCK_SEQPACKET` socket at once each get whole messages: one took the size
  and another what followed it. A message looked at with `MSG_PEEK` stays where all of them find it.
- A loader killed by force (Task Manager, a crash) lost what its container had written since it was last started:
  the launcher above it, which holds the files in memory with it, now writes the layer. If the launcher is killed
  too, what was saved while the container ran is kept. `inspect` showed such a container as `created`.
- Files of the writable layer (`elfo-layer-*`) stayed in `%TEMP%` for ever. Without the AppContainer they are now in
  `ELFO_HOME\layers`, where a temporary file cleaner does not take them; they go with their run, and every start
  removes the ones nothing can still want, also those older builds left in `%TEMP%` (there only the ones of a
  process that no longer exists, older than the last start of the machine or than a day, that no registry names).
- `bind` of a port with a connection in `TIME_WAIT` is refused with `EADDRINUSE` unless both have `SO_REUSEADDR` (or
  `SO_REUSEPORT`), and an accepted socket inherits these options from its listener, as on Linux.
- With `ELFO_SANDBOX=0`, what a container had written was lost when it was started again by `restart`,
  `stop` and `start` or `kill` and `start`, unless it had run for some seconds: it is saved as the container ends,
  as in the AppContainer. Since 0.1.0.
- A new container could lose its files, or get those of an old one, when Windows gave it the process id of an earlier
  one: what that one left behind is removed.
- Of two TCP sockets bound to one port with `SO_REUSEADDR`, connections reach the one that listens, also when it is
  not the last one bound.
- The errors that Docker's daemon gives are written as Docker's client writes them, `Error response from daemon: ...`, and no
  longer with `[loader]` before them, and those of the client itself, as of `attach` to a paused container, have nothing
  before them. `rm` of a running container, `kill` of a stopped one, `rename`, and a name that is taken have Docker's texts.
- `run` and `create` refuse `--rm` with a restart policy, and `--no-healthcheck` with `--health-*`, with Docker's messages,
  and the API refuses `AutoRemove` with a restart policy. A `run` that is refused before it makes its container ends with
  125, as in Docker, and no longer with 1, and so does a `create` with options that make no sense.
- Where Windows has little memory left to give, a thread that went more than 128 KB down its stack ended the program
  with a segmentation fault: a program with 300 MB under a Job of 2 GB was enough. The stack now grows as it is used, to
  its end. Memory asked for in pieces under 1 MB is promised as on Linux, and no longer `ENOMEM`: it is the OOM killer that
  answers when it is touched.
- A port is taken where Linux says so: `127.0.0.1:P` could be bound beside `0.0.0.0:P` in one container, which now
  gives `EADDRINUSE`, and sockets that share a port with `SO_REUSEPORT`, of the same user, or UDP sockets with
  `SO_REUSEADDR`, share it in one container and across the containers of one network.
- A container on an internal network publishes no ports. In the AppContainer, which is the default, what the networks
  say of published ports was not applied at all: internal networks, `com.docker.network.bridge.host_binding_ipv4`
  and macvlan and ipvlan.
- A container that joined the network of another and was left without it lets go of the published ports it listened
  on, so the other serves them when started again.
- `compose run -d --rm` removes the container when it ends.
- A start that logs to a server connects to it once. It connected first only to see whether the server was there.
- A `poststart` hook runs to its end when the program of the container is over before it. It was killed, and the start
  was said to have failed.
- `logs` writes to standard error what the container wrote there, and the API marks it as such in `logs` and in the log
  that `attach` sends first (`logs=1`), and gives only the stream that was asked for. All of it was standard output.
- `run --sig-proxy=false` and `start -a` of a container with a terminal follow Docker's rules for signals, and an `exec`
  whose client is gone goes on.
- `run` and `create` take their short options joined in any order: `-di` was refused, `-dit` lost the terminal and the
  input, and `-itv /a:/b` and `-w=/x` were not understood.
- Programs no longer die where Windows gives no more memory: inside a Job with a limit of commit (a service, a
  build agent) or on a machine short of it. Only the innermost Job was looked at, and the stacks of
  threads took all their size at once, so that a program with a thousand threads left nothing for the loader, which
  ended with a stack overflow or an abort. Now the limit around the container applies as the one of a parent cgroup: the
  stacks take what is touched, a refusal is `ENOMEM` or `EAGAIN`, or the OOM killer makes room, and the loader keeps a
  reserve for itself.
- A thread that a program may not make (`EAGAIN` for the limit of processes of its user) no longer takes a
  place among the threads and the `--pids-limit` of the container for good.
- `run`, `create` and the Engine API accept `--network container:x` (`--net`, `HostConfig.NetworkMode`), which only
  Compose's `network_mode` accepted: the container joins the network of `x`, which has to be running, `inspect`
  shows `container:<id>`, and the options Docker refuses with it are refused with its messages. A program of the
  joined container is reached on the ports that `x` publishes.
- Containers of one network namespace (also with Compose's `network_mode`) have the same `/etc/hosts`,
  `/etc/hostname` and `/etc/resolv.conf`, a port that one listens on is taken in the others (`EADDRINUSE`), and one
  whose target stopped or started again keeps only its loopback until it is started again, as with Docker.
- `exec` and the health check no longer lose their output when the first process of the container has closed its
  standard input, as `nc -lk -e` does, and no longer receive the other files it has open.
- A file mounted by itself in memory shared between containers is refused to `rm` with `EBUSY`, not `EISDIR`.
- A process born while another was sending a descriptor (`SCM_RIGHTS`) to a socket of both can receive it. One born
  after the descriptor was packed and before the message went out got the number of a file that was not there.
- `stats` and the stats of the API count the `PIDS` of a container in the sandbox, the default: they
  were always 0.
- A program that connects to a Unix socket of a container of another version of Elfo, in a volume or by an
  abstract name, finds nobody listening. It told the other where to look in a memory they do not share, and
  what listens in a container of 0.2.4 died of it.
- A container that another version of Elfo started is told, and not answered for with nothing: `top`,
  the `PIDS` of `stats` (`--`), `--ipc container:` and a `tmpfs` volume that it has in memory say to
  restart it, and `--pid host` and `--ipc host` name the ones they leave out. `stop`, `kill`, `rm`,
  `pause`, `exec`, `logs` and the others work on it.
- `volume rm` and `volume prune -a` leave alone the volumes that a container mounts by name
  (`-v data:/data`): only those given as a folder of the store were seen as in use.
- What a program does to files in a bind mount is told once to `inotify`. On a busy machine the notice
  of Windows could come before the program was done, and pass for a change made on Windows. A file
  made and renamed or removed at once no longer appears to move back to its first name.
- `top` shows the command lines of the programs, as `docker top` does, and not the names of Windows
  processes. It takes the options of `ps`: `-ef` (the default), `aux`, and `-o` or `-eo` with columns.
  The PIDs, also in the API, are those of the container, as `ps` in it shows them, and not those of Windows.
- `attach` and `start` of a paused container are refused with the messages of Docker, and `kill` of one
  resumes it to deliver the signal; one that is not the container's own stop signal waits for `unpause`.
- The terminal of `run -it`, `exec -it` and `start -ai` is one, shared by the processes of the container.
  A program that a shell started could not read it (`cat`, `vi`, `less`, `read` in a subshell), what
  `stty` or an editor set was seen by no other process, and the shell had no job control: `^C`, `^\` and
  `^Z` were noticed only while something read the terminal. They go to the foreground group, `fg` and
  `bg` work, a process of the background that reads stops with `SIGTTIN`, `SIGWINCH` follows the
  window, and closing it sends `SIGHUP`.
- `-t` without `-i` no longer passes the keys to the container, and `exec -dt` has its terminal.
- Containers started by 0.2.4 or before and still running: `unpause` and `stop` resume one that was paused, and `--pid container:` on one is refused with a message instead of reading its process table, whose layout changed. `pid: host` leaves them out.
- A signal that comes as a thread leaves a system call, or on a busy machine, no longer waits for the next system call of a program that only computes.
- After `execve`, and after a library is unloaded, code loaded where the old one had been rewritten is no longer taken for the old rewriting, which could hold a traced program forever.
- A process made less important with `nice`, on a busy machine, answers about itself at once: its `/proc` entries and the calls about it no longer fail as if it did not exist.
- A paused container answers what Docker answers: its `/proc` is read by the containers that share its PID namespace, `exec` is refused with the error of Docker instead of waiting, `stop` unpauses it to deliver the signal, and no health test runs in it.
- An exchange of names on disk, or a move of a folder in use, that a process ends in the middle of is finished or undone by the next look at the folder.
- Renaming over a file that a Windows program holds without delete sharing answers `EBUSY`, as the other ways of taking its name do, instead of `EACCES`.
- Many containers at once start and end in the time they take, and no longer wait for each other: each
  start and each end read the files of every running container once for each pair of them. 24
  that start together took over 100 s and take 2.4; with `-m` and more memory touched than it
  allows, over 150 s became 3.6.
- The memory of a container counts everything its programs touched, as on Linux. Shared anonymous
  memory, `tmpfs` and `/dev/shm` add up where only the larger of them counted, and so do two shared
  regions of different processes; shared pages that Windows took out of memory are found again;
  `memory.peak` has all that a process ended by a signal used, and swap is counted with
  `--memory-swap -1` too. What a mapping only makes room for in a file in memory no longer counts.
- The OOM killer picks as Linux does, by all the memory a process touched and its page tables, and
  while the one that went over the limit still has it. It used to go by what was resident, could
  pick a helper after the process that had used the memory gave it back, and counted the console of
  Windows as a process of the container.
- The OOM killer waits for the memory of the process it killed, up to a second as on Linux, before it
  takes another. On a busy machine it could end every process of the container, one after the
  other, for memory the first had held.
- On a busy machine the memory of a container is counted as soon as on an idle one. A third of the looks
  at it came late, and memory taken out of a process while the limit was shared out again was missed,
  so that a container over its limit could go on.
- Small writes to a pipe cost what they did before 0.2.4, 40 % less than in it: Windows was asked
  for the room of the pipe before each one.
- On processors that other programs keep busy, who waits for a pipe goes on as soon as there is something in
  it, in `read`, `poll`, `select` and `epoll`, and who sleeps wakes on time. Each message between two
  processes took one or more turns of the scheduler: 7.6 ms, and now 0.015. A sleep of 1 ms took 8, and
  now 1.5.
- `sendfile` from a pipe, a socket or a terminal fails with `EINVAL`, as on Linux, and programs go on
  with `read`. It took the end of the input for a pause: `cat` at a terminal did not end at `^D`.
- A signal always ends a read of the console. Windows may lose the cancellation of one, and then
  neither the read nor whoever sent the signal went on; now the read is woken by a character of the
  console itself. What was typed of a line before the signal is kept for the next read, as on
  Linux, and so is what one program read of a line and did not take, for the others.
- A program that only waits is charged about a quarter of the CPU time it was: in `select` or `poll` on pipes
  and sockets, or in a read of a pipe, it was looked after a thousand times per second. The limits
  counted in CPU time, as the `max_execution_time` of PHP, come later for it.
- `ITIMER_VIRTUAL` counts only the time in the program, without the time in the system. A program with a
  timer of CPU time is no longer interrupted a hundred times per second to look at it.
- Threads that open, close and remove the same files in memory at once no longer crash the program: a file could
  be let go of twice, and its memory given to two others.
- `exec` gives the status of its command when the container ends right after it, or because of it, instead of 137.
- `stop`, `kill` and `rm -f` no longer end another program of the user when Windows gave it the number of the container's
  process, which had just left.
- A process started while another one ends no longer loses its place in the container now and then: it was given the
  number of its Windows process, a normal end was taken for a kill, and its files in memory could be let go of while open.
- A file on disk that is being replaced with `rename` is there at every moment for who opens it or asks about it: now and
  then Windows says for an instant that the name has no file, and the program was told so.
- `rename` over a file on disk no longer fails with `EACCES` now and then: Windows refuses to replace a file for as long
  as its own kernel has it, which may last minutes, and then the old file goes aside first.
- A program that receives an `inotify` descriptor through a socket while it watches a volume itself no longer hangs now
  and then: two of its threads waited for each other.
- What Elfo keeps of the modes and owners in a bind mount no longer grows with every file ever made there: a start that
  finds nobody writing to it drops the files that are gone, also from the records of 0.2.4 and before. One of 22 MB, of
  700,000 files, came down to 41 kB. Such a start may take half a second more for each folder.
- `rm -f`, `stop` and `kill` of a container at the moment its restart policy brings it back no longer leave the new run
  going without a record: once it is told to stop nothing more is started, and a run that has begun is ended.
- With `ELFO_SANDBOX=1` a container is recorded with the status its program ended with, and no longer always with 137.

## [0.2.4] - 2026-12-25

### Added

- `LOADER_TRACE=calls`: each process says at its end how many times it made each system call and how long
  they took, and the requests it made to the loader outside the sandbox.
- `LOADER_TRACE` tells the Windows version, the account, the processor state and the volume Elfo
  runs on, and why Windows refused to rename, link or name a file. A fault in Elfo itself is always
  reported, with the place it happened in.
- `FDSize`, `SigQ` and `VmPin` in `/proc/<pid>/status`.

### Changed

- Opening and listing a folder of a volume or bind mount no longer goes through the loader outside the
  sandbox: `scandir` of a folder in a named volume went from 1.48 ms to 0.31, and reading the
  6,000 files of a tree of folders from 2.04 ms per file to 0.63, with the changes below.
- A path with `..`, or in a volume mounted inside another one, no longer opens each folder on its way:
  a query says whether there is a link. In the same volume a `stat` that took 344 us takes 58, and
  one of a missing name in a nested volume went from 747 us to 68. Names in a container's own
  root cost about half too.
- A `syscall` with no room for a jump before it, such as the one in the `read` of glibc, takes along the
  comparison that follows it. Each `read` took an exception. What was found in the code of an image
  is looked for again once.
- `open` no longer goes through every mapping of the process: only when it cuts a file, or another process
  cut one in memory. `php artisan --version`, with its `vendor` in a named volume inside a bind
  mount, went from 3.4 s to 1.1 with this and the changes above.

### Fixed

- A Windows hook (and any program run in a job of its own) started for a detached container gets a console with no
  window: Windows opened one with a window, and now and then ended the program with `STATUS_CONTROL_C_EXIT`
  (`exit status -1073741510`), which failed the start.
- The inodes that a listing of a directory gives (`d_ino`) are those that `stat` gives; they were only
  the position in the list. The listings of `/proc` have `.` and `..`, and its links the device of
  `/proc`.
- A directory is read when it is asked for, as on Linux: `readdir` after `opendir`, and again after
  `rewinddir`, shows the names made since. `/proc/self/fd` lists the descriptor it is read by.
- A process killed while it looked at a `SOCK_SEQPACKET` message with `MSG_PEEK` still resets the connection of
  its peer (`ECONNRESET`).
- A process started by `exec` has `PPid` 0 (`status`, `stat`, `getppid()`), as with Docker; it was 1.
- `task/<tid>/status` gives the thread in `Pid` and the process in `Tgid` (and `stat` the thread in field 1), and
  `/proc/<tid>` of a thread opens without being listed.
- The names given with `prctl(PR_SET_NAME)` and `pthread_setname_np` show in `/proc` (`comm`, `Name` of `status`,
  `stat`, per thread in `task/<tid>`), also to the other processes, and `comm` can be written by the threads of
  the process.
- Programs no longer end with a fault of the loader after a trap or a signal in some versions of Windows
  (Windows Server 2025, Windows 11 24H2): what Windows leaves in the reserved bytes of the extended
  state, which `XRSTOR` does not take, is cleared.
- A program that steps through its own code gets the step also when the processor tells of it together
  with a stop of the loader at the next instruction.
- When Elfo may create native links (an administrator, or Developer Mode), those in its own folders are
  of the kind that Windows does not follow, as nothing looks for native ones there.
- `ln` of a symbolic link to a directory works also when the link is a native one, to which NTFS gives
  no second name.
- In the sandbox of the versions of Windows that do not tell an AppContainer the name of an open file, the
  loader outside the sandbox tells it.
- `linkat` of an open file whose first name was removed finds its other names also when Elfo runs as
  an administrator.
- A fault of the loader ends its process at once, without the error report of Windows, which could keep
  a container waiting.
- Thousands of threads with large stacks no longer take all the memory that Windows can promise: when
  little is left, memory is committed as it is used.
- With `--memory`, a write of one thread was lost, or it read zeros, when another thread replaced or
  freed a piece of the same mapping at that moment.
- A container with `--memory` that starts no longer fails at times with `/etc/hosts: errno 12`: Windows
  ends a process with no thread when whoever looked at it lets it go first. The OOM killer, which looks
  at the processes of its container, also gives up the right to open any process that an administrator
  may have.
- `--blkio-weight`: what a container read while it was alone was held against it when another one
  started, which then had the disk for itself.
- The OOM killer no longer takes for memory of the program a file of the container's root that is mapped
  while it looks.
- A process killed right after a `fork` no longer leaves its child to nobody: when the child ended at once,
  pid 1 got `ECHILD` instead of it.
- `SIGCHLD` comes before `wait` can take the child, as on Linux: it could come after it, for a child that
  the program had already done with.
- A container that joined the PID namespace of another always ends with it: when other containers started or
  ended at that moment, it could stay.
- A child just born could be reached with `process_vm_readv` by whoever its parent had let in with
  `PR_SET_PTRACER`, which a child does not inherit.
- With `SIGCHLD` ignored, `wait` said that there was no child left a moment before the last one was gone:
  `kill(pid, 0)` still found it.
- A process stopped right after it was born stops: on a busy machine the `SIGSTOP` could be lost, and its
  parent waited for ever.
- A signal always interrupts a `write` that waits in a full pipe: the write, and the thread that sent
  the signal, could stay there until somebody read. And the write returns what was read of it in the
  meantime: it said `EINTR`, and a program that wrote again repeated data.
- `memory.peak` was too low when a process with much memory ended quickly. With `--memory` it missed what the
  process had touched beyond its part of the limit, up to half, and without a limit what the other
  processes had. A program that read it while it was being written could also find too little.
- `--memory` could go without its OOM killer for what is in a `tmpfs`. Who writes there now waits until
  the killer has counted it: on a busy machine a program could fill it and end before the killer had its turn.
  And the folder where a container tells what it did was read from a file at its start, which could fail once.
- A `tmpfs` file that was removed or cut still counted for the limit of `--memory`, and so did the holes of a sparse
  one: a program could be killed with memory free.

## [0.2.3] - 2026-12-25

### Added

- `prctl(PR_SET_CHILD_SUBREAPER)` and `PR_GET_CHILD_SUBREAPER`: the orphans below a subreaper become its
  children, running or already ended, and it waits for them.
- The orphans of a container become children of its first process, which hears of their end and waits
  for them, running or already ended, left by an exit, by a kill or by `exec`; its `wait` used to say
  that there was no child. With `--init` they are reaped as before.
- With `--pid container:x` (Compose `pid: service:x`), the orphans of the container that joined become
  children of the first process of `x`, which hears of their end and waits for them, also of what
  is left when the first process of the one that joined ends or is killed. Joining one that joined
  another shares the namespace of that other.
- `/proc` lists the processes that ended and wait to be reaped, in state `Z` with their name, parent, group,
  session and ids, so `ps` shows them. `kill` with signal 0, `getpgid` and `getsid` find those of
  other processes too.
- `/proc/<pid>` of itself and of the other processes of a container: `maps`, `smaps`, `smaps_rollup`, `limits`,
  `fd/`, `fdinfo/`, `cgroup`, `auxv`, `io` (counted), `ns/` and a fuller `status`.
- `/sys/fs/cgroup` has `memory.peak` (read-only, as before Linux 6.12), `memory.stat`, `memory.min`,
  `memory.events.local`, `memory.swap.events`, `memory.swap.high` and `memory.swap.peak`, and
  `memory.current` counts what `tmpfs` mounts hold.
- `open` takes `O_TMPFILE`, whose file `linkat` can name later, and `renameat2` takes `RENAME_EXCHANGE`,
  both in memory (a container's own layer, `tmpfs`, `/dev/shm`) and on disk (volumes, bind mounts).
- A `NETLINK_KOBJECT_UEVENT` socket (the udev monitor) opens and binds, as in a Docker container, and
  never receives an event.
- `inspect` shows the last 5 health checks, with their output and exit code, in
  `State.Health.Log`.
- `prctl(PR_SET_PTRACER)` names the process that may reach into the memory of the caller, and
  `PR_SET_DUMPABLE` keeps the others out; `/proc/<pid>` has the owners and modes of Linux.
- The real-time policies (`SCHED_FIFO`, `SCHED_RR`), with `--cap-add SYS_NICE` or up to
  `--ulimit rtprio`, for the caller and for other processes of the container; threads, children and
  `execve` keep them, and `SCHED_RESET_ON_FORK` does not. They answered `EPERM` always. A real-time
  thread takes the priority 15 of Windows, above the others of the container. `/proc/<pid>/sched`,
  and the priorities and the policy in `/proc/<pid>/stat` and `task/<tid>/stat`.
- `/proc/version`, with what `uname` says; `Referenced`, `Swap` and `SwapPss` in `smaps`; `Umask`,
  `RssAnon`, `RssFile`, `RssShmem`, `VmData`, `VmStk`, `VmExe`, `VmLib` and `VmSwap` in `status`; and
  `cgroup`, `limits`, `mounts` and `mountinfo` of the pid 1 that `--init` gives.
- With `LOADER_TRACE`, each process says at its end how many times it arrived at a page that is mapped
  without execution because it may hold a `syscall` not proven, and at which pages. A fault that
  becomes a signal and a process that was killed are reported, a fault in the loader or in
  Windows lists the functions of the loader it happened in, and a program ended by a fault says where
  it was and what is there.
- The lines of `LOADER_TRACE` have the time, the same clock in all the processes, and those of a call that
  begins have its arguments and path: what each thread waits in can be read.

### Changed

- A system call that Elfo does not have prints nothing, as Linux: the program gets the errno
  (`ENOSYS`; `LOADER_TRACE` still names the call). `sched_getattr` and `sched_setattr` work, and
  `landlock_*` answers as a kernel without Landlock.
- A page that may hold a `syscall` not proven runs in its place, at full speed, from the first
  arrival while the processor's debug registers are free (when they are taken, a page the program
  keeps coming back to takes them): they stop it only if it gets to those bytes. Each call into such
  a page took a fault, some 9 us.
- An Elfo of another version uses what an older one found in the code of an image, unless the part
  that finds it changed (`.scans3` beside the image, in place of `.scans2`): the first run after an
  upgrade does not disassemble everything again (8.5 s to 2.0 s for a very large program).
- The first run of a very large program takes some 10 to 20% less: several threads decode its code
  ahead of the walk that follows it.
- Far fewer pages have a `0F 05` in doubt: a `syscall` repeated after a signal is proven where nothing
  leads to it. In 4,415 files, 167 pages have one instead of 452.
- The code a signal handler returns to in a static musl program is proven before it runs. Its page
  could stay without execution, and every call into it took a fault.
- `--pids-limit` counts threads as well as processes, as Linux does: `pthread_create` and `fork`
  get `EAGAIN` at the limit, and `pids.current`, `pids.max`, `pids.peak`, `pids.events` and the
  PIDs of `stats` count tasks.
- A working folder that the container does not have (`-w`, `WORKDIR`, `working_dir`, `WorkingDir`)
  is made, as `root:root` and 0755, instead of failing the start. `exec -w` of a missing folder
  fails with runc's message and exit code 127.
- The processes of a container get the environment Docker gives: `PATH`, `HOSTNAME`, the variables
  of the image and of the user, `TERM=xterm` only with `-t`, and `HOME` from the `/etc/passwd` of
  the user they run as (with `--user` it was still `/root`). `USER`, `LOGNAME` and `SHELL` are no
  longer added, variables that look like Windows ones are no longer dropped, a `RUN` has no
  `HOSTNAME`, and a health check runs with the user and folder of the container.
- The first run of an image with a large program waits half as long for its code to be read: the loader
  inside the container and the one outside read it at the same time, not one after the other. The first
  start of a very large one went from 10.0 s to 5.9 s.
- Static programs without symbols or an unwind table, such as the `busybox` of Alpine's static package,
  run at full speed again: their code is proven before it runs, instead of piece by piece at a fault
  each time. A loop of 100,000 steps in its `sh` went from 11.3 s to 0.37 s, one of 40,000 in its
  `awk` from 3.8 s to 0.09 s, and starting it from 82 ms to 59.
- Signals treat the first process of a container as Linux treats the init of a PID namespace: it
  gets only what it has a handler for, `SIGKILL` and `SIGSTOP` work only from outside, and `stop`
  and `kill -s` signal it alone instead of every process. A program without a `SIGTERM` handler now
  takes the whole grace period to stop, as in Docker (`--init` avoids it).
- Starting and ending processes no longer costs by the files in RAM (a `--rm` container, an image
  build): one process that never runs holds them for the container, and the others only what they
  have open. With 36,000 files each process went from 16.4 ms to 10.3 (from 112 ms to 17 with
  `ELFO_SANDBOX=0`), and compiling PHP's `pcntl` in `php:8.5-cli-bookworm` from 53 s to 35. A file
  also takes 40% less of the memory the processes of a container share. Containers of this version
  and of earlier ones that run at the same time do not share IPC, `tmpfs` volumes or descriptors.
- With `--memory`, starting and ending processes costs almost what it does without a limit: 500
  runs of `/bin/true` in `-m 2g` went from 12.0 s to 3.8 s (3.6 s without a limit). A process
  that waits for the OOM killer now wakes it and is woken by it, large ranges that were never
  committed are not waited for, the killer no longer walks address spaces while the container
  cannot reach its limit, and forked processes no longer write a file to be found.
- Starting a program that maps a large library costs less: the pages the loader patches are built
  once per container and mapped by every process, instead of being copied and patched again by
  each. 500 runs of `/bin/true` in a Debian image went from 5.9 s to 4.5 s.
- `fork` in the sandbox no longer waits twice for the file broker: the child's first message goes
  ahead of its first request, and a process that forks again has the next channel made in advance
  (0.25 ms less for each process).
- Starting a container no longer slows down as a volume ages: the log of modes and owners kept
  those of deleted files forever. With 24,000 of them a start took 0.43 s; it now takes 0.26 s, as
  on an empty volume, and the log is compacted.
- `poll`, `select` and `epoll_wait` over pipes and sockets cost half: an idle pipe is asked for its
  state instead of being peeked, and a socket wait that ended on its own is no longer cancelled.
  PostgreSQL waits on both in every query: `pgbench -S` went from 31,000 to 39,000 transactions per
  second, and `pgbench` with `--cpus 1` from 850 to 1,000.
- A process that waits for a semaphore, mutex or condition shared between processes, or for a
  `fcntl` or `flock` lock, is woken by the one that releases it instead of looking every
  millisecond: 0.03 ms instead of 0.5 ms for a semaphore, 0.07 ms instead of 1.5 ms for a lock.
- Mapping and unmapping anonymous memory makes fewer calls to Windows, so compiling the Python
  library to bytecode takes 7% less time.
- `readv`, `writev`, `preadv` and `pwritev` with small blocks make a single call to Windows instead
  of one per block: 4 µs instead of 10 for eight blocks of 512 bytes. A `readv` from a pipe no
  longer waits for more data once the first block is full.
- `elfo run --rm alpine true` takes about 0.3 s: a container that starts or ends no
  longer reads back from disk the records it has just written. The records of a container are also
  replaced in one step, so another command never reads one half written.

### Fixed

- On disk, a directory can be renamed while something in it is open, by any process of the container; it
  gave `EACCES`. A rename over an empty directory is one step: the name was missing for a moment.
- `rename` and `link` between two volumes give `EXDEV`, as on Linux, also when Windows has both on one
  disk, and `rename` of a directory with a volume mounted in it gives `EBUSY`.
- `linkat` names a file on disk by its descriptor also when the name it was opened by was removed and
  the file has another.
- `restart` of a `--rm` container restarts it, with its files, instead of removing it and failing, and
  takes `--signal`. It is removed when it ends by itself.
- After a change of user past `RLIMIT_NPROC`, the next `execve` fails with `EAGAIN` while the user still
  has more processes than the limit.
- `process_vm_readv` and `process_vm_writev` reached into any process of the same user, though
  `kernel.yama.ptrace_scope` says 1. As on Linux with it, they reach what descends from the caller and
  who named it with `PR_SET_PTRACER`, and all of them with `--cap-add SYS_PTRACE`. A process that
  changed user and did not run another program since, or that turned `PR_SET_DUMPABLE` off, shows its
  memory, environment and descriptors only to that capability.
- `VmRSS`, `VmSize`, `stat` and `statm` count the mappings of the program, as the sum of `smaps`; they
  counted the memory of the loader too.
- What a child read and wrote, its CPU times and its greatest memory are added to its parent's when it
  is waited for: `/proc/<pid>/io`, `getrusage(RUSAGE_CHILDREN)`, `times` and `cutime` of `stat`,
  which were 0, and `ru_maxrss` of `wait4`.
- `/proc/<pid>` of a process just born could be missing for a moment.
- A process stopped by a signal (`SIGSTOP`, `SIGTSTP`) still answers: `process_vm_readv` and
  `process_vm_writev` reach memory it never used and code it ran, and `/proc/<pid>/maps`, `status` and
  the rest are there. It was suspended as a whole, wherever its threads were, and could keep a lock
  the others needed. `exec` works in a container whose first process is stopped; it hung until
  `SIGCONT`.
- `ptrace` said `EPERM` to everything; it says `ENOSYS`, as it is not there, to those that may trace.
- In a container, `/proc/<pid>/maps`, `smaps`, `limits`, `io`, `auxv`, `ns/` and `fdinfo/` of another
  process were missing, after 2 s of waiting, and `process_vm_readv` waited as long: Windows did not
  let a process of a container make the pipe on which it answers.
- A look at another process (`/proc/<pid>`, `process_vm_readv`) fails at once when that one cannot answer,
  and one that is suspended is waited for once, not again for each file or thread; a suspended one
  that had answered before was waited for without end. A program that looks at each thread of the
  processes it starts stood still for 2 s per thread.
- With `--memory`, a container that wrote large files to its own root exited with 137, and lost all it
  had written, though its program had ended well: saving the files made copies of them in memory,
  and the OOM killer ended the container for it, also every few seconds while it ran, at `stop` and
  at `kill`. The files now go to the disk piece by piece, `--rm` saves nothing, and what is left to
  do after the program ends is not held to its limit. `cp`, `export`, `commit` and the start of a
  stopped container do not hold the files in memory either.
- Files in a container's own root no longer count against `--memory`, as page cache does not on Linux:
  a program could be killed for writing a file larger than the limit. `tmpfs`, `/dev/shm`, memfds
  and shared anonymous memory count as before.
- A container that takes long to save its files at `stop` or `kill` is waited for while it does.
- An AF_UNIX stream, seqpacket or `socketpair` end closed with something it had not read, also by a
  process that ended or was killed, now gives the other end `ECONNRESET` once, and `POLLERR` until it
  is told, before the end of the stream. An end whose other side only ended its writing with
  `shutdown` no longer gets `POLLHUP`.
- What a killed process had not waited for goes on to who takes its orphans, with its exit code, also when
  its own parent was killed with it. It was lost.
- `/proc/<pid>/maps` and `smaps` show the full path of a mapped file with its offset, device and inode, the
  ones `stat` gives, `(deleted)` for a removed file, and the names Linux gives to shared memory;
  memory with no file has no name. A program was shown by its bare name, a library as `[file]`.
- `fstat` of a removed file on the disk says it has no link left, and its link in `/proc/<pid>/fd` ends in
  `(deleted)`.
- `/proc/<number>` of the process that asks is a folder, not a link: `realpath` of a path under
  `/proc/self` failed with `ELOOP` in musl programs.
- A container that was created and never started has its working folder, as with Docker: `diff`,
  `cp`, `export` and `commit` see it.
- `pids.current` and `--pids-limit` count a child that ended until it is reaped. `--ulimit nproc` counts the
  tasks of the real user, threads included, and does not hold root (nor `CAP_SYS_ADMIN` or
  `CAP_SYS_RESOURCE`), as on Linux. A program run without a container keeps the limits it sets.
- A container could end with 101 when others were created or removed while it listed them.
- Under a memory limit already reached, a process that needs memory gets it from those at rest. It
  could only page itself out, and a new one stayed slow for as long as the others lived.
- When Windows refuses memory a program had mapped, the OOM killer ends the guilty process with
  `SIGKILL` and the others go on. The program hung on the page.
- A program that traps after each of its own instructions (the TF flag) keeps doing so after the
  handler returns, sees none of the loader's code, and may step over a system call. It got one
  `SIGTRAP`, and could end at a system call.
- The debug registers are the loader's no more once something else (a debugger, what protects a
  program from one) takes them: the pages that ran by them are closed for good. `perf_event_open`
  answers `EPERM`, as in a container without `CAP_PERFMON`, instead of `ENOSYS`.
- Every `0F 05` that can run is accounted for. One inside an instruction, in a constant or a distance,
  was left there, and a jump into it ran it as a system call of Windows: the instruction now runs in a
  stub without those bytes (about 1 ns each time). Those in parts of an executable segment that no
  section calls code, and in code a program generates, have a guard as well.
- An instruction that has to run alone in a page without execute permission does it with the other
  threads stopped: they could run what was in doubt there meanwhile.
- Signals of `kill` and `stop` sent in a row are all delivered, in order; one sent within 250 ms of
  another used to replace it.
- `process_vm_writev` wrote into read-only and executable memory, past the check of the code for
  system calls. It now honours the page protections of the target, as on Linux, moves what comes
  before the first page it may not access, and asks for the permission to trace it (`EPERM`).
- Programs that generate code in several large regions, such as a `node` build with worker threads,
  no longer stall for a minute at a time, or die of signal 11, when nothing above such a region is
  free: room for the loader's copies of code is also taken below it, Windows is asked for it at most
  twice instead of 512 times, and a place that had none is not searched again.
- In the files kept in memory (a container's own layer, `tmpfs`, `/dev/shm`), processes that use one
  name at the same moment no longer get in each other's way. Two of them that created the same file
  each got a file of its own, and what one wrote was lost; `O_EXCL`, `mkdir`, `symlink` and `link`
  could succeed for both, which let two processes hold one lock file; an `O_APPEND` write could
  land on another's; and a file replaced by `rename` was missing for a moment. This was so since
  v0.1.0.
- The rest of what is done to names in memory is also one step, since v0.1.0 too: a file created in a
  folder while another process removes the folder is no longer left without one, two folders renamed
  into each other no longer vanish, `RENAME_NOREPLACE` has a single winner, a socket's `bind` gives
  the name to its own socket, and a path under a folder being made or removed no longer fails with
  `ENOTDIR`.
- `openat` and the like, from the descriptor of a folder that another process is renaming, no longer
  fail with `ENOENT`, in memory and on disk.
- Files in memory made by short-lived processes could have the same inode number, when Windows gave
  a process the number of one that had ended. The numbers are also never the same in containers of
  different stores (`ELFO_HOME`), where the address of a Unix socket in memory is made from them.
- In volumes and folders of Windows, `open` with `O_CREAT` and `O_EXCL` gives a file of its own also
  to read or to append. The new file was opened again by its name, and another process that removed
  and created it in between shared it without knowing; since v0.1.0. A name that is taken, also by
  a folder, is always `EEXIST`, and no longer `EACCES` or `EISDIR` at times.
- In volumes and folders of Windows, `unlink`, `rmdir` and `rename` of one name by several processes
  succeed for one of them, `RENAME_NOREPLACE` never replaces, `open` with `O_CREAT` no longer fails
  when the file is removed at that moment, and a folder is renamed even if another process is
  creating a file in it just then.
- With `--oom-kill-disable`, a program that waits at the memory limit no longer goes on without
  room. The memory it had swapped out was left out of the sum between two looks at it, so on a busy
  machine the program ran in short bursts past the limit to its end. When Windows refuses memory to
  a process of such a container, it waits instead of ending.
- Processes that accept on the same listener after a `fork` no longer break each other: Winsock
  kept waiting on the event of the parent in every child, so the answer of one process ended the
  wait of another and the kernel wrote over its memory later. `php -S` with
  `PHP_CLI_SERVER_WORKERS` (what `php artisan serve` starts) died of signal 11 within seconds of
  concurrent requests, and took the container with it. `accept` now waits on an event of Elfo's
  own, and where Winsock keeps its event is checked when a program first forks: on a Windows that
  moved it, the calls that need it run where nothing is inherited.
- A thread or signal stack in memory that is only committed when touched (a mapping larger than a
  process may commit whole) no longer ends the process without a word: the stack is committed when
  the thread starts or `sigaltstack` is called.
- What `exec` and the health check start leads a session and a process group of its own, as in
  Docker. It shared those of the container's program, so a signal to its own group (`kill 0`) also
  reached the program's processes.
- A program that generates code no longer leaves memory behind each time it unmaps some: the copies
  the loader runs in place of a page it cannot prove are used again instead of staying until `execve`.
- Code is no longer patched by mistake after a `switch` whose index is moved before its table is read:
  the loader took entries of the next table as well, and with them bytes in the middle of
  instructions for instructions (found in `libLLVM`).
- A program that sets its title no longer erases its own environment. The arguments and the variables
  are now laid out in memory in the order Linux uses; in the reverse order npm, which writes over its
  arguments at the start, wiped the first variables: `exec app npm run build` ran without the `PATH`
  npm had made (`sh: 1: vite: not found`), while `exec app sh -c 'npm run build'` worked.
- A write past the end of the stack ends the program with `SIGSEGV` instead of reaching what Windows
  had put next to it, which could be a file in RAM shared by the whole container. npm did this at
  every start.
- `exec -e` wins over `--env-file`, as in Docker, and a variable given by name only is no longer
  there twice.
- The upper half of a 32-bit argument (a descriptor, a flag) is ignored, as Linux ignores it.
- A pointer the program may not read or write gives `EFAULT` in every system call that copies from
  or to it; some ended the process instead.
- `SO_PASSCRED` and `SCM_CREDENTIALS` tell which process sent each message, also when several share
  one end of a socket, and check the credentials a message claims.
- What a process sent through a socket arrives, and the end after it, also when the process is
  killed or leaves something unread. The peer got `ECONNRESET` and lost the data.
- A process that received by `SCM_RIGHTS` a file it had already, or the same file twice, lost the
  position of all of them when it closed one, and could end with a fault in the loader.
- `/proc/self/fd/N` opens a file of its own, with the access asked for, also when the file has no
  name (`memfd_create`). It was the same description under another number.
- `/proc/<pid>` of another process has `task`, `oom_score_adj` (writable), `oom_score` and
  `oom_adj`, `/proc/self` has `statm`, and `/proc/sys` has the `fs.inotify` limits and other keys
  programs look for. `oom_score` counted the address space instead of the memory in use.
- `setpriority` applies to the calling thread, as on Linux, and does not raise the priority without
  `CAP_SYS_NICE`: a background thread lowered the whole process.
- `clock_gettime` knows the CPU clocks of other threads and processes, `getrusage` the times of the
  calling thread, and `membarrier` its commands within a process.
- `Healthcheck` in `inspect` is what Docker gives: `StartInterval` is no longer missing from
  `image inspect`, only what is set appears (no filled-in defaults), and a container shows its
  own `--health-*` settings over the image's, also in the CLI. A Compose `healthcheck` with a
  `test` now inherits the timings it does not set from the image.
- A `connect` or a datagram to `0.0.0.0`, `::` or `::ffff:0.0.0.0` reaches the loopback, as on
  Linux, instead of failing with "cannot assign requested address". Health checks that dial the
  address their server listens on, as Mailpit's does, no longer report `unhealthy`.
- With `--memory`, address space reserved with no access is no longer charged: Go
  programs under `-m 128m` no longer die now and then with "out of memory".
- A program with many threads no longer gets "Resource temporarily unavailable" (EAGAIN) from
  thread creation under `--memory`. The limit was applied to what the process had mapped, not only
  to what it used: about 500 threads with 8 MB stacks were the most in `-m 1536m`, and 68 with
  glibc's allocator (`vite build` died there). Memory mapped without access is now only reserved,
  the limit counts what is touched, and a process may have 32,768 threads instead of 1,024.
- Large writable mappings that Windows refuses to commit whole are committed as they are touched,
  as Linux's overcommit does, with and without `--memory`, instead of failing with ENOMEM.
- Under `--memory`, unmapping a large stretch that was hardly touched (a thread stack) no longer
  waits for the OOM killer: ending 480 threads took 15 s and now takes a fraction of one.
- Memory a JIT opens whole is committed as it is used: Node.js runs 128 worker threads, where it
  ended with "Failed to reserve virtual memory for CodeRange" from about 64.
- A container counts only the processors it can run on: `nproc`, `/proc/cpuinfo` and
  `cpuset.cpus.effective` included the two kept for Windows. `/proc/stat` and
  `/sys/devices/system/cpu` now exist and agree with them, and `cpu.max` is right with a cpuset.
- The calls of io_uring answer EPERM, as under Docker's default seccomp profile.
- A file or folder another process or container has just created is no longer refused with
  "Permission denied" when the machine is busy, or when the two containers share a volume.
- `mknod`, `mkfifo`, `bind` of a UNIX socket and `symlink` by a user other than root give the new
  name to that user instead of root, and `mknod` keeps the mode of a regular file.
- `mknod`, `mkfifo`, `bind` of a UNIX socket and `symlink` by a user other than root are refused with
  "Permission denied" in a folder the user may not write in and search, as `open` and `mkdir`
  already were. `mknod` of an unknown type answers "Invalid argument".
- The protections Linux distributions turn on are applied, and `/proc/sys/fs/protected_*` shows them
  (`hardlinks` 1, `symlinks` 1, `fifos` 1, `regular` 2): a user hard-links only their own files, or
  regular ones they can read and write that run as nobody else ("Operation not permitted"); in a
  sticky folder all may write in, such as `/tmp`, another user's symbolic link is not followed, and
  `O_CREAT` does not open another user's file or FIFO ("Permission denied", for root too).
- Paths are judged as on Linux: `missing/..` is "No such file or directory"; a `/` at the end of a name
  follows a symbolic link and asks for a directory (`stat link/`, `open file/`), `unlink`, `rmdir` and
  `rename` refuse a link written that way, and `symlink`, `mknod`, `bind` and `link` create no name
  that ends in it; `rmdir dir/.` no longer removes the directory.
- With `ELFO_SANDBOX=0`, a `--rm` container whose first process another of its processes kills leaves no
  record behind, and `ps` no longer lists, once, a `--rm` container that was killed from outside.
- `/proc/<pid>/exe`, `cwd`, `root`, `fd/` and `environ` of a process with other user or group ids answer `EACCES`
  without `CAP_SYS_PTRACE`, as Linux's ptrace access check does; in a default container that includes root.
- `fcntl(F_GETFL)` of a file, directory or device opened by name has `O_LARGEFILE`, as on x86-64.
- A descriptor of a folder (`openat`, `fchdir`, `fchmod`, `fstat`, `getdents`, `/proc/self/fd`),
  the current directory, and an `O_PATH` descriptor of a symbolic link or FIFO stay with it when
  it or a folder above it is renamed, on every kind of mount. A removed folder takes nothing from
  what gets its name next.
- `fchmod`, `fchown`, `linkat` and changes through `/proc/self/fd` reach the file of the descriptor
  after it was renamed or another file took its name, not whatever the old name holds now.
- `select` reports an `O_PATH` descriptor as ready in every set it is in, as Linux does.
- `linkat` with `AT_EMPTY_PATH` follows Linux 6.10 and later: without `CAP_DAC_READ_SEARCH` it works
  for the credentials that opened the descriptor, and answers "No such file or directory" after a
  `fork`, an `execve` or a change of user.
- `F_GETFL` on an `O_PATH` descriptor reports `O_DIRECTORY` and `O_NOFOLLOW` when the open gave
  them.
- A hard link to a symbolic link (`ln -P`, `cp -al`) works in a `tmpfs` and the other RAM-backed
  folders, where it answered "Operation not permitted".
- `/proc/<pid>/root/...` and `/proc/<pid>/cwd/...` lead to the files under them, for the caller and
  for the other processes of the container, which now also have these two links in `/proc`.
- A path that goes through a regular file (`file/x`), or names one followed by `/`, `/.` or `/..`,
  answers "Not a directory" as on Linux, instead of "No such file or directory" or succeeding.
- `run --rm` (and `rm`) no longer returns with the container's record left behind, which kept its
  name in use, when something else had a file of the record open for a moment (another `elfo`
  command, the antivirus).
- Files in RAM that a killed process held are released when its parent had already ended: nothing
  watched such a process, and a deleted file it had open or mapped stayed until another process of
  the container ended.
- A long `make -j` no longer hangs in silence, with every compiler gone (`docker-php-ext-install
  intl`). Once 4096 newer processes and threads had been started, a process that was still running
  lost its pid: `wait4` never reported its end, `kill` and `/proc` did not find it, and its own
  children saw `getppid()` change to 1.
- A process no longer dies with `Aborted` now and then in a build (`index out of bounds` in the
  log) because another one ended, right after its child, in the middle of a change to the list of
  files in RAM. The same moment also made the others wait up to 10 ms.
- A container run with `ELFO_SANDBOX=0` no longer takes a third of a processor while idle when the
  temporary folder of the user has tens of thousands of files.
- `elfo start` no longer reports success for a container with a restart policy that ended before
  its program started without saying why. It ended with status -1073741510 when the console that
  Windows made for it, unseen, failed on a loaded machine: a detached container no longer gets one.
- When the first process of a container ends, the others are killed, as Linux does with a PID
  namespace. With `ELFO_SANDBOX=0` what was left in the background ran on, a busy loop forever.
- Constants kept among a library's code are no longer patched as `syscall` or `fs:` instructions.
  OpenSSL's table of P-256 points was corrupted, so TLS handshakes and ECDSA signatures on that
  curve failed with `bad signature` (`pecl download` said "No releases available").
  Only bytes proven to be instructions are patched now: what cannot be proven from the file is
  proven when the program gets to it, and a `syscall` that is reached that way (hand-written
  assembly, computed jumps) is still served.
- GNU tar can set the mode of the directories it extracts (`Cannot change mode: Permission
  denied`, as in `docker-php-source extract`): `chmod`, `chown` and `utimensat` work through
  `/proc/self/fd/N`, O_PATH descriptors work on symbolic links and FIFOs without waiting,
  `fchmodat2` and `utimensat` honor their flags, and a change by a link in an anonymous or named
  volume reaches its target.
- O_PATH descriptors of files and directories give no access, as on Linux: reading, writing,
  `fchmod`, `fchown`, `ftruncate`, `mmap`, `ioctl`, locks and the other calls on the file answer
  `EBADF`. Paths go through `/proc/self/fd/N` and `/proc/self/cwd` (`/proc/self/fd/N/sub/file`),
  and `linkat` takes `AT_EMPTY_PATH` and follows `/proc/self/fd/N` with `AT_SYMLINK_FOLLOW`.
- With `--memory`, a program that unmapped or replaced only a piece of an anonymous mapping got
  `EIO`: executables over 4 MiB (`redis-server`) did not start (`mapping at 0x...: errno 5`) and
  Go programs (`gosu`) died while starting.
- A build or a container that starts tens of thousands of processes no longer runs out of the memory
  its processes share (`panicked at ram.rs: common memory`): every file kept an entry for each
  process that ever ran. With 28,000 files that memory reached 930 MB after 1,100 processes; it now
  stays at 27 MB after 4,000. What killed processes left in the lists of open files, sockets,
  FIFOs, inotify and message queues is taken back too.
- Without room in the memory its processes share, a container gets `ENOMEM` from `fork`, `open`,
  `mkdir`, `link`, `rename` and the like, and goes on. A process that dies inside the loader no
  longer stops the others with the lock it held: it ends as if by `SIGABRT`, with its message. A
  `RUN` ends with its first process, so a build whose step dies fails with the exit code instead of
  hanging.

## [0.2.2] - 2026-12-17

### Fixed

- `ADD httpd.conf /etc/` was taken for a URL because the name starts with `http`; only `http://`
  and `https://` are URLs again.
- A git `ADD`/context whose URL or ref starts with `-` is refused instead of reaching `git` as an
  option.
- A stage built `FROM` another stage no longer inherits its `ARG`s (only the `ENV`), as in Docker.
- `ADD --chown` now owns the files an archive unpacks, as in Docker.
- `--log-opt syslog-tls-skip-verify=false` no longer turns the certificate check off.
- `docker container prune --filter ...` over the API honours `label` and `until`; before, it
  removed every stopped container.
- `docker push repo:tag` finds an image that only has that tag.
- A container created with a name whose folder a renamed container holds is listed under its
  own name, not as `name~1`.
- A connection that followed `logs` or `events` ends with its answer, and one that failed with
  an unread body ends too, so the next request on it is not eaten or mistaken.
- `start` of a program that is not in the image answers 400, not 404 (which meant "no such
  container").
- NFS version 4.0: a process that locked a second file, or the same one again, got `EIO` because
  every `OPEN` of a lock owner started its sequence at 0; each open is now an owner of its own.
- NFS: a server that answers `NFS4ERR_DELAY` (busy, recalling a delegation) is asked again
  instead of failing with `EIO`; a bitmap longer than 8 words no longer corrupts the reply.
- Kerberos `DIR:` identities: the certificate that holds the key is the client's, whatever the
  order of the files (a folder with `ca.pem` and `client.crt` used to send the authority).
- A Wayland client can no longer ask for a 16384 x 16384 scaled surface (a gigabyte per
  commit): the size is kept within an 8K screen.
- `EVIOCSCLOCKID` with a size smaller than the clock no longer kills the program, and closing a
  controller while another descriptor plays an effect on it no longer deadlocks (the two took
  the device and the effect table in opposite orders).
- A controller that appears while the list of devices is read is no longer taken for unplugged,
  and one plugged again in the same run gets its effects cleared.
- The monitor of a container with a memory limit and several processes looked at them a thousand
  times a second even when nothing moved (about 4% of a core, idle). It now looks less often
  while the memory, the records and the processes stay as they were, and goes back to the short
  pause at the first change.
- The accounting of a process is turned off when the limit is removed, so its exits do not wait
  for an answer that no one gives.
- A shrinking `brk` is discounted from the memory charged to the container, as `munmap` is.
- PulseAudio: a module argument with a quote in the middle (`sink_properties=device.description=
  "My Sink"`) is one value, as in `pa_modargs`; the equalizer's `SinkRemoved` signal is sent when
  its module is unloaded (it never was); a message with credentials is no longer read as
  descriptors, which could close handles of the loader; a sample upload is finished only by the
  client that began it and only when complete.
- `HostConfig.Runtime`, `CgroupnsMode`, `BlkioWeight`, `Annotations` and `StorageOpt` reach the
  container when it is created over the API.
- A remote build cache (S3, Azure, GitHub Actions, a folder) is only read when each blob matches
  its digest; before, only a registry was checked.

## [0.2.1] - 2026-12-16

### Added

- `scripts/check-release.ps1`, run first by every release: the version is newer than the last
  tag and the same in `Cargo.lock`, the changelog has its dated section, the commits since the
  last tag are Conventional Commits, and the documentation builds in the four languages showing
  that version.
- Logical processors 0 and 1 belong to Windows: no container process runs on them, and `cpuset`
  cannot pick them. The program still sees every processor (`nproc` is as in Docker). Machines
  with fewer than 4 processors keep all of them.

### Changed

- `fork` followed by `exec` is about 10% faster: the child no longer walks the whole table of
  socket descriptors, nor opens it again, to announce that it has none.

### Fixed

- A made-up controller (`ELFO_GAMEPAD_TEST`) was unplugged while its mask file was being
  rewritten, which made `tests/input.rs` fail now and then. This failed the build of v0.2.0, so
  that version has no published release; 0.2.1 is the first with this content.

## [0.2.0] - 2026-12-16

This release closes the gaps with Docker that were listed in the compatibility pages, and adds
sound, game controllers, the graphics card and a much larger GUI.

### Upgrade notes

- Files copied from a Windows folder into an image now have mode `0755`, as with a `docker`
  client on Windows (before: `0644`, and `0755` for programs). Use `COPY --chmod` for another
  mode. The modes of a tar context and of a git repository are kept.
- `elfo build -o <path>` with a plain path now writes a folder, as `docker buildx` does. Use
  `-o type=docker,dest=file.tar` for a tar archive.
- A Dockerfile with `# syntax=docker/dockerfile:...` now runs that frontend image, which is
  downloaded once. Before, the built-in builder was used and no download was needed.
- A build with `--cache-from` or `--cache-to` makes its steps with the
  Dockerfile frontend `docker/dockerfile:1.29.0`, downloaded once, so that its cache is
  BuildKit's. `ELFO_CACHE_FRONTEND=off` keeps the built-in builder and Elfo's own cache format.
- `--privileged` now also gives the graphics card, the sound devices (the microphone included)
  and the game controllers.
- `amixer sset` in a container with a sound card changes the volume of Windows.
- `--gpus` with a driver that is not there is now refused, as Docker refuses it.

### Added

- NFS volumes with `sec=krb5`, `krb5i` and `krb5p`, through a Kerberos client of Elfo's own: the
  machine's `krb5.keytab`, a credential cache per user and `krb5.conf`, in `ELFO_HOME`. The AES
  and Camellia enctypes are spoken, and referrals between realms are followed. The machine can
  also use a certificate (PKINIT), with `pkinit_identities` (PEM or PKCS#12) and `pkinit_anchors` in `krb5.conf`.
- **API and CLI:** the Docker Engine API (`elfo api`) and `use_api_socket`; a BuildKit service,
  so `docker build`, `docker buildx` and `docker compose build` work with their defaults;
  renaming of running containers; untagged (`<none>`) images.
- **Build:** a build cache that can live in a folder, a registry, an image, S3, Azure Blob or
  GitHub Actions; SSH agent forwarding and key files; provenance and SBOM attestations;
  `# syntax=` frontends; `--check` and `--call`; entitlements; `RUN --device`;
  `oci-layout://` contexts; `buildx du`, `prune` and `history`.
- **Build cache shared with BuildKit:** `--cache-to` and `--cache-from` with `registry`,
  `local`, `inline`, `s3`, `azblob` and `gha` write and read BuildKit's format and keys, in `min` and
  `max` mode: each of the two uses what the other built, including
  the steps after an `ADD` of a URL or of a git repository.
- **Compose:** provider services and models; `uid`, `gid` and `mode` of secrets and configs;
  `delay` and `window` of the restart policy; services start and stop in parallel.
- **Networks:** addresses from the configured subnets, IPv6, the embedded DNS server over UDP and
  TCP, `macvlan`, `ipvlan`, `host`, `none` and `overlay` drivers, SCTP with multihoming
  (`sctp_bindx`, `sctp_connectx`, failover between networks), `ping` and `ping6`,
  access to programs of the host, and socket tables for `ss` and `netstat`.
- **Logging:** the `syslog`, `gelf`, `fluentd`, `splunk` and `awslogs` drivers.
- **Volumes and storage:** `tmpfs`, `bind`, `cifs` and NFS volumes (NFS through a client of
  Elfo's own); volumes shared between running containers, with FIFOs, UNIX sockets, `inotify`
  and descriptor passing; `inotify` events for changes made by Windows programs, so file
  watchers reload.
- **Resources:** memory limits enforced with kernel working set limits; block I/O weights;
  CDI devices, with the hooks of their specs.
- **Sound:** a PulseAudio server that plays and records through Windows, with modules, D-Bus,
  LADSPA and echo cancellation; ALSA devices (`--device /dev/snd`), with sequencer and MIDI.
- **Game controllers:** `--device /dev/input` with XInput and HID pads, hotplug, rumble, force
  feedback, and the motion sensors, touchpad, lights and battery of PlayStation and Switch pads.
- **Graphics card:** `--gpus` and `/dev/dri` give Vulkan and OpenGL; on NVIDIA cards also CUDA,
  NVML and `nvidia-smi` (glibc images with WSL installed get `/dev/dxg`, so PyTorch works).
- **GUI:** drag and drop between programs and with Windows, copy and paste of images, mouse
  capture for games, scaling, and the X SHAPE, XFIXES, RandR and GLX extensions.

### Changed

- `execve` costs about half: the code of shared libraries is patched once and reused by forked
  processes, and unmapping a program no longer copies its pages first. A loop of `/bin/true` went
  from 20 to 9 ms per turn, and `apt-get install` takes about 20% less time.
- Creating processes (`fork`) no longer gets slower with each file a container has in RAM: in the sandbox only its first process keeps their handles, and the libraries of a script's programs are kept built. An `apt-get install` takes about half the time.
- A program run over and over by a shell no longer has its libraries patched again in every
  child: the patched code is kept in the memory the container's processes share.

### Fixed

- `ADD` of a git repository into a folder wrote the folder twice, which left a broken whiteout
  in the layers of later steps.
- `ADD --checksum` of a git repository accepts the id of an annotated tag, and a downloaded file
  is named after `Content-Disposition` when no name is given, as with BuildKit.
- A process run as a named or numbered user had no supplementary groups: it now gets the primary
  group and the ones /etc/group lists for the user, as with Docker.
- /proc/sys/kernel/random (`uuid`, `boot_id` and the entropy values) did not exist.
- `--cache-to` wrote over a cache that BuildKit had written under the same name, in a format
  BuildKit cannot read; Elfo's own format is now refused there.
- With a `# syntax=` frontend, the folders a `COPY --chown` creates above its destination now
  belong to the given owner, as with BuildKit, and a step taken from the cache shows `CACHED`.
- `start -a`, `start -ai` and `attach` show only the run they follow, each stream to its own,
  as Docker does; a restart policy emits `start` and `die` for every run.
- A container that fails to start is left as Docker leaves it (`Created`, with the status of the
  failure), `run -d` prints its id, and `run` exits with 125, 126 or 127. A restart policy does
  not retry it.
- A second `start` ran the image's copy of an entrypoint that the container had deleted or
  replaced.
- Events written at the same moment could both be lost, as the `start` and `die` of a container
  that ends at once.
- `events` showed `start` before the start was known to work, so also for a failed one; a start
  over the Engine API showed it twice.
- `rm` on a single file mounted with `-v` deleted the file on Windows; it now fails with
  `EBUSY`, as on Linux.
- With memory plus swap bounded, pages a program filled with zeros could escape the limit.
- `apt-get` on Debian and Ubuntu images stopped with "stack smashing detected".
- Programs that shrink and grow their heap could find old data in it, and `mmap` failed after
  8 GiB.
- Layers larger than 4 GiB had a wrong digest.
- Passing a file of a container's private `tmpfs` or `/dev/shm` to another container over
  `SCM_RIGHTS` failed with `EOPNOTSUPP`; both now share the file.
- `inotify` and POSIX message queue descriptors could not be passed to another container over
  `SCM_RIGHTS`.
- A file of an NFS volume and a sound device can now be passed to another container over
  `SCM_RIGHTS`, also to one that has neither the volume nor the device.
- Passing an epoll descriptor over `SCM_RIGHTS` failed with `EOPNOTSUPP`; it now arrives with
  the files it watches, also in another container.
- An epoll set was each process's own copy after `fork`. It is now one set, as on Linux: an
  `epoll_ctl` or a one-shot in one process counts for all that have it.
- Several hangs after `fork`, in sockets, signals and threads.
- Parallel builds or versions of Elfo could remove each other's loader copy.
- Datagram sockets now keep their replies apart for each destination.
- NFS volumes against a real server: with version 4, locks were lost when the server restarted,
  files of `root` showed as belonging to nobody, and a volume idle for longer than the lease gave
  I/O errors; with version 3, a lock manager that did not answer failed a `hard` mount and a
  refusal for lack of resources looked like a lock held elsewhere.

### Still different from Docker

The compatibility page of the documentation has the full list. The largest items: Vulkan and
OpenGL get no card in a program executed after `fork` when the parent had used it, and CUDA in
images without glibc or on hosts without WSL has the same limit; `macvlan` and `ipvlan` cannot
reach the physical network without administrator rights (Docker
Desktop for Windows does not support `macvlan` either).

## [0.1.2] - 2026-12-15

### Added

- The help of each command and subcommand lists and describes its options.

### Fixed

- Hangs after `fork` while threads of the loader held locks.

## [0.1.1] - 2026-12-14

### Added

- `--help`, `--version` and the usage of each command, as Docker has.

## [0.1.0] - 2026-12-14

First release: Linux x86-64 binaries and Docker images run on Windows without a virtual machine,
with a Docker and Compose compatible command line and a GUI for Wayland and X11 programs.

[0.2.0]: https://github.com/erycson/Elfo/compare/v0.1.2...v0.2.0
[0.1.2]: https://github.com/erycson/Elfo/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/erycson/Elfo/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/erycson/Elfo/releases/tag/v0.1.0
