//! Sandbox mode (step 5):
//! - `ELFO_SANDBOX=1`: the loader relaunches itself as a child inside a Job Object with a limit on
//!   memory and processes.
//! - `elfo run <image>`: the default is the AppContainer (token with no capabilities, no access to anything
//!   of the user's) inside the Job. `ELFO_SANDBOX=0` turns off all isolation (for debugging only).
//!   The child is the whole loader (runtime and guest in the same process): the image and the Compose file
//!   arrive through inherited memory sections. It opens what is in its volumes itself, through an ACE
//!   for a capability of each volume ([`crate::acl`]); the broker (this process, outside the
//!   AppContainer, in `hostfs`) covers what has no ACE yet. The executable runs from a copy in the
//!   profile's own folder, which the AppContainer already has access to.
//!
//! The child is marked by `ELFO_SANDBOX_CHILD=1` and runs the guest normally.

use crate::hostfs::{self, Broker};
use crate::image::Input;
use std::ffi::{OsStr, OsString, c_void};
use std::fs::{File, OpenOptions};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{env, mem, ptr};
use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, GetLastError, HANDLE, HANDLE_FLAG_INHERIT,
    LocalFree, SetHandleInformation,
};
use windows_sys::Win32::Foundation::{GENERIC_EXECUTE, GENERIC_READ};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName, GetAppContainerFolderPath,
};
use windows_sys::Win32::Security::{FreeSid, PSID, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::GetFileSizeEx;
use windows_sys::Win32::System::Console::{
    CTRL_CLOSE_EVENT, GetConsoleCP, GetConsoleWindow, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_CPU_RATE_CONTROL_ENABLE,
    JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, JOB_OBJECT_CPU_RATE_CONTROL_WEIGHT_BASED,
    JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_AFFINITY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOBOBJECT_CPU_RATE_CONTROL_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectCpuRateControlInformation,
    JobObjectExtendedLimitInformation, OpenJobObjectW, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, PAGE_EXECUTE_WRITECOPY,
    PAGE_READWRITE, UnmapViewOfFile,
};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{
    ALL_PROCESSOR_GROUPS, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW,
    DETACHED_PROCESS, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
    GetActiveProcessorCount, GetCurrentProcess, GetExitCodeProcess,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcess,
    PROCESS_INFORMATION, PROCESS_SET_LIMITED_INFORMATION, ResumeThread, STARTF_USESTDHANDLES,
    STARTUPINFOEXW, STARTUPINFOW, UpdateProcThreadAttribute, WaitForSingleObject,
};

/// Variable that turns on sandbox mode in the parent.
pub const VAR_SANDBOX: &str = "ELFO_SANDBOX";
/// Variable that marks the child already inside the sandbox.
pub const VAR_CHILD: &str = "ELFO_SANDBOX_CHILD";
/// In the AppContainer child: `req,rep,folder` (handles in hexadecimal) of the channel to the broker.
const VAR_CHANNEL: &str = "ELFO_CHANNEL";
/// In the AppContainer child: `image,size,package,size` (section handles in hex).
const VAR_PACKAGE: &str = "ELFO_PACKAGE";
/// The section with what is known of the image's code ([`crate::scans::stored`]).
const VAR_SCANS: &str = "ELFO_SCANS";

/// Variables with the limits requested by an image's manifest.
pub const VAR_MEMORY: &str = "ELFO_LIMIT_MEMORY";
/// `--oom-kill-disable`.
pub const VAR_CGROUP: &str = "ELFO_CGROUP";
pub const VAR_PROCESSES: &str = "ELFO_LIMIT_PROCESSES";
/// CPU hard cap (1/100 of a percent of the machine), relative weight (1..=9) and affinity mask.
pub const VAR_CPU_RATE: &str = "ELFO_LIMIT_CPU_RATE";
pub const VAR_CPU_WEIGHT: &str = "ELFO_LIMIT_CPU_WEIGHT";
pub const VAR_CPUSET: &str = "ELFO_LIMIT_CPUSET";
/// Maximum number of guest processes (each fork is a Windows process), if nothing was requested.
const LIMIT_PROCESSES: u32 = 256;

fn limit<T: std::str::FromStr>(var: &str, default: T) -> T {
    env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
/// Name of the AppContainer profile (up to 64 characters).
const NAME_PROFILE: &str = "elfo.guest";
/// PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY and the value that leaves them.
const ATTRIBUTE_PACKAGES_POLICY: usize = 0x0002_000F;
static PACKAGES_OPT_OUT: u32 = 1;

/// PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES.
const ATTRIBUTE_CAPABILITIES: usize = 0x0002_0009;
/// PROC_THREAD_ATTRIBUTE_HANDLE_LIST.
const ATTRIBUTE_HANDLES: usize = 0x0002_0002;
/// HRESULT of ERROR_ALREADY_EXISTS: the profile was already created in another run.
const HRESULT_ALREADY_EXIST: i32 = 0x8007_00B7_u32 as i32;

/// How an image's `run` should isolate the guest.
#[derive(PartialEq, Eq, Debug)]
pub enum Mode {
    /// Without relaunching: no isolation.
    Disabled,
    /// Job Object only (memory and process limits).
    Job,
    /// Job Object and AppContainer.
    AppContainer,
}

/// The mode requested by `ELFO_SANDBOX` for `run <image>` (the default is the AppContainer).
pub fn image_mode() -> Mode {
    match env::var(VAR_SANDBOX).as_deref() {
        Ok("0") => Mode::Disabled,
        Ok("1") => Mode::Job,
        _ => Mode::AppContainer,
    }
}

static ARGS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// Replaces the command line the sandboxed child receives (`run` with Docker options becomes `run -f file`).
pub fn set_child_args(a: Vec<String>) {
    let _ = ARGS.set(a);
}

fn child_args() -> Vec<OsString> {
    match ARGS.get() {
        Some(a) => a.iter().map(OsString::from).collect(),
        None => env::args_os().skip(1).collect(),
    }
}

/// True when the current process must relaunch itself inside the sandbox (standalone program).
pub fn request() -> bool {
    env::var_os(VAR_SANDBOX).is_some_and(|v| v != "0") && env::var_os(VAR_CHILD).is_none()
}

/// True in the child the loader already launched inside the sandbox.
pub fn is_child() -> bool {
    env::var_os(VAR_CHILD).is_some()
}

/// Relaunches the loader as a child in the Job and returns its exit code.
pub fn run_child() -> Result<i32, String> {
    let exe = env::current_exe().map_err(|e| format!("sandbox: current exe: {e}"))?;
    let args = child_args();
    let size = OwnSize::new();
    let mut extra = Vec::new();
    if let Some(id) = crate::status::current_id() {
        let path = size.0.to_string_lossy().into_owned();
        crate::status::set(id, crate::tty::SIZE_FIELD, &path);
        extra.push((crate::tty::VAR_SIZE.to_string(), path));
    }
    let l = Launch {
        line: command_line(&exe, &args),
        environment: environment_block(&extra),
        cwd: None,
        sid: None,
        inherit: Vec::new(),
        broker: None,
        gpu: false,
        size: size.0.clone(),
        ctl: crate::status::ctl_dir(),
        salvage: None,
    };
    create_and_wait(watched(l, &extra))
}

/// `l`, with its loader watched so that what it wrote is kept if it is killed (see `salvage`).
fn watched(mut l: Launch, extra: &[(String, String)]) -> Launch {
    let id = crate::status::current_id();
    if let Some(watch) = id.and_then(|id| crate::salvage::Watch::new(Some(id))) {
        let mut extra = extra.to_vec();
        extra.push(watch.env());
        l.environment = environment_block(&extra);
        l.inherit.extend(watch.handles());
        l.salvage = Some(watch);
    }
    l
}

/// A container that is to run outside the sandbox (`ELFO_SANDBOX=0`), before the process that runs
/// it exists.
pub fn is_held() -> bool {
    image_mode() == Mode::Disabled
        && !is_child()
        && env::var_os(crate::containers::VAR_AWAITED).is_some()
        && env::var_os(crate::attach::VAR_HELD).is_none()
}

/// Runs the same command in another process, which is the container, and holds its input and output
/// for those attached to it, as the process outside a sandbox does. Returns the status it ended with.
pub fn hold(c: &crate::compose::Manifest) -> Result<i32, String> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    crate::containers::prepare_log(Some(c));
    if c.tty {
        // SAFETY: still a single thread, before any loader work.
        unsafe { env::set_var("ELFO_TTY", "1") };
    }
    let mut tee = Tee::new()?.ok_or("cannot hold the output of the container")?;
    let pipe = tee.hub.as_ref().map(|h| h.name().to_string());
    let size = OwnSize::new();
    let id = crate::status::current_id();
    if let Some(id) = id {
        crate::status::set(id, crate::tty::SIZE_FIELD, &size.0.to_string_lossy());
    }
    if let Some(hub) = &tee.hub {
        size.begin();
        hub.wait();
    }
    let ends = std::mem::replace(&mut tee.child, [ptr::null_mut(); 2]);
    // SAFETY: the ends of the pipes made for the child, owned here from now on.
    let [out, err] = ends.map(|h| unsafe { File::from_raw_handle(h as _) });
    let mut command = Command::new(env::current_exe().map_err(|e| e.to_string())?);
    command
        .args(child_args())
        .env(crate::attach::VAR_HELD, pipe.unwrap_or_default())
        .env(crate::process::VAR_AWAITED, "1")
        .env(crate::tty::VAR_SIZE, &size.0)
        .stdin(tee.stdin.take().map_or_else(Stdio::null, Stdio::from))
        .stdout(out)
        .stderr(err);
    // SAFETY: no preconditions.
    let console = if unsafe { GetConsoleCP() } == 0 {
        DETACHED_PROCESS
    } else {
        0
    };
    command.creation_flags(CREATE_SUSPENDED | console);
    let mut watch = crate::salvage::Watch::new(id);
    if let Some(w) = &watch {
        let (k, v) = w.env();
        command.env(k, v);
    }
    let started = crate::status::start_run(id, crate::status::HELD, &mut command);
    // It has the ends that count: with these, the output would never be over.
    drop(command);
    let Some(started) = started else {
        tee.finish(crate::status::KILLED);
        return Ok(crate::status::KILLED);
    };
    let mut child = started.map_err(|e| e.to_string())?;
    // Without limits: what else runs in the container ends with its first process, however that
    // ends.
    let job = crate::job::Job::of_suspended(&child);
    // Without an id of its own here, the process started is the run.
    let run = id.unwrap_or(child.id());
    if let Some(w) = watch.as_mut() {
        w.serve(child.as_raw_handle() as HANDLE, run);
    }
    let code = child.wait().map_err(|e| e.to_string())?.code().unwrap_or(1);
    let code = crate::process::end_of_run(code as u32, crate::status::is_up(run));
    let code = crate::process::guest_exit_code(code as u32);
    if let Some(w) = watch {
        w.ended(run, Some(job.handle()));
        crate::layer::collect(run);
    }
    job.end();
    // It ends its record itself, unless it was killed.
    crate::status::ended_from_outside(run);
    crate::oci_hooks::tell_error();
    tee.finish(code);
    Ok(code)
}

/// In the process that `hold` started: waits, not for long, until what it wrote was taken, so that
/// whoever sees the container ended finds it in the log.
pub fn output_taken() {
    use windows_sys::Win32::Storage::FileSystem::FlushFileBuffers;
    if env::var_os(crate::attach::VAR_HELD).is_none() {
        return;
    }
    let (done, taken) = std::sync::mpsc::channel();
    let flush = move || {
        for which in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: our own standard handles; one that is no pipe is refused or done at once.
            unsafe { FlushFileBuffers(GetStdHandle(which)) };
        }
        let _ = done.send(());
    };
    if std::thread::Builder::new().spawn(flush).is_ok() {
        let _ = taken.recv_timeout(std::time::Duration::from_secs(3));
    }
}

