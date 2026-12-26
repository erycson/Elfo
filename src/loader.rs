//! Load sequence: mm -> files/proc -> image (+ interpreter) -> rewrite
//! -> protection -> VEH -> stack -> entry.

use crate::compose::Manifest;
use crate::elf::{self, Elf, PF_R, PF_W, PF_X};
use crate::exec::Program;
use crate::image::Image;
use crate::procfs;
use crate::stack::{
    self, AT_BASE, AT_CLKTCK, AT_EGID, AT_ENTRY, AT_EUID, AT_GID, AT_PAGESZ, AT_PHDR, AT_PHENT,
    AT_PHNUM, AT_SECURE, AT_UID,
};
use crate::{elf_image, exec, files, fsemu, mm, process, rewrite, signals, threads, trace, veh};
use std::convert::Infallible;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const PAGE_SIZE: u64 = 4096;

/// Guest root: the ELFO_ROOT variable, if set (e.g. a whole distro with /usr and /lib),
/// or the program's folder.
fn guest_root(program: &Path) -> PathBuf {
    match env::var_os("ELFO_ROOT") {
        Some(r) => PathBuf::from(r),
        None => program.parent().unwrap_or(Path::new(".")).to_path_buf(),
    }
}

/// Program path as seen from inside the root; outside it, just the name, at the root.
fn path_in_guest(program: &Path, root: &Path, name: &str) -> String {
    let absolute = |p: &Path| {
        let p = if p.as_os_str().is_empty() {
            Path::new(".")
        } else {
            p
        };
        std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
    };
    match absolute(program).strip_prefix(absolute(root)) {
        Ok(rel) => format!(
            "/{}",
            rel.to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/")
        ),
        Err(_) => format!("/{name}"),
    }
}

/// Variables that only exist because the host is Windows.
const WINDOWS_ONLY: &[&str] = &[
    "ALLUSERSPROFILE",
    "APPDATA",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMW6432",
    "COMPUTERNAME",
    "COMSPEC",
    "DRIVERDATA",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOCALAPPDATA",
    "LOGONSERVER",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PATHEXT",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMW6432",
    "PSMODULEPATH",
    "PUBLIC",
    "SESSIONNAME",
    "SYSTEMDRIVE",
    "SYSTEMROOT",
    "TEMP",
    "TMP",
    "USERDOMAIN",
    "USERDOMAIN_ROAMINGPROFILE",
    "USERNAME",
    "USERPROFILE",
    "WINDIR",
];

/// Does the value carry a Windows path (`C:\...` or `C:/...`)?
fn windows_path(v: &str) -> bool {
    let b = v.as_bytes();
    (0..b.len()).any(|i| {
        b[i].is_ascii_alphabetic()
            && (i == 0 || b[i - 1] == b';' || b[i - 1] == b'=')
            && b.get(i + 1) == Some(&b':')
            && matches!(b.get(i + 2), None | Some(0x5C | 0x2F))
    })
}

