//! Protótipo (não faz parte do loader): o que funciona dentro de um AppContainer e quanto custa
//! falar com um broker fora dele. O pai (sem sandbox) cria o que o filho vai usar e o lança no
//! AppContainer `elfo.proto`; o filho tenta, imprime `ok`/`NEGADO` por teste e mede a fila.
//!
//! `cargo run --release --example ac_proto [without-network|network]`

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Instant;
use std::{env, mem, ptr};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::{
    PSID, SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES,
};
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::*;

const NAME: &str = "elfo.proto";
const ATTR_CAPABILITIES: usize = 0x0002_0009;
const ATTR_INHERIT: usize = 0x0002_0002;
const SIZE_SECTION: usize = 1 << 20;

fn w(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s).encode_wide().chain([0]).collect()
}

fn hex(h: HANDLE) -> String {
    format!("{:x}", h as usize)
}

fn from_hex(s: &str) -> HANDLE {
    usize::from_str_radix(s, 16).unwrap() as HANDLE
}

fn inheritable() -> SECURITY_ATTRIBUTES {
    SECURITY_ATTRIBUTES {
        nLength: mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: ptr::null_mut(),
        bInheritHandle: 1,
    }
}

fn main() {
    match env::var("AC_PAPEL").as_deref() {
        Ok("filho") => child(),
        Ok("neto") => std::process::exit(7),
        _ => parent(),
    }
}

// ───────────────────────────── pai (broker) ─────────────────────────────

/// Pasta de dados do próprio perfil: o AppContainer tem acesso total a ela sem ACL nenhuma.
fn profile_folder() -> std::path::PathBuf {
    use windows_sys::Win32::Security::Isolation::GetAppContainerFolderPath;
    let sid = profile();
    let mut s: *mut u16 = ptr::null_mut();
    let mut txt: *mut u16 = ptr::null_mut();
    // SAFETY: sid válido; as saídas são cadeias alocadas pela API.
    unsafe {
        windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW(sid, &mut txt);
        let hr = GetAppContainerFolderPath(txt, &mut s);
        assert_eq!(hr, 0, "GetAppContainerFolderPath {hr:#x}");
        let n = (0..).take_while(|&i| *s.add(i) != 0).count();
        std::path::PathBuf::from(String::from_utf16_lossy(std::slice::from_raw_parts(s, n)))
    }
}

fn profile() -> PSID {
    let name = w(NAME);
    let mut sid: PSID = ptr::null_mut();
    // SAFETY: nome UTF-16 com NUL; sid é saída.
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
    if hr != 0 {
        // SAFETY: idem.
        let hr2 = unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) };
        assert_eq!(hr2, 0, "perfil: {hr:#x} / {hr2:#x}");
    }
    sid
}

