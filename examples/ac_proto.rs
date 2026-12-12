//! Prototype (not part of the loader): what works inside an AppContainer and how much it costs
//! to talk to a broker outside it. The parent (unsandboxed) creates what the child will use and launches it in the
//! `elfo.proto` AppContainer; the child tries each test, prints `ok`/`DENIED` and measures the queue.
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
    match env::var("AC_ROLE").as_deref() {
        Ok("child") => child(),
        Ok("grandchild") => std::process::exit(7),
        _ => parent(),
    }
}

// ───────────────────────────── parent (broker) ─────────────────────────────

/// Data folder of the profile itself: the AppContainer has full access to it without any ACL.
fn profile_folder() -> std::path::PathBuf {
    use windows_sys::Win32::Security::Isolation::GetAppContainerFolderPath;
    let sid = profile();
    let mut s: *mut u16 = ptr::null_mut();
    let mut txt: *mut u16 = ptr::null_mut();
    // SAFETY: valid sid; the outputs are strings allocated by the API.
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
    // SAFETY: UTF-16 name with NUL; sid is an output.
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
        // SAFETY: same.
        let hr2 = unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) };
        assert_eq!(hr2, 0, "profile: {hr:#x} / {hr2:#x}");
    }
    sid
}

fn parent() {
    let with_network = env::args().nth(1).as_deref() == Some("network");
    let dir = env::temp_dir().join("ac_proto");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("secret.txt"), "0123456789").unwrap();
    let file_w = w(dir.join("secret.txt").to_str().unwrap());
    let dir_w = w(dir.to_str().unwrap());
    let sa = inheritable();
    // SAFETY: valid UTF-16 paths; `sa` lives through the calls.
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
    // SAFETY: valid section.
    let seen = unsafe { MapViewOfFile(section, FILE_MAP_ALL_ACCESS, 0, 0, SIZE_SECTION) };
    assert!(!seen.Value.is_null());
    let base = seen.Value as usize;
    let (rq, rp) = (ev_req as usize, ev_rep as usize);

    // Queue server: serves the child while it measures.
    let server = std::thread::spawn(move || server(base, rq, rp));

    let sid = profile();
    let mut caps_sid: PSID = ptr::null_mut();
    let mut caps = [SID_AND_ATTRIBUTES {
        Sid: ptr::null_mut(),
        Attributes: 4,
    }];
    if with_network {
        // internetClient, internetClientServer and privateNetworkClientServer.
        let t = w("S-1-15-3-1");
        // SAFETY: valid SID string; output in `caps_sid`.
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

    // SAFETY: the parent's standard handles.
    let (so, se) = unsafe {
        (
            GetStdHandle(STD_OUTPUT_HANDLE),
            GetStdHandle(STD_ERROR_HANDLE),
        )
    };
    let list_h = [file, folder, section, ev_req, ev_rep, so, se];
    for h in [so, se] {
        // SAFETY: handle of the process itself.
        unsafe { SetHandleInformation(h, 1, 1) };
    }
    let mut size = 0usize;
    // SAFETY: size query.
    unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 2, 0, &mut size) };
    let mut buf = vec![0u8; size];
    let list = buf.as_mut_ptr().cast::<c_void>();
    // SAFETY: buffer of the requested size; seg and the handle list live until CreateProcess.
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
    // Environment: the parent's plus the role and the handle values.
    let mut env_block: Vec<u16> = Vec::new();
    for (k, v) in env::vars() {
        env_block.extend(format!("{k}={v}").encode_utf16());
        env_block.push(0);
    }
    let extra = format!(
        "AC_ROLE=child\0AC_H={},{},{},{},{}\0AC_DIR={}\0",
        hex(file),
        hex(folder),
        hex(section),
        hex(ev_req),
        hex(ev_rep),
        dir.display()
    );
    env_block.extend(extra.encode_utf16());
    env_block.push(0);
    let exe = profile_folder().join("proto.exe");
    std::fs::copy(env::current_exe().unwrap(), &exe).unwrap();
    let mut line = w(&format!("\"{}\"", exe.display()));
    // SAFETY: zeroed and filled structures; valid UTF-16 blocks.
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
            env_block.as_ptr().cast(),
            ptr::null(),
            &si.StartupInfo,
            &mut pi,
        );
        assert!(ok != 0, "CreateProcessW: {}", GetLastError());
        WaitForSingleObject(pi.hProcess, INFINITE);
        let mut code = 0;
        GetExitCodeProcess(pi.hProcess, &mut code);
        println!("[parent] child exited with {code}");
    }
    // Did the child change the file?
    let after = std::fs::read_to_string(dir.join("secret.txt")).unwrap();
    println!("[parent] secret.txt now: {after:?}");
    // SAFETY: queue base.
    unsafe { (*(base as *const AtomicU32).add(50)).store(2, Ordering::SeqCst) };
    // SAFETY: valid event.
    unsafe { SetEvent(ev_req) };
    server.join().unwrap();
}