/// The file with the size of the terminal of a container that has no control folder of its own.
struct OwnSize(PathBuf);

impl OwnSize {
    fn new() -> OwnSize {
        OwnSize(env::temp_dir().join(format!("elfo-size-{}", std::process::id())))
    }

    /// The size the terminal starts with: that of whoever asked for the start.
    fn begin(&self) {
        let _ = match crate::attach::awaited_size() {
            Some((rows, cols)) => std::fs::write(&self.0, format!("{rows} {cols}")),
            // Of another process that had this number.
            None => std::fs::remove_file(&self.0),
        };
    }
}

impl Drop for OwnSize {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Runs `elfo run` in the AppContainer: the parent is the file broker and keeps waiting.
pub fn run_appcontainer(
    e: &Input,
    compose: Option<&crate::compose::Manifest>,
) -> Result<i32, String> {
    let image = e.path_image(compose)?;
    let file = open_image(&image).map_err(|x| format!("{}: {x}", image.display()))?;
    let size_img = {
        let mut t = 0i64;
        // SAFETY: valid file handle.
        unsafe { GetFileSizeEx(file.as_raw_handle() as HANDLE, &mut t) };
        t as usize
    };
    let sec_img = file_section(&file, size_img)?;
    let json = e.to_json();
    let sec_pkt = section_with(json.as_bytes())?;
    let store = crate::scans::stored::Store::open(&image, &file);
    let known = store.as_ref().map(|s| s.bytes()).unwrap_or_default();
    let sec_scans = match known.len() {
        0 => None,
        n => Some((section_with(&known)?, n)),
    };

    let sid = profile_appcontainer()?;
    let folder = profile_folder(sid)?;
    // `held` keeps another build from deleting the copy before the last process starts from it.
    let (exe, held) = exe_copy(&folder)?;
    sweep_runs(&folder);
    // One folder per run: the guest's TEMP (AF_UNIX addresses etc.) belongs to no one else.
    let exec = folder.join(format!("exec-{}", std::process::id()));
    let temp = exec.join("tmp");
    // Windows reuses process ids: what a killed run left here (a `stop` request) is not ours.
    let _ = std::fs::remove_dir_all(&exec);
    std::fs::create_dir_all(&temp).map_err(|x| format!("sandbox: {}: {x}", temp.display()))?;
    if let Some(id) = crate::status::current_id() {
        // Whose registry has the run: see `sweep_runs`.
        let _ = std::fs::write(
            exec.join(HOME_FILE),
            crate::status::entry_path(id).as_os_str().as_encoded_bytes(),
        );
        crate::status::set(id, "ctl_dir", &temp.to_string_lossy());
        crate::resources::publish_hosts();
    }

    // Initial channel to the broker: anonymous pipes, inherited only by the child.
    let (req_r, req_w) = hostfs::pipe().map_err(|x| format!("sandbox: pipe: {x}"))?;
    let (rep_r, rep_w) = hostfs::pipe().map_err(|x| format!("sandbox: pipe: {x}"))?;

    let mut roots: Vec<(PathBuf, bool)> = Vec::new();
    if let Some(c) = compose {
        for v in &c.volumes {
            // A volume of the `local` driver may live elsewhere, or in memory.
            if let Some(host) = crate::volume_driver::source(Path::new(&v.host), true)? {
                roots.push((host, v.only_read));
            }
            if let crate::compose::Cache::Bytes { path: Some(p), .. } = &v.cache
                && let Some(parent) = Path::new(p).parent()
            {
                roots.push((parent.to_path_buf(), false));
            }
        }
    }

    let broker = Broker::new(&roots, broker_ports(compose));
    if let Some(c) = compose {
        broker.allow(c.gui, c.audio_access(), c.input);
        broker.network(c.network);
    }

    let hex = |h: HANDLE| format!("{:x}", h as usize);
    let h_req = req_w.as_raw_handle() as HANDLE;
    let h_rep = rep_r.as_raw_handle() as HANDLE;
    let mut extra = vec![
        (
            VAR_CHANNEL.to_string(),
            format!("{},{},{}", hex(h_req), hex(h_rep), folder.display()),
        ),
        (
            VAR_PACKAGE.to_string(),
            format!(
                "{},{:x},{},{:x}",
                hex(sec_img),
                size_img,
                hex(sec_pkt),
                json.len()
            ),
        ),
        ("TEMP".to_string(), temp.display().to_string()),
        (hostfs::VAR_GRANTED.to_string(), broker.granted()),
        (
            crate::volume_driver::VAR_OPTIONS.to_string(),
            compose.map_or_else(String::new, crate::volume_driver::for_child),
        ),
        (
            crate::files::etc::VAR_DNS.to_string(),
            crate::files::etc::host_dns(),
        ),
        (
            crate::status::VAR_CTL.to_string(),
            temp.display().to_string(),
        ),
        ("TMP".to_string(), temp.display().to_string()),
    ];
    let mut inherit = vec![h_req, h_rep, sec_img, sec_pkt];
    let wake = crate::oom::wake_event();
    // Always set, so that what the caller's environment has is never taken for a handle.
    extra.push((
        crate::charge::VAR_WAKE.to_string(),
        (wake as usize).to_string(),
    ));
    if !wake.is_null() {
        inherit.push(wake);
    }
    // This process answers the Docker API for the guest that asked for it.
    if compose.is_some_and(|c| c.api_socket.is_some()) {
        let socket = temp.join("elfo-unix").join("api");
        crate::api::serve_guest(&socket)?;
        extra.push((
            crate::api::VAR_SOCKET.to_string(),
            socket.display().to_string(),
        ));
    }
    if let Some((h, n)) = sec_scans {
        extra.push((VAR_SCANS.to_string(), format!("{},{n:x}", hex(h))));
        inherit.push(h);
    }
    // What the guest wrote is kept if its loader is killed.
    let salvage = crate::status::current_id().and_then(|id| crate::salvage::Watch::new(Some(id)));
    if let Some(watch) = &salvage {
        extra.push(watch.env());
        inherit.extend(watch.handles());
    }
    // Disassembles what the container had to, for the next ones.
    let keeper = store.map(|s| {
        let (to, asked) = std::sync::mpsc::channel();
        broker.scans_to(Some(to));
        std::thread::spawn(move || s.keep(&asked))
    });
    let serving = broker.clone();
    let args = child_args();
    let l = Launch {
        line: command_line(&exe, &args),
        environment: environment_block(&extra),
        cwd: Some(utf16(&exec.to_string_lossy())),
        sid: Some(sid),
        inherit,
        broker: Some((broker, req_r, rep_w)),
        gpu: compose.is_some_and(|c| c.gpu),
        size: temp.join(crate::tty::SIZE_FILE),
        ctl: temp,
        salvage,
    };
    let r = create_and_wait(l);
    crate::oci_hooks::ended();
    drop(held);
    serving.scans_to(None);
    if let Some(keeper) = keeper {
        let _ = keeper.join();
    }
    // SAFETY: handles created above; the child has already exited.
    unsafe {
        CloseHandle(sec_img);
        CloseHandle(sec_pkt);
        if let Some((h, _)) = sec_scans {
            CloseHandle(h);
        }
        FreeSid(sid);
    }
    drop((req_w, rep_r));
    await_readers(&exec.join("tmp"));
    let _ = std::fs::remove_dir_all(&exec);
    r
}

/// The answers of the container to an `exec` or a `cp` go away with its folder: whoever asked and
/// has not read the end of one yet still does. Each takes its files away once it has.
fn await_readers(folder: &Path) {
    /// For one that is there and does not read: the container does not stay for it.
    const PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);
    let start = std::time::Instant::now();
    let unread = || {
        std::fs::read_dir(folder).is_ok_and(|entries| {
            entries.flatten().any(|e| {
                (e.file_name().to_str())
                    .and_then(|n| n.strip_prefix("elfo-op-")?.strip_suffix(".exit"))
                    .and_then(|n| n.rsplit('-').next()?.parse().ok())
                    .is_some_and(may_be_running)
            })
        })
    };
    while unread() && start.elapsed() < PATIENCE {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// The published ports the broker makes sockets for (`None`: host network, any port).
fn broker_ports(compose: Option<&crate::compose::Manifest>) -> Option<Vec<(u16, bool)>> {
    match compose {
        Some(c) if c.network == crate::compose::Network::Host => None,
        Some(c) => Some(
            (c.ports.iter().filter(|p| !p.sctp))
                // And those of the container whose network this one joined.
                .chain(&crate::ports::from_field(&c.netns_ports))
                .map(|p| (p.host, p.udp))
                .collect(),
        ),
        None => Some(Vec::new()),
    }
}

/// Everything `CreateProcessW` needs to know about the child.
struct Launch {
    line: Vec<u16>,
    environment: Vec<u16>,
    cwd: Option<Vec<u16>>,
    sid: Option<PSID>,
    /// Handles inherited by the child (besides the standard ones); only valid with `sid`.
    inherit: Vec<HANDLE>,
    broker: Option<(Arc<Broker>, File, File)>,
    /// The graphics card was asked for.
    gpu: bool,
    /// The control folder. Not asked of the registry: a container whose folder is not known has no
    /// limit of memory.
    ctl: PathBuf,
    /// Where the size of the terminal is kept.
    size: PathBuf,
    salvage: Option<crate::salvage::Watch>,
}

/// `^C` and the closing of the window are for the program in the child, which hears of them too: this
/// process ends when that does, and with it the Job.
unsafe extern "system" fn of_the_child(event: u32) -> i32 {
    if event == CTRL_CLOSE_EVENT {
        // Windows ends the process when this returns, and by itself after some seconds.
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
    1
}

fn create_and_wait(l: Launch) -> Result<i32, String> {
    // The Job is named by the container id, when there is one, so that `update` can open it.
    let name = crate::status::current_id().map(job_name);
    // SAFETY: CreateJobObjectW with a NUL-terminated name or none (anonymous).
    let job = unsafe {
        CreateJobObjectW(
            ptr::null(),
            name.as_ref().map_or(ptr::null(), |n| n.as_ptr()),
        )
    };
    if job.is_null() {
        return Err(error("CreateJobObjectW"));
    }
    let result = create_in_job(job, l);
    // SAFETY: `job` is the handle created above. With KILL_ON_JOB_CLOSE, closing kills what is left.
    unsafe { CloseHandle(job) };
    result
}

/// Variable with the container log: a foreground `run` copies the output there as well as to the
/// terminal (Docker's `logs` works for it too).
pub const VAR_TEE_LOG: &str = "ELFO_TEE_LOG";
/// `size:files` of the rotation of that log.
pub const VAR_TEE_ROTATE: &str = "ELFO_TEE_ROTATE";
/// The output goes only to the log (a detached container, whose log is rotated).
pub const VAR_TEE_QUIET: &str = "ELFO_TEE_QUIET";
/// The logging driver that also gets the output, as JSON.
pub const VAR_TEE_DRIVER: &str = "ELFO_TEE_DRIVER";

/// The child's standard output and error through pipes, copied to our own standard handles and
/// appended to the container log.
struct Tee {
    /// Write ends for the child (stdout, stderr).
    child: [HANDLE; 2],
    threads: Vec<std::thread::JoinHandle<()>>,
    /// The thread of the logging driver.
    delivery: Option<std::thread::JoinHandle<()>>,
    /// Those attached to the container, who get the output too.
    hub: Option<Arc<crate::attach::Hub>>,
    /// The end of the container's input for the child, when the other one is the hub's.
    stdin: Option<File>,
}

impl Tee {
    fn new() -> Result<Option<Tee>, String> {
        use windows_sys::Win32::System::Pipes::CreatePipe;
        let Some(log) = env::var_os(VAR_TEE_LOG) else {
            return Ok(None);
        };
        let driver = match env::var(VAR_TEE_DRIVER) {
            Ok(text) => {
                let config = serde_json::from_str(&text).map_err(|e| e.to_string())?;
                Some(crate::logdriver::start(&config).map_err(|e| {
                    format!(
                        "failed to create task for container: failed to initialize logging \
                         driver: {e}"
                    )
                })?)
            }
            Err(_) => None,
        };
        let (mut streams, delivery) = match driver {
            Some(d) => (d.streams.map(Some), Some(d.thread)),
            None => ([None, None], None),
        };
        let rotate = env::var(VAR_TEE_ROTATE).unwrap_or_default();
        let (max, files) = rotate.split_once(':').unwrap_or(("0", "1"));
        let log = std::sync::Arc::new(std::sync::Mutex::new(
            crate::containers::LogFile::open(
                log.into(),
                max.parse().unwrap_or(0),
                files.parse().unwrap_or(1),
            )
            .map_err(|e| format!("cannot open the log: {e}"))?,
        ));
        let quiet = env::var_os(VAR_TEE_QUIET).is_some();
        // A detached container has nobody at its input but those attached to it.
        let name = env::var("ELFO_NAME").unwrap_or_default();
        let typed = quiet && crate::containers::takes_input(&name);
        let (stdin, typed) = match typed.then(hostfs::pipe) {
            Some(Ok((r, w))) => (Some(r), Some(w)),
            _ => (None, None),
        };
        let tty = env::var_os("ELFO_TTY").is_some_and(|v| v == "1");
        let once = !tty && crate::containers::input_once(&name);
        let hub = crate::attach::Hub::open(typed, once);
        let mut child = [ptr::null_mut(); 2];
        let mut threads = Vec::new();
        for (i, which) in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
            .into_iter()
            .enumerate()
        {
            let (mut r, mut w): (HANDLE, HANDLE) = (ptr::null_mut(), ptr::null_mut());
            // SAFETY: valid out-pointers; no security attributes, default buffer.
            if unsafe { CreatePipe(&mut r, &mut w, ptr::null(), 0) } == 0 {
                return Ok(None);
            }
            child[i] = w;
            // SAFETY: standard handle of this process (may be invalid: then only the log is written).
            let out = unsafe { GetStdHandle(which) } as usize;
            let out = if quiet { 0 } else { out };
            let (r, log) = (r as usize, log.clone());
            let mut stream = streams[i].take();
            let hub = hub.clone();
            threads.push(std::thread::spawn(move || {
                use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
                let mut buf = [0u8; 8192];
                loop {
                    let mut n = 0u32;
                    // SAFETY: read end of the pipe owned by this thread; buffer of the stated size.
                    let ok = unsafe {
                        ReadFile(
                            r as HANDLE,
                            buf.as_mut_ptr(),
                            buf.len() as u32,
                            &mut n,
                            ptr::null_mut(),
                        )
                    };
                    if ok == 0 || n == 0 {
                        break;
                    }
                    let data = &buf[..n as usize];
                    if out != 0 && out != usize::MAX {
                        let (mut done, mut w) = (0usize, 0u32);
                        while done < data.len() {
                            // SAFETY: our own standard handle; slice within the buffer.
                            let ok = unsafe {
                                WriteFile(
                                    out as HANDLE,
                                    data[done..].as_ptr(),
                                    (data.len() - done) as u32,
                                    &mut w,
                                    ptr::null_mut(),
                                )
                            };
                            if ok == 0 {
                                break;
                            }
                            done += w as usize;
                        }
                    }
                    if let Ok(mut f) = log.lock() {
                        f.write(data, i == 1);
                    }
                    if let Some(s) = stream.as_mut() {
                        s.write(data);
                    }
                    if let Some(h) = &hub {
                        h.show(crate::attach::STDOUT + i as u8, data);
                    }
                }
                // SAFETY: closes the read end opened above.
                unsafe { CloseHandle(r as HANDLE) };
            }));
        }
        Ok(Some(Tee {
            child,
            threads,
            delivery,
            hub,
            stdin,
        }))
    }

    /// The parent's copies of the write ends, once the child holds its own.
    fn close_child_ends(&mut self) {
        for h in &mut self.child {
            if !h.is_null() {
                // SAFETY: write end created in `new`, closed once.
                unsafe { CloseHandle(*h) };
                *h = ptr::null_mut();
            }
        }
        self.stdin = None;
    }

    /// Waits for what is still in the pipes (a grandchild left running could hold them open), and
    /// for those attached, who are told how the container ended.
    fn finish(mut self, code: i32) {
        self.close_child_ends();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
        for t in self.threads {
            while !t.is_finished() && std::time::Instant::now() < end {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
        // The driver ends once every stream is gone and what they held is delivered.
        if let Some(d) = self.delivery {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !d.is_finished() && std::time::Instant::now() < end {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        if let Some(hub) = self.hub {
            hub.end(code);
        }
    }
}

const JOB_OBJECT_SET_ATTRIBUTES: u32 = 0x2;
const JOB_OBJECT_QUERY: u32 = 0x4;

/// What the Job Object enforces; `None` is no limit.
pub struct JobLimits {
    pub memory: Option<usize>,
    pub processes: u32,
    pub cpuset: Option<usize>,
    pub rate: Option<u32>,
    pub weight: Option<u32>,
}

impl JobLimits {
    /// From the variables `main` leaves for the sandbox.
    fn from_env() -> JobLimits {
        let memory: usize = limit(VAR_MEMORY, default_memory());
        JobLimits {
            memory: (memory > 0).then_some(memory),
            processes: limit(VAR_PROCESSES, LIMIT_PROCESSES),
            // The first two processors are Windows's: an explicit set loses them, and one made
            // only of them is as if none had been given.
            cpuset: env::var(VAR_CPUSET)
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .and_then(crate::cpusets::usable),
            rate: env::var(VAR_CPU_RATE).ok().and_then(|v| v.parse().ok()),
            weight: env::var(VAR_CPU_WEIGHT).ok().and_then(|v| v.parse().ok()),
        }
    }

    /// The group of processors a quota keeps to (see `cpusets`), empty for none; `None` when
    /// these limits do not speak of the CPU. An explicit `cpuset` is followed as it is.
    fn processors(&self, seed: u32) -> Option<Vec<u32>> {
        if self.cpuset.is_some() {
            return Some(Vec::new());
        }
        let Some(rate) = self.rate else {
            // No quota: every processor but the ones of Windows.
            return Some(crate::cpusets::allowed());
        };
        // The rate is in hundredths of a percent of the machine.
        // SAFETY: no preconditions.
        let all = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) };
        let cpus = f64::from(rate) * f64::from(all) / 10_000.0;
        // Process ids are multiples of 4.
        Some(crate::cpusets::pick(cpus, seed / 4))
    }
}

/// The memory cgroup the container starts with: the table of its limits, or what
/// `ELFO_LIMIT_MEMORY` asks for without one.
fn cgroup() -> crate::oom::Cgroup {
    let mut kv = env::var(VAR_CGROUP)
        .map(|t| crate::limits::decode(&t))
        .unwrap_or_default();
    if let Ok(m) = env::var(VAR_MEMORY)
        && !kv.contains_key("memory")
        && env::var_os(VAR_CGROUP).is_none()
    {
        kv.insert("memory".into(), m);
    }
    crate::oom::Cgroup::parse(&kv)
}

/// The commit limit of each process when none was asked for. Docker sets none, but Docker
/// Desktop's VM has half the machine's memory: the same bound protects the host.
pub fn default_memory() -> usize {
    // SAFETY: the struct carries its size.
    unsafe {
        let mut m: MEMORYSTATUSEX = mem::zeroed();
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut m) == 0 {
            return 2 << 30;
        }
        usize::try_from(m.ullTotalPhys / 2).unwrap_or(usize::MAX)
    }
}

/// The bound of RAM plus swap for a table of limits, which is also what the Job lets each
/// process commit: `memswap`, or twice the memory as Docker does; `-1` removes it. 0 is no
/// limit.
pub fn memory_of(memory: Option<u64>, memswap: Option<i64>) -> Option<u64> {
    match (memory, memswap) {
        (_, Some(-1)) => Some(0),
        (Some(_), Some(s)) if s > 0 => Some(s as u64),
        (Some(m), _) => Some(m.saturating_mul(2)),
        (None, _) => None,
    }
}

/// What the Job lets a process commit when RAM plus swap is bounded to `memory`. Linux charges a
/// container for the pages it touches, never for what it maps: thread stacks and the arenas of an
/// allocator are committed whole and hardly used. So the OOM killer, which looks at what is used,
/// enforces the limit, and this only protects the host (`host`), as it does without a limit.
fn commit_bound(memory: usize, host: usize) -> usize {
    memory.max(host).saturating_add(crate::oom::SLACK)
}

fn apply_limits(job: HANDLE, l: &JobLimits) -> Result<(), String> {
    // SAFETY: the struct is plain C data; zeroed and then filled in field by field.
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags =
        JOB_OBJECT_LIMIT_ACTIVE_PROCESS | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // Against fork bombs.
    // One more for the process that holds the files in RAM (`ram::holder`), which is not a guest.
    limits.BasicLimitInformation.ActiveProcessLimit = l.processes.saturating_add(1);
    if let Some(mask) = l.cpuset {
        limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_AFFINITY;
        limits.BasicLimitInformation.Affinity = mask;
    }
    if let Some(m) = l.memory {
        limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
        limits.ProcessMemoryLimit = commit_bound(m, default_memory());
    }
    // SAFETY: `limits` has the size and layout the API expects.
    let ok = unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast::<c_void>(),
            mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if ok == 0 {
        return Err(error("SetInformationJobObject"));
    }
    // CPU: a hard cap (`cpus`, quota/period) or a weight (`cpu_shares`), never both.
    if l.rate.is_some() || l.weight.is_some() {
        // SAFETY: plain C data, zeroed and then filled in.
        let mut cpu: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION = unsafe { mem::zeroed() };
        if let Some(r) = l.rate {
            cpu.ControlFlags =
                JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP;
            cpu.Anonymous.CpuRate = r;
        } else if let Some(w) = l.weight {
            cpu.ControlFlags =
                JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_WEIGHT_BASED;
            cpu.Anonymous.Weight = w;
        }
        // SAFETY: `cpu` has the layout the information class expects.
        let ok = unsafe {
            SetInformationJobObject(
                job,
                JobObjectCpuRateControlInformation,
                (&cpu as *const JOBOBJECT_CPU_RATE_CONTROL_INFORMATION).cast::<c_void>(),
                mem::size_of::<JOBOBJECT_CPU_RATE_CONTROL_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(error("SetInformationJobObject(cpu)"));
        }
    }
    Ok(())
}

/// Name of the container's Job Object, so that `update` can reach it.
fn job_name(id: impl std::fmt::Display) -> Vec<u16> {
    let mut v: Vec<u16> = format!(r"Local\elfo-job-{id}").encode_utf16().collect();
    v.push(0);
    v
}

/// `update`: applies new limits to the Job of a running container.
pub fn update_job(id: impl std::fmt::Display, l: &JobLimits) -> Result<(), String> {
    let name = job_name(id);
    // SAFETY: `name` is a NUL-terminated wide string.
    let job = unsafe {
        OpenJobObjectW(
            JOB_OBJECT_SET_ATTRIBUTES | JOB_OBJECT_QUERY,
            0,
            name.as_ptr(),
        )
    };
    if job.is_null() {
        return Err(error("OpenJobObjectW"));
    }
    let r = apply_limits(job, l);
    // The processes that are running change group too; their children follow them.
    if r.is_ok() {
        for pid in crate::oom::members(job) {
            let Some(ids) = l.processors(pid) else {
                break;
            };
            // SAFETY: the handle is opened and closed here.
            unsafe {
                let h = OpenProcess(PROCESS_SET_LIMITED_INFORMATION, 0, pid);
                if !h.is_null() {
                    crate::cpusets::set(h, &ids);
                    CloseHandle(h);
                }
            }
        }
    }
    // SAFETY: the handle opened above; the Job lives while its owner holds it.
    unsafe { CloseHandle(job) };
    r
}

fn create_in_job(job: HANDLE, l: Launch) -> Result<i32, String> {
    apply_limits(job, &JobLimits::from_env())?;

    // SAFETY: C data structure, zeroed and filled in field by field.
    let mut info: STARTUPINFOEXW = unsafe { mem::zeroed() };
    info.StartupInfo.cb = mem::size_of::<STARTUPINFOW>() as u32;
    info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    info.StartupInfo.hStdInput = handle_inheritable(STD_INPUT_HANDLE);
    info.StartupInfo.hStdOutput = handle_inheritable(STD_OUTPUT_HANDLE);
    info.StartupInfo.hStdError = handle_inheritable(STD_ERROR_HANDLE);
    let mut tee = Tee::new()?;
    if let Some(t) = tee.as_ref() {
        info.StartupInfo.hStdOutput = t.child[0];
        info.StartupInfo.hStdError = t.child[1];
        if let Some(r) = &t.stdin {
            info.StartupInfo.hStdInput = r.as_raw_handle() as HANDLE;
        }
    }
    let mut flags = CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT;
    // With no console (detached container) the child gets none: CREATE_NO_WINDOW would start a
    // conhost.exe for it, about 7 MB in the container and time at each start. With a console that
    // has no window (tests) the child must not open one.
    // SAFETY: no preconditions.
    if unsafe { GetConsoleCP() } == 0 {
        flags |= DETACHED_PROCESS;
    } else if unsafe { GetConsoleWindow() }.is_null() {
        flags |= 0x0800_0000; // CREATE_NO_WINDOW
    } else {
        // SAFETY: a function with the signature of a console handler.
        unsafe { SetConsoleCtrlHandler(Some(of_the_child), 1) };
    }

    // The attribute list only exists with an AppContainer; without it the child is an ordinary process in the Job.
    // Like Docker's default network: outbound to the internet and the local network, and servers.
    let mut capabilities: Vec<SID_AND_ATTRIBUTES> = if l.sid.is_some() {
        // The network's, and one for each volume the guest reaches by itself.
        let volumes = l.broker.as_ref().map(|b| b.0.capabilities());
        network_capabilities()
            .iter()
            .copied()
            .chain(less_privileged().then_some("registryRead"))
            // The driver of the graphics card does not load in an LPAC without it.
            .chain((less_privileged() && l.gpu).then_some("lpacMedia"))
            .chain(volumes.iter().flatten().map(String::as_str))
            .filter_map(capacity)
            .map(|sid| SID_AND_ATTRIBUTES {
                Sid: sid,
                Attributes: SE_GROUP_ENABLED,
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut caps = l.sid.map(|sid| SECURITY_CAPABILITIES {
        AppContainerSid: sid,
        Capabilities: if capabilities.is_empty() {
            ptr::null_mut()
        } else {
            capabilities.as_mut_ptr()
        },
        CapabilityCount: capabilities.len() as u32,
        Reserved: 0,
    });
    // It only inherits what was listed: the standard handles and those of the channel and the sections.
    let mut inherit: Vec<HANDLE> = [
        info.StartupInfo.hStdInput,
        info.StartupInfo.hStdOutput,
        info.StartupInfo.hStdError,
    ]
    .into_iter()
    .filter(|h| !h.is_null() && *h as isize != -1)
    .chain(l.inherit.iter().copied())
    .collect();
    inherit.sort_unstable();
    inherit.dedup();
    for h in &inherit {
        // SAFETY: handles of this process.
        unsafe { SetHandleInformation(*h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    }
    let mut buffer: Vec<u8> = Vec::new();
    let mut list: LPPROC_THREAD_ATTRIBUTE_LIST = ptr::null_mut();
    if let Some(caps) = caps.as_mut() {
        let mut size = 0usize;
        // SAFETY: the first call only queries the size of the attribute buffer.
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 3, 0, &mut size) };
        buffer.resize(size, 0);
        list = buffer.as_mut_ptr().cast::<c_void>() as LPPROC_THREAD_ATTRIBUTE_LIST;
        // SAFETY: `buffer` has the requested size and lives until DeleteProcThreadAttributeList.
        unsafe {
            if InitializeProcThreadAttributeList(list, 3, 0, &mut size) == 0 {
                return Err(error("InitializeProcThreadAttributeList"));
            }
            let ok = UpdateProcThreadAttribute(
                list,
                0,
                ATTRIBUTE_CAPABILITIES,
                (caps as *mut SECURITY_CAPABILITIES).cast::<c_void>(),
                mem::size_of::<SECURITY_CAPABILITIES>(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            let ok2 = UpdateProcThreadAttribute(
                list,
                0,
                ATTRIBUTE_HANDLES,
                inherit.as_ptr().cast::<c_void>(),
                inherit.len() * mem::size_of::<HANDLE>(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            let ok3 = if less_privileged() {
                UpdateProcThreadAttribute(
                    list,
                    0,
                    ATTRIBUTE_PACKAGES_POLICY,
                    (&raw const PACKAGES_OPT_OUT).cast::<c_void>(),
                    mem::size_of::<u32>(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            } else {
                1
            };
            if ok == 0 || ok2 == 0 || ok3 == 0 {
                DeleteProcThreadAttributeList(list);
                return Err(error("UpdateProcThreadAttribute"));
            }
        }
        info.StartupInfo.cb = mem::size_of::<STARTUPINFOEXW>() as u32;
        info.lpAttributeList = list;
        flags |= EXTENDED_STARTUPINFO_PRESENT;
    }

    // SAFETY: C data structure, filled in by CreateProcessW.
    let mut pi: PROCESS_INFORMATION = unsafe { mem::zeroed() };
    let cwd = l.cwd.as_ref().map_or(ptr::null(), |c| c.as_ptr());
    // Many loaders starting at once can find the freshly written copy of the executable still
    // locked or not yet visible: a few retries cover it.
    let mut created = 0;
    for attempt in 0..6 {
        let mut line = l.line.clone();
        // SAFETY: `line` and `environment` are NUL-terminated UTF-16 blocks; `info` and `pi` are valid.
        created = unsafe {
            CreateProcessW(
                ptr::null(),
                line.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                1,
                flags,
                l.environment.as_ptr().cast::<c_void>(),
                cwd,
                &info.StartupInfo,
                &mut pi,
            )
        };
        // SAFETY: reads the thread's last error.
        let code = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        if created != 0 || attempt == 5 || ![2, 3, 5, 32].contains(&code) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if !list.is_null() {
        // SAFETY: the list was initialized above and is not used after this line.
        unsafe { DeleteProcThreadAttributeList(list) };
    }
    if created == 0 {
        return Err(error("CreateProcessW"));
    }
    if let Some(t) = tee.as_mut() {
        t.close_child_ends();
    }

    // SAFETY: the child is suspended; it joins the Job before running and only then is resumed.
    unsafe {
        if AssignProcessToJobObject(job, pi.hProcess) == 0 {
            let e = error("AssignProcessToJobObject");
            CloseHandle(pi.hProcess);
            CloseHandle(pi.hThread);
            return Err(e);
        }
    }
    if let Some((broker, req_r, rep_w)) = l.broker {
        // The broker only hands handles to processes in the Job, and the Job only exists here.
        broker.with_job(job);
        let mut dup: HANDLE = ptr::null_mut();
        // SAFETY: duplicates the child's handle for the channel handler's use.
        unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                pi.hProcess,
                GetCurrentProcess(),
                &mut dup,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        broker.serve(req_r, rep_w, Some(dup));
    }
    let mut salvage = l.salvage;
    let id = crate::status::current_id();
    if let (Some(watch), Some(id)) = (salvage.as_mut(), id) {
        watch.serve(pi.hProcess, id);
    }
    if let Some(id) = id {
        crate::layer::offer(id);
        // The guest's first process: what the containers that share its PID namespace open.
        crate::status::set(id, crate::status::ROOT, &pi.dwProcessId.to_string());
        crate::resources::publish_hosts();
    }
    if let Some(ids) = JobLimits::from_env().processors(pi.dwProcessId) {
        crate::cpusets::set(pi.hProcess, &ids);
    }
    if let Some(hub) = tee.as_ref().and_then(|t| t.hub.as_ref()) {
        if let Some((rows, cols)) = crate::attach::awaited_size() {
            let _ = std::fs::write(&l.size, format!("{rows} {cols}"));
        }
        hub.wait();
    }
    // SAFETY: handles of the child created above.
    unsafe {
        ResumeThread(pi.hThread);
        let ended = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let announcing = id.map(|id| announce_start(id, ended.clone()));
        let cid = id.unwrap_or(0);
        crate::oom::wait(
            job,
            pi.hProcess,
            pi.dwProcessId,
            cgroup(),
            cid,
            id.map(|_| l.ctl),
            crate::status::oom_killed,
        );
        ended.store(true, std::sync::atomic::Ordering::Release);
        // Not left behind: the process may exit while it writes the event.
        if let Some(thread) = announcing {
            thread.thread().unpark();
            let _ = thread.join();
        }
        // It may have ended before that thread looked. What was never up is a failed start.
        if let Some(id) = id.filter(|&id| crate::status::is_up(id)) {
            crate::status::started(id);
        }
        let mut code = 1u32;
        GetExitCodeProcess(pi.hProcess, &mut code);
        // A signal death (OOM kill, crash) is 128 + signal, as Docker shows it.
        let code = crate::process::end_of_run(code, id.is_none_or(crate::status::is_up));
        let code = crate::process::guest_exit_code(code as u32);
        // Before the Job ends: what keeps the files of the container is in it.
        if let (Some(watch), Some(id)) = (salvage, id) {
            watch.ended(id, Some(job));
        }
        // As in Docker, the end of the first process ends the others, at once: left running they
        // would also hold the output pipes open.
        TerminateJobObject(job, code as u32);
        // Those that did not end by themselves gave nothing back.
        crate::nfs::host::release_all();
        if let Some(id) = id {
            crate::layer::collect(id);
        }
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        crate::oci_hooks::tell_error();
        if let Some(t) = tee.take() {
            t.finish(code);
        }
        Ok(code)
    }
}

/// Waits for the child to have its program in place, to emit the `start` event.
fn announce_start(
    id: u32,
    ended: std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        while !ended.load(std::sync::atomic::Ordering::Acquire) {
            if crate::status::is_up(id) {
                return crate::status::started(id);
            }
            // Woken when the container ends, which must not wait for the next look.
            std::thread::park_timeout(std::time::Duration::from_millis(10));
        }
    })
}

/// AppContainer network capabilities (platform names), the ones Docker grants by default.
/// SE_GROUP_ENABLED.
const SE_GROUP_ENABLED: u32 = 4;
const NETWORK_CAPABILITIES: [&str; 3] = [
    "internetClient",
    "internetClientServer",
    "privateNetworkClientServer",
];

/// Variable with the requested network mode (`bridge`, `none`, `internal`, `host`).
pub const VAR_NETWORK: &str = "ELFO_NETWORK";

/// Set to `compat` by `run --isolation compat`: the ordinary AppContainer instead of the
/// less privileged one.
pub const VAR_ISOLATION: &str = "ELFO_ISOLATION";

/// A less privileged AppContainer (LPAC) does not get what Windows opens to every application
/// package. Winsock needs `registryRead` to work in one. Without any network capability it
/// makes no socket at all, so a container without network stays an ordinary AppContainer.
fn less_privileged() -> bool {
    env::var(VAR_ISOLATION).as_deref() != Ok("compat") && !network_capabilities().is_empty()
}

pub fn network_name(r: crate::compose::Network) -> &'static str {
    use crate::compose::Network;
    match r {
        Network::Bridge => "bridge",
        Network::None => "none",
        Network::Internal => "internal",
        Network::Host => "host",
    }
}

/// `none`: no capability, the guest only reaches itself. `internal`: only the private network,
/// without the internet. In the others, Docker's default network.
fn network_capabilities() -> &'static [&'static str] {
    match env::var(VAR_NETWORK).as_deref() {
        Ok("none") => &[],
        Ok("internal") => &["privateNetworkClientServer"],
        _ => &NETWORK_CAPABILITIES,
    }
}

#[link(name = "kernelbase", kind = "raw-dylib")]
unsafe extern "system" {
    fn DeriveCapabilitySidsFromName(
        name: *const u16,
        groups: *mut *mut PSID,
        n_groups: *mut u32,
        sids: *mut *mut PSID,
        n_sids: *mut u32,
    ) -> i32;
}

/// SID of capability `name`. The memory stays allocated until the process ends (the parent only launches one).
pub(crate) fn capacity(name: &str) -> Option<PSID> {
    let n = utf16(name);
    let (mut groups, mut n_groups, mut sids, mut n_sids) =
        (ptr::null_mut(), 0u32, ptr::null_mut(), 0u32);
    // SAFETY: NUL-terminated UTF-16 name; the outputs are allocated by the API.
    let ok = unsafe {
        DeriveCapabilitySidsFromName(
            n.as_ptr(),
            &mut groups,
            &mut n_groups,
            &mut sids,
            &mut n_sids,
        )
    };
    (ok != 0 && n_sids > 0 && !sids.is_null()).then(|| {
        // SAFETY: `sids` has `n_sids` pointers.
        unsafe { *sids }
    })
}

/// Standard handle, made inheritable for the child.
fn handle_inheritable(which: u32) -> HANDLE {
    // SAFETY: GetStdHandle has no preconditions beyond the identifier.
    let h = unsafe { GetStdHandle(which) };
    if !h.is_null() && h != usize::MAX as HANDLE {
        // SAFETY: `h` is a handle of this process.
        unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    }
    h
}

/// The image file, opened so that a section over it may hold code.
fn open_image(path: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .access_mode(GENERIC_READ | GENERIC_EXECUTE)
        .open(path)
}

/// Section over a file (the image): the child maps it without opening the file. Views of it are
/// read, or copied on write, and run.
fn file_section(file: &File, size: usize) -> Result<HANDLE, String> {
    if size == 0 {
        return Err("sandbox: empty image".to_string());
    }
    // SAFETY: valid file handle; no name or attributes.
    let h = unsafe {
        CreateFileMappingW(
            file.as_raw_handle() as HANDLE,
            ptr::null(),
            PAGE_EXECUTE_WRITECOPY,
            0,
            0,
            ptr::null(),
        )
    };
    if h.is_null() {
        return Err(error("CreateFileMappingW"));
    }
    Ok(h)
}

/// Maps a file read-only until the process ends.
pub fn map_file(path: &std::path::Path) -> Result<&'static [u8], String> {
    let fail = |e: std::io::Error| format!("{}: {e}", path.display());
    let file = open_image(path).map_err(fail)?;
    let size = file.metadata().map_err(fail)?.len() as usize;
    let h = file_section(&file, size)?;
    match map(h as usize, size) {
        Ok(view) => {
            crate::section::keep_image(view.as_ptr() as u64, size as u64, h);
            Ok(view)
        }
        Err(e) => {
            // SAFETY: created above and not handed out.
            unsafe { CloseHandle(h) };
            Err(e)
        }
    }
}

/// Anonymous section with a copy of `data`.
fn section_with(data: &[u8]) -> Result<HANDLE, String> {
    let n = data.len().max(1);
    // SAFETY: anonymous section of `n` bytes.
    let h = unsafe {
        CreateFileMappingW(
            usize::MAX as HANDLE,
            ptr::null(),
            PAGE_READWRITE,
            (n >> 32) as u32,
            n as u32,
            ptr::null(),
        )
    };
    if h.is_null() {
        return Err(error("CreateFileMappingW"));
    }
    // SAFETY: the view has `n` bytes; it is unmapped right after the copy.
    unsafe {
        let v = MapViewOfFile(h, FILE_MAP_WRITE, 0, 0, n);
        if v.Value.is_null() {
            CloseHandle(h);
            return Err(error("MapViewOfFile"));
        }
        ptr::copy_nonoverlapping(data.as_ptr(), v.Value.cast::<u8>(), data.len());
        UnmapViewOfFile(v);
    }
    Ok(h)
}

fn map(h: usize, size: usize) -> Result<&'static [u8], String> {
    // SAFETY: section handle inherited from the parent; the view lasts until the process ends.
    unsafe {
        let v = MapViewOfFile(h as HANDLE, FILE_MAP_READ, 0, 0, 0);
        if v.Value.is_null() {
            return Err(error("MapViewOfFile"));
        }
        Ok(std::slice::from_raw_parts(v.Value.cast::<u8>(), size))
    }
}

/// In the AppContainer child: hooks up disk access through the broker and hands over the image and the command
/// line the parent prepared. `None` if this process was not launched that way.
pub fn start_child_ac() -> Result<Option<(Input, &'static [u8])>, String> {
    let (Ok(channel), Ok(package)) = (env::var(VAR_CHANNEL), env::var(VAR_PACKAGE)) else {
        return Ok(None);
    };
    let hex = |s: &str| usize::from_str_radix(s, 16).map_err(|e| format!("sandbox: {e}"));
    let c: Vec<&str> = channel.splitn(3, ',').collect();
    let p: Vec<&str> = package.split(',').collect();
    let [req, rep, folder] = c[..] else {
        return Err("sandbox: malformed channel".to_string());
    };
    let [h_img, t_img, h_pkt, t_pkt] = p[..] else {
        return Err("sandbox: malformed package".to_string());
    };
    hostfs::link_remote(hex(req)?, hex(rep)?, PathBuf::from(folder));
    let bytes_img = map(hex(h_img)?, hex(t_img)?)?;
    let h = hex(h_img)? as HANDLE;
    crate::section::keep_image(bytes_img.as_ptr() as u64, bytes_img.len() as u64, h);
    let json = map(hex(h_pkt)?, hex(t_pkt)?)?;
    if let Ok(known) = env::var(VAR_SCANS)
        && let Some((h, n)) = known.split_once(',')
    {
        crate::scans::stored::preload(map(hex(h)?, hex(n)?)?, bytes_img.len() as u64);
    }
    let e = Input::from_json(&String::from_utf8_lossy(json))?;
    Ok(Some((e, bytes_img)))
}

/// SID of the guest's AppContainer profile; creates the profile the first time.
fn profile_appcontainer() -> Result<PSID, String> {
    // An existing profile is only derived: calling `CreateAppContainerProfile` again while other
    // loaders are starting can recreate the profile folder under their feet (their `exec-<pid>`
    // folder vanishes before the child is created: CreateProcessW error 267).
    if let Some(sid) = derive_existing() {
        return Ok(sid);
    }
    let _lock = ProfileLock::take();
    if let Some(sid) = derive_existing() {
        return Ok(sid);
    }
    // Creating the profile from several loaders at once can fail with E_UNEXPECTED: try again.
    let mut last = Err(String::new());
    for _ in 0..6 {
        last = create_profile();
        if last.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    last
}

/// The SID of the profile if its folder is already there.
fn derive_existing() -> Option<PSID> {
    let name = utf16(NAME_PROFILE);
    let mut sid: PSID = ptr::null_mut();
    // SAFETY: name is NUL-terminated UTF-16; sid receives a SID allocated by the API.
    if unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) } != 0 {
        return None;
    }
    if profile_folder(sid).is_ok_and(|f| f.is_dir()) {
        Some(sid)
    } else {
        // SAFETY: allocated by the call above, not used afterwards.
        unsafe { FreeSid(sid) };
        None
    }
}

/// Machine-wide lock around the creation of the profile (one loader at a time).
struct ProfileLock(HANDLE);

impl ProfileLock {
    fn take() -> ProfileLock {
        use windows_sys::Win32::System::Threading::CreateMutexW;
        let name = utf16(r"Local\elfo-profile-lock");
        // SAFETY: valid NUL-terminated name; the handle is closed in Drop.
        let h = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
        if !h.is_null() {
            // SAFETY: handle just created.
            unsafe { WaitForSingleObject(h, 30_000) };
        }
        ProfileLock(h)
    }
}

impl Drop for ProfileLock {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: owned handle; released only if it was acquired.
            unsafe {
                windows_sys::Win32::System::Threading::ReleaseMutex(self.0);
                CloseHandle(self.0);
            }
        }
    }
}

fn create_profile() -> Result<PSID, String> {
    let name = utf16(NAME_PROFILE);
    let mut sid: PSID = ptr::null_mut();
    // SAFETY: name is NUL-terminated UTF-16; sid receives a SID allocated by the API.
    let hr = unsafe {
        CreateAppContainerProfile(
            name.as_ptr(),
            name.as_ptr(),
            name.as_ptr(),
            ptr::null(),
            0,
            &mut sid,
        )
    };
    if hr == HRESULT_ALREADY_EXIST {
        // SAFETY: same requirements as the call above.
        let hr2 = unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) };
        if hr2 != 0 {
            return Err(format!(
                "sandbox: derive AppContainer SID (HRESULT {hr2:#x})"
            ));
        }
    } else if hr != 0 {
        return Err(format!(
            "sandbox: create AppContainer profile (HRESULT {hr:#x})"
        ));
    }
    Ok(sid)
}

/// The TEMP that Windows gives the containers, whatever their environment says.
pub fn guest_temp() -> Option<PathBuf> {
    let sid = profile_appcontainer().ok()?;
    Some(profile_folder(sid).ok()?.join("Temp"))
}

/// Where Windows keeps the named objects of the AppContainer, as a process outside of it names them
/// after `Local\`.
pub fn named_objects() -> Option<&'static str> {
    static FOLDER: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let folder = FOLDER.get_or_init(|| {
        let sid = derive_existing()?;
        let mut text: *mut u16 = ptr::null_mut();
        // SAFETY: a SID allocated by the API, freed after its last use; so is the text, which
        // ends in zero.
        unsafe {
            let ok = ConvertSidToStringSidW(sid, &mut text) != 0 && !text.is_null();
            FreeSid(sid);
            if !ok {
                return None;
            }
            let n = (0..).take_while(|&i| *text.add(i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            LocalFree(text.cast());
            Some(format!(r"AppContainerNamedObjects\{sid}"))
        }
    });
    folder.as_deref()
}

/// The profile's own data folder: the AppContainer has full access to it without any ACL.
fn profile_folder(sid: PSID) -> Result<PathBuf, String> {
    let mut text: *mut u16 = ptr::null_mut();
    // SAFETY: valid sid; the string allocated by the API is freed below.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 || text.is_null() {
        return Err(error("ConvertSidToStringSidW"));
    }
    let mut folder: *mut u16 = ptr::null_mut();
    // SAFETY: `text` is the SID as text; `folder` receives a string allocated by the API.
    let hr = unsafe { GetAppContainerFolderPath(text, &mut folder) };
    // SAFETY: `text` was allocated by ConvertSidToStringSidW.
    unsafe { LocalFree(text.cast()) };
    if hr != 0 || folder.is_null() {
        return Err(format!("sandbox: profile folder (HRESULT {hr:#x})"));
    }
    // SAFETY: NUL-terminated UTF-16 string, allocated by CoTaskMemAlloc (freed below).
    let s = unsafe {
        let n = (0..).take_while(|&i| *folder.add(i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(folder, n));
        windows_sys::Win32::System::Com::CoTaskMemFree(folder.cast());
        s
    };
    Ok(PathBuf::from(s))
}

/// Copy of the executable in the profile folder, where the AppContainer can run it. The name carries the
/// size and the date: a new loader produces another copy, and the one already in use is not touched.
fn exe_copy(folder: &Path) -> Result<(PathBuf, File), String> {
    let exe = env::current_exe().map_err(|e| format!("sandbox: current exe: {e}"))?;
    let meta = std::fs::metadata(&exe).map_err(|e| format!("sandbox: {}: {e}", exe.display()))?;
    let data = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let destination = folder.join(format!("elfo-{}-{data:x}.exe", meta.len()));
    // Shared for reading only: it cannot be deleted while this handle is open.
    const FILE_SHARE_READ: u32 = 1;
    let hold = || {
        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&destination)
    };
    if let Ok(held) = hold() {
        return Ok((destination, held));
    }
    let tmp = folder.join(format!("elfo-{}.tmp", std::process::id()));
    std::fs::copy(&exe, &tmp).map_err(|e| format!("sandbox: copy the loader: {e}"))?;
    // Another loader may have arrived first: its copy is just as good.
    if std::fs::rename(&tmp, &destination).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    // While another loader's copy takes the name, opening it fails for a moment.
    let held = (0..100)
        .find_map(|_| {
            hold()
                .map_err(|_| std::thread::sleep(std::time::Duration::from_millis(10)))
                .ok()
        })
        .ok_or("sandbox: could not create the loader copy")?;
    remove_old_copies(folder, &destination);
    Ok((destination, held))
}

/// Loader copies kept: the builds in use side by side (a release and a debug one, say).
const COPIES: usize = 3;

/// Each build of the loader leaves a copy in the profile folder: only the newest stay. A copy
/// that is running cannot be deleted, and stays as well. The one just made is never removed: a
/// name deleted moments before gets its old creation time back (NTFS tunneling).
fn remove_old_copies(folder: &Path, current: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let mut copies: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            // A copy still being made belongs to its process: only those left behind go.
            if let Some(pid) = name
                .strip_prefix("elfo-")
                .and_then(|n| n.strip_suffix(".tmp"))
            {
                if pid.parse().is_ok_and(|pid| !may_be_running(pid)) {
                    let _ = std::fs::remove_file(e.path());
                }
                return false;
            }
            e.path() != current && name.starts_with("elfo-") && name.ends_with(".exe")
        })
        .filter_map(|e| Some((e.metadata().ok()?.created().ok()?, e.path())))
        .collect();
    copies.sort_by(|a, b| b.cmp(a));
    for (_, path) in copies.into_iter().skip(COPIES - 1) {
        let _ = std::fs::remove_file(path);
    }
}

/// A run removes its folder when it ends; one that was killed could not, and the next one does.
/// Nothing reads that folder once its process is gone.
fn sweep_runs(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let pid = name
            .to_str()
            .and_then(|n| n.strip_prefix("exec-"))
            .and_then(|n| n.parse::<u32>().ok());
        // One killed by force stays while its registry has it: what it saved last is still to be
        // taken from here, also by another `ELFO_HOME` than this one.
        if pid.is_some_and(|pid| !may_be_running(pid) && !recorded(&e.path())) {
            // Links the guest left in its TEMP are removed, never followed.
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// The homes that the runs of the AppContainer on this machine say they are of.
pub fn homes_of_runs() -> Vec<PathBuf> {
    let Some(folder) = derive_existing().and_then(|sid| profile_folder(sid).ok()) else {
        return Vec::new();
    };
    std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|run| std::fs::read_to_string(run.path().join(HOME_FILE)).ok())
        // `<home>\run\<id>`.
        .filter_map(|entry| Some(Path::new(&entry).parent()?.parent()?.to_path_buf()))
        .collect()
}

/// The file of a run's folder with the path of its registry entry.
const HOME_FILE: &str = "entry";

fn recorded(run: &Path) -> bool {
    std::fs::read_to_string(run.join(HOME_FILE)).is_ok_and(|p| Path::new(&p).is_file())
}

/// Whether a process with this id exists. In doubt (one we may not open), it does.
fn may_be_running(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, GetLastError, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{PROCESS_SYNCHRONIZE, WaitForSingleObject};
    // SAFETY: the handle is opened and closed here.
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let running = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
        CloseHandle(h);
        running
    }
}

/// Command line: the exe itself and the arguments, with Windows quoting.
fn command_line(exe: &Path, args: &[OsString]) -> Vec<u16> {
    let mut s: Vec<u16> = Vec::new();
    quotes(exe.as_os_str(), &mut s);
    for a in args {
        s.push(u16::from(b' '));
        quotes(a, &mut s);
    }
    s.push(0);
    s
}

/// Appends `arg` in quotes, escaping quotes and backslashes before them (CRT rule).
fn quotes(arg: &OsStr, out: &mut Vec<u16>) {
    out.push(u16::from(b'"'));
    let mut slashes = 0usize;
    for c in arg.encode_wide() {
        if c == u16::from(b'\\') {
            slashes += 1;
            continue;
        }
        if c == u16::from(b'"') {
            out.extend(std::iter::repeat_n(u16::from(b'\\'), slashes * 2 + 1));
        } else {
            out.extend(std::iter::repeat_n(u16::from(b'\\'), slashes));
        }
        slashes = 0;
        out.push(c);
    }
    out.extend(std::iter::repeat_n(u16::from(b'\\'), slashes * 2));
    out.push(u16::from(b'"'));
}

/// Child's environment block: the parent's (minus what `extra` replaces) plus `ELFO_SANDBOX_CHILD=1`,
/// terminated by a double NUL.
fn environment_block(extra: &[(String, String)]) -> Vec<u16> {
    let mut block: Vec<u16> = Vec::new();
    for (k, v) in env::vars_os() {
        if extra
            .iter()
            .any(|(x, _)| k.to_string_lossy().eq_ignore_ascii_case(x))
        {
            continue;
        }
        block.extend(k.encode_wide());
        block.push(u16::from(b'='));
        block.extend(v.encode_wide());
        block.push(0);
    }
    for (k, v) in extra {
        block.extend(format!("{k}={v}").encode_utf16());
        block.push(0);
    }
    for mark in [VAR_CHILD, crate::process::VAR_AWAITED] {
        block.extend(format!("{mark}=1").encode_utf16());
        block.push(0);
    }
    block.push(0);
    block
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn error(location: &str) -> String {
    // SAFETY: GetLastError only reads the thread's state.
    let code = unsafe { GetLastError() };
    format!("sandbox: {location} failed (error {code})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leftovers_of_killed_runs_and_old_builds_are_removed() {
        let folder = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/target/tmp"))
            .join(format!("elfo-sweep-{}", std::process::id()));
        // No process has an id that is not a multiple of four.
        let dead = folder.join("exec-4294967293");
        // Killed, and still in its registry.
        let kept = folder.join("exec-4294967289");
        std::fs::create_dir_all(&kept).expect("folder");
        let entry = folder.join("entry");
        std::fs::write(&entry, b"").expect("entry");
        std::fs::write(kept.join(HOME_FILE), entry.as_os_str().as_encoded_bytes()).expect("file");
        let ours = folder.join(format!("exec-{}", std::process::id()));
        for d in [&dead.join("tmp"), &ours.join("tmp")] {
            std::fs::create_dir_all(d).expect("folder");
            std::fs::write(d.join("file"), b"x").expect("file");
        }
        for i in 0..COPIES + 2 {
            std::fs::write(folder.join(format!("elfo-1-{i}.exe")), b"x").expect("copy");
        }
        sweep_runs(&folder);
        // The oldest of the copies is the one in use: it stays.
        let current = folder.join("elfo-1-0.exe");
        remove_old_copies(&folder, &current);
        assert!(current.exists());
        assert!(!dead.exists());
        assert!(kept.exists());
        assert!(ours.join("tmp/file").exists());
        let left = std::fs::read_dir(&folder)
            .expect("read")
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "exe"))
            .count();
        assert_eq!(left, COPIES);
        std::fs::remove_dir_all(&folder).expect("remove");
    }
}
