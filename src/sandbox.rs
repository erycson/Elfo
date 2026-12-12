//! Modo sandbox (degrau 5):
//! - `ELFO_SANDBOX=1`: o loader se relança como filho dentro de um Job Object com limite de
//!   memória e de processos.
//! - `loader run <image>`: o padrão é o AppContainer (token sem capacidades, sem acesso a nada
//!   do usuário) dentro do Job. `ELFO_SANDBOX=0` desliga todo o isolamento (só para depuração).
//!   O filho é o loader inteiro (runtime e convidado no mesmo processo): a imagem e o Compose
//!   chegam por seções de memória herdadas, os volumes são abertos pelo broker (este processo,
//!   fora do AppContainer, em `hostfs`) e o handle é entregue ao filho. Nenhuma ACL é mexida:
//!   o executável roda de uma cópia na pasta do próprio perfil, que o AppContainer já acessa.
//!
//! O filho é marcado por `ELFO_SANDBOX_CHILD=1` e executa o convidado normalmente.

use crate::hostfs::{self, Broker};
use crate::image::Input;
use std::ffi::{OsStr, OsString, c_void};
use std::fs::File;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::{env, mem, ptr};
use windows_sys::Win32::Foundation::{
    CloseHandle, DUPLICATE_SAME_ACCESS, DuplicateHandle, GetLastError, HANDLE, HANDLE_FLAG_INHERIT,
    LocalFree, SetHandleInformation,
};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName, GetAppContainerFolderPath,
};
use windows_sys::Win32::Security::{FreeSid, PSID, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::GetFileSizeEx;
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, PAGE_READONLY,
    PAGE_READWRITE, UnmapViewOfFile,
};
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess, INFINITE,
    InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
    ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, STARTUPINFOW, UpdateProcThreadAttribute,
    WaitForSingleObject,
};

/// Variável que liga o modo sandbox no pai.
pub const VAR_SANDBOX: &str = "ELFO_SANDBOX";
/// Variável que marca o filho já dentro do sandbox.
pub const VAR_CHILD: &str = "ELFO_SANDBOX_CHILD";
/// No filho do AppContainer: `req,rep,folder` (handles em hexadecimal) do canal com o broker.
const VAR_CHANNEL: &str = "ELFO_CANAL";
/// No filho do AppContainer: `image,size,package,size` (handles das seções em hex).
const VAR_PACKAGE: &str = "ELFO_PACOTE";

/// Variáveis com os limites pedidos pelo manifesto de uma imagem.
pub const VAR_MEMORY: &str = "ELFO_LIMIT_MEMORY";
pub const VAR_PROCESSES: &str = "ELFO_LIMIT_PROCESSES";
/// Limite de memória comprometida do convidado (bytes), se nada foi pedido.
const LIMIT_MEMORY: usize = 2 << 30;
/// Máximo de processos do convidado (cada fork é um processo do Windows), se nada foi pedido.
const LIMIT_PROCESSES: u32 = 256;

