//! Files and text dragged from Windows onto a window: each window is an OLE drop target. What is
//! dropped is kept here until the compositor takes it, file by file, into the container.

use super::{emit, hidden};
use crate::gui::{DROP_CHUNK, DROP_DIR, DROP_FILE, DROP_TEXT, E_DROP};
use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use windows_sys::Win32::Foundation::{HWND, POINT, POINTL, S_OK};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, STGMEDIUM, TYMED_HGLOBAL};
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows_sys::Win32::System::Ole::{
    DROPEFFECT_COPY, DROPEFFECT_NONE, OleInitialize, RegisterDragDrop, ReleaseStgMedium,
    RevokeDragDrop,
};
use windows_sys::Win32::UI::Shell::DragQueryFileW;
use windows_sys::core::{GUID, HRESULT};

const CF_UNICODETEXT: u16 = 13;
const CF_HDROP: u16 = 15;
const E_NOINTERFACE: HRESULT = 0x8000_4002u32 as i32;
/// The most files and folders one drop brings.
const MOST: usize = 20_000;

/// One thing dropped.
pub enum Item {
    Text(Vec<u8>),
    /// A folder, by its name inside what was dropped.
    Dir(String),
    /// A file, by its name inside what was dropped, and where it is in Windows.
    File(String, PathBuf),
}

static DROPS: Mutex<Option<HashMap<u32, Vec<Item>>>> = Mutex::new(None);
static NEXT: AtomicU32 = AtomicU32::new(1);

fn drops<T>(f: impl FnOnce(&mut HashMap<u32, Vec<Item>>) -> T) -> T {
    let mut g = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(HashMap::new))
}

/// Tells the compositor of a drop at a place of the window `id`.
fn dropped(id: u32, at: (i32, i32), items: Vec<Item>) {
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    drops(|d| d.insert(number, items));
    emit(E_DROP, id, at.0, at.1, number);
}

/// What the compositor asks of a drop: the `chunk` of the item at `index`. The reply has the
/// kind of item (0 past the last), whether more chunks follow, the length of the name, the name
/// and the bytes. Past the last item the drop is forgotten.
pub fn get(number: u32, index: usize, chunk: u32) -> Vec<u8> {
    let found = drops(|d| {
        let items = d.get(&number)?;
        Some(match items.get(index)? {
            Item::Text(text) => (DROP_TEXT, String::new(), Ok(text.clone())),
            Item::Dir(name) => (DROP_DIR, name.clone(), Ok(Vec::new())),
            Item::File(name, path) => (DROP_FILE, name.clone(), Err(path.clone())),
        })
    });
    let Some((kind, name, data)) = found else {
        drops(|d| d.remove(&number));
        return vec![0; 12];
    };
    let (data, more) = match data {
        Ok(data) => (data, false),
        // A file that cannot be read arrives empty.
        Err(path) => read_chunk(&path, chunk).unwrap_or_default(),
    };
    let mut reply = Vec::with_capacity(12 + name.len() + data.len());
    for word in [kind, u32::from(more), name.len() as u32] {
        reply.extend_from_slice(&word.to_le_bytes());
    }
    reply.extend_from_slice(name.as_bytes());
    reply.extend_from_slice(&data);
    reply
}

fn read_chunk(path: &Path, chunk: u32) -> std::io::Result<(Vec<u8>, bool)> {
    let mut file = std::fs::File::open(path)?;
    let start = u64::from(chunk) * DROP_CHUNK as u64;
    let size = file.metadata()?.len();
    file.seek(std::io::SeekFrom::Start(start))?;
    let mut data = Vec::new();
    file.take(DROP_CHUNK as u64).read_to_end(&mut data)?;
    let more = start + (data.len() as u64) < size && !data.is_empty();
    Ok((data, more))
}

/// The items of what was dropped: files, and folders with what they hold. Links are left out.
fn walk(paths: &[PathBuf]) -> Vec<Item> {
    let mut items = Vec::new();
    let mut names = Vec::new();
    for path in paths {
        let base = path
            .file_name()
            .map_or_else(|| "drive".into(), |n| n.to_string_lossy().into_owned());
        // Two of the same name from different folders: the next ones get a number.
        let mut name = base.clone();
        for k in 2.. {
            if !names.contains(&name) {
                break;
            }
            name = format!("{k}-{base}");
        }
        names.push(name.clone());
        visit(path, name, &mut items);
    }
    items
}

fn visit(path: &Path, name: String, items: &mut Vec<Item>) {
    if items.len() >= MOST {
        return;
    }
    let Ok(kind) = std::fs::symlink_metadata(path).map(|m| m.file_type()) else {
        return;
    };
    if kind.is_dir() {
        items.push(Item::Dir(name.clone()));
        let Ok(entries) = std::fs::read_dir(path) else {
            return;
        };
        for entry in entries.flatten() {
            let child = format!("{name}/{}", entry.file_name().to_string_lossy());
            visit(&entry.path(), child, items);
        }
    } else if kind.is_file() {
        items.push(Item::File(name, path.to_path_buf()));
    }
}

