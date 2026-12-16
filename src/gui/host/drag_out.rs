//! Files and text dragged from a program out of the windows of the container: the files are
//! copied to a folder of Elfo's in Windows, and the drag goes on as one of Windows.

use super::{hidden, wide};
use crate::gui::{DROP_DIR, DROP_FILE, DROP_TEXT};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::Ole::{DROPEFFECT_COPY, OleInitialize};
use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
use windows_sys::Win32::UI::Shell::{ILCreateFromPathW, SHCreateDataObject, SHDoDragDrop};
use windows_sys::core::{GUID, HRESULT};

const CF_UNICODETEXT: u16 = 13;
const IID_IDATA_OBJECT: GUID = GUID::from_u128(0x0000010e_0000_0000_c000_000000000046);

/// What is being staged.
#[derive(Default)]
pub struct Staged {
    /// The files and folders at the top.
    top: Vec<PathBuf>,
    text: Vec<u8>,
}

static STAGED: Mutex<Option<Staged>> = Mutex::new(None);

fn folder() -> PathBuf {
    crate::store::home()
        .join("drag")
        .join(std::process::id().to_string())
}

/// Forgets what was staged before, its files included.
pub fn clear() {
    let mut staged = STAGED.lock().unwrap_or_else(|e| e.into_inner());
    if staged.take().is_some() {
        // Only the folder this process made.
        let _ = std::fs::remove_dir_all(folder());
    }
    // Those of other runs stay a day, for what still reads them.
    let day = std::time::Duration::from_secs(24 * 3600);
    let others = std::fs::read_dir(crate::store::home().join("drag"));
    for entry in others.into_iter().flatten().flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|t| t.elapsed().is_ok_and(|e| e > day));
        // Only folders of this kind: named by a process number.
        if old && entry.file_name().to_string_lossy().parse::<u32>().is_ok() {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// A name inside the drag, without what Windows reads as something else than a name.
fn safe(name: &str) -> Option<PathBuf> {
    let mut path = PathBuf::new();
    for part in name.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        let mut clean: String = part
            .chars()
            .map(|c| match c {
                '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
                c if c.is_control() => '_',
                c => c,
            })
            .collect();
        if clean.ends_with(['.', ' ']) {
            clean.push('_');
        }
        // Names of devices.
        let stem = clean
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        let numbered = stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_ascii_digit());
        if numbered || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
            clean.insert(0, '_');
        }
        path.push(clean);
    }
    Some(path)
}

/// A part of an item: `first` begins a file.
pub fn stage(kind: u32, first: bool, name: &str, data: &[u8]) -> std::io::Result<()> {
    let mut staged = STAGED.lock().unwrap_or_else(|e| e.into_inner());
    let staged = staged.get_or_insert_with(Staged::default);
    if kind == DROP_TEXT {
        staged.text = data.to_vec();
        return Ok(());
    }
    let Some(relative) = safe(name) else {
        return Err(std::io::ErrorKind::InvalidInput.into());
    };
    let path = folder().join(&relative);
    if first {
        std::fs::create_dir_all(path.parent().unwrap_or(&path))?;
        if relative.components().count() == 1 {
            staged.top.push(path.clone());
        }
    }
    match kind {
        DROP_DIR => std::fs::create_dir_all(&path),
        DROP_FILE => std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(first)
            .append(!first)
            .open(&path)?
            .write_all(data),
        _ => Ok(()),
    }
}

/// Runs the drag of Windows with what was staged, while the button is held on `hwnd`. Returns
/// when it is dropped or given up.
pub fn run(hwnd: HWND) {
    if hidden() {
        return;
    }
    // SAFETY: OLE on the thread of the window.
    unsafe {
        OleInitialize(std::ptr::null());
        let Some(data) = data_object() else {
            return;
        };
        let mut effect = 0;
        // Without a source of its own the shell follows the mouse button.
        SHDoDragDrop(
            hwnd,
            data,
            std::ptr::null_mut(),
            DROPEFFECT_COPY,
            &mut effect,
        );
        release(data);
    }
}