/// Section layout: u64 at 0 (request), 64 (reply); u32 at 200 (mode: 0 busy wait,
/// 1 event, 2 stop); data from 256.
fn server(base: usize, ev_req: usize, ev_rep: usize) {
    // SAFETY: the section is 1 MiB and stays mapped until the process ends.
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
                // SAFETY: inheritable events created in the parent.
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

// ───────────────────────────── child (AppContainer) ─────────────────────────────

fn ok(name: &str, good: bool, detail: impl std::fmt::Display) {
    println!(
        "[child] {:<44} {} {detail}",
        name,
        if good { "ok    " } else { "FAILED" }
    );
}

fn child() {
    let hs: Vec<HANDLE> = env::var("AC_H").unwrap().split(',').map(from_hex).collect();
    let (file, folder, section, ev_req, ev_rep) = (hs[0], hs[1], hs[2], hs[3], hs[4]);
    let dir = env::var("AC_DIR").unwrap();

    // T1: by path, the child cannot open the host file.
    let r = std::fs::read(format!("{dir}\\secret.txt"));
    ok(
        "open host file by path (expected: denied)",
        r.is_err(),
        format!("{:?}", r.err().map(|e| e.kind())),
    );

    // T2: an inherited handle works for reading and writing, file pointer and all.
    let mut b = [0u8; 4];
    let mut n = 0u32;
    // SAFETY: valid inherited handle; local buffers.
    let read = unsafe { ReadFile(file, b.as_mut_ptr().cast(), 4, &mut n, ptr::null_mut()) };
    ok(
        "ReadFile on the inherited handle",
        read != 0 && &b == b"0123",
        format!("{b:?}"),
    );
    // SAFETY: same.
    let written = unsafe { WriteFile(file, b"XY".as_ptr().cast(), 2, &mut n, ptr::null_mut()) };
    ok(
        "WriteFile on the inherited handle",
        written != 0 && n == 2,
        "",
    );
    let t = Instant::now();
    let mut cycles = 0u32;
    for _ in 0..20000 {
        // SAFETY: same.
        unsafe {
            SetFilePointer(file, 0, ptr::null_mut(), 0);
            ReadFile(file, b.as_mut_ptr().cast(), 4, &mut n, ptr::null_mut());
        }
        cycles += 1;
    }
    println!(
        "[child]   4 B pread on the inherited handle: {:.2} us",
        t.elapsed().as_secs_f64() * 1e6 / f64::from(cycles)
    );

    // T3: create a new file relative to the inherited folder (expected: denied, the token does not change).
    let new = std::fs::File::create(format!("{dir}\\new.txt"));
    ok(
        "create file in the host folder (expected: denied)",
        new.is_err(),
        "",
    );
    let rel = nt_create_relative(folder, "new2.txt");
    ok(
        "NtCreateFile relative to the inherited folder",
        true,
        format!("status {rel:#x} (0 = created, c0000022 = denied)"),
    );

    // T4: inherited section and a new section, shared with a grandchild.
    // SAFETY: inherited section.
    let v = unsafe { MapViewOfFile(section, FILE_MAP_ALL_ACCESS, 0, 0, SIZE_SECTION) };
    ok(
        "map the section inherited from the parent",
        !v.Value.is_null(),
        "",
    );
    // SAFETY: new anonymous section.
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
    ok("create own anonymous section", !own.is_null(), "");

    // T5: child process inside the AppContainer (CreateProcess), in three different places.
    let exe = env::current_exe().unwrap();
    for (label, line, expected) in [
        (
            "system executable (System32)",
            r"C:\Windows\System32\cmd.exe /c exit 7".to_string(),
            7,
        ),
        (
            "the exe itself, in the project folder",
            format!("\"{}\"", exe.display()),
            7,
        ),
    ] {
        let mut l = w(&line);
        let env_block: Vec<u16> = "AC_ROLE=grandchild\0\0".encode_utf16().collect();
        // SAFETY: zeroed and filled structures.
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
                env_block.as_ptr().cast(),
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
            format!("code {code}"),
        );
    }
    let clone = clone_process();
    ok(
        "RtlCloneUserProcess (Elfo's fork)",
        clone == 0,
        format!("{clone}"),
    );

    // T6: anonymous pipe.
    let (mut l, mut e) = (ptr::null_mut(), ptr::null_mut());
    // SAFETY: local outputs.
    let p = unsafe { CreatePipe(&mut l, &mut e, ptr::null(), 0) };
    let mut ok_pipe = p != 0;
    if ok_pipe {
        let mut c = [0u8; 4];
        // SAFETY: pipe handles.
        unsafe {
            WriteFile(e, b"ping".as_ptr().cast(), 4, &mut n, ptr::null_mut());
            ReadFile(l, c.as_mut_ptr().cast(), 4, &mut n, ptr::null_mut());
        }
        ok_pipe = &c == b"ping";
    }
    ok("anonymous pipe", ok_pipe, "");

    // T7: sockets.
    network();

    // T8: queue with the parent.
    // SAFETY: section mapped above, 1 MiB.
    let base = v.Value as usize;
    // SAFETY: same.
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
        "[child] in-memory queue, busy wait:     {:.2} us per round trip",
        t.elapsed().as_secs_f64() * 1e6 / turns as f64
    );
    mode.store(1, Ordering::Release);
    std::thread::sleep(std::time::Duration::from_millis(5));
    let turns = 20_000u64;
    let t = Instant::now();
    for i in 1..=turns {
        req.store(1_000_000 + i, Ordering::Release);
        // SAFETY: inherited events.
        unsafe {
            SetEvent(ev_req);
            WaitForSingleObject(ev_rep, INFINITE);
        }
    }
    println!(
        "[child] in-memory queue, with events:  {:.2} us per round trip",
        t.elapsed().as_secs_f64() * 1e6 / turns as f64
    );
    mode.store(0, Ordering::Release);
}

fn network() {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    let l = TcpListener::bind("127.0.0.1:0");
    match l {
        Err(e) => ok("bind TCP on 127.0.0.1", false, e),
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
                    ok("TCP loopback round trip", r.is_ok() && &b == b"pong", "");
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
    // SAFETY: layout of RTL_USER_PROCESS_INFORMATION, as in the loader.
    unsafe {
        let mut i: Info = mem::zeroed();
        i.len = mem::size_of::<Info>() as u32;
        let st = RtlCloneUserProcess(2, ptr::null(), ptr::null(), ptr::null_mut(), &mut i);
        if st == 0x129 {
            // This is the clone: exits with 0 through NT.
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
    // SAFETY: valid local structures.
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