/// Tests have no one to drag: `ELFO_GUI_DROP` names what is dropped on each new window of a
/// hidden server, paths and `text:...` with `|` between them.
pub fn pretend(id: u32, at: (i32, i32)) {
    if !hidden() {
        return;
    }
    let Ok(wanted) = std::env::var("ELFO_GUI_DROP") else {
        return;
    };
    let (texts, paths): (Vec<&str>, Vec<&str>) =
        wanted.split('|').partition(|p| p.starts_with("text:"));
    let paths: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
    let mut items = walk(&paths);
    items.extend(
        texts
            .iter()
            .map(|t| Item::Text(t.as_bytes()["text:".len()..].to_vec())),
    );
    dropped(id, at, items);
}

// ───────────── the OLE drop target ─────────────

#[repr(C)]
struct DataVtbl {
    query_interface: usize,
    add_ref: usize,
    release: usize,
    get_data: unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut STGMEDIUM) -> HRESULT,
    get_data_here: usize,
    query_get_data: unsafe extern "system" fn(*mut c_void, *const FORMATETC) -> HRESULT,
}

#[repr(C)]
struct TargetVtbl {
    query_interface:
        unsafe extern "system" fn(*mut Target, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut Target) -> u32,
    release: unsafe extern "system" fn(*mut Target) -> u32,
    drag_enter:
        unsafe extern "system" fn(*mut Target, *mut c_void, u32, POINTL, *mut u32) -> HRESULT,
    drag_over: unsafe extern "system" fn(*mut Target, u32, POINTL, *mut u32) -> HRESULT,
    drag_leave: unsafe extern "system" fn(*mut Target) -> HRESULT,
    drop: unsafe extern "system" fn(*mut Target, *mut c_void, u32, POINTL, *mut u32) -> HRESULT,
}

#[repr(C)]
struct Target {
    vtbl: &'static TargetVtbl,
    references: AtomicU32,
    window: u32,
    hwnd: usize,
    /// What is over the window has something to take.
    takes: bool,
}

static VTBL: TargetVtbl = TargetVtbl {
    query_interface,
    add_ref,
    release,
    drag_enter,
    drag_over,
    drag_leave,
    drop: drop_data,
};

fn format(kind: u16) -> FORMATETC {
    FORMATETC {
        cfFormat: kind,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT,
        lindex: -1,
        tymed: TYMED_HGLOBAL as u32,
    }
}

/// # Safety
/// `data` must be an `IDataObject`.
unsafe fn has(data: *mut c_void, kind: u16) -> bool {
    let format = format(kind);
    // SAFETY: an object begins with its table of methods.
    unsafe {
        let vtbl = *data.cast::<*const DataVtbl>();
        ((*vtbl).query_get_data)(data, &format) == S_OK
    }
}

/// Runs `f` on the global memory `data` gives for a format.
///
/// # Safety
/// `data` must be an `IDataObject`.
unsafe fn with<T>(data: *mut c_void, kind: u16, f: impl FnOnce(*mut c_void) -> T) -> Option<T> {
    let format = format(kind);
    // SAFETY: a zeroed medium the call fills, released after use.
    unsafe {
        let vtbl = *data.cast::<*const DataVtbl>();
        let mut medium: STGMEDIUM = std::mem::zeroed();
        if ((*vtbl).get_data)(data, &format, &mut medium) != S_OK {
            return None;
        }
        let out = f(medium.u.hGlobal);
        ReleaseStgMedium(&mut medium);
        Some(out)
    }
}

/// # Safety
/// `data` must be an `IDataObject`.
unsafe fn items(data: *mut c_void) -> Vec<Item> {
    // SAFETY: the handles are read while the medium holds them.
    unsafe {
        let files = with(data, CF_HDROP, |drop| {
            let count = DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0);
            (0..count)
                .map(|k| {
                    let length = DragQueryFileW(drop, k, std::ptr::null_mut(), 0);
                    let mut name = vec![0u16; length as usize + 1];
                    DragQueryFileW(drop, k, name.as_mut_ptr(), name.len() as u32);
                    name.pop();
                    PathBuf::from(String::from_utf16_lossy(&name))
                })
                .collect::<Vec<_>>()
        });
        if let Some(files) = files {
            return walk(&files);
        }
        let text = with(data, CF_UNICODETEXT, |memory| {
            let at = GlobalLock(memory);
            if at.is_null() {
                return Vec::new();
            }
            let units = std::slice::from_raw_parts(at.cast::<u16>(), GlobalSize(memory) / 2);
            let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
            let text = String::from_utf16_lossy(&units[..end]).replace("\r\n", "\n");
            GlobalUnlock(memory);
            text.into_bytes()
        });
        text.map(Item::Text).into_iter().collect()
    }
}

