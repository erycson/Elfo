//! `stat` do convidado e os atributos de um nó em RAM.

use crate::ram::comum;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const S_IFMT: u32 = 0o170000;
pub const S_IFCHR: u32 = 0o020000;
pub const S_IFIFO: u32 = 0o010000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFREG: u32 = 0o100000;
pub const S_IFLNK: u32 = 0o120000;

// `st_dev` distinto por montagem: o df acha o ponto de montagem comparando esse número.
pub const DEV_RAM: u64 = 2;
pub const DEV_PROC: u64 = 3;

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Tempo {
    pub seg: i64,
    pub nano: i64,
}

impl Tempo {
    pub fn agora() -> Tempo {
        let d = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Tempo {
            seg: d.as_secs() as i64,
            nano: i64::from(d.subsec_nanos()),
        }
    }

    pub fn para_sistema(self) -> SystemTime {
        UNIX_EPOCH + Duration::new(self.seg.max(0) as u64, self.nano.max(0) as u32)
    }
}

/// O que o convidado vê em `struct stat`.
#[derive(Clone, Copy, Default)]
pub struct Stat {
    /// Sistema de arquivos: 1 disco, `DEV_RAM`, `DEV_PROC` (0 vale 1).
    pub dev: u64,
    pub mode: u32,
    pub nlink: u64,
    pub uid: u32,
    pub gid: u32,
    pub size: u64,
    pub ino: u64,
    pub rdev: u64,
    pub blocks: u64,
    pub atime: Tempo,
    pub mtime: Tempo,
    pub ctime: Tempo,
}

impl Stat {
    pub fn eh_dir(&self) -> bool {
        self.mode & S_IFMT == S_IFDIR
    }

    /// Objeto sintético (/proc, dispositivos, stdio).
    pub fn simples(mode: u32, size: u64, ino: u64) -> Stat {
        Stat {
            mode,
            nlink: 1,
            size,
            ino,
            ..Stat::default()
        }
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
pub struct Attr {
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub nlink: u64,
    pub atime: Tempo,
    pub mtime: Tempo,
    pub ctime: Tempo,
}

impl Attr {
    /// `mode` com o tipo (`S_IFREG`, `S_IFDIR`...).
    pub fn novo(mode: u32) -> Attr {
        let t = Tempo::agora();
        Attr {
            mode,
            uid: crate::cred::euid(),
            gid: crate::cred::egid(),
            nlink: 1,
            atime: t,
            mtime: t,
            ctime: t,
        }
    }
}

/// Os atributos de um objeto em RAM, que ficam na memória comum. O inode é dele, não do nome:
/// sobrevive a `rename` e `link`.
pub struct Meta {
    pub ino: u64,
    a: u64,
}

impl Meta {
    /// `a`: endereço do `Attr` na memória comum.
    pub fn de(ino: u64, a: u64) -> Meta {
        Meta { ino, a }
    }

    fn com<R>(&self, f: impl FnOnce(&mut Attr) -> R) -> R {
        let _t = comum::trava();
        // SAFETY: o `Attr` vive com o nó, que o dono deste `Meta` segura.
        f(unsafe { &mut *(self.a as *mut Attr) })
    }

    pub fn muda(&self, f: impl FnOnce(&mut Attr)) {
        self.com(|a| {
            f(a);
            a.ctime = Tempo::agora();
        });
    }

    /// Conteúdo alterado.
    pub fn tocado(&self) {
        let t = Tempo::agora();
        self.com(|a| {
            a.mtime = t;
            a.ctime = t;
        });
    }

    /// `stat` de um objeto em RAM.
    pub fn stat(&self, size: u64) -> Stat {
        let a = self.com(|a| *a);
        Stat {
            dev: DEV_RAM,
            mode: a.mode,
            nlink: a.nlink,
            uid: a.uid,
            gid: a.gid,
            size,
            ino: self.ino,
            rdev: 0,
            blocks: size.div_ceil(4096) * 8,
            atime: a.atime,
            mtime: a.mtime,
            ctime: a.ctime,
        }
    }
}