fn parent() {
    let with_network = env::args().nth(1).as_deref() == Some("rede");
    let dir = env::temp_dir().join("ac_proto");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("segredo.txt"), "0123456789").unwrap();
    let file_w = w(dir.join("segredo.txt").to_str().unwrap());
    let dir_w = w(dir.to_str().unwrap());
    let sa = inheritable();
    // SAFETY: caminhos UTF-16 válidos; `sa` vive durante as chamadas.
    let (file, folder, section, ev_req, ev_rep) = unsafe {
        (
            CreateFileW(
                file_w.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &sa,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            ),
            CreateFileW(
                dir_w.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &sa,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                ptr::null_mut(),
            ),
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                &sa,
                PAGE_READWRITE,
                0,
                SIZE_SECTION as u32,
                ptr::null(),
            ),
            CreateEventW(&sa, 0, 0, ptr::null()),
            CreateEventW(&sa, 0, 0, ptr::null()),
        )
    };
    assert!(file != INVALID_HANDLE_VALUE && folder != INVALID_HANDLE_VALUE && !section.is_null());
    // SAFETY: seção válida.
    let seen = unsafe { MapViewOfFile(section, FILE_MAP_ALL_ACCESS, 0, 0, SIZE_SECTION) };
    assert!(!seen.Value.is_null());
    let base = seen.Value as usize;
    let (rq, rp) = (ev_req as usize, ev_rep as usize);

    // Servidor da fila: atende o filho enquanto ele mede.
    let server = std::thread::spawn(move || server(base, rq, rp));

    let sid = profile();
    let mut caps_sid: PSID = ptr::null_mut();
    let mut caps = [SID_AND_ATTRIBUTES {
        Sid: ptr::null_mut(),
        Attributes: 4,
    }];
    if with_network {
        // internetClient, internetClientServer e privateNetworkClientServer.
        let t = w("S-1-15-3-1");
        // SAFETY: string de SID válida; saída em `caps_sid`.
        assert!(unsafe { ConvertStringSidToSidW(t.as_ptr(), &mut caps_sid) } != 0);
        caps[0].Sid = caps_sid;
    }
    let seg = SECURITY_CAPABILITIES {
        AppContainerSid: sid,
        Capabilities: if with_network {
            caps.as_mut_ptr()
        } else {
            ptr::null_mut()
        },
        CapabilityCount: u32::from(with_network),
        Reserved: 0,
    };

    // SAFETY: handles padrão do pai.
    let (so, se) = unsafe {
        (
            GetStdHandle(STD_OUTPUT_HANDLE),
            GetStdHandle(STD_ERROR_HANDLE),
        )
    };
    let list_h = [file, folder, section, ev_req, ev_rep, so, se];
    for h in [so, se] {
        // SAFETY: handle do próprio processo.
        unsafe { SetHandleInformation(h, 1, 1) };
    }
    let mut size = 0usize;
    // SAFETY: consulta de tamanho.
    unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 2, 0, &mut size) };
    let mut buf = vec![0u8; size];
    let list = buf.as_mut_ptr().cast::<c_void>();
    // SAFETY: buffer do tamanho pedido; seg e lista_h vivem até o CreateProcess.
    unsafe {
        assert!(InitializeProcThreadAttributeList(list, 2, 0, &mut size) != 0);
        assert!(
            UpdateProcThreadAttribute(
                list,
                0,
                ATTR_CAPABILITIES,
                (&seg as *const SECURITY_CAPABILITIES).cast(),
                mem::size_of::<SECURITY_CAPABILITIES>(),
                ptr::null_mut(),
                ptr::null_mut()
            ) != 0
        );
        assert!(
            UpdateProcThreadAttribute(
                list,
                0,
                ATTR_INHERIT,
                list_h.as_ptr().cast(),
                mem::size_of_val(&list_h),
                ptr::null_mut(),
                ptr::null_mut()
            ) != 0
        );
    }
    // Ambiente: o do pai mais o papel e os valores dos handles.
    let mut amb: Vec<u16> = Vec::new();
    for (k, v) in env::vars() {
        amb.extend(format!("{k}={v}").encode_utf16());
        amb.push(0);
    }
    let extra = format!(
        "AC_PAPEL=filho\0AC_H={},{},{},{},{}\0AC_DIR={}\0",
        hex(file),
        hex(folder),
        hex(section),
        hex(ev_req),
        hex(ev_rep),
        dir.display()
    );
    amb.extend(extra.encode_utf16());
    amb.push(0);
    let exe = profile_folder().join("proto.exe");
    std::fs::copy(env::current_exe().unwrap(), &exe).unwrap();
    let mut line = w(&format!("\"{}\"", exe.display()));
    // SAFETY: estruturas zeradas e preenchidas; blocos UTF-16 válidos.
    unsafe {
        let mut si: STARTUPINFOEXW = mem::zeroed();
        si.StartupInfo.cb = mem::size_of::<STARTUPINFOEXW>() as u32;
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdOutput = so;
        si.StartupInfo.hStdError = se;
        si.lpAttributeList = list;
        let mut pi: PROCESS_INFORMATION = mem::zeroed();
        let ok = CreateProcessW(
            ptr::null(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            amb.as_ptr().cast(),
            ptr::null(),
            &si.StartupInfo,
            &mut pi,
        );
        assert!(ok != 0, "CreateProcessW: {}", GetLastError());
        WaitForSingleObject(pi.hProcess, INFINITE);
        let mut code = 0;
        GetExitCodeProcess(pi.hProcess, &mut code);
        println!("[pai] filho saiu com {code}");
    }
    // O arquivo mudou pelo filho?
    let after = std::fs::read_to_string(dir.join("segredo.txt")).unwrap();
    println!("[pai] segredo.txt agora: {after:?}");
    // SAFETY: base da fila.
    unsafe { (*(base as *const AtomicU32).add(50)).store(2, Ordering::SeqCst) };
    // SAFETY: evento válido.
    unsafe { SetEvent(ev_req) };
    server.join().unwrap();
}