fn limit<T: std::str::FromStr>(var: &str, default: T) -> T {
    env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
/// Nome do perfil AppContainer (até 64 caracteres).
const NAME_PROFILE: &str = "elfo.guest";
/// PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES.
const ATTRIBUTE_CAPABILITIES: usize = 0x0002_0009;
/// PROC_THREAD_ATTRIBUTE_HANDLE_LIST.
const ATTRIBUTE_HANDLES: usize = 0x0002_0002;
/// HRESULT de ERROR_ALREADY_EXISTS: o perfil já foi criado em outra execução.
const HRESULT_ALREADY_EXIST: i32 = 0x8007_00B7_u32 as i32;

/// Como o `run` de imagem deve isolar o convidado.
#[derive(PartialEq, Eq, Debug)]
pub enum Mode {
    /// Sem relançar: nenhum isolamento.
    Disabled,
    /// Só o Job Object (limites de memória e de processos).
    Job,
    /// Job Object e AppContainer.
    AppContainer,
}

/// O modo pedido por `ELFO_SANDBOX` para `run <image>` (o padrão é o AppContainer).
pub fn image_mode() -> Mode {
    match env::var(VAR_SANDBOX).as_deref() {
        Ok("0") => Mode::Disabled,
        Ok("1") => Mode::Job,
        _ => Mode::AppContainer,
    }
}

/// Verdadeiro quando o processo atual deve se relançar dentro do sandbox (programa avulso).
pub fn request() -> bool {
    env::var_os(VAR_SANDBOX).is_some_and(|v| v != "0") && env::var_os(VAR_CHILD).is_none()
}

/// Verdadeiro no filho que o loader já lançou dentro do sandbox.
pub fn is_child() -> bool {
    env::var_os(VAR_CHILD).is_some()
}

/// Relança o loader como filho no Job e devolve o código de saída dele.
pub fn run_child() -> Result<u32, String> {
    let exe = env::current_exe().map_err(|e| format!("sandbox: exe atual: {e}"))?;
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let l = Launch {
        line: command_line(&exe, &args),
        environment: environment_block(&[]),
        cwd: None,
        sid: None,
        inherit: Vec::new(),
        broker: None,
    };
    create_and_wait(l)
}

/// Executa `loader run` no AppContainer: o pai é o broker de arquivos e fica esperando.
pub fn run_appcontainer(
    e: &Input,
    compose: Option<&crate::compose::Manifest>,
) -> Result<u32, String> {
    let image = e.path_image(compose)?;
    let file = File::open(&image).map_err(|x| format!("{}: {x}", image.display()))?;
    let size_img = {
        let mut t = 0i64;
        // SAFETY: handle de arquivo válido.
        unsafe { GetFileSizeEx(file.as_raw_handle() as HANDLE, &mut t) };
        t as usize
    };
    let sec_img = file_section(&file, size_img)?;
    let json = e.para_json();
    let sec_pkt = section_with(json.as_bytes())?;

    let sid = profile_appcontainer()?;
    let folder = profile_folder(sid)?;
    let exe = exe_copy(&folder)?;
    // Uma pasta por execução: o TEMP do convidado (endereços AF_UNIX etc.) não é de mais ninguém.
    let exec = folder.join(format!("exec-{}", std::process::id()));
    let temp = exec.join("tmp");
    std::fs::create_dir_all(&temp).map_err(|x| format!("sandbox: {}: {x}", temp.display()))?;
    if let Some(id) = crate::status::current_id() {
        crate::status::set(id, "ctl_dir", &temp.to_string_lossy());
    }

    // Canal inicial com o broker: pipes anônimos, herdados só pelo filho.
    let (req_r, req_w) = hostfs::pipe().map_err(|x| format!("sandbox: pipe: {x}"))?;
    let (rep_r, rep_w) = hostfs::pipe().map_err(|x| format!("sandbox: pipe: {x}"))?;

    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(c) = compose {
        for v in &c.volumes {
            roots.push(PathBuf::from(&v.host));
            if let crate::compose::Cache::Bytes { path: Some(p), .. } = &v.cache
                && let Some(parent) = Path::new(p).parent()
            {
                roots.push(parent.to_path_buf());
            }
        }
    }

    let hex = |h: HANDLE| format!("{:x}", h as usize);
    let h_req = req_w.as_raw_handle() as HANDLE;
    let h_rep = rep_r.as_raw_handle() as HANDLE;
    let extra = [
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
        (
            crate::status::VAR_CTL.to_string(),
            temp.display().to_string(),
        ),
        ("TMP".to_string(), temp.display().to_string()),
    ];
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let l = Launch {
        line: command_line(&exe, &args),
        environment: environment_block(&extra),
        cwd: Some(utf16(&exec.to_string_lossy())),
        sid: Some(sid),
        inherit: vec![h_req, h_rep, sec_img, sec_pkt],
        broker: Some((Broker::new(&roots), req_r, rep_w)),
    };
    let r = create_and_wait(l);
    // SAFETY: handles criados acima; o filho já saiu.
    unsafe {
        CloseHandle(sec_img);
        CloseHandle(sec_pkt);
        FreeSid(sid);
    }
    drop((req_w, rep_r));
    let _ = std::fs::remove_dir_all(&exec);
    r
}

/// Tudo o que `CreateProcessW` precisa saber do filho.
struct Launch {
    line: Vec<u16>,
    environment: Vec<u16>,
    cwd: Option<Vec<u16>>,
    sid: Option<PSID>,
    /// Handles herdados pelo filho (além dos padrão); só vale com `sid`.
    inherit: Vec<HANDLE>,
    broker: Option<(Arc<Broker>, File, File)>,
}

fn create_and_wait(l: Launch) -> Result<u32, String> {
    // SAFETY: CreateJobObjectW sem atributos cria um Job anônimo.
    let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    if job.is_null() {
        return Err(error("CreateJobObjectW"));
    }
    let result = create_in_job(job, l);
    // SAFETY: `job` é o handle criado acima. Com KILL_ON_JOB_CLOSE, fechar mata o que sobrou.
    unsafe { CloseHandle(job) };
    result
}

fn create_in_job(job: HANDLE, l: Launch) -> Result<u32, String> {
    // SAFETY: a struct é só dados C; zerada e depois preenchida campo a campo.
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
        | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // Contra fork bomb.
    limits.BasicLimitInformation.ActiveProcessLimit = limit(VAR_PROCESSES, LIMIT_PROCESSES);
    limits.ProcessMemoryLimit = limit(VAR_MEMORY, LIMIT_MEMORY);
    // SAFETY: `limits` tem o tamanho e o layout esperados pela API.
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

    // SAFETY: estrutura de dados C, zerada e preenchida campo a campo.
    let mut info: STARTUPINFOEXW = unsafe { mem::zeroed() };
    info.StartupInfo.cb = mem::size_of::<STARTUPINFOW>() as u32;
    info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    info.StartupInfo.hStdInput = handle_inheritable(STD_INPUT_HANDLE);
    info.StartupInfo.hStdOutput = handle_inheritable(STD_OUTPUT_HANDLE);
    info.StartupInfo.hStdError = handle_inheritable(STD_ERROR_HANDLE);
    let mut flags = CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT;

    // Lista de atributos só existe com AppContainer; sem ele o filho é um processo comum no Job.
    // Como a rede padrão do Docker: saída para a internet e para a rede local, e servidores.
    let mut capabilities: Vec<SID_AND_ATTRIBUTES> = if l.sid.is_some() {
        network_capabilities()
            .iter()
            .filter_map(|n| capacity(n))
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
    // Só herda o que foi listado: os handles padrão e os do canal e das seções.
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
        // SAFETY: handles deste processo.
        unsafe { SetHandleInformation(*h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    }
    let mut buffer: Vec<u8> = Vec::new();
    let mut list: LPPROC_THREAD_ATTRIBUTE_LIST = ptr::null_mut();
    if let Some(caps) = caps.as_mut() {
        let mut size = 0usize;
        // SAFETY: a primeira chamada só consulta o tamanho do buffer de atributos.
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 2, 0, &mut size) };
        buffer.resize(size, 0);
        list = buffer.as_mut_ptr().cast::<c_void>() as LPPROC_THREAD_ATTRIBUTE_LIST;
        // SAFETY: `buffer` tem o tamanho pedido e vive até DeleteProcThreadAttributeList.
        unsafe {
            if InitializeProcThreadAttributeList(list, 2, 0, &mut size) == 0 {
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
            if ok == 0 || ok2 == 0 {
                DeleteProcThreadAttributeList(list);
                return Err(error("UpdateProcThreadAttribute"));
            }
        }
        info.StartupInfo.cb = mem::size_of::<STARTUPINFOEXW>() as u32;
        info.lpAttributeList = list;
        flags |= EXTENDED_STARTUPINFO_PRESENT;
    }

    // SAFETY: estrutura de dados C, preenchida pelo CreateProcessW.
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
        // SAFETY: a lista foi inicializada acima e não é mais usada depois desta linha.
        unsafe { DeleteProcThreadAttributeList(list) };
    }
    if created == 0 {
        return Err(error("CreateProcessW"));
    }

    // SAFETY: o filho está suspenso; entra no Job antes de rodar e só então é retomado.
    unsafe {
        if AssignProcessToJobObject(job, pi.hProcess) == 0 {
            let e = error("AssignProcessToJobObject");
            CloseHandle(pi.hProcess);
            CloseHandle(pi.hThread);
            return Err(e);
        }
    }
    if let Some((broker, req_r, rep_w)) = l.broker {
        // O broker só entrega handles a processos do Job, e o Job só existe aqui.
        broker.with_job(job);
        let mut dup: HANDLE = ptr::null_mut();
        // SAFETY: duplica o handle do filho para uso do atendente do canal.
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
    // SAFETY: handles do filho criado acima.
    unsafe {
        ResumeThread(pi.hThread);
        WaitForSingleObject(pi.hProcess, INFINITE);
        let mut code = 1u32;
        GetExitCodeProcess(pi.hProcess, &mut code);
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        Ok(code)
    }
}

/// Capacidades de rede do AppContainer (nomes da plataforma), as que o Docker dá por padrão.
/// SE_GROUP_ENABLED.
const SE_GROUP_ENABLED: u32 = 4;
const NETWORK_CAPABILITIES: [&str; 3] = [
    "internetClient",
    "internetClientServer",
    "privateNetworkClientServer",
];

/// Variável com o modo de rede pedido (`bridge`, `none`, `internal`, `host`).
pub const VAR_NETWORK: &str = "ELFO_REDE";

pub fn network_name(r: crate::compose::Network) -> &'static str {
    use crate::compose::Network;
    match r {
        Network::Bridge => "bridge",
        Network::None => "none",
        Network::Internal => "internal",
        Network::Host => "host",
    }
}

/// `none`: nenhuma capacidade, o convidado só alcança a si mesmo. `internal`: só a rede privada,
/// sem a internet. Nos demais, a rede padrão do Docker.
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

/// SID da capacidade `name`. A memória fica alocada até o fim do processo (o pai só lança um).
fn capacity(name: &str) -> Option<PSID> {
    let n = utf16(name);
    let (mut groups, mut n_groups, mut sids, mut n_sids) =
        (ptr::null_mut(), 0u32, ptr::null_mut(), 0u32);
    // SAFETY: nome UTF-16 terminado em NUL; as saídas são alocadas pela API.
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
        // SAFETY: `sids` tem `n_sids` ponteiros.
        unsafe { *sids }
    })
}