#[repr(C)]
struct DataVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut core::ffi::c_void) -> u32,
    get_data: usize,
    get_data_here: usize,
    query_get_data: usize,
    get_canonical_format: usize,
    set_data: unsafe extern "system" fn(
        *mut core::ffi::c_void,
        *const windows_sys::Win32::System::Com::FORMATETC,
        *const windows_sys::Win32::System::Com::STGMEDIUM,
        i32,
    ) -> HRESULT,
}

/// # Safety
/// `data` must be an `IDataObject`, not used after.
unsafe fn release(data: *mut core::ffi::c_void) {
    // SAFETY: an object begins with its table of methods.
    unsafe {
        let vtbl = *data.cast::<*const DataVtbl>();
        ((*vtbl).release)(data);
    }
}

/// A data object of the shell with the staged files or text.
///
/// # Safety
/// Called on a thread with OLE.
unsafe fn data_object() -> Option<*mut core::ffi::c_void> {
    let staged = STAGED.lock().unwrap_or_else(|e| e.into_inner());
    let staged = staged.as_ref()?;
    // SAFETY: lists made here and freed after the object copied them.
    unsafe {
        let lists: Vec<*const ITEMIDLIST> = staged
            .top
            .iter()
            .map(|p| ILCreateFromPathW(wide(&p.to_string_lossy()).as_ptr()).cast_const())
            .filter(|p| !p.is_null())
            .collect();
        if lists.is_empty() && staged.text.is_empty() {
            return None;
        }
        // With no folder given the lists are whole paths.
        let mut data = std::ptr::null_mut();
        let made = SHCreateDataObject(
            std::ptr::null(),
            lists.len() as u32,
            lists.as_ptr(),
            std::ptr::null_mut(),
            &IID_IDATA_OBJECT,
            &mut data,
        );
        for list in &lists {
            CoTaskMemFree(list.cast());
        }
        if made < 0 {
            return None;
        }
        if lists.is_empty() {
            set_text(data, &staged.text);
        }
        Some(data)
    }
}

/// # Safety
/// `data` must be an `IDataObject`.
unsafe fn set_text(data: *mut core::ffi::c_void, text: &[u8]) {
    let lines = String::from_utf8_lossy(text)
        .replace("\r\n", "\n")
        .replace('\n', "\r\n");
    let units = wide(&lines);
    // SAFETY: memory of the size written, which the object takes.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2);
        let at = GlobalLock(memory);
        if at.is_null() {
            return;
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), at.cast(), units.len());
        GlobalUnlock(memory);
        let format = windows_sys::Win32::System::Com::FORMATETC {
            cfFormat: CF_UNICODETEXT,
            ptd: std::ptr::null_mut(),
            dwAspect: windows_sys::Win32::System::Com::DVASPECT_CONTENT,
            lindex: -1,
            tymed: windows_sys::Win32::System::Com::TYMED_HGLOBAL as u32,
        };
        let mut medium: windows_sys::Win32::System::Com::STGMEDIUM = std::mem::zeroed();
        medium.tymed = windows_sys::Win32::System::Com::TYMED_HGLOBAL as u32;
        medium.u.hGlobal = memory;
        let vtbl = *data.cast::<*const DataVtbl>();
        ((*vtbl).set_data)(data, &format, &medium, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_inside_the_folder() {
        assert!(safe("a/../b").is_none());
        assert!(safe("/etc").is_none());
        assert_eq!(safe("a:b/c.").unwrap(), PathBuf::from("a_b").join("c._"));
        assert_eq!(safe("con.txt").unwrap(), PathBuf::from("_con.txt"));
        assert_eq!(safe("..\\x").unwrap(), PathBuf::from(".._x"));
    }

    #[test]
    fn a_data_object_takes_files_and_text() {
        let dir = std::env::temp_dir().join(format!("elfo-out-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("f"), b"x").unwrap();
        for staged in [
            Staged {
                top: vec![dir.join("f")],
                text: Vec::new(),
            },
            Staged {
                top: Vec::new(),
                text: b"words".to_vec(),
            },
        ] {
            *STAGED.lock().unwrap() = Some(staged);
            // SAFETY: OLE on this thread, the object released after.
            unsafe {
                OleInitialize(std::ptr::null());
                let data = data_object().expect("a data object");
                release(data);
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