/// Layout da seção: u64 em 0 (pedido), 64 (resposta); u32 em 200 (modo: 0 espera ativa,
/// 1 evento, 2 parar); dados a partir de 256.
fn server(base: usize, ev_req: usize, ev_rep: usize) {
    // SAFETY: a seção tem 1 MiB e fica mapeada até o fim do processo.
    let (req, rep, mode) = unsafe {
        (
            &*(base as *const AtomicU64),
            &*((base + 64) as *const AtomicU64),
            &*((base + 200) as *const AtomicU32),
        )
    };
    let mut last = 0;
    loop {
        match mode.load(Ordering::Acquire) {
            2 => return,
            0 => {
                let v = req.load(Ordering::Acquire);
                if v != last {
                    last = v;
                    rep.store(v, Ordering::Release);
                } else {
                    std::hint::spin_loop();
                }
            }
            _ => {
                // SAFETY: eventos herdáveis criados no pai.
                unsafe {
                    if WaitForSingleObject(ev_req as HANDLE, 1) == 0 {
                        let v = req.load(Ordering::Acquire);
                        last = v;
                        rep.store(v, Ordering::Release);
                        SetEvent(ev_rep as HANDLE);
                    }
                }
            }
        }
    }
}

// ───────────────────────────── filho (AppContainer) ─────────────────────────────

fn ok(name: &str, good: bool, detail: impl std::fmt::Display) {
    println!(
        "[filho] {:<44} {} {detail}",
        name,
        if good { "ok    " } else { "FALHOU" }
    );
}

