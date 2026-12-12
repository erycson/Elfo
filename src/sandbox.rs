//! Modo sandbox (degrau 5):
//! - `ELFO_SANDBOX=1`: o loader se relança como filho dentro de um Job Object com limite de
//!   memória e de processos.
//! - `loader run <imagem>`: o padrão é o AppContainer (token sem capacidades, sem acesso a nada
//!   do usuário) dentro do Job. `ELFO_SANDBOX=0` desliga todo o isolamento (só para depuração).
//!   O filho é o loader inteiro (runtime e convidado no mesmo processo): a imagem e o Compose
//!   chegam por seções de memória herdadas, os volumes são abertos pelo broker (este processo,
//!   fora do AppContainer, em `hostfs`) e o handle é entregue ao filho. Nenhuma ACL é mexida:
//!   o executável roda de uma cópia na pasta do próprio perfil, que o AppContainer já acessa.
//!
//! O filho é marcado por `ELFO_SANDBOX_CHILD=1` e executa o convidado normalmente.

use crate::hostfs::{self, Broker};
use crate::imagem::Entrada;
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
/// No filho do AppContainer: `req,rep,pasta` (handles em hexadecimal) do canal com o broker.
const VAR_CANAL: &str = "ELFO_CANAL";
/// No filho do AppContainer: `imagem,tamanho,pacote,tamanho` (handles das seções em hex).
const VAR_PACOTE: &str = "ELFO_PACOTE";

/// Variáveis com os limites pedidos pelo manifesto de uma imagem.
pub const VAR_MEMORIA: &str = "ELFO_LIMIT_MEMORY";
pub const VAR_PROCESSOS: &str = "ELFO_LIMIT_PROCESSES";
/// Limite de memória comprometida do convidado (bytes), se nada foi pedido.
const LIMITE_MEMORIA: usize = 2 << 30;
/// Máximo de processos do convidado (cada fork é um processo do Windows), se nada foi pedido.
const LIMITE_PROCESSOS: u32 = 256;

fn limite<T: std::str::FromStr>(var: &str, padrao: T) -> T {
    env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(padrao)
}
/// Nome do perfil AppContainer (até 64 caracteres).
const NOME_PERFIL: &str = "elfo.guest";
/// PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES.
const ATRIBUTO_CAPACIDADES: usize = 0x0002_0009;
/// PROC_THREAD_ATTRIBUTE_HANDLE_LIST.
const ATRIBUTO_HANDLES: usize = 0x0002_0002;
/// HRESULT de ERROR_ALREADY_EXISTS: o perfil já foi criado em outra execução.
const HRESULT_JA_EXISTE: i32 = 0x8007_00B7_u32 as i32;

/// Como o `run` de imagem deve isolar o convidado.
#[derive(PartialEq, Eq, Debug)]
pub enum Modo {
    /// Sem relançar: nenhum isolamento.
    Nenhum,
    /// Só o Job Object (limites de memória e de processos).
    Job,
    /// Job Object e AppContainer.
    AppContainer,
}

/// O modo pedido por `ELFO_SANDBOX` para `run <imagem>` (o padrão é o AppContainer).
pub fn modo_da_imagem() -> Modo {
    match env::var(VAR_SANDBOX).as_deref() {
        Ok("0") => Modo::Nenhum,
        Ok("1") => Modo::Job,
        _ => Modo::AppContainer,
    }
}

/// Verdadeiro quando o processo atual deve se relançar dentro do sandbox (programa avulso).
pub fn pedido() -> bool {
    env::var_os(VAR_SANDBOX).is_some_and(|v| v != "0") && env::var_os(VAR_CHILD).is_none()
}

/// Verdadeiro no filho que o loader já lançou dentro do sandbox.
pub fn eh_filho() -> bool {
    env::var_os(VAR_CHILD).is_some()
}

/// Relança o loader como filho no Job e devolve o código de saída dele.
pub fn executar_filho() -> Result<u32, String> {
    let exe = env::current_exe().map_err(|e| format!("sandbox: exe atual: {e}"))?;
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let l = Lancamento {
        linha: linha_de_comando(&exe, &args),
        ambiente: bloco_de_ambiente(&[]),
        cwd: None,
        sid: None,
        herdar: Vec::new(),
        broker: None,
    };
    criar_e_esperar(l)
}

