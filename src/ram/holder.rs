//! The process that holds the sections of the container's files in RAM. Windows keeps a section
//! while some process has a handle to it: if each process had one to each file, `fork` would copy
//! them all, and the end of a process close them all.

use std::sync::OnceLock;

/// Its pid. It is a process made for this ([`crate::section::keeper`]) and not the first of the
/// container: outside the sandbox the others go on without the first, and in it a fork of the
/// first would cost by the handles it has. The first call is before the first fork.
pub fn pid() -> u32 {
    static PID: OnceLock<u32> = OnceLock::new();
    *PID.get_or_init(|| {
        crate::section::keeper().unwrap_or_else(|| match crate::tree::root() {
            0 => std::process::id(),
            root => root,
        })
    })
}