fn child() {
    let hs: Vec<HANDLE> = env::var("AC_H").unwrap().split(',').map(from_hex).collect();
    let (file, folder, section, ev_req, ev_rep) = (hs[0], hs[1], hs[2], hs[3], hs[4]);
    let dir = env::var("AC_DIR").unwrap();

    // T1: por caminho, o filho não pode abrir o arquivo do host.
    let r = std::fs::read(format!("{dir}\\segredo.txt"));
    ok(
        "abrir arquivo do host por caminho (esperado: negado)",
        r.is_err(),
        format!("{:?}", r.err().map(|e| e.kind())),
    );

    // T2: handle herdado funciona para ler e gravar, com ponteiro e tudo.
    let mut b = [0u8; 4];
    let mut n = 0u32;
    // SAFETY: handle herdado válido; buffers locais.
    let read = unsafe { ReadFile(file, b.as_mut_ptr().cast(), 4, &mut n, ptr::null_mut()) };
    ok(
        "ReadFile no handle herdado",
        read != 0 && &b == b"0123",
        format!("{b:?}"),
    );
    // SAFETY: idem.
    let esc = unsafe { WriteFile(file, b"XY".as_ptr().cast(), 2, &mut n, ptr::null_mut()) };
    ok("WriteFile no handle herdado", esc != 0 && n == 2, "");
    let t = Instant::now();
    let mut cycles = 0u32;
    for _ in 0..20000 {
        // SAFETY: idem.
        unsafe {
            SetFilePointer(file, 0, ptr::null_mut(), 0);
            ReadFile(file, b.as_mut_ptr().cast(), 4, &mut n, ptr::null_mut());
        }
        cycles += 1;
    }
    println!(
        "[filho]   pread de 4 B no handle herdado: {:.2} us",
        t.elapsed().as_secs_f64() * 1e6 / f64::from(cycles)
    );

    // T3: criar arquivo novo relativo à pasta herdada (esperado: negado, o token não muda).
    let new = std::fs::File::create(format!("{dir}\\novo.txt"));
    ok(
        "criar arquivo na pasta do host (esperado: negado)",
        new.is_err(),
        "",
    );
    let rel = nt_create_relative(folder, "novo2.txt");
    ok(
        "NtCreateFile relativo à pasta herdada",
        true,
        format!("status {rel:#x} (0 = criou, c0000022 = negado)"),
    );

    // T4: seção herdada e seção nova, compartilhada com um neto.
    // SAFETY: seção herdada.
    let v = unsafe { MapViewOfFile(section, FILE_MAP_ALL_ACCESS, 0, 0, SIZE_SECTION) };
    ok("mapear a seção herdada do pai", !v.Value.is_null(), "");
    // SAFETY: seção anônima nova.
    let own = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            ptr::null(),
            PAGE_READWRITE,
            0,
            4096,
            ptr::null(),
        )
    };
    ok("criar seção anônima própria", !own.is_null(), "");

    // T5: processo filho dentro do AppContainer (CreateProcess), em três lugares diferentes.
    let exe = env::current_exe().unwrap();
    for (label, line, expected) in [
        (
            "executavel do sistema (System32)",
            r"C:\Windows\System32\cmd.exe /c exit 7".to_string(),
            7,
        ),
        (
            "o proprio exe, na pasta do projeto",
            format!("\"{}\"", exe.display()),
            7,
        ),
    ] {
        let mut l = w(&line);
        let amb: Vec<u16> = "AC_PAPEL=neto\0\0".encode_utf16().collect();
        // SAFETY: estruturas zeradas e preenchidas.
        let code = unsafe {
            let mut si: STARTUPINFOW = mem::zeroed();
            si.cb = mem::size_of::<STARTUPINFOW>() as u32;
            let mut pi: PROCESS_INFORMATION = mem::zeroed();
            let c = CreateProcessW(
                ptr::null(),
                l.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                CREATE_UNICODE_ENVIRONMENT,
                amb.as_ptr().cast(),
                ptr::null(),
                &si,
                &mut pi,
            );
            if c == 0 {
                9999 + GetLastError()
            } else {
                WaitForSingleObject(pi.hProcess, INFINITE);
                let mut x = 0;
                GetExitCodeProcess(pi.hProcess, &mut x);
                x
            }
        };
        ok(
            &format!("CreateProcess: {label}"),
            code == expected,
            format!("codigo {code}"),
        );
    }
    let clone = clone_process();
    ok(
        "RtlCloneUserProcess (o fork do Elfo)",
        clone == 0,
        format!("{clone}"),
    );

    // T6: pipe anônimo.
    let (mut l, mut e) = (ptr::null_mut(), ptr::null_mut());
    // SAFETY: saídas locais.
    let p = unsafe { CreatePipe(&mut l, &mut e, ptr::null(), 0) };
    let mut ok_pipe = p != 0;
    if ok_pipe {
        let mut c = [0u8; 4];
        // SAFETY: handles do pipe.
        unsafe {
            WriteFile(e, b"ping".as_ptr().cast(), 4, &mut n, ptr::null_mut());
            ReadFile(l, c.as_mut_ptr().cast(), 4, &mut n, ptr::null_mut());
        }
        ok_pipe = &c == b"ping";
    }
    ok("pipe anônimo", ok_pipe, "");

    // T7: soquetes.
    network();

    // T8: fila com o pai.
    // SAFETY: seção mapeada acima, 1 MiB.
    let base = v.Value as usize;
    // SAFETY: idem.
    let (req, rep, mode) = unsafe {
        (
            &*(base as *const AtomicU64),
            &*((base + 64) as *const AtomicU64),
            &*((base + 200) as *const AtomicU32),
        )
    };
    let turns = 200_000u64;
    mode.store(0, Ordering::Release);
    let t = Instant::now();
    for i in 1..=turns {
        req.store(i, Ordering::Release);
        while rep.load(Ordering::Acquire) != i {
            std::hint::spin_loop();
        }
    }
    println!(
        "[filho] fila em memória, espera ativa:  {:.2} us por ida e volta",
        t.elapsed().as_secs_f64() * 1e6 / turns as f64
    );
    mode.store(1, Ordering::Release);
    std::thread::sleep(std::time::Duration::from_millis(5));
    let turns = 20_000u64;
    let t = Instant::now();
    for i in 1..=turns {
        req.store(1_000_000 + i, Ordering::Release);
        // SAFETY: eventos herdados.
        unsafe {
            SetEvent(ev_req);
            WaitForSingleObject(ev_rep, INFINITE);
        }
    }
    println!(
        "[filho] fila em memória, com eventos:   {:.2} us por ida e volta",
        t.elapsed().as_secs_f64() * 1e6 / turns as f64
    );
    mode.store(0, Ordering::Release);
}

