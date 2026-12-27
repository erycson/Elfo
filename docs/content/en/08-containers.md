---
title: Containers
section: Guides
---

# Containers

This page covers the parts of the container lifecycle where Elfo differs from Docker. Command names and most flags match Docker, so only the differences are listed.

## Records and the registry

Elfo has no daemon. State lives in files under `ELFO_HOME`:

- `containers\<name>\spec` and `state` are `key=value` files. `state` holds `id`, `image`, `created`, `started`, `finished`, `exit` and `command`. `spec` holds `file`, `service`, `project`, `rm`, `networks` and `index`. The container's output is in `containers\<name>\log`.
- A running container is registered in `run\<pid>`, where the pid is the outermost process of the container. The file carries the name, stop signal, grace period, stopped and paused marks, the control folder, the child process and health fields.
- A machine-wide mutex, `Local\elfo-registry-lock`, protects registry updates.
- If a registered process is gone, its record is closed with exit code 137.

## Names and ids

- An id is 12 hex digits: an FNV hash of the name and the time.
- Without `--name`, Elfo generates an `adjective_noun` name such as `brave_elf`.
- A name must not be empty or contain `/`, `\` or `:`. A name in use is an error.
- Commands that take a container accept the name, the id, a unique id prefix, or the pid of a running container.

## Starting

`elfo run IMAGE [args]` with Docker options (the first argument starts with `-` and is not `-f`) creates the record and a one-service Compose file (`compose.json`, service name `app`), then runs it.

- In the foreground, the output goes to the terminal and is also appended to the container log.
- A foreground `run` is a client of the container: `ctrl-p,ctrl-q` (or `--detach-keys`) leaves it in `run -it`, and when the client is gone the container goes on. Without `-i` the program gets no input. With a restart policy `run` ends with the first run of the program.
- `run` ends with the status of the program. When it is refused or the container cannot start, it ends with 125, with 126 if the program may not be executed and with 127 if the program is not found. A `create` with options that make no sense ends with 125.
- Short options may be joined in any order (`-di`, `-itv /a:/b`).
- With `-d`, and with `start`, Elfo launches `elfo run -f <compose.json>` as a detached process (new process group, hidden when possible), with stdout and stderr appended to the log. The log keeps accumulating over restarts.
- `--rm` removes the container when it exits; when `run` returns, the record is gone and the name is free. It is refused together with a restart policy, as in Docker.
- When the first process of a container ends, what it left running in the container is killed at once, as Linux does with a PID namespace (also with `ELFO_SANDBOX=0`).

Every Docker flag is either mapped, accepted with no effect, or an error:

- Mapped to Compose keys: `-d`, `--name`, `-e/--env`, `--env-file`, `-p/--publish`, `--expose`, `-v/--volume`, `--mount`, `--tmpfs`, `--network/--net`, `--network-alias`, `-h/--hostname`, `--domainname`, `-u/--user`, `-w/--workdir`, `--entrypoint`, `--restart`, `--health-*`, `--no-healthcheck`, `-m/--memory`, `--pids-limit`, `--add-host`, `--dns*`, `-l/--label`, `--label-file`, `--stop-signal`, `--stop-timeout`, `--read-only`, `--privileged`, `--init`, `--gui`.
- Implemented or validated like Docker (see "Security, namespace and device options" below): `--cap-add/--cap-drop`, `--security-opt`, `--group-add`, `--sysctl`, `--init`, `--ip/--ip6/--link-local-ip/--mac-address`, `--ipc`, `--pid`, `--uts`, `--userns`, `--cgroupns`, `--cgroup-parent`, `--runtime`, `--isolation`, `--device`, `--device-cgroup-rule`, `--gpus`, `--storage-opt`, `--annotation`, `--volume-driver`, `--platform`, `--sig-proxy`, `--detach-keys`.
- Accepted with no effect: `--disable-content-trust`; the value of `-a`/`--attach` is ignored. `--pull` (`missing` by default, `always`, `never`) decides whether the image is downloaded first, `--cidfile` writes the container id to a file, and `--log-driver` and `--log-opt` map to `logging` (`max-size`, `max-file`; `none` keeps no log).
- An unknown flag stops with `unknown option: X (see `elfo run --help`)`.

`-P` publishes the image's exposed ports on free host ports. `--network` accepts `none`, `host`, `bridge`, `default` and `container:<name or id>` (the network of another container), or the name of an existing user network.

`-p` takes `[ip:]host:container[/tcp|udp]`; TCP and UDP are separate tables, and the `ip` limits the address the host port listens on.

## Stopping

`stop` writes a `stopped` mark in the registry and a control file `elfo-ctl-<id>` with one signal number per line into the container's control folder, so that signals sent one after the other (`kill`, `stop`) all arrive, in order. A control thread in the container wakes when the folder changes (and looks at least every 250 ms), picks the file up and signals the first process (pid 1) alone, as Docker does. The signal is 15 by default, or the container's `stop_signal`. After the grace period, 10 s by default or the `stop_grace` value, the process tree is terminated.

Pid 1 is the init of the container's PID namespace and is treated as in Linux (`pid_namespaces(7)`): a signal it has no handler for does nothing, whether it comes from the container itself (`raise`, `kill 1`, also from `exec`) or from `kill -s` and `stop`. `SIGKILL` and `SIGSTOP` work only from outside the container (`elfo kill`, `elfo stop`, the memory killer); sent from inside they are dropped and `kill` still returns 0. `kill -1` never reaches pid 1. A fault of pid 1 (a real `SIGSEGV`, `abort`) still ends it. So a program without a `SIGTERM` handler makes `stop` wait the grace period and end with 137; `--init` avoids that. A program run directly (`elfo ./prog`) is pid 1 too, but Ctrl+C and closing the terminal still end it.

A process whose parent ended becomes a child of pid 1 (or of the nearest `PR_SET_CHILD_SUBREAPER` above it), as on Linux: pid 1 gets `SIGCHLD` when it ends and collects it with `wait`, also when it had already ended or was started by `exec`. A program that never waits leaves zombies; with `--init`, `docker-init` collects them.

| Command | Notes |
| --- | --- |
| `stop -t N -s SIG` | Grace period and signal |
| `kill [-s SIG]` | Default signal is 9. `SIGKILL` ends the container at once and marks it stopped. Other signals go to the first process without a grace period. |
| `restart` | `stop` followed by `start`; a `--rm` container stays, with its files, and goes when it exits by itself |
| `rm [-f] [-v] [-l]` | A running container needs `-f`, which stops it with a grace period of 0 |
| `pause` / `unpause` | Hold and resume every thread of the program. A paused container keeps answering reads of its `/proc`, `top` and `cp`; `exec`, `attach` and `start` are refused, no health test runs, and `stop` unpauses it to deliver the signal. So does `kill`, unless the container has a stop signal of its own (`--stop-signal`, `STOPSIGNAL`) and this is another one: that signal waits for `unpause` |
| `rename` | Also a running container; other containers find it by the new name |
| `wait` | Polls every 100 ms and prints the exit code |
| `logs` | `-f`, `--tail/-n`, `-t`, `--since`, `--until`. Elfo records when each line is written, and `-t` and the time filters use that time. What the container wrote to standard error comes out on standard error. `--details` is accepted and has no effect. |
| `update` | `--restart`, `-m`, `--memory-swap`, `--memory-reservation`, `--kernel-memory`, `--pids-limit`, `--cpus`, `-c`, `--cpu-period`, `--cpu-quota`, `--cpu-rt-*`, `--cpuset-*`, `--blkio-weight`. A running container takes the new limits at once. This also works for containers created by Compose. |

## The control channel

`exec` needs a running container; `cp`, `diff`, `export` and `commit` also work on a stopped one, over the saved layer (see below).

1. The client writes `elfo-op-<id>-<n>.req`, a JSON request.
2. The container's control thread renames it to `.run` and starts a request thread.
3. The thread writes the result to `.out` and `.err` files and finally `.exit`.

Request kinds are `exec`, `cp-out`, `cp-in`, `diff` and `dump`. The container remembers its environment, working directory and user and applies them to processes started by `exec`.

Differences from Docker:

- `top` and `attach` need a running container, as in Docker. `top` shows the command lines of the programs, under the options of `ps` it is given (`-ef` by default; also `aux` and `-o`, `-eo` with a list of columns). The PIDs are those of the container, as `ps` inside it shows them (the first process is 1), and not those of the machine, as in Docker: here those are the ones of Windows, which mean nothing to the program. `inspect` has in `State.Pid` the Windows PID of the process that runs the first program of the container, as in Docker, and 0 when there is none (ended, or between two runs of a restart policy). Whoever ends that process by force ends the container with 137, as a `SIGKILL` from outside does in Docker (`OOMKilled` stays `false`): a restart policy counts it as a failure, and what it wrote is kept as below. A user other than root is its number. The writable layer is kept with the container record (`layer.tar` and `layer.changes`): it is saved when the container ends, every few seconds while it runs, and before `stop` or `kill` ends it by force. A loader killed by force (Task Manager, a crash) loses nothing: the launcher above it, which holds the files in memory with it, writes the layer. If the launcher is killed too, what was saved last is kept, so up to the last few seconds of writes are lost. Outside the AppContainer the files being saved are in `ELFO_HOME\layers`, and a start removes those of runs that are over. Those that older versions left in `%TEMP%` are removed only if no process has the number in their name, they are older than the last start of the machine or than 24 hours, and neither this home, the default one nor one that a run in the AppContainer names has the run in its registry.
- `exec -i` and `exec -t` work like Docker's: `-i` streams stdin while the command runs, `-t` gives the command a simulated terminal (with `-it` the input must be a console, otherwise: `the input device is not a TTY`).
- The terminal of `-t` (`run`, `exec`, `start -ai`, Compose and the API) is one object of the container, shared by its processes. The settings (`stty`), the size, the session and the foreground group belong to the terminal, so a child reads the keys and an editor gives the shell its settings back. `^C`, `^\` and `^Z` go to the foreground group also while nobody reads, a background process that reads stops with `SIGTTIN`, and a new window size arrives as `SIGWINCH`. The launcher of the container holds the terminal, and `run -it`, `start -ai` and `attach` are clients of it: `ctrl-p,ctrl-q` (or `--detach-keys`) leaves the container running, and so does closing the window, unless the first process ends at the `SIGHUP` that `run` passes on, as with Docker. `--rm` still removes the container when it ends.
- `attach` passes the input to a container created with `-i` (`--no-stdin` does not), puts the console in raw mode when there is a terminal, and exits with the status of the container, or 0 when the keys detach it. When the input of a client ends, that of a container without a terminal is closed only if it was created attached (`run -i`), and stays open with `run -di`. The client shows the output until the container ends, also after its own input is over. A foreground `run` without `-t` and `compose run` are clients in the same way: others may attach beside them, and when the client is gone the container goes on. The same holds with `ELFO_SANDBOX=0` and `1`.
- Anonymous volumes are kept by `rm`; `rm -v` and `--rm` remove them.

## Security, namespace and device options

Elfo has no kernel, so each option below is simulated inside the loader and behaves as Docker's does. Invalid values fail with Docker's own message.

| Option (Compose key) | Behavior |
| --- | --- |
| `--cap-add`, `--cap-drop`, `--privileged` (`cap_add`, `cap_drop`, `privileged`) | Real capability sets, starting from Docker's default bounding set. `--cap-drop` is applied first, then `--cap-add`; `ALL` is accepted. `capget`, `capset` and `prctl` work, and `/proc/self/status` shows `CapInh`, `CapPrm`, `CapEff`, `CapBnd`, `CapAmb`. Without `DAC_OVERRIDE` (`--cap-drop DAC_OVERRIDE` or `ALL`), root obeys file permissions like any user; with `DAC_READ_SEARCH` it still reads every file and folder. Without `CHOWN` and `FOWNER` it changes only what is its own. An unknown name fails with `Unknown capability to add/drop: "X"`. |
| `--security-opt` (`security_opt`) | `no-new-privileges` sets `NoNewPrivs` in `/proc/self/status`. `seccomp`, `apparmor`, `label`, `systempaths` and `writable-cgroups` are accepted. Anything else fails with `invalid --security-opt`. |
| `--group-add` (`group_add`) | Names are resolved in `/etc/group` (error: `Unable to find group X`), numbers are used as they are. The groups show in `Groups:` of `/proc/self/status`. |
| `--sysctl` (`sysctls`) | Only the keys Docker allows (`net.*`, `fs.mqueue.*`, `kernel.msg*`, `kernel.sem`, `kernel.shm*`); others fail with `sysctl "X" is not whitelisted`. Values show in `/proc/sys`. Writing to `/proc/sys` fails with `EROFS` unless the container is privileged. |
| `--init` (`init`) | The program runs as pid 2 under a pid 1 named `docker-init`. `/proc/1` exists, the parent of the program is 1, and a signal to pid 1 (`kill 1`, `kill -s`, `stop`) is handed to the program, which gets it as any process does. `SIGKILL` and `SIGSTOP` sent to pid 1 from inside do nothing. |
| `--ip`, `--ip6`, `--link-local-ip`, `--mac-address` (`ipv4_address`, `ipv6_address`, `link_local_ips`, `mac_address`) | A fixed address on a user-defined network (on the default network `run` fails with `user specified IP address is supported on user defined networks only`). Other containers of the network reach it, the container sees `eth0` (`/proc/net`, `/sys/class/net/eth0`) with that IP and MAC, and `inspect` shows them. Without `--mac-address` the MAC is `02:42:` plus the IP. |
| `--isolation` (`isolation`) | `default`: less privileged AppContainer (LPAC). `compat`: ordinary AppContainer (see [Isolation](isolation.md)). Docker's Windows values are refused, as Docker on Linux does. |
| `--ipc`, `--pid`, `--uts`, `--userns`, `--cgroupns`, `--cgroup-parent`, `--runtime` | Validated with Docker's messages (`invalid IPC mode`, `invalid PID mode`, `unknown or invalid runtime name`, ...) and shown by `inspect`. `--uts host` uses the Windows host name. `pid: host` and `container:x` share the process namespace between containers, and the `ipc` modes `shareable`, `host` and `container:x` share SysV IPC, POSIX queues and `/dev/shm`. A container started by a version of Elfo with another layout of the process table does not take part: `--pid container:x` onto it is refused, and `pid: host` leaves it out; restart it. `--ipc container:x` onto one with other structures in memory is refused too. |
| `--device`, `--device-cgroup-rule` | Devices the guest has (`/dev/null`, `zero`, `full`, `random`, `urandom`, `tty`, `console`, `ptmx`) are accepted. `/dev/snd` gives the container the sound of Windows, microphone included (see [Sound](#sound)). `/dev/input` gives it the game controllers (see [Graphical programs](#graphical-programs)). `/dev/dri` gives it the graphics card (see [Graphics card](#graphics-card)). A Windows file or folder is mounted at the container path. Any other device fails with `error gathering device information while adding custom device`. Rules are checked against Docker's format. |
| `--gpus` | Gives the container the graphics card of Windows (see [Graphics card](#graphics-card)). The driver may be left out or be `nvidia`; another driver, or a host with no Vulkan, fails with Docker's `could not select device driver ... with capabilities: [[gpu]]`. |
| `--storage-opt` | Fails with Docker's error for a host without that support (`--storage-opt is supported only for overlay over xfs with 'pquota' mount option`). |
| `--annotation`, `--volume-driver`, `--platform` | Annotations are stored and shown by `inspect`. Only the `local` volume driver exists. The platform must be `linux/amd64`. |
| `--sig-proxy` | The signals of the client go to the first process of the container, and the command keeps waiting: Ctrl+C is `SIGINT`, Ctrl+Break `SIGQUIT`, a closed window `SIGHUP`, as on Linux (the command line of Docker for Windows sends `SIGTERM`), the end of the Windows session `SIGTERM`. `run` passes them always; `start -a` and `attach` only for a container without a terminal, as in one the keys go to the terminal. With `--sig-proxy=false` (`run`, `attach`) Ctrl+C ends only the client, with 130, and the container goes on. |
| `use_api_socket` | Gives the container the Docker API socket (see [Docker API](#docker-api)). |

### CDI devices

As in Docker, `--device vendor.com/class=name` (also in `devices` of Compose and in `RUN --device`) adds what a [CDI](https://github.com/cncf-tags/container-device-interface) spec lists: environment variables, mounts, device nodes, groups and [hooks](#cdi-hooks). The specs are the `.json` and `.yaml` files of `ELFO_HOME\etc\cdi` and `ELFO_HOME\var\run\cdi` (the latter wins), and `docker info` lists their devices. The `hostPath` of a mount is a Windows path; a device node is one `--device` accepts. Without a spec, `nvidia.com/gpu` is the card of `--gpus`. In a build, a device needs `--allow device` unless the spec annotates it with `org.mobyproject.buildkit.device.autoallow`, and one nobody has is left out unless `required`.

#### CDI hooks

The `hooks` of a spec run at the OCI lifecycle points, as `runc` runs them for Docker: `prestart`, `createRuntime`, `createContainer`, `startContainer`, `poststart` and `poststop`, each with its `args`, `env` and `timeout`, and the container's state as JSON on its input. The bundle folder has a `config.json` with `root.path`, the process, the hostname and the annotations. A hook that fails before or right after the start fails the start with what the hook wrote, as any failed start does (`run` exits with 125, `start` with 1, and the container stays `Created` with status 128); a failing `poststop` is only a warning. The `path` is one of the host, except in `startContainer`, where it is one of the container; a path starting with `/` is under `ELFO_HOME`.

- A **Linux** program (ELF or `#!`) runs inside the container, where `root.path` is `/`, so it changes the rootfs directly (as `nvidia-ctk` does with links, the linker cache and permissions).
- A **Windows** program runs on the host. The rootfs lives in memory, so it gets a copy of it in the folder `root.path` points to, and what it changes there goes back into the container. Without `env` it inherits Elfo's. Names Windows refuses use the same substitute characters as WSL, and links of the rootfs are not copied.
- `poststop` sees the rootfs as the container left it, in a copy under the bundle (empty if the container was killed before it could be made).