unsafe extern "system" fn query_interface(
    this: *mut Target,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    const UNKNOWN: u128 = 0x00000000_0000_0000_c000_000000000046;
    const DROP_TARGET: u128 = 0x00000122_0000_0000_c000_000000000046;
    // SAFETY: OLE gives an interface id and room for a pointer.
    unsafe {
        let iid = *iid;
        let wanted = u128::from(iid.data1) << 96
            | u128::from(iid.data2) << 80
            | u128::from(iid.data3) << 64
            | u128::from(u64::from_be_bytes(iid.data4));
        if wanted == UNKNOWN || wanted == DROP_TARGET {
            add_ref(this);
            *out = this.cast();
            S_OK
        } else {
            *out = std::ptr::null_mut();
            E_NOINTERFACE
        }
    }
}

unsafe extern "system" fn add_ref(this: *mut Target) -> u32 {
    // SAFETY: a target alive while it has references.
    unsafe { (*this).references.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut Target) -> u32 {
    // SAFETY: a target made by `register`, freed with its last reference.
    unsafe {
        let left = (*this).references.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            drop(Box::from_raw(this));
        }
        left
    }
}

unsafe extern "system" fn drag_enter(
    this: *mut Target,
    data: *mut c_void,
    keys: u32,
    at: POINTL,
    effect: *mut u32,
) -> HRESULT {
    // SAFETY: a target of this thread and the data OLE gives.
    unsafe {
        (*this).takes = has(data, CF_HDROP) || has(data, CF_UNICODETEXT);
        drag_over(this, keys, at, effect)
    }
}

unsafe extern "system" fn drag_over(
    this: *mut Target,
    _keys: u32,
    _at: POINTL,
    effect: *mut u32,
) -> HRESULT {
    // SAFETY: a target of this thread and the effect OLE reads.
    unsafe {
        *effect &= if (*this).takes {
            DROPEFFECT_COPY
        } else {
            DROPEFFECT_NONE
        };
    }
    S_OK
}

unsafe extern "system" fn drag_leave(_this: *mut Target) -> HRESULT {
    S_OK
}

unsafe extern "system" fn drop_data(
    this: *mut Target,
    data: *mut c_void,
    keys: u32,
    at: POINTL,
    effect: *mut u32,
) -> HRESULT {
    // SAFETY: a target of this thread, the data OLE gives and the window it was made for.
    unsafe {
        drag_over(this, keys, at, effect);
        let items = items(data);
        let mut point = POINT { x: at.x, y: at.y };
        ScreenToClient((*this).hwnd as HWND, &mut point);
        if !items.is_empty() {
            dropped((*this).window, (point.x, point.y), items);
        }
    }
    S_OK
}

/// Makes the window of this thread a drop target.
pub fn register(hwnd: HWND, window: u32) {
    let target = Box::into_raw(Box::new(Target {
        vtbl: &VTBL,
        references: AtomicU32::new(1),
        window,
        hwnd: hwnd as usize,
        takes: false,
    }));
    // SAFETY: OLE on the thread of the window, which keeps a reference of its own.
    unsafe {
        OleInitialize(std::ptr::null());
        RegisterDragDrop(hwnd, target.cast());
        release(target);
    }
}

/// Before the window is destroyed.
pub fn revoke(hwnd: HWND) {
    // SAFETY: a window of this thread.
    unsafe { RevokeDragDrop(hwnd) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_walked_and_files_read_in_chunks() {
        let dir = std::env::temp_dir().join(format!("elfo-drop-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a/inner")).unwrap();
        std::fs::write(dir.join("a/inner/x.txt"), b"content").unwrap();
        let items = walk(&[dir.join("a"), dir.join("a")]);
        let names: Vec<&str> = items
            .iter()
            .map(|i| match i {
                Item::Dir(n) | Item::File(n, _) => n.as_str(),
                Item::Text(_) => "",
            })
            .collect();
        assert_eq!(
            names,
            [
                "a",
                "a/inner",
                "a/inner/x.txt",
                "2-a",
                "2-a/inner",
                "2-a/inner/x.txt"
            ]
        );
        drops(|d| d.insert(0, items));
        let reply = get(0, 2, 0);
        assert_eq!(&reply[..4], DROP_FILE.to_le_bytes());
        assert!(reply.ends_with(b"a/inner/x.txtcontent"));
        assert_eq!(get(0, 9, 0), vec![0; 12]);
        assert!(drops(|d| !d.contains_key(&0)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