fn network() {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    let l = TcpListener::bind("127.0.0.1:0");
    match l {
        Err(e) => ok("bind TCP em 127.0.0.1", false, e),
        Ok(l) => {
            let port = l.local_addr().unwrap().port();
            let t = std::thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                let mut b = [0u8; 4];
                s.read_exact(&mut b).unwrap();
                s.write_all(&b).unwrap();
            });
            match TcpStream::connect(("127.0.0.1", port)) {
                Err(e) => ok("connect TCP loopback", false, e),
                Ok(mut s) => {
                    s.write_all(b"pong").unwrap();
                    let mut b = [0u8; 4];
                    let r = s.read_exact(&mut b);
                    ok("TCP loopback ida e volta", r.is_ok() && &b == b"pong", "");
                }
            }
            let _ = t.join();
        }
    }
}

fn clone_process() -> i32 {
    #[repr(C)]
    struct Info {
        len: u32,
        process: HANDLE,
        thread: HANDLE,
        pid: usize,
        tid: usize,
        image: [u8; 128],
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlCloneUserProcess(
            f: u32,
            a: *const c_void,
            b: *const c_void,
            c: HANDLE,
            i: *mut Info,
        ) -> i32;
    }
    // SAFETY: layout de RTL_USER_PROCESS_INFORMATION, como no loader.
    unsafe {
        let mut i: Info = mem::zeroed();
        i.len = mem::size_of::<Info>() as u32;
        let st = RtlCloneUserProcess(2, ptr::null(), ptr::null(), ptr::null_mut(), &mut i);
        if st == 0x129 {
            // Este é o clone: sai com 0 pelo NT.
            #[link(name = "ntdll")]
            unsafe extern "system" {
                fn NtTerminateProcess(h: HANDLE, st: i32) -> i32;
            }
            NtTerminateProcess(-1isize as HANDLE, 0);
        }
        if st < 0 {
            return st;
        }
        WaitForSingleObject(i.process, INFINITE);
        let mut x = 0;
        GetExitCodeProcess(i.process, &mut x);
        x as i32
    }
}

fn nt_create_relative(folder: HANDLE, name: &str) -> i32 {
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::NtCreateFile;
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
    let mut n: Vec<u16> = name.encode_utf16().collect();
    let us = UNICODE_STRING {
        Length: (n.len() * 2) as u16,
        MaximumLength: (n.len() * 2) as u16,
        Buffer: n.as_mut_ptr(),
    };
    let oa = OBJECT_ATTRIBUTES {
        Length: mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: folder,
        ObjectName: &us,
        Attributes: 0x40,
        SecurityDescriptor: ptr::null(),
        SecurityQualityOfService: ptr::null(),
    };
    let mut h: HANDLE = ptr::null_mut();
    // SAFETY: estruturas locais válidas.
    unsafe {
        let mut io: IO_STATUS_BLOCK = mem::zeroed();
        NtCreateFile(
            &mut h,
            0x4000_0000 | 0x10_0000,
            &oa,
            &mut io,
            ptr::null(),
            0x80,
            7,
            5,
            0x20,
            ptr::null(),
            0,
        )
    }
}