## Graphical programs

`run --gui` (Compose key `x-elfo-gui: true`) shows the windows of Linux programs, Wayland or X11, as windows of Windows. There is no VNC, no separate X server and nothing to install: the container gets a Wayland compositor and an X11 server that are part of Elfo, with `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR` and `DISPLAY=:0` already set (also in `exec`).

```powershell
elfo run --gui my-image my-program
```

- Each program window, and each popup, is one Windows window, with the Windows title bar. Mouse, wheel, keyboard (with the Windows layout, AltGr included), resizing (within the smallest and largest sizes the program asks for), maximizing and closing work, and so does the program's own mouse cursor.
- Text and images copied in a program go to the clipboard of Windows (images as `image/png`), and what is copied in Windows can be pasted in the program. As on Linux, a program only reads or writes the clipboard while one of its windows has the keyboard.
- Programs drag and drop between their windows as on Linux (XDND and `wl_data_device`), also from a Wayland program to an X11 program of the same container and back. Files, folders and text dragged from Windows can be dropped on a program. The files are copied into the container, under `/tmp/.elfo-drop`, and the program gets their `file://` addresses. A drag from a program that leaves its windows goes on as a drag of Windows: the files are copied to `%USERPROFILE%\.elfo\drag` and can be dropped on the desktop or on any Windows program.
- The compositor runs inside the sandbox; only the finished pixels reach the process that owns the windows, through shared memory. It needs the sandbox (`ELFO_SANDBOX=0` shows no windows).
- Protocols: `wl_compositor`, `wl_subcompositor`, `wl_shm`, `wl_seat` (pointer and keyboard), `wl_output`, `wl_data_device_manager` (clipboard), `xdg_wm_base`, `xdg-decoration`.
- X11: the core protocol (windows, drawing, pixmaps, events, selections), the XKEYBOARD, XInput2 (with smooth scrolling), MIT-SHM, RENDER and BIG-REQUESTS extensions, and the duties of a window manager, so no other one is needed (an image may run its own, see below). Core fonts are drawn with the Consolas of Windows. X programs have the clipboard of Windows too.
- A game can hold the mouse: locked or confined pointer and relative movement (Wayland `zwp_pointer_constraints_v1` and `zwp_relative_pointer_manager_v1`; X11 grabs and XInput 2 raw motion). Windows frees it when you switch to another window (Alt+Tab). Full screen at a lower resolution works too (`wp_viewporter`, `xdg_output`).
- Game controllers: with `--device /dev/input`, the controllers of Windows are in `/dev/input` as evdev (`event0`..) and joydev (`js0`..) devices. One that Windows sees through XInput (Xbox and compatible) is an Xbox 360 pad, with rumble. Force feedback is the kernel's: rumble, periodic effects and gain on pads with two motors, as Linux emulates them there, and on wheels and joysticks of the HID PID class all the effects they have, gain and autocentering, as `hid-pidff` does; effects end when the program closes the device. A Switch Pro controller or Joy-Con is taken over as `hid-nintendo` does, with calibration and HD rumble. Any other joystick or gamepad is read through HID and keeps its name, ids, buttons and axes, mapped as Linux's `hid-input` maps them; a DualShock 4 or DualSense is mapped as `hid-playstation` does, with rumble. As those two drivers do, a PlayStation or Switch controller also has a second device with its accelerometer and gyroscope, calibrated and timestamped, and a PlayStation one a multitouch device for its touchpad; their lights are in `/sys/class/leds` (written by a privileged container, as Docker mounts `/sys` read-only) and their battery in `/sys/class/power_supply`. As on Linux, a controller plugged in or unplugged while the container runs appears or disappears there, with inotify events, and in `/sys/class/input`; reading an unplugged one fails with `ENODEV`. It works without `--gui` too.
- OpenGL (up to 4.5) works on Wayland, on X11 with GLX and with EGL: Mesa draws with the processor inside the container (install `mesa-dri-gallium` on Alpine, `libgl1-mesa-dri` on Debian).
- Drawing is done by the processor, in shared memory, unless the container has the [graphics card](#graphics-card).
- Tested with the `foot` terminal, `xterm`, `xclock` and `xeyes` of Alpine and with Elfo's own test programs (`fixtures/musl/wayland.c` and `x11.c`), and with GTK 3, GTK 4, Qt 5 (`keepassxc`, over X11) and Qt 6 (`qterminal`) programs, over Wayland and over X11. With the SHAPE extension, windows that are not rectangles keep their shape on Windows (`xeyes` shows only the eyes), and where a window takes no pointer the click goes to what is under it.

### Whole desktops

When a program in the container becomes the X11 window manager, as a desktop environment does, the whole X screen is shown as one borderless Windows window the size of the primary screen, and the guest's window manager places, decorates and focuses the windows inside it. XFCE 4 of Alpine runs this way: panel, menus, desktop icons, terminal, file manager, moving, maximizing and closing windows.

![XFCE of Alpine running in an Elfo container on Windows](../../assets/xfce.jpg)

```dockerfile
FROM alpine:3.22
RUN apk add --no-cache xfce4 xfce4-terminal dbus dbus-x11 font-dejavu adwaita-icon-theme
RUN dbus-uuidgen --ensure=/etc/machine-id
ENV XDG_SESSION_TYPE=x11
CMD ["dbus-launch", "--exit-with-session", "startxfce4"]
```

```powershell
elfo build -t my-desktop .
```

```powershell
elfo run --gui my-desktop
```

- `ENV XDG_SESSION_TYPE=x11` tells Elfo the image is a desktop: toolkits are pointed at X11 (`GDK_BACKEND=x11`, `QT_QPA_PLATFORM=xcb`) and no `WAYLAND_DISPLAY` is set, so no program opens a window outside the desktop.
- Keys such as Alt+F4 go to the desktop. Switch away with Alt+Tab or the Windows taskbar; closing the "Elfo" window from the taskbar ends the session.
- The screen starts with the size of the primary monitor and follows its resolution; `xrandr` lists common sizes and switches to one, and takes new modes. There is no system D-Bus, so features that need it, such as power management, are absent.

## Graphics card

With `--gpus all` (in Compose, `gpus` or a device reservation), `--device /dev/dri`, `-v /dev/dri:/dev/dri` or `--privileged`, the container uses the graphics card of Windows. There is nothing to install on Windows beyond the card's own driver.

```powershell
elfo run --gui --gpus all my-image vkcube
```

- Vulkan: Elfo adds a driver to the container (`/usr/share/vulkan/icd.d/elfo.json`) that passes each call to the Vulkan of Windows. The image needs the Vulkan loader (`vulkan-loader` on Alpine, `libvulkan1` on Debian). With `--gui`, programs present to Wayland and X11 windows.
- OpenGL and OpenGL ES: Mesa draws them over Vulkan (Zink). Elfo sets `GALLIUM_DRIVER=zink` when the image has the Vulkan loader and none of `GALLIUM_DRIVER`, `MESA_LOADER_DRIVER_OVERRIDE` and `LIBGL_ALWAYS_SOFTWARE` is set. Install Mesa as for drawing without the card.
- Each finished frame is copied back to memory and handed to the compositor, so very large windows cost more than on Linux.
- With an NVIDIA card, CUDA, NVML and `nvidia-smi` are there, as with Docker and the NVIDIA container toolkit. In an image with glibc (Debian, Ubuntu), on a Windows that has WSL installed, the container gets what Docker on WSL2 gives it: `/dev/dxg`, whose calls Elfo passes to the graphics kernel of Windows, and the Linux libraries of NVIDIA and Microsoft (`libcuda`, `libnvidia-ml`, `libdxcore`, `nvidia-smi`), read from this computer when the container starts and never copied. Programs that use the driver API, NVIDIA's runtime library (`libcudart`) or PyTorch run on the card. As on WSL2, there are no `/dev/dri` or `/dev/nvidia*` nodes.
- In an image without glibc (Alpine), or without WSL on Windows, `libcuda.so.1` and `libnvidia-ml.so.1` of Elfo pass each call to `nvcuda.dll` and `nvml.dll` of Windows, and `nvidia-smi` runs the one of Windows. Only the driver API and NVML work this way: `libcudart` checks the integrity of the driver, which a forwarded library fails (`Error 103: integrity checks failed`). No process of Windows is listed and options that change the card are refused with `Insufficient Permissions`.
- A forked child of a process that used the card does not have it: in CUDA it gets `CUDA_ERROR_NOT_INITIALIZED`, as on Linux. A program it then executes has CUDA through `/dev/dxg`, but not Vulkan: it draws OpenGL with the processor and sees no Vulkan card (an editor that starts the game it runs, for example), and so does not reach CUDA through the forwarding libraries either. The graphics driver of Windows stays in the memory of the forked process, without its threads and connections, and cannot be started again there.
- Tested with an NVIDIA RTX 3090 (`nvidia-smi`, `libcudart` 11 and 12, PyTorch 2.15 training on Debian, a CUDA kernel and callbacks, `vulkaninfo`, `vkcube` on Wayland, XCB and Xlib, `glxgears` and `es2gears` of Alpine).

## Sound

Linux programs are heard through Windows. Elfo has its own PulseAudio server inside the container, so there is nothing to install on the host, and `PULSE_SERVER` is already set.

| How the container is run | Playback | Microphone |
|---|---|---|
| `run --gui` | Yes | No |
| `run --device /dev/snd`, `run --privileged` | Yes | Yes |
| `-v /run/user/1000/pulse:/run/user/1000/pulse` (or the socket itself), as on a Linux host | Yes | Yes |
| Otherwise | No | No |

```powershell
elfo run --device /dev/snd my-image paplay /sounds/bell.wav
```

- Each stream of a program is one stream of the default Windows device, so it follows the Windows volume mixer and a change of the default device. `pactl` lists and changes the streams, volumes and mutes.
- Sample formats from 8 bits to 32-bit float, A-law and μ-law, any rate, and up to 32 channels; Windows resamples and remixes.
- A program that speaks PulseAudio needs only its client library (`libpulse`). A program that only speaks ALSA works with `--device /dev/snd` (or `--privileged`), with no plugin in the image: the container has the kernel's devices `controlC0`, `pcmC0D0p` and `pcmC0D0c` of one card, `Elfo`, with `mmap` or read/write transfer and `poll`, and its entries in `/sys/class/sound` (and `/proc/asound` when privileged, as Docker hides it otherwise). It plays and records on the default Windows devices, and its mixer (`amixer`, `alsamixer`) is their volume and mute, so changing it changes them in Windows. As on a card without hardware mixing, one program at a time holds each `hw` device, of this container or another one given the card (another gets `Resource busy`), and the `default` device goes through `dmix` and `dsnoop`, which share it (`/dev/snd/timer` included). Also as on Linux: the status and control pages can be mapped, the two directions can be linked, descriptors can be passed to another process, and the nodes are `root:audio` (gid 29) with mode 0660. MIDI works as well: the sequencer (`/dev/snd/seq`, so `aplaymidi`, `aconnect`, `aseqdump` and soft synths see each other, also across containers, as on one Linux host) has a `Midi Through` port and, for card 0, one port for each MIDI device of Windows, which `/dev/snd/midiC0D0` (`amidi`) gives as raw MIDI. As on a USB sound card, there is no `hwdep` device.
- The server runs inside the sandbox and only numbers and samples leave it. Sound needs the sandbox. A container that was not given the microphone is refused it, and one without `--gui` is refused windows and the clipboard.
- Modules are loaded and unloaded with `pactl load-module`: `module-null-sink`, `module-loopback`, `module-remap-sink`, `module-virtual-sink`, `module-combine-sink`, `module-null-source`, `module-remap-source`, `module-virtual-source`, `module-pipe-sink`, `module-pipe-source`, `module-native-protocol-unix` and `module-native-protocol-tcp`. Every sink has a monitor source. The monitor of the Windows output records all that Windows plays when the container may record, and only the sound of the container otherwise.
- The sample cache (`pactl upload-sample` and `play-sample`) and shared memory between client and server (POSIX and memfd) work. So do `module-echo-cancel` (an adaptive filter takes what the sink plays out of the microphone), `module-ladspa-sink` (the plugin is Linux code of the image, run as a program of the container with its C library, musl or glibc), `module-equalizer-sink` (set through D-Bus as in PulseAudio, after `load-module module-dbus-protocol`; `qpaeq` finds it by `PULSE_DBUS_SERVER`, already set, or by `org.PulseAudio.ServerLookup1` on the session bus, as soon as the programs that use the sound have one), `module-simple-protocol-tcp` and `-unix`, `parec --monitor-stream`, and the notice to a stream that it was moved.

## Logging drivers

`--log-driver`/`--log-opt` and Compose's `logging` take Docker's drivers with their options and messages:

| Driver | Where the log goes |
| --- | --- |
| `json-file` (default), `local` | `containers\<name>\log`, rotated by `max-size` and `max-file` |
| `none` | nowhere; `logs` is refused |
| `syslog` | `udp://`, `tcp://` or `tcp+tls://` (`syslog-tls-ca-cert`, `-cert`, `-key`, `-skip-verify`), RFC 3164 or 5424; `unix://` and `unixgram://` to a socket a container bound in a shared folder or volume, named by its path on the machine (`unix:///C:/data/log.sock`) |
| `gelf` | `udp://` (compressed, chunked) or `tcp://` |
| `fluentd` | `tcp://` or `tls://`, or `unix://` (as for syslog), with async mode, acknowledgements and retries |
| `splunk` | the HTTP Event Collector, in the `inline`, `json` or `raw` format |
| `awslogs` | CloudWatch Logs; credentials from `AWS_*` variables, `~/.aws/credentials`, the container endpoint or the role of the EC2 instance, which also gives the region |
| `journald`, `gcplogs`, `etwlogs` | the error Docker gives on a Linux host without the journal, Google credentials or that plugin |

The drivers that send the log elsewhere also keep a local copy for `logs` (dual logging): `cache-max-size` (20m), `cache-max-file` (5) and `cache-disabled`. `tag`, `labels`, `labels-regex`, `env`, `env-regex`, `mode=non-blocking` and `max-buffer-size` work as in Docker. A driver that cannot reach its server keeps the container from starting. TLS trusts the authorities of Windows.

## Compose global options

- `--ansi always|never|auto` and `--no-ansi` control the colored service prefix of `up` and `logs` (one color per service, as Compose does).
- `--compatibility` names containers `<project>_<service>_<n>` as Compose v1 did.
- `--all-resources` also creates and lists the networks and volumes that no service uses.
- Services that do not depend on each other are started and stopped at the same time. `--parallel N` (or `COMPOSE_PARALLEL_LIMIT`) limits how many images are pulled, and containers started or stopped, at once; there is no limit by default.
- `config --no-interpolate` leaves `${VAR}` as written; `--no-normalize` prints the files as merged, without normalizing; `--no-path-resolution` keeps relative paths; `--no-consistency` skips the checks for undefined services, networks and volumes; `--resolve-image-digests` and `--lock-image-digests` pin each image to the digest recorded when it was pulled (a locally built image fails, as an image with no registry does in Docker).

## Containers of another version

After an update, the containers that the older Elfo started keep running with it, and the new command line works on them. `stop`, `kill`, `rm`, `restart`, `pause`, `unpause`, `exec`, `cp`, `diff`, `logs`, `inspect`, `port`, `ps`, `compose ps`, `compose stop` and `compose down` are as for any other container.

What needs the structures that the other version keeps in memory is refused with a message that ends in `another version of Elfo started it, restart it with this one`: `--pid container:x`, `--ipc container:x`, `--network container:x`, a `tmpfs` volume that the container mounts, and `top` of a container of 0.2.4 or before. `stats` shows `--` in `PIDS` with the same message, and the API leaves `pids_stats` empty. `--pid host` and `--ipc host` start without the containers of the other version and name them once on stderr. Unix sockets, by path or by abstract name, do not meet between versions. `elfo restart` starts the container again with the new version.

## Docker API

`elfo api` serves the Docker Engine API (version 1.47), so that the `docker` CLI, `docker compose`, SDKs and IDEs work against Elfo.

```powershell
elfo api
```

```powershell
docker -H npipe:////./pipe/elfo_engine ps
```

Without `-H` it listens on the named pipe `npipe:////./pipe/elfo_engine`, which only your Windows user can open. `-H` also takes `tcp://127.0.0.1:2375` and `unix://<path>`, and can be repeated. A TCP address has no authentication: whoever reaches it controls Elfo. `DOCKER_HOST` points a client at the server for a whole terminal.

`docker build`, `docker buildx build` and `docker compose build` work with their default settings: the API serves the BuildKit control service and the client's session (context, named contexts, secrets, registry credentials and `-o` outputs). `DOCKER_BUILDKIT=0` still selects the classic builder. `docker buildx du`, `docker builder prune` and `docker buildx history` (`ls`, `inspect`, `logs`, `rm`) read the same cache and the last 50 builds (`ELFO_HOME\buildhistory`).

`attach` over the API is the same as on the command line: the hijacked stream, with standard error apart when there is no terminal, and the websocket (`/containers/{id}/attach/ws`), both with input, `detachKeys` and any number of clients at once. As in Docker, over the API the end of the input of a client also ends what it is sent, unless the container has a terminal or its input ends with that client (`StdinOnce`).

The window size of a terminal follows the client (`resize` of containers and execs), and the program is told with `SIGWINCH`.

A container gets the socket with `-v /var/run/docker.sock:/var/run/docker.sock`, `--use-api-socket` or Compose `use_api_socket`; Elfo then serves the API for it, without `elfo api` running. As with Docker, such a container controls the images, containers and volumes, and can mount any folder your user can read.

## Related commands

`ps`, `inspect`, `top`, `stats`, `port`, `events`, `volume`, `network`, `system`, `version`, `info`, `images`, `tag`, `rmi`, `save`, `import`, `history`, `commit`, `login`, `logout`, `push`, `search`, `prune`, `image prune`, `builder prune` and `create` are all implemented. `--format` accepts a subset of Go templates (field paths, `json`, `index`, `join`, `len`, `lower`, `upper`, `title`, `split`, comparisons, `if`, `range`, `with`, and the `table` prefix).

`elfo version` and `elfo info` report the platform as `linux/amd64`, the storage driver as `elfo-ram` and the isolation as `appcontainer`.
