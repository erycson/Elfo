//! Volumes the guest reaches by itself from the AppContainer: the folder carries an inheritable
//! ACE for a capability of its own, and only the containers that mount it have that capability in
//! their token. The broker (the parent) writes the ACEs: on the volume before the guest starts,
//! and on what was moved into it later, which keeps the permissions of where it came from.

use std::fs::{File, OpenOptions};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr;
use windows_sys::Win32::Foundation::{HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    EXPLICIT_ACCESS_W, GRANT_ACCESS, GetSecurityInfo, SE_FILE_OBJECT, SetEntriesInAclW,
    SetSecurityInfo, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, EqualSid, GetAce, PSID,
};

/// Read, write, execute, delete, and delete what is inside (on Linux the folder's permission is
/// what lets a name go).
const WRITE: u32 = 0x0013_01FF;
/// Read and execute.
const READ: u32 = 0x0012_00A9;
/// `OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE`.
const INHERITED_BELOW: u32 = 3;
const READ_CONTROL: u32 = 0x0002_0000;
const WRITE_DAC: u32 = 0x0004_0000;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// The capability of a volume: one per folder and mode.
pub fn volume_capability(folder: &str, only_read: bool) -> String {
    let mode = if only_read { "ro" } else { "rw" };
    let id = crate::sha256::hex(folder.to_lowercase().as_bytes());
    format!("elfo.volume.{mode}.{id}")
}

/// The capability of one container, for its anonymous volumes.
pub fn container_capability(name: &str) -> String {
    format!("elfo.container.{}", name.to_lowercase())
}

/// Opens what `path` names (a link itself, not where it leads) to change its permissions.
pub fn open(path: &Path) -> Option<File> {
    OpenOptions::new()
        .access_mode(READ_CONTROL | WRITE_DAC)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .ok()
}

/// Gives `capability` access to an open file or folder, and to everything under the folder.
/// Does nothing if it already has it. `false` if it cannot be done (a link, a file system
/// without permissions, a file of someone else's): the broker keeps serving those.
pub fn grant(file: &File, capability: &str, only_read: bool) -> bool {
    let Ok(meta) = file.metadata() else {
        return false;
    };
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return false;
    }
    let Some(sid) = crate::sandbox::capacity(capability) else {
        return false;
    };
    let mask = if only_read { READ } else { WRITE };
    let below = if meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0 {
        INHERITED_BELOW
    } else {
        0
    };
    let handle = file.as_raw_handle() as HANDLE;
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    // SAFETY: the handle has READ_CONTROL; the outputs are pointers into `descriptor`.
    let status = unsafe {
        GetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return false;
    }
    // Without a DACL everyone has access; adding one would take it away from them.
    let done =
        !dacl.is_null() && (has(dacl, sid, mask, below) || add(handle, dacl, sid, mask, below));
    // SAFETY: allocated by GetSecurityInfo.
    unsafe { LocalFree(descriptor) };
    done
}

/// Whether `file` already grants `mask` to `capability`.
#[cfg(test)]
fn granted(file: &File, capability: &str) -> bool {
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut descriptor = ptr::null_mut();
    // SAFETY: as in `grant`.
    let status = unsafe {
        GetSecurityInfo(
            file.as_raw_handle() as HANDLE,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut descriptor,
        )
    };
    let sid = crate::sandbox::capacity(capability).expect("sid");
    let found = status == 0 && !dacl.is_null() && has(dacl, sid, READ, 0);
    // SAFETY: allocated by GetSecurityInfo.
    unsafe { LocalFree(descriptor) };
    found
}

fn has(dacl: *const ACL, sid: PSID, mask: u32, below: u32) -> bool {
    // SAFETY: a DACL returned by the system; each ACE is read within its bounds.
    unsafe {
        (0..u32::from((*dacl).AceCount)).any(|i| {
            let mut ace = ptr::null_mut();
            if GetAce(dacl, i, &mut ace) == 0 {
                return false;
            }
            let head = &*(ace as *const ACE_HEADER);
            // ACCESS_ALLOWED_ACE_TYPE.
            if head.AceType != 0 || u32::from(head.AceFlags) & below != below {
                return false;
            }
            let allowed = ace as *const ACCESS_ALLOWED_ACE;
            let holder = (&raw const (*allowed).SidStart).cast_mut().cast();
            (*allowed).Mask & mask == mask && EqualSid(holder, sid) != 0
        })
    }
}

fn add(handle: HANDLE, dacl: *const ACL, sid: PSID, mask: u32, below: u32) -> bool {
    // SAFETY: plain C structure; zero is valid.
    let mut entry: EXPLICIT_ACCESS_W = unsafe { std::mem::zeroed() };
    entry.grfAccessPermissions = mask;
    entry.grfAccessMode = GRANT_ACCESS;
    entry.grfInheritance = below;
    entry.Trustee.TrusteeForm = TRUSTEE_IS_SID;
    entry.Trustee.TrusteeType = TRUSTEE_IS_UNKNOWN;
    entry.Trustee.ptstrName = sid.cast();
    let mut new: *mut ACL = ptr::null_mut();
    // SAFETY: one entry with a valid SID, merged into a valid DACL.
    if unsafe { SetEntriesInAclW(1, &entry, dacl, &mut new) } != 0 {
        return false;
    }
    // SAFETY: the handle has WRITE_DAC and `new` is the ACL built above. The system passes the
    // inheritable entry on to what is already in the folder.
    let status = unsafe {
        SetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            new,
            ptr::null(),
        )
    };
    // SAFETY: allocated by SetEntriesInAclW.
    unsafe { LocalFree(new.cast()) };
    status == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has_it(path: &Path, capability: &str) -> bool {
        granted(&open(path).expect("open"), capability)
    }

    #[test]
    fn a_folder_passes_the_grant_on_but_not_through_a_junction() {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp/acl");
        let _ = std::fs::remove_dir_all(&base);
        let (volume, outside) = (base.join("volume"), base.join("outside"));
        std::fs::create_dir_all(volume.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(volume.join("sub/old"), "x").unwrap();
        std::fs::write(outside.join("file"), "x").unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(
                volume
                    .join("out")
                    .as_os_str()
                    .to_string_lossy()
                    .replace('/', "\\"),
            )
            .arg(outside.as_os_str().to_string_lossy().replace('/', "\\"))
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let capability = volume_capability("acl-test", false);

        assert!(grant(&open(&volume).unwrap(), &capability, false));
        std::fs::write(volume.join("sub/new"), "x").unwrap();
        assert!(has_it(&volume.join("sub/old"), &capability));
        assert!(has_it(&volume.join("sub/new"), &capability));
        assert!(!has_it(&outside.join("file"), &capability));
        assert!(!grant(
            &open(&volume.join("out")).unwrap(),
            &capability,
            false
        ));
        assert!(!has_it(&outside, &capability));

        // Moved in: it keeps the permissions it had, until it is granted.
        std::fs::rename(outside.join("file"), volume.join("moved")).unwrap();
        assert!(!has_it(&volume.join("moved"), &capability));
        assert!(grant(
            &open(&volume.join("moved")).unwrap(),
            &capability,
            false
        ));
        assert!(has_it(&volume.join("moved"), &capability));
        std::fs::remove_dir(volume.join("out")).unwrap();
        std::fs::remove_dir_all(&base).unwrap();
    }
}