/// Handle padrão, tornado herdável para o filho.
fn handle_inheritable(which: u32) -> HANDLE {
    // SAFETY: GetStdHandle não tem pré-condições além do identificador.
    let h = unsafe { GetStdHandle(which) };
    if !h.is_null() && h != usize::MAX as HANDLE {
        // SAFETY: `h` é um handle deste processo.
        unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    }
    h
}

/// Seção só de leitura sobre um arquivo (a imagem): o filho a mapeia sem abrir o arquivo.
fn file_section(file: &File, size: usize) -> Result<HANDLE, String> {
    if size == 0 {
        return Err("sandbox: imagem vazia".to_string());
    }
    // SAFETY: handle de arquivo válido; sem nome nem atributos.
    let h = unsafe {
        CreateFileMappingW(
            file.as_raw_handle() as HANDLE,
            ptr::null(),
            PAGE_READONLY,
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

/// Seção anônima com uma cópia de `data`.
fn section_with(data: &[u8]) -> Result<HANDLE, String> {
    let n = data.len().max(1);
    // SAFETY: seção anônima de `n` bytes.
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
    // SAFETY: a vista tem `n` bytes; é desmapeada logo depois da cópia.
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
    // SAFETY: handle de seção herdado do pai; a vista dura até o fim do processo.
    unsafe {
        let v = MapViewOfFile(h as HANDLE, FILE_MAP_READ, 0, 0, 0);
        if v.Value.is_null() {
            return Err(error("MapViewOfFile"));
        }
        Ok(std::slice::from_raw_parts(v.Value.cast::<u8>(), size))
    }
}

/// No filho do AppContainer: liga o acesso ao disco pelo broker e entrega a imagem e a linha de
/// comando que o pai preparou. `None` se este processo não foi lançado assim.
pub fn start_child_ac() -> Result<Option<(Input, &'static [u8])>, String> {
    let (Ok(channel), Ok(package)) = (env::var(VAR_CHANNEL), env::var(VAR_PACKAGE)) else {
        return Ok(None);
    };
    let hex = |s: &str| usize::from_str_radix(s, 16).map_err(|e| format!("sandbox: {e}"));
    let c: Vec<&str> = channel.splitn(3, ',').collect();
    let p: Vec<&str> = package.split(',').collect();
    let [req, rep, folder] = c[..] else {
        return Err("sandbox: canal mal formado".to_string());
    };
    let [h_img, t_img, h_pkt, t_pkt] = p[..] else {
        return Err("sandbox: pacote mal formado".to_string());
    };
    hostfs::link_remote(hex(req)?, hex(rep)?, PathBuf::from(folder));
    let bytes_img = map(hex(h_img)?, hex(t_img)?)?;
    let json = map(hex(h_pkt)?, hex(t_pkt)?)?;
    let e = Input::from_json(&String::from_utf8_lossy(json))?;
    Ok(Some((e, bytes_img)))
}

/// SID do perfil AppContainer do convidado; cria o perfil na primeira vez.
fn profile_appcontainer() -> Result<PSID, String> {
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

fn create_profile() -> Result<PSID, String> {
    let name = utf16(NAME_PROFILE);
    let mut sid: PSID = ptr::null_mut();
    // SAFETY: nome é UTF-16 terminado em NUL; sid recebe um SID alocado pela API.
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
        // SAFETY: mesmos requisitos da chamada acima.
        let hr2 = unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) };
        if hr2 != 0 {
            return Err(format!(
                "sandbox: derivar SID do AppContainer (HRESULT {hr2:#x})"
            ));
        }
    } else if hr != 0 {
        return Err(format!(
            "sandbox: criar perfil AppContainer (HRESULT {hr:#x})"
        ));
    }
    Ok(sid)
}

/// Pasta de dados do próprio perfil: o AppContainer tem acesso total a ela sem ACL nenhuma.
fn profile_folder(sid: PSID) -> Result<PathBuf, String> {
    let mut text: *mut u16 = ptr::null_mut();
    // SAFETY: sid válido; a cadeia alocada pela API é liberada abaixo.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 || text.is_null() {
        return Err(error("ConvertSidToStringSidW"));
    }
    let mut folder: *mut u16 = ptr::null_mut();
    // SAFETY: `text` é o SID em texto; `folder` recebe uma cadeia alocada pela API.
    let hr = unsafe { GetAppContainerFolderPath(text, &mut folder) };
    // SAFETY: `text` foi alocado por ConvertSidToStringSidW.
    unsafe { LocalFree(text.cast()) };
    if hr != 0 || folder.is_null() {
        return Err(format!("sandbox: pasta do perfil (HRESULT {hr:#x})"));
    }
    // SAFETY: cadeia UTF-16 terminada em NUL, alocada por CoTaskMemAlloc (liberada abaixo).
    let s = unsafe {
        let n = (0..).take_while(|&i| *folder.add(i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(folder, n));
        windows_sys::Win32::System::Com::CoTaskMemFree(folder.cast());
        s
    };
    Ok(PathBuf::from(s))
}

/// Cópia do executável na pasta do perfil, onde o AppContainer pode executá-lo. O nome leva o
/// tamanho e a data: um loader novo gera outra cópia, e o que já estava em uso não é tocado.
fn exe_copy(folder: &Path) -> Result<PathBuf, String> {
    let exe = env::current_exe().map_err(|e| format!("sandbox: exe atual: {e}"))?;
    let meta = std::fs::metadata(&exe).map_err(|e| format!("sandbox: {}: {e}", exe.display()))?;
    let data = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let destination = folder.join(format!("elfo-{}-{data:x}.exe", meta.len()));
    if destination.is_file() {
        return Ok(destination);
    }
    let tmp = folder.join(format!("elfo-{}.tmp", std::process::id()));
    std::fs::copy(&exe, &tmp).map_err(|e| format!("sandbox: copiar o loader: {e}"))?;
    // Outro loader pode ter chegado antes: a cópia dele vale igual.
    if std::fs::rename(&tmp, &destination).is_err() {
        let _ = std::fs::remove_file(&tmp);
        if !destination.is_file() {
            return Err("sandbox: nao consegui criar a copia do loader".to_string());
        }
    }
    Ok(destination)
}

/// Linha de comando: o próprio exe e os argumentos, com as aspas do Windows.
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

/// Acrescenta `arg` entre aspas, escapando aspas e barras invertidas antes delas (regra do CRT).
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

/// Bloco de ambiente do filho: o do pai (menos o que `extra` troca) mais `ELFO_SANDBOX_CHILD=1`,
/// terminado por NUL duplo.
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
    block.extend(format!("{VAR_CHILD}=1").encode_utf16());
    block.push(0);
    block.push(0);
    block
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn error(location: &str) -> String {
    // SAFETY: GetLastError só lê o estado da thread.
    let code = unsafe { GetLastError() };
    format!("sandbox: {location} falhou (erro {code})")
}