/// Executa `loader run` no AppContainer: o pai é o broker de arquivos e fica esperando.
pub fn executar_appcontainer(
    e: &Entrada,
    compose: Option<&crate::compose::Manifesto>,
) -> Result<u32, String> {
    let imagem = e.caminho_imagem(compose)?;
    let arq = File::open(&imagem).map_err(|x| format!("{}: {x}", imagem.display()))?;
    let tam_img = {
        let mut t = 0i64;
        // SAFETY: handle de arquivo válido.
        unsafe { GetFileSizeEx(arq.as_raw_handle() as HANDLE, &mut t) };
        t as usize
    };
    let sec_img = secao_do_arquivo(&arq, tam_img)?;
    let json = e.para_json();
    let sec_pac = secao_com(json.as_bytes())?;

    let sid = perfil_appcontainer()?;
    let pasta = pasta_do_perfil(sid)?;
    let exe = copia_do_exe(&pasta)?;
    // Uma pasta por execução: o TEMP do convidado (endereços AF_UNIX etc.) não é de mais ninguém.
    let exec = pasta.join(format!("exec-{}", std::process::id()));
    let temp = exec.join("tmp");
    std::fs::create_dir_all(&temp).map_err(|x| format!("sandbox: {}: {x}", temp.display()))?;
    if let Some(id) = crate::status::current_id() {
        crate::status::set(id, "ctl_dir", &temp.to_string_lossy());
    }

    // Canal inicial com o broker: pipes anônimos, herdados só pelo filho.
    let (req_r, req_w) = hostfs::pipe().map_err(|x| format!("sandbox: pipe: {x}"))?;
    let (rep_r, rep_w) = hostfs::pipe().map_err(|x| format!("sandbox: pipe: {x}"))?;

    let mut raizes: Vec<PathBuf> = Vec::new();
    if let Some(c) = compose {
        for v in &c.volumes {
            raizes.push(PathBuf::from(&v.host));
            if let crate::compose::Cache::Bytes { path: Some(p), .. } = &v.cache
                && let Some(pai) = Path::new(p).parent()
            {
                raizes.push(pai.to_path_buf());
            }
        }
    }

    let hex = |h: HANDLE| format!("{:x}", h as usize);
    let h_req = req_w.as_raw_handle() as HANDLE;
    let h_rep = rep_r.as_raw_handle() as HANDLE;
    let extra = [
        (
            VAR_CANAL.to_string(),
            format!("{},{},{}", hex(h_req), hex(h_rep), pasta.display()),
        ),
        (
            VAR_PACOTE.to_string(),
            format!(
                "{},{:x},{},{:x}",
                hex(sec_img),
                tam_img,
                hex(sec_pac),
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
    let l = Lancamento {
        linha: linha_de_comando(&exe, &args),
        ambiente: bloco_de_ambiente(&extra),
        cwd: Some(utf16(&exec.to_string_lossy())),
        sid: Some(sid),
        herdar: vec![h_req, h_rep, sec_img, sec_pac],
        broker: Some((Broker::novo(&raizes), req_r, rep_w)),
    };
    let r = criar_e_esperar(l);
    // SAFETY: handles criados acima; o filho já saiu.
    unsafe {
        CloseHandle(sec_img);
        CloseHandle(sec_pac);
        FreeSid(sid);
    }
    drop((req_w, rep_r));
    let _ = std::fs::remove_dir_all(&exec);
    r
}

/// Tudo o que `CreateProcessW` precisa saber do filho.
struct Lancamento {
    linha: Vec<u16>,
    ambiente: Vec<u16>,
    cwd: Option<Vec<u16>>,
    sid: Option<PSID>,
    /// Handles herdados pelo filho (além dos padrão); só vale com `sid`.
    herdar: Vec<HANDLE>,
    broker: Option<(Arc<Broker>, File, File)>,
}

fn criar_e_esperar(l: Lancamento) -> Result<u32, String> {
    // SAFETY: CreateJobObjectW sem atributos cria um Job anônimo.
    let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    if job.is_null() {
        return Err(erro("CreateJobObjectW"));
    }
    let resultado = criar_no_job(job, l);
    // SAFETY: `job` é o handle criado acima. Com KILL_ON_JOB_CLOSE, fechar mata o que sobrou.
    unsafe { CloseHandle(job) };
    resultado
}

fn criar_no_job(job: HANDLE, l: Lancamento) -> Result<u32, String> {
    // SAFETY: a struct é só dados C; zerada e depois preenchida campo a campo.
    let mut limites: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { mem::zeroed() };
    limites.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
        | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // Contra fork bomb.
    limites.BasicLimitInformation.ActiveProcessLimit = limite(VAR_PROCESSOS, LIMITE_PROCESSOS);
    limites.ProcessMemoryLimit = limite(VAR_MEMORIA, LIMITE_MEMORIA);
    // SAFETY: `limites` tem o tamanho e o layout esperados pela API.
    let ok = unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&limites as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast::<c_void>(),
            mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if ok == 0 {
        return Err(erro("SetInformationJobObject"));
    }

    // SAFETY: estrutura de dados C, zerada e preenchida campo a campo.
    let mut info: STARTUPINFOEXW = unsafe { mem::zeroed() };
    info.StartupInfo.cb = mem::size_of::<STARTUPINFOW>() as u32;
    info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    info.StartupInfo.hStdInput = handle_herdavel(STD_INPUT_HANDLE);
    info.StartupInfo.hStdOutput = handle_herdavel(STD_OUTPUT_HANDLE);
    info.StartupInfo.hStdError = handle_herdavel(STD_ERROR_HANDLE);
    let mut flags = CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT;

    // Lista de atributos só existe com AppContainer; sem ele o filho é um processo comum no Job.
    // Como a rede padrão do Docker: saída para a internet e para a rede local, e servidores.
    let mut capacidades: Vec<SID_AND_ATTRIBUTES> = if l.sid.is_some() {
        capacidades_da_rede()
            .iter()
            .filter_map(|n| capacidade(n))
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
        Capabilities: if capacidades.is_empty() {
            ptr::null_mut()
        } else {
            capacidades.as_mut_ptr()
        },
        CapabilityCount: capacidades.len() as u32,
        Reserved: 0,
    });
    // Só herda o que foi listado: os handles padrão e os do canal e das seções.
    let mut herdar: Vec<HANDLE> = [
        info.StartupInfo.hStdInput,
        info.StartupInfo.hStdOutput,
        info.StartupInfo.hStdError,
    ]
    .into_iter()
    .filter(|h| !h.is_null() && *h as isize != -1)
    .chain(l.herdar.iter().copied())
    .collect();
    herdar.sort_unstable();
    herdar.dedup();
    for h in &herdar {
        // SAFETY: handles deste processo.
        unsafe { SetHandleInformation(*h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    }
    let mut buffer: Vec<u8> = Vec::new();
    let mut lista: LPPROC_THREAD_ATTRIBUTE_LIST = ptr::null_mut();
    if let Some(caps) = caps.as_mut() {
        let mut tamanho = 0usize;
        // SAFETY: a primeira chamada só consulta o tamanho do buffer de atributos.
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 2, 0, &mut tamanho) };
        buffer.resize(tamanho, 0);
        lista = buffer.as_mut_ptr().cast::<c_void>() as LPPROC_THREAD_ATTRIBUTE_LIST;
        // SAFETY: `buffer` tem o tamanho pedido e vive até DeleteProcThreadAttributeList.
        unsafe {
            if InitializeProcThreadAttributeList(lista, 2, 0, &mut tamanho) == 0 {
                return Err(erro("InitializeProcThreadAttributeList"));
            }
            let ok = UpdateProcThreadAttribute(
                lista,
                0,
                ATRIBUTO_CAPACIDADES,
                (caps as *mut SECURITY_CAPABILITIES).cast::<c_void>(),
                mem::size_of::<SECURITY_CAPABILITIES>(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            let ok2 = UpdateProcThreadAttribute(
                lista,
                0,
                ATRIBUTO_HANDLES,
                herdar.as_ptr().cast::<c_void>(),
                herdar.len() * mem::size_of::<HANDLE>(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            if ok == 0 || ok2 == 0 {
                DeleteProcThreadAttributeList(lista);
                return Err(erro("UpdateProcThreadAttribute"));
            }
        }
        info.StartupInfo.cb = mem::size_of::<STARTUPINFOEXW>() as u32;
        info.lpAttributeList = lista;
        flags |= EXTENDED_STARTUPINFO_PRESENT;
    }

    // SAFETY: estrutura de dados C, preenchida pelo CreateProcessW.
    let mut pi: PROCESS_INFORMATION = unsafe { mem::zeroed() };
    let cwd = l.cwd.as_ref().map_or(ptr::null(), |c| c.as_ptr());
    // Many loaders starting at once can find the freshly written copy of the executable still
    // locked or not yet visible: a few retries cover it.
    let mut criado = 0;
    for attempt in 0..6 {
        let mut linha = l.linha.clone();
        // SAFETY: `linha` and `ambiente` are NUL-terminated UTF-16 blocks; `info` and `pi` are valid.
        criado = unsafe {
            CreateProcessW(
                ptr::null(),
                linha.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                1,
                flags,
                l.ambiente.as_ptr().cast::<c_void>(),
                cwd,
                &info.StartupInfo,
                &mut pi,
            )
        };
        // SAFETY: reads the thread's last error.
        let code = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        if criado != 0 || attempt == 5 || ![2, 3, 5, 32].contains(&code) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if !lista.is_null() {
        // SAFETY: a lista foi inicializada acima e não é mais usada depois desta linha.
        unsafe { DeleteProcThreadAttributeList(lista) };
    }
    if criado == 0 {
        return Err(erro("CreateProcessW"));
    }

    // SAFETY: o filho está suspenso; entra no Job antes de rodar e só então é retomado.
    unsafe {
        if AssignProcessToJobObject(job, pi.hProcess) == 0 {
            let e = erro("AssignProcessToJobObject");
            CloseHandle(pi.hProcess);
            CloseHandle(pi.hThread);
            return Err(e);
        }
    }
    if let Some((broker, req_r, rep_w)) = l.broker {
        // O broker só entrega handles a processos do Job, e o Job só existe aqui.
        broker.com_job(job);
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
        let mut codigo = 1u32;
        GetExitCodeProcess(pi.hProcess, &mut codigo);
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        Ok(codigo)
    }
}

/// Capacidades de rede do AppContainer (nomes da plataforma), as que o Docker dá por padrão.
/// SE_GROUP_ENABLED.
const SE_GROUP_ENABLED: u32 = 4;
const CAPACIDADES_DE_REDE: [&str; 3] = [
    "internetClient",
    "internetClientServer",
    "privateNetworkClientServer",
];

/// Variável com o modo de rede pedido (`bridge`, `none`, `internal`, `host`).
pub const VAR_REDE: &str = "ELFO_REDE";

pub fn nome_da_rede(r: crate::compose::Rede) -> &'static str {
    use crate::compose::Rede;
    match r {
        Rede::Bridge => "bridge",
        Rede::Nenhuma => "none",
        Rede::Interna => "internal",
        Rede::Host => "host",
    }
}

/// `none`: nenhuma capacidade, o convidado só alcança a si mesmo. `internal`: só a rede privada,
/// sem a internet. Nos demais, a rede padrão do Docker.
fn capacidades_da_rede() -> &'static [&'static str] {
    match env::var(VAR_REDE).as_deref() {
        Ok("none") => &[],
        Ok("internal") => &["privateNetworkClientServer"],
        _ => &CAPACIDADES_DE_REDE,
    }
}

#[link(name = "kernelbase", kind = "raw-dylib")]
unsafe extern "system" {
    fn DeriveCapabilitySidsFromName(
        nome: *const u16,
        grupos: *mut *mut PSID,
        n_grupos: *mut u32,
        sids: *mut *mut PSID,
        n_sids: *mut u32,
    ) -> i32;
}

/// SID da capacidade `nome`. A memória fica alocada até o fim do processo (o pai só lança um).
fn capacidade(nome: &str) -> Option<PSID> {
    let n = utf16(nome);
    let (mut grupos, mut n_grupos, mut sids, mut n_sids) =
        (ptr::null_mut(), 0u32, ptr::null_mut(), 0u32);
    // SAFETY: nome UTF-16 terminado em NUL; as saídas são alocadas pela API.
    let ok = unsafe {
        DeriveCapabilitySidsFromName(
            n.as_ptr(),
            &mut grupos,
            &mut n_grupos,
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
fn handle_herdavel(which: u32) -> HANDLE {
    // SAFETY: GetStdHandle não tem pré-condições além do identificador.
    let h = unsafe { GetStdHandle(which) };
    if !h.is_null() && h != usize::MAX as HANDLE {
        // SAFETY: `h` é um handle deste processo.
        unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
    }
    h
}

/// Seção só de leitura sobre um arquivo (a imagem): o filho a mapeia sem abrir o arquivo.
fn secao_do_arquivo(arq: &File, tam: usize) -> Result<HANDLE, String> {
    if tam == 0 {
        return Err("sandbox: imagem vazia".to_string());
    }
    // SAFETY: handle de arquivo válido; sem nome nem atributos.
    let h = unsafe {
        CreateFileMappingW(
            arq.as_raw_handle() as HANDLE,
            ptr::null(),
            PAGE_READONLY,
            0,
            0,
            ptr::null(),
        )
    };
    if h.is_null() {
        return Err(erro("CreateFileMappingW"));
    }
    Ok(h)
}

/// Seção anônima com uma cópia de `dados`.
fn secao_com(dados: &[u8]) -> Result<HANDLE, String> {
    let n = dados.len().max(1);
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
        return Err(erro("CreateFileMappingW"));
    }
    // SAFETY: a vista tem `n` bytes; é desmapeada logo depois da cópia.
    unsafe {
        let v = MapViewOfFile(h, FILE_MAP_WRITE, 0, 0, n);
        if v.Value.is_null() {
            CloseHandle(h);
            return Err(erro("MapViewOfFile"));
        }
        ptr::copy_nonoverlapping(dados.as_ptr(), v.Value.cast::<u8>(), dados.len());
        UnmapViewOfFile(v);
    }
    Ok(h)
}

fn mapeia(h: usize, tam: usize) -> Result<&'static [u8], String> {
    // SAFETY: handle de seção herdado do pai; a vista dura até o fim do processo.
    unsafe {
        let v = MapViewOfFile(h as HANDLE, FILE_MAP_READ, 0, 0, 0);
        if v.Value.is_null() {
            return Err(erro("MapViewOfFile"));
        }
        Ok(std::slice::from_raw_parts(v.Value.cast::<u8>(), tam))
    }
}

/// No filho do AppContainer: liga o acesso ao disco pelo broker e entrega a imagem e a linha de
/// comando que o pai preparou. `None` se este processo não foi lançado assim.
pub fn inicia_filho_ac() -> Result<Option<(Entrada, &'static [u8])>, String> {
    let (Ok(canal), Ok(pacote)) = (env::var(VAR_CANAL), env::var(VAR_PACOTE)) else {
        return Ok(None);
    };
    let hex = |s: &str| usize::from_str_radix(s, 16).map_err(|e| format!("sandbox: {e}"));
    let c: Vec<&str> = canal.splitn(3, ',').collect();
    let p: Vec<&str> = pacote.split(',').collect();
    let [req, rep, pasta] = c[..] else {
        return Err("sandbox: canal mal formado".to_string());
    };
    let [h_img, t_img, h_pac, t_pac] = p[..] else {
        return Err("sandbox: pacote mal formado".to_string());
    };
    hostfs::liga_remoto(hex(req)?, hex(rep)?, PathBuf::from(pasta));
    let bytes_img = mapeia(hex(h_img)?, hex(t_img)?)?;
    let json = mapeia(hex(h_pac)?, hex(t_pac)?)?;
    let e = Entrada::de_json(&String::from_utf8_lossy(json))?;
    Ok(Some((e, bytes_img)))
}

/// SID do perfil AppContainer do convidado; cria o perfil na primeira vez.
fn perfil_appcontainer() -> Result<PSID, String> {
    // Creating the profile from several loaders at once can fail with E_UNEXPECTED: try again.
    let mut last = Err(String::new());
    for _ in 0..6 {
        last = criar_perfil();
        if last.is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    last
}

fn criar_perfil() -> Result<PSID, String> {
    let nome = utf16(NOME_PERFIL);
    let mut sid: PSID = ptr::null_mut();
    // SAFETY: nome é UTF-16 terminado em NUL; sid recebe um SID alocado pela API.
    let hr = unsafe {
        CreateAppContainerProfile(
            nome.as_ptr(),
            nome.as_ptr(),
            nome.as_ptr(),
            ptr::null(),
            0,
            &mut sid,
        )
    };
    if hr == HRESULT_JA_EXISTE {
        // SAFETY: mesmos requisitos da chamada acima.
        let hr2 = unsafe { DeriveAppContainerSidFromAppContainerName(nome.as_ptr(), &mut sid) };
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
fn pasta_do_perfil(sid: PSID) -> Result<PathBuf, String> {
    let mut texto: *mut u16 = ptr::null_mut();
    // SAFETY: sid válido; a cadeia alocada pela API é liberada abaixo.
    if unsafe { ConvertSidToStringSidW(sid, &mut texto) } == 0 || texto.is_null() {
        return Err(erro("ConvertSidToStringSidW"));
    }
    let mut pasta: *mut u16 = ptr::null_mut();
    // SAFETY: `texto` é o SID em texto; `pasta` recebe uma cadeia alocada pela API.
    let hr = unsafe { GetAppContainerFolderPath(texto, &mut pasta) };
    // SAFETY: `texto` foi alocado por ConvertSidToStringSidW.
    unsafe { LocalFree(texto.cast()) };
    if hr != 0 || pasta.is_null() {
        return Err(format!("sandbox: pasta do perfil (HRESULT {hr:#x})"));
    }
    // SAFETY: cadeia UTF-16 terminada em NUL, alocada por CoTaskMemAlloc (liberada abaixo).
    let s = unsafe {
        let n = (0..).take_while(|&i| *pasta.add(i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(pasta, n));
        windows_sys::Win32::System::Com::CoTaskMemFree(pasta.cast());
        s
    };
    Ok(PathBuf::from(s))
}

/// Cópia do executável na pasta do perfil, onde o AppContainer pode executá-lo. O nome leva o
/// tamanho e a data: um loader novo gera outra cópia, e o que já estava em uso não é tocado.
fn copia_do_exe(pasta: &Path) -> Result<PathBuf, String> {
    let exe = env::current_exe().map_err(|e| format!("sandbox: exe atual: {e}"))?;
    let meta = std::fs::metadata(&exe).map_err(|e| format!("sandbox: {}: {e}", exe.display()))?;
    let data = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let destino = pasta.join(format!("elfo-{}-{data:x}.exe", meta.len()));
    if destino.is_file() {
        return Ok(destino);
    }
    let tmp = pasta.join(format!("elfo-{}.tmp", std::process::id()));
    std::fs::copy(&exe, &tmp).map_err(|e| format!("sandbox: copiar o loader: {e}"))?;
    // Outro loader pode ter chegado antes: a cópia dele vale igual.
    if std::fs::rename(&tmp, &destino).is_err() {
        let _ = std::fs::remove_file(&tmp);
        if !destino.is_file() {
            return Err("sandbox: nao consegui criar a copia do loader".to_string());
        }
    }
    Ok(destino)
}

/// Linha de comando: o próprio exe e os argumentos, com as aspas do Windows.
fn linha_de_comando(exe: &Path, args: &[OsString]) -> Vec<u16> {
    let mut s: Vec<u16> = Vec::new();
    aspas(exe.as_os_str(), &mut s);
    for a in args {
        s.push(u16::from(b' '));
        aspas(a, &mut s);
    }
    s.push(0);
    s
}

/// Acrescenta `arg` entre aspas, escapando aspas e barras invertidas antes delas (regra do CRT).
fn aspas(arg: &OsStr, out: &mut Vec<u16>) {
    out.push(u16::from(b'"'));
    let mut barras = 0usize;
    for c in arg.encode_wide() {
        if c == u16::from(b'\\') {
            barras += 1;
            continue;
        }
        if c == u16::from(b'"') {
            out.extend(std::iter::repeat_n(u16::from(b'\\'), barras * 2 + 1));
        } else {
            out.extend(std::iter::repeat_n(u16::from(b'\\'), barras));
        }
        barras = 0;
        out.push(c);
    }
    out.extend(std::iter::repeat_n(u16::from(b'\\'), barras * 2));
    out.push(u16::from(b'"'));
}

/// Bloco de ambiente do filho: o do pai (menos o que `extra` troca) mais `ELFO_SANDBOX_CHILD=1`,
/// terminado por NUL duplo.
fn bloco_de_ambiente(extra: &[(String, String)]) -> Vec<u16> {
    let mut bloco: Vec<u16> = Vec::new();
    for (k, v) in env::vars_os() {
        if extra
            .iter()
            .any(|(x, _)| k.to_string_lossy().eq_ignore_ascii_case(x))
        {
            continue;
        }
        bloco.extend(k.encode_wide());
        bloco.push(u16::from(b'='));
        bloco.extend(v.encode_wide());
        bloco.push(0);
    }
    for (k, v) in extra {
        bloco.extend(format!("{k}={v}").encode_utf16());
        bloco.push(0);
    }
    bloco.extend(format!("{VAR_CHILD}=1").encode_utf16());
    bloco.push(0);
    bloco.push(0);
    bloco
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn erro(onde: &str) -> String {
    // SAFETY: GetLastError só lê o estado da thread.
    let code = unsafe { GetLastError() };
    format!("sandbox: {onde} falhou (erro {code})")
}
