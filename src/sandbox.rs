//! Modo sandbox (degrau 5), ativado por `ELFO_SANDBOX`:
//! - `ELFO_SANDBOX=1`: o loader se relança como filho dentro de um Job Object com limite de
//!   memória e de um processo. Não altera ACL de nada.
//! - `ELFO_SANDBOX=appcontainer`: além do Job, o filho roda num AppContainer sem capacidades.
//!   Para ele ler a raiz do convidado, a pasta precisa de ACE para o SID do perfil; o loader
//!   imprime o SID e o `icacls` que concede o acesso, e não altera ACL sozinho.
//!
//! O filho é marcado por `ELFO_SANDBOX_CHILD=1` e executa o convidado normalmente.

use std::ffi::{OsStr, OsString, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::{env, mem, ptr};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, HANDLE, HANDLE_FLAG_INHERIT, LocalFree, SetHandleInformation,
};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::{FreeSid, PSID, SECURITY_CAPABILITIES};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, ResumeThread, STARTF_USESTDHANDLES,
    STARTUPINFOEXW, STARTUPINFOW, UpdateProcThreadAttribute, WaitForSingleObject,
};

/// Variável que liga o modo sandbox no pai.
pub const VAR_SANDBOX: &str = "ELFO_SANDBOX";
/// Variável que marca o filho já dentro do sandbox.
pub const VAR_CHILD: &str = "ELFO_SANDBOX_CHILD";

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
/// HRESULT de ERROR_ALREADY_EXISTS: o perfil já foi criado em outra execução.
const HRESULT_JA_EXISTE: i32 = 0x8007_00B7_u32 as i32;

/// Verdadeiro quando o processo atual deve se relançar dentro do sandbox.
pub fn pedido() -> bool {
    env::var_os(VAR_SANDBOX).is_some() && env::var_os(VAR_CHILD).is_none()
}

/// Relança o loader como filho e devolve o código de saída dele.
pub fn executar_filho() -> Result<u32, String> {
    let exe = env::current_exe().map_err(|e| format!("sandbox: exe atual: {e}"))?;
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let linha = linha_de_comando(&exe, &args);
    let ambiente = bloco_de_ambiente();

    let appcontainer = env::var(VAR_SANDBOX).is_ok_and(|v| v == "appcontainer");
    let sid = if appcontainer {
        let sid = perfil_appcontainer()?;
        mostrar_como_conceder(sid, &args);
        Some(sid)
    } else {
        None
    };
    let resultado = criar_e_esperar(&linha, &ambiente, sid);
    if let Some(sid) = sid {
        // SAFETY: `sid` veio de CreateAppContainerProfile/DeriveAppContainerSidFromAppContainerName.
        unsafe { FreeSid(sid) };
    }
    resultado
}

fn criar_e_esperar(linha: &[u16], ambiente: &[u16], sid: Option<PSID>) -> Result<u32, String> {
    // SAFETY: CreateJobObjectW sem atributos cria um Job anônimo.
    let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
    if job.is_null() {
        return Err(erro("CreateJobObjectW"));
    }
    let resultado = criar_no_job(job, linha, ambiente, sid);
    // SAFETY: `job` é o handle criado acima. Com KILL_ON_JOB_CLOSE, fechar mata o que sobrou.
    unsafe { CloseHandle(job) };
    resultado
}