/// A Linux environment: what the user defined passes through, what belongs to Windows does not, and the basics
/// that a root login would give are filled in.
fn guest_environment(vars: impl Iterator<Item = (String, String)>) -> Vec<String> {
    let mut envp: Vec<String> = vars
        .filter(|(k, v)| {
            let k = k.to_ascii_uppercase();
            !k.is_empty()
                && !k.starts_with("ELFO_")
                && k != "LOADER_TRACE"
                && !k.contains('(')
                && !k.starts_with("PROCESSOR_")
                && !WINDOWS_ONLY.contains(&k.as_str())
                && !windows_path(v)
        })
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    for (name, value) in [
        (
            "PATH",
            "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        ),
        ("HOME", "/root"),
        ("USER", "root"),
        ("LOGNAME", "root"),
        ("SHELL", "/bin/sh"),
        ("TERM", "xterm-256color"),
    ] {
        let has = envp
            .iter()
            .any(|e| e.split_once('=').is_some_and(|(k, _)| k == name));
        if !has {
            envp.push(format!("{name}={value}"));
        }
    }
    envp
}

const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// What Docker gives the processes of a container (moby's `CreateDaemonEnvironment`): `PATH`,
/// `HOSTNAME` and, over them, the variables of the image and of the user. `TERM` goes with a
/// terminal (`add_term`) and `HOME` with the user of each process (`add_home`).
fn container_environment(config: &[(String, String)], hostname: &str) -> Vec<String> {
    let mut envp = vec![format!("PATH={DEFAULT_PATH}")];
    if !hostname.is_empty() {
        envp.push(format!("HOSTNAME={hostname}"));
    }
    for (name, value) in config {
        // The loader's own never reach the program.
        if name.is_empty() || name.starts_with("ELFO_") || name == "LOADER_TRACE" {
            continue;
        }
        let entry = format!("{name}={value}");
        match envp.iter_mut().find(|e| named(e, name)) {
            Some(e) => *e = entry,
            None => envp.push(entry),
        }
    }
    envp
}

fn named(entry: &str, name: &str) -> bool {
    entry.split_once('=').is_some_and(|(k, _)| k == name)
}

/// `TERM` of a process with a terminal, unless the container or the request chose one.
pub fn add_term(envp: &mut Vec<String>) {
    if !envp.iter().any(|e| named(e, "TERM")) {
        envp.push("TERM=xterm".to_string());
    }
}

/// `HOME` as runc fills it: when it is not set, or is empty, the home of the user the process
/// runs as (`cred::define_user` first).
pub fn add_home(envp: &mut Vec<String>) {
    if envp
        .iter()
        .any(|e| named(e, "HOME") && e.len() > "HOME=".len())
    {
        return;
    }
    envp.retain(|e| !named(e, "HOME"));
    envp.push(format!("HOME={}", crate::cred::home()));
}

const PHENT: u64 = 56;

/// Loads and runs `program`. `guest_args` is the guest's argv (argv[0] included).
/// Only returns on error: on success the guest ends the process with exit_group.
/// If the ELF asks for an interpreter (PT_INTERP), the ld.so from the guest root is loaded and
/// takes over the entry; it then loads the libraries with mmap, as on Linux.
pub fn run(program: &Path, guest_args: &[String]) -> Result<Infallible, String> {
    mm::init()?;
    let root = guest_root(program);
    let name = program
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    files::init(root.clone(), &files::tmpfs_from_env());
    let envp = guest_environment(
        env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
    );
    let path = path_in_guest(program, &root, &name);
    // argv[0] is the path as the guest sees it, never the host's.
    let mut argv = guest_args.to_vec();
    if let Some(first) = argv.first_mut() {
        first.clone_from(&path);
    }

    let data = std::sync::Arc::new(
        fs::read(program).map_err(|e| format!("could not read {}: {e}", program.display()))?,
    );
    // A script runs its interpreter, resolved inside the guest like any execve.
    if data.starts_with(b"#!") {
        let program = crate::exec::program(path.clone(), argv, envp)
            .map_err(|e| format!("could not execute {path} (errno {})", -e))?;
        return part_final(program);
    }
    let elf = elf::parse(&data)?;
    let interp = match &elf.interp {
        None => None,
        Some(guest) => Some(read_interpreter(guest)?),
    };
    crate::exec::remember(&path, &data);
    part_final(Program {
        path,
        name,
        data,
        elf,
        interp,
        argv,
        envp,
        mapped: false,
    })
}

fn default_nic(m: &Manifest) -> crate::ports::Nic {
    let ip: std::net::Ipv4Addr =
        m.ipv4
            .parse()
            .unwrap_or_else(|_| match u8::try_from(m.service_index) {
                Ok(i) if i > 0 => std::net::Ipv4Addr::new(127, 77, 0, i),
                _ => std::net::Ipv4Addr::new(172, 17, 0, 2),
            });
    let mac: Vec<u8> = crate::compose::mac_of(m, ip.octets())
        .split(':')
        .filter_map(|p| u8::from_str_radix(p, 16).ok())
        .collect();
    crate::ports::Nic {
        name: if m.interface.is_empty() {
            "eth0".to_string()
        } else {
            m.interface.clone()
        },
        mac: mac.try_into().unwrap_or([2, 0x42, 0, 0, 0, 0]),
        mtu: 1500,
        v4: Some(crate::ipam::Cidr {
            addr: ip.into(),
            prefix: 16,
        }),
        gw4: (ip.octets()[0] == 172).then_some(std::net::Ipv4Addr::new(172, 17, 0, 1)),
        v6: None,
        gw6: None,
        dns: false,
    }
}

/// The hostname the container gets when none is given (set by the parent process).
pub const VAR_HOSTNAME: &str = "ELFO_HOSTNAME";

/// The id of the container whose network this one has (set by the parent process).
pub const VAR_NETNS_OWNER: &str = "ELFO_NETNS_OWNER";

/// What the container's networks say of its ports (`resources::Rules`, set by the parent).
pub const VAR_NETWORK_RULES: &str = "ELFO_NETWORK_RULES";

/// Runs an image (step 7): the rootfs layer lives in RAM and the volumes point to the
/// host. `extra` replaces the manifest's `cmd`. Only returns on error.
pub fn run_image(img: &Image, m: &Manifest, extra: &[String]) -> Result<Infallible, String> {
    mm::init()?;
    files::init(PathBuf::from("."), &["/".to_string()]);
    img.mount(m)?;
    let mut tmpfs = m.tmpfs.clone();
    tmpfs.push("/dev/shm".to_string());
    crate::layer::set_tmpfs(&tmpfs);
    crate::limits::init(&m.limits);
    crate::limits::publish_to_oom_killer();
    files::share_ipc();
    // The id of the container whose network this one has, its own unless it joined another.
    let mut shared = m.shared_tmpfs.clone();
    let mut joined = false;
    if let Ok(owner) = std::env::var(VAR_NETNS_OWNER) {
        joined = std::env::var(VAR_HOSTNAME).is_ok_and(|own| own != owner);
        shared.extend(files::etc::shared_files(&owner)?);
    }
    files::share_volumes(&shared, &m.nfs)?;
    let rules = std::env::var(VAR_NETWORK_RULES)
        .map(|t| crate::resources::Rules::from_field(&t))
        .unwrap_or_default();
    let mut ports = m.ports.clone();
    // A port published by the joined container leads to whoever listens on it in the namespace.
    ports.extend(crate::ports::from_field(&m.netns_ports));
    if let Some(host_ip) = &rules.host_ip {
        for p in ports.iter_mut().filter(|p| p.ip.is_empty()) {
            p.ip.clone_from(host_ip);
        }
    }
    if rules.no_publish {
        ports.clear();
    }
    crate::ports::start(&ports, m.network);
    if rules.closed {
        crate::ports::close();
    }
    // Two stores may hold projects of the same name: their services never meet.
    crate::ports::join_project(&crate::ports::project_key(&m.project), m.service_index);
    // Docker names a container after its id when no `hostname` is given.
    let hostname = if m.hostname.is_empty() {
        std::env::var(VAR_HOSTNAME).unwrap_or_default()
    } else {
        m.hostname.clone()
    };
    files::etc::configure(&m.hosts, &m.dns, &m.dns_search, &hostname, &m.domainname);
    if let Some(p) = crate::status::current_id().and_then(crate::resources::read_hosts) {
        files::etc::set_peers(p);
    }
    crate::sysv::init_uts(false, &hostname);
    crate::sysv::init_uts(true, &m.domainname);
    if m.network == crate::compose::Network::None {
        crate::ports::isolate();
        crate::ports::set_nics(Vec::new());
    } else if m.network != crate::compose::Network::Host && crate::ports::nics().is_empty() {
        // Not on a network of the engine: the interface Docker's default bridge would give.
        crate::ports::set_nics(vec![default_nic(m)]);
    }
    files::etc::install(m.network == crate::compose::Network::Host, joined)?;
    files::socket::table::keep();
    if !joined {
        files::socket::table::new_namespace();
    }
    if m.init {
        let cmd = std::iter::once("/sbin/docker-init".to_string())
            .chain(std::iter::once("--".to_string()))
            .chain(m.argv(extra))
            .collect::<Vec<_>>()
            .join(" ");
        crate::limits::put("init_cmd", &format!("{cmd} "));
    }
    let hostname_used = hostname.clone();
    let mut env = m.env.clone();
    if let Some(access) = m.audio_access() {
        let record = access == crate::audio::Access::Record;
        crate::limits::put("audio", if record { "record" } else { "play" });
        crate::limits::put("audio_sockets", &m.sound_sockets.join(";"));
        if !env.iter().any(|(k, _)| k == "PULSE_SERVER") {
            env.push((
                "PULSE_SERVER".into(),
                format!("unix:{}", crate::audio::SOCKET),
            ));
        }
        // Where `module-dbus-protocol` listens once loaded (`qpaeq`).
        if !env.iter().any(|(k, _)| k == "PULSE_DBUS_SERVER") {
            env.push((
                "PULSE_DBUS_SERVER".into(),
                format!("unix:path={}", crate::audio::DBUS_SOCKET),
            ));
        }
    }
    if m.sound {
        crate::limits::put("sound", "1");
        // The folders are listed and looked up; the devices in them are simulated.
        files::seed("/dev/snd", 0o040755, 0, 0, &[], None)?;
        files::seed("/sys/class/sound", 0o040755, 0, 0, &[], None)?;
    }
    if m.input {
        crate::limits::put("input", "1");
        // The folder is listed and watched; the devices in it are simulated.
        files::seed("/dev/input", 0o040755, 0, 0, &[], None)?;
        files::seed("/sys/class/input", 0o040755, 0, 0, &[], None)?;
        // SDL looks for udev, which no container runs.
        if !env.iter().any(|(k, _)| k == "SDL_JOYSTICK_DISABLE_UDEV") {
            env.push(("SDL_JOYSTICK_DISABLE_UDEV".into(), "1".into()));
        }
    }
    if m.gpu {
        crate::gpu::install()?;
        // Mesa has no driver of its own for the card here: its OpenGL goes over Vulkan (Zink).
        // An image without the Vulkan loader keeps drawing on the CPU.
        let loader = [
            "/usr/lib/libvulkan.so.1",
            "/usr/lib/x86_64-linux-gnu/libvulkan.so.1",
            "/usr/lib64/libvulkan.so.1",
        ];
        let chosen = [
            "GALLIUM_DRIVER",
            "MESA_LOADER_DRIVER_OVERRIDE",
            "LIBGL_ALWAYS_SOFTWARE",
        ];
        if loader.iter().any(|p| files::present(p))
            && !env.iter().any(|(k, _)| chosen.contains(&k.as_str()))
        {
            env.push(("GALLIUM_DRIVER".into(), "zink".into()));
        }
    }
    if m.gui {
        crate::limits::put("gui", "1");
        // An image that says its session is X11, as desktop ones do, gets no Wayland: the
        // toolkits are told so, since they try its socket even without `WAYLAND_DISPLAY`.
        let x11 = env
            .iter()
            .any(|(k, v)| k == "XDG_SESSION_TYPE" && v == "x11");
        for (name, value) in [
            ("XDG_RUNTIME_DIR", crate::gui::RUNTIME_DIR),
            ("WAYLAND_DISPLAY", crate::gui::DISPLAY),
            // X_DISPLAY_NUMBER of the X server that goes with it.
            ("DISPLAY", ":0"),
        ] {
            if !env.iter().any(|(k, _)| k == name) && !(x11 && name == "WAYLAND_DISPLAY") {
                env.push((name.into(), value.into()));
            }
        }
        if x11 {
            for (name, value) in [("GDK_BACKEND", "x11"), ("QT_QPA_PLATFORM", "xcb")] {
                if !env.iter().any(|(k, _)| k == name) {
                    env.push((name.into(), value.into()));
                }
            }
        }
    }
    // BuildKit names the host of a `RUN` but gives it no `HOSTNAME`.
    let named_host = match std::env::var_os("ELFO_DUMP") {
        Some(_) => "",
        None => hostname.as_str(),
    };
    let base = container_environment(&env, named_host);
    // The saved layer comes back before the program is looked up: it may have deleted or
    // replaced it.
    files::mark_baseline();
    if !crate::sandbox::is_child()
        && let Some(id) = crate::status::current_id()
    {
        crate::layer::offer(id);
    }
    let id = crate::status::current_id();
    if let Some(id) = id {
        crate::salvage::tell(id);
    }
    crate::layer::restore();
    crate::salvage::arm();
    // After the saved layer: what it did to the folder and to /etc/passwd counts. The folder is
    // made while still root, as the Docker daemon makes it.
    let workdir = make_workdir(&m.workdir)?;
    crate::cred::define_user(&m.user)?;
    crate::cred::add_groups(&m.limits.list("group_add"))?;
    crate::caps::init();
    files::ops::chdir_at_start(&workdir).map_err(|e| format!("workdir {workdir}: errno {}", -e))?;
    let mut envp = base.clone();
    if m.tty {
        add_term(&mut envp);
    }
    add_home(&mut envp);
    let mut argv = m.argv(extra);
    let path = find_program(&argv[0], &envp)?;
    argv[0].clone_from(&path);
    // The same reading as `execve`: an entrypoint script (`#!`) runs under its interpreter.
    let program = crate::exec::program(path.clone(), argv, envp.clone())
        .map_err(|e| format!("could not execute {path} (errno {})", -e))?;
    if let Some(guest) = &m.api_socket
        && let Some(host) = std::env::var_os(crate::api::VAR_SOCKET)
    {
        files::socket::hand(guest, host.into())
            .map_err(|e| format!("{guest}: could not hand over the API socket (errno {})", -e))?;
    }
    crate::forward::hand()?;
    crate::oci_hooks::prepare_guest(m, &program.argv, &envp, &hostname_used);
    if m.read_only {
        // With hooks, only after them: they may change a read-only rootfs.
        match m.hooks.is_empty() {
            true => files::set_read_only(&m.tmpfs),
            false => *READ_ONLY.lock().expect("read-only") = Some(m.tmpfs.clone()),
        }
    }
    crate::health::prepare(
        m.health.clone(),
        &base,
        m.restart != crate::health::Restart::Never,
        &workdir,
        &m.user,
    );
    part_final(program)
}

/// Docker makes the working folder that the container does not have, with its parents, as
/// `root:root` and 0755 (moby's `SetupWorkingDirectory`). Returns the path cleaned as it does.
pub fn make_workdir(path: &str) -> Result<String, String> {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    let mut at = String::new();
    for part in parts {
        at.push('/');
        at.push_str(part);
        match files::ops::stat_guest(&at) {
            Ok(s) if s.is_dir() => {}
            Ok(_) => return Err(format!("Cannot mkdir: {path} is not a directory")),
            Err(_) => files::ops::mkdir(files::ops::AT_FDCWD, &at, 0o755)
                .map_err(|e| format!("Cannot mkdir: {path}: errno {}", -e))?,
        }
    }
    Ok(if at.is_empty() { "/".into() } else { at })
}

/// Program path inside the image: the given one if it has a slash, or the first match in PATH.
pub fn find_program(name: &str, envp: &[String]) -> Result<String, String> {
    if name.contains('/') {
        return Ok(name.to_string());
    }
    let path = envp
        .iter()
        .find_map(|e| e.strip_prefix("PATH="))
        .unwrap_or("/usr/bin:/bin");
    path.split(':')
        .map(|d| format!("{}/{name}", d.trim_end_matches('/')))
        .find(|c| files::ops::stat_guest(c).is_ok_and(|s| !s.is_dir()))
        .ok_or_else(|| format!("{name}: not found in the image PATH"))
}

fn part_final(program: Program) -> Result<Infallible, String> {
    crate::section::refresh_images();
    rewrite::built::start();
    threads::register_main();
    crate::tree::start();
    // The containers that share the PID namespace, before the program looks.
    crate::pidns::poll();
    if crate::limits::get("init_cmd").is_some() {
        crate::tree::enable_init();
    }
    crate::tty::start();
    veh::install();
    crate::oci_hooks::before_start()?;
    if let Some(tmpfs) = READ_ONLY.lock().expect("read-only").take() {
        files::set_read_only(&tmpfs);
    }
    // Before the program's image: the compositor is a fork and has no use for a copy of it.
    if crate::limits::get("gui").is_some() {
        crate::gui::start();
    }
    crate::audio::start_from_limits();
    crate::input::start();
    // As in `replace`.
    let gate = threads::enter();
    let (entry, sp) = install(program, Vec::new())?;
    if !crate::oci_hooks::after_start(crate::status::mark_up) {
        crate::status::mark_up();
    }
    crate::health::start();
    drop(gate);
    // SAFETY: entry and sp belong to the freshly mapped image and stack; the VEH is already installed.
    unsafe { enter(entry, sp) }
}

/// execve: discards the current program and jumps to `p`. There is no way back on error.
pub fn replace(p: Program) -> ! {
    // A fork that a thread of the loader makes meanwhile (`exec`, health checks, hooks) would find
    // the locks of the memory taken, and half of a program: it waits for the new one.
    let gate = threads::enter();
    mm::flush_shared();
    files::close_in_exec();
    // What the new program loads and is already in memory can stay: its code is rewritten.
    let mut wanted = vec![&p.data];
    wanted.extend(p.interp.iter().map(|(_, data, _)| data));
    let mut loaded = std::mem::take(&mut *LOADED.lock().expect("loaded images"));
    loaded.retain(|l| wanted.iter().any(|w| Arc::ptr_eq(w, &l.data)));
    let names: Vec<u64> = loaded.iter().map(Loaded::name).collect();
    stack::release();
    fsemu::set_base(0);
    signals::no_exec();
    crate::sys::proc::personality_in_exec();
    let installed = mm::reset(&names, crate::sys::proc::fixed_addresses()).and_then(|kept| {
        loaded.retain(|l| kept.contains(&l.name()));
        let ranges: Vec<(u64, u64)> = loaded.iter().flat_map(|l| l.ranges.clone()).collect();
        veh::keep_sites(&ranges);
        elf_image::release(&ranges);
        install(p, loaded)
    });
    match installed {
        Ok((entry, sp)) if crate::ptrace::tracee::new_program() => {
            drop(gate);
            crate::signals::delivery::begin(entry, sp)
        }
        Ok((entry, sp)) => {
            drop(gate);
            // SAFETY: as in `run`.
            unsafe { enter(entry, sp) }
        }
        Err(e) => {
            eprintln!("[loader] execve: {e}");
            process::die_by_signal(11)
        }
    }
}

/// An image in memory, rewritten, that the next execve can take over.
struct Loaded {
    /// The file it was read from: the same bytes are the same allocation (`exec` keeps them).
    data: Arc<Vec<u8>>,
    base: u64,
    /// The image and then its stubs.
    ranges: Vec<(u64, u64)>,
    /// The pages of its data.
    writable: Vec<(u64, u64)>,
}

impl Loaded {
    fn name(&self) -> u64 {
        self.ranges[0].0
    }
}

/// The `tmpfs` mounts of a read-only rootfs, until the hooks that may change it have run.
static READ_ONLY: Mutex<Option<Vec<String>>> = Mutex::new(None);

static LOADED: Mutex<Vec<Loaded>> = Mutex::new(Vec::new());

/// Puts the image in memory, ready to run: the one already there, if `kept` has it, or a new
/// one. Returns its base.
fn map_image(elf: &Elf, data: &Arc<Vec<u8>>, kept: &mut Vec<Loaded>) -> Result<u64, String> {
    let found = kept.iter().position(|l| Arc::ptr_eq(&l.data, data));
    let loaded = match found {
        Some(i) => {
            let l = kept.swap_remove(i);
            // Nothing is left to protect: the code is as it was (a program that had changed it would
            // not have kept the image) and the data was just committed again, read and write.
            elf_image::refresh(elf, data, l.base, &l.writable)?;
            l
        }
        None => {
            let base = elf_image::load(elf, data)?;
            let blocks = rewrite::blocks();
            let found = rewrite::rewrite(elf, base, data);
            veh::add_sites(found.sites);
            elf_image::protect(elf, base)?;
            mm::gate(&found.suspects);
            let mut ranges = vec![elf_image::extent(elf, base)];
            ranges.extend(rewrite::blocks().iter().filter(|b| !blocks.contains(b)));
            // A large file is not kept read, so no execve would find it again.
            match elf_image::data_pages(elf, base) {
                Some(writable) if data.len() <= exec::LARGEST_KEPT => {
                    mm::watch(ranges.clone(), writable.clone());
                    Loaded {
                        data: data.clone(),
                        base,
                        ranges,
                        writable,
                    }
                }
                _ => return Ok(base),
            }
        }
    };
    let base = loaded.base;
    LOADED.lock().expect("loaded images").push(loaded);
    Ok(base)
}

fn read_interpreter(guest: &str) -> Result<(String, std::sync::Arc<Vec<u8>>, Elf), String> {
    crate::exec::startup_interpreter(guest)
        .map_err(|e| format!("interpreter {guest}: errno {}", -e))
}

/// Maps the image (and the interpreter), builds the stack and returns (entry, rsp).
fn install(p: Program, mut kept: Vec<Loaded>) -> Result<(u64, u64), String> {
    let elf = &p.elf;
    let base = if p.mapped {
        map_file(elf, &p.path)?
    } else {
        let base = map_image(elf, &p.data, &mut kept)?;
        // An execve of /proc/self/exe runs the same file again.
        if p.path.starts_with("/proc/") {
            record_image(elf, base, &procfs::program());
        } else {
            record_image(elf, base, &p.path);
        }
        base
    };
    let main_entry = base + elf.entry;

    let (entry, interp_base) = match &p.interp {
        None => (main_entry, 0),
        Some((guest, data, elf)) => {
            let base = map_image(elf, data, &mut kept)?;
            record_image(elf, base, guest);
            trace!("interpreter {guest} at 0x{base:x}");
            (base + elf.entry, base)
        }
    };

    let (stack_base, stack_region) = stack::alloc(crate::sys::proc::fixed_addresses())?;
    mm::record(
        stack_base,
        stack_region.len() as u64,
        mm::PROT_READ | mm::PROT_WRITE,
        "[stack]",
        None,
    );
    let aux = auxv(elf, base, main_entry, interp_base);
    let sp = stack::fill(stack_region, stack_base, &p.argv, &p.envp, &aux);
    let exe = (!p.mapped).then_some(p.data);
    procfs::set_auxv(sp);
    procfs::set_process(exe, p.path, p.name, p.argv, p.envp);
    trace!("entry=0x{entry:x} sp=0x{sp:x}");
    Ok((entry, sp))
}

/// Maps the segments of the executable at `path` from the file, as the kernel does: nothing is
/// read until it is used, and only the code with something to patch is copied. Returns its base.
fn map_file(elf: &Elf, path: &str) -> Result<u64, String> {
    const MAP_PRIVATE_FIXED: u64 = 0x12;
    const MAP_ANONYMOUS: u64 = 0x20;
    let fd = files::open_at(files::ops::AT_FDCWD, path, 0, 0);
    if fd < 0 {
        return Err(format!("{path}: errno {}", -fd));
    }
    let (lo, hi) = elf_image::extent(elf, 0);
    let base = if elf.is_dyn() {
        mm::reserve(hi - lo)?.wrapping_sub(lo)
    } else {
        mm::reserve_fixed(lo, hi - lo)?;
        0
    };
    let up = |a: u64| a.next_multiple_of(PAGE_SIZE);
    let map = |at: u64, len: u64, prot: u64, flags: u64, fd: u64, off: u64| {
        let r = mm::mmap(at, len, prot, flags, fd, off);
        if r < 0 {
            return Err(format!("{path}: mapping at 0x{at:x}: errno {}", -r));
        }
        Ok(())
    };
    let segments = elf.segments.iter().try_for_each(|s| {
        let prot = protection(s.flags);
        let start = base.wrapping_add(s.vaddr);
        let (file_end, end) = (start + s.filesz, up(start + s.memsz));
        let page = start & !(PAGE_SIZE - 1);
        if s.filesz != 0 {
            let off = s.offset & !(PAGE_SIZE - 1);
            map(
                page,
                up(file_end) - page,
                prot,
                MAP_PRIVATE_FIXED,
                fd as u64,
                off,
            )?;
        }
        let zeros = if s.filesz != 0 { up(file_end) } else { page };
        // The rest of the last page of the file is the start of the zeros.
        if s.memsz > s.filesz && s.filesz != 0 && s.flags & PF_W != 0 {
            // SAFETY: inside the writable view mapped just above.
            unsafe { std::ptr::write_bytes(file_end as *mut u8, 0, (zeros - file_end) as usize) };
        }
        if end > zeros {
            map(
                zeros,
                end - zeros,
                prot,
                MAP_PRIVATE_FIXED | MAP_ANONYMOUS,
                u64::MAX,
                0,
            )?;
        }
        Ok(())
    });
    files::close(fd as u64);
    segments.map(|()| base)
}

/// The Linux protection of a segment.
fn protection(flags: u32) -> u64 {
    [
        (PF_R, mm::PROT_READ),
        (PF_W, mm::PROT_WRITE),
        (PF_X, mm::PROT_EXEC),
    ]
    .iter()
    .filter(|(pf, _)| flags & pf != 0)
    .fold(0, |acc, (_, prot)| acc | prot)
}

/// Registers each PT_LOAD segment in /proc/self/maps.
fn record_image(elf: &Elf, base: u64, name: &str) {
    for s in &elf.segments {
        let start = (base + s.vaddr) & !(PAGE_SIZE - 1);
        let end = (base + s.vaddr + s.memsz + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let prot = protection(s.flags);
        // What goes beyond the file is memory with no name, as the kernel maps it.
        let file_end = match s.filesz {
            0 => start,
            n => (base + s.vaddr + n).next_multiple_of(PAGE_SIZE),
        };
        if file_end > start {
            let off = s.offset & !(PAGE_SIZE - 1);
            mm::record(start, file_end - start, prot, name, Some(off));
        }
        if end > file_end {
            mm::record(file_end, end - file_end, prot, "[anon]", None);
        }
        if s.flags & (PF_W | PF_X) == PF_W | PF_X {
            // Each page is writable or runs, as in any memory of the program that is both.
            mm::mprotect(start, end - start, prot);
        }
    }
}

fn auxv(elf: &Elf, base: u64, main_entry: u64, interp_base: u64) -> [(u64, u64); 12] {
    // Without the ids musl takes every program for a set-uid one, and its dynamic loader then
    // ignores LD_LIBRARY_PATH and LD_PRELOAD.
    let [uid, euid, _, gid, egid, _] = crate::cred::ids();
    [
        (AT_PHDR, base + elf.phdr_vaddr),
        (AT_PHENT, PHENT),
        (AT_PHNUM, elf.phnum),
        (AT_PAGESZ, PAGE_SIZE),
        (AT_ENTRY, main_entry),
        (AT_BASE, interp_base),
        (AT_UID, uid.into()),
        (AT_EUID, euid.into()),
        (AT_GID, gid.into()),
        (AT_EGID, egid.into()),
        (AT_CLKTCK, 100),
        (AT_SECURE, 0),
    ]
}

/// Jumps to `entry` with rsp = `sp`, zeroing rbp and rdx as the kernel does for _start.
///
/// # Safety
/// `entry` must be executable code of the image and `sp` must point to a valid stack
/// built by `stack::fill`.
unsafe fn enter(entry: u64, sp: u64) -> ! {
    let rsp: u64;
    // SAFETY: only reads rsp.
    unsafe { std::arch::asm!("mov {}, rsp", out(reg) rsp, options(nomem, nostack)) };
    threads::keep_rsp(rsp);
    // SAFETY: the assembly block does not return; the input registers are explicit.
    unsafe {
        std::arch::asm!(
            "mov rsp, rcx",
            "xor ebp, ebp",
            "xor edx, edx",
            "jmp rax",
            in("rax") entry,
            in("rcx") sp,
            options(noreturn)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_from_windows_reaches_the_guest() {
        let vars = [
            ("Path", r"C:\Windows;C:\x"),
            ("SystemRoot", r"C:\Windows"),
            ("ELFO_ROOT", "x"),
            ("ProgramFiles(x86)", "x"),
            ("OneDrive", r"C:\Users\a\OneDrive"),
            ("LANG", "pt_BR.UTF-8"),
            ("URL", "http://example/a:/b"),
            ("HOME", "/home/a"),
        ];
        let envp = guest_environment(vars.iter().map(|(k, v)| ((*k).into(), (*v).into())));
        for expected in [
            "LANG=pt_BR.UTF-8",
            "URL=http://example/a:/b",
            "HOME=/home/a",
        ] {
            assert!(envp.iter().any(|e| e == expected), "{envp:?}");
        }
        assert!(envp.iter().any(|e| e.starts_with("PATH=/usr/local/sbin:")));
        let leaked = |e: &String| e.contains(char::from(0x5C)) || e.starts_with("Path=");
        assert!(!envp.iter().any(leaked), "{envp:?}");
        assert_eq!(envp.iter().filter(|e| e.starts_with("HOME=")).count(), 1);
    }
}