fn criar_no_job(
    job: HANDLE,
    linha: &[u16],
    ambiente: &[u16],
    sid: Option<PSID>,
) -> Result<u32, String> {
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

    let mut info: STARTUPINFOEXW = unsafe { mem::zeroed() };
    info.StartupInfo.cb = mem::size_of::<STARTUPINFOW>() as u32;
    info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    info.StartupInfo.hStdInput = handle_herdavel(STD_INPUT_HANDLE);
    info.StartupInfo.hStdOutput = handle_herdavel(STD_OUTPUT_HANDLE);
    info.StartupInfo.hStdError = handle_herdavel(STD_ERROR_HANDLE);
    let mut flags = CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT;

    // Lista de atributos só existe com AppContainer; sem ele o filho é um processo comum no Job.
    let mut caps = sid.map(|sid| SECURITY_CAPABILITIES {
        AppContainerSid: sid,
        Capabilities: ptr::null_mut(),
        CapabilityCount: 0,
        Reserved: 0,
    });
    let mut buffer: Vec<u8> = Vec::new();
    let mut lista: LPPROC_THREAD_ATTRIBUTE_LIST = ptr::null_mut();
    if let Some(caps) = caps.as_mut() {
        let mut tamanho = 0usize;
        // SAFETY: a primeira chamada só consulta o tamanho do buffer de atributos.
        unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut tamanho) };
        buffer.resize(tamanho, 0);
        lista = buffer.as_mut_ptr().cast::<c_void>() as LPPROC_THREAD_ATTRIBUTE_LIST;
        // SAFETY: `buffer` tem o tamanho pedido e vive até DeleteProcThreadAttributeList.
        unsafe {
            if InitializeProcThreadAttributeList(lista, 1, 0, &mut tamanho) == 0 {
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
            if ok == 0 {
                DeleteProcThreadAttributeList(lista);
                return Err(erro("UpdateProcThreadAttribute"));
            }
        }
        info.StartupInfo.cb = mem::size_of::<STARTUPINFOEXW>() as u32;
        info.lpAttributeList = lista;
        flags |= EXTENDED_STARTUPINFO_PRESENT;
    }

    let mut linha = linha.to_vec();
    let mut pi: PROCESS_INFORMATION = unsafe { mem::zeroed() };
    // SAFETY: `linha` e `ambiente` são blocos UTF-16 terminados em NUL; `info` e `pi` são válidos.
    let criado = unsafe {
        CreateProcessW(
            ptr::null(),
            linha.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            flags,
            ambiente.as_ptr().cast::<c_void>(),
            ptr::null(),
            &info.StartupInfo,
            &mut pi,
        )
    };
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
        ResumeThread(pi.hThread);
        WaitForSingleObject(pi.hProcess, INFINITE);
        let mut codigo = 1u32;
        GetExitCodeProcess(pi.hProcess, &mut codigo);
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        Ok(codigo)
    }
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

/// SID do perfil AppContainer do convidado; cria o perfil na primeira vez.
fn perfil_appcontainer() -> Result<PSID, String> {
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

/// Imprime o SID do perfil e o comando que concede a ele acesso à raiz do convidado.
fn mostrar_como_conceder(sid: PSID, args: &[OsString]) {
    let mut texto: *mut u16 = ptr::null_mut();
    // SAFETY: sid é válido; a string alocada pela API é liberada logo abaixo.
    if unsafe { ConvertSidToStringSidW(sid, &mut texto) } == 0 || texto.is_null() {
        return;
    }
    let len = (0..).take_while(|&i| unsafe { *texto.add(i) } != 0).count();
    // SAFETY: `texto` aponta para `len` unidades UTF-16 válidas antes do NUL.
    let s = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(texto, len) });
    // SAFETY: `texto` foi alocado por ConvertSidToStringSidW.
    unsafe { LocalFree(texto.cast()) };

    let programa = args.first().map(Path::new);
    let raiz: PathBuf = env::var_os("ELFO_ROOT")
        .map(PathBuf::from)
        .or_else(|| programa.and_then(Path::parent).map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    eprintln!(
        "[loader] sandbox: AppContainer {s}. Para ele ler a raiz, conceda com: icacls \"{}\" /grant *{s}:(OI)(CI)RX",
        raiz.display()
    );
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

/// Bloco de ambiente do filho: o do pai mais `ELFO_SANDBOX_CHILD=1`, terminado por NUL duplo.
fn bloco_de_ambiente() -> Vec<u16> {
    let mut bloco: Vec<u16> = Vec::new();
    for (k, v) in env::vars_os() {
        bloco.extend(k.encode_wide());
        bloco.push(u16::from(b'='));
        bloco.extend(v.encode_wide());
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
