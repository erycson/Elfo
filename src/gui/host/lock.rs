//! A program that holds the mouse: the pointer is kept inside its window, or still at its centre,
//! and the movement of the mouse itself is told to it, as games ask.

use super::*;
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT,
    RegisterRawInputDevices,
};

/// Holds the pointer as the window with the keyboard asked, or lets it go. Called when either
/// changes, and when the window moves.
pub(super) fn apply() {
    let (held, was) = state(|s| {
        let held = s.focus.and_then(|id| {
            let mode = *s.locks.get(&id)?;
            (mode != LOCK_WATCH).then_some((s.windows.get(&id)?.hwnd as HWND, mode))
        });
        (held, std::mem::replace(&mut s.clipped, held.is_some()))
    });
    // Hidden windows leave the user's pointer alone.
    if hidden() {
        return;
    }
    let Some((hwnd, mode)) = held else {
        if was {
            // SAFETY: no rectangle: the pointer is free.
            unsafe { ClipCursor(std::ptr::null()) };
        }
        return;
    };
    // SAFETY: a rectangle and points that live across the calls.
    unsafe {
        let mut r: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut r);
        let mut from = POINT { x: 0, y: 0 };
        let mut to = POINT {
            x: r.right,
            y: r.bottom,
        };
        ClientToScreen(hwnd, &mut from);
        ClientToScreen(hwnd, &mut to);
        if mode == LOCK_STILL {
            from.x = (from.x + to.x) / 2;
            from.y = (from.y + to.y) / 2;
            to.x = from.x + 1;
            to.y = from.y + 1;
        }
        ClipCursor(&RECT {
            left: from.x,
            top: from.y,
            right: to.x,
            bottom: to.y,
        });
    }
}

/// A program asks for the mouse of a window, or gives it back.
pub(super) fn set(id: u32, mode: u32) {
    state(|s| match mode {
        LOCK_FREE => drop(s.locks.remove(&id)),
        _ => drop(s.locks.insert(id, mode)),
    });
    if mode != LOCK_FREE {
        // The generic mouse: its own movement goes to the window with the keyboard.
        let mouse = RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 2,
            dwFlags: 0,
            hwndTarget: std::ptr::null_mut(),
        };
        // SAFETY: one device, of this size.
        unsafe { RegisterRawInputDevices(&mouse, 1, size_of::<RAWINPUTDEVICE>() as u32) };
        // With no user at a hidden window, a movement stands for that of the mouse.
        if hidden() {
            emit(E_RELATIVE, id, 5, -3, 0);
        }
    }
    apply();
}

/// A movement of the mouse (`WM_INPUT`), for the window that asked for it.
pub(super) fn moved(id: u32, input: LPARAM) {
    if !state(|s| s.locks.contains_key(&id)) {
        return;
    }
    // SAFETY: an all-zero structure is valid, and the system writes at most its size.
    let (read, raw) = unsafe {
        let mut raw: RAWINPUT = std::mem::zeroed();
        let mut size = size_of::<RAWINPUT>() as u32;
        let header = size_of::<RAWINPUTHEADER>() as u32;
        let to = (&raw mut raw).cast();
        let read = GetRawInputData(input as HRAWINPUT, RID_INPUT, to, &mut size, header);
        (read, raw)
    };
    // A mouse (type 0).
    if read == u32::MAX || raw.header.dwType != 0 {
        return;
    }
    // SAFETY: the data of a mouse.
    let mouse = unsafe { raw.data.mouse };
    let (mut x, mut y) = (mouse.lLastX, mouse.lLastY);
    // Tablets and remote desktops tell places (0 to 65535 across the screen), not movements.
    if mouse.usFlags & 1 != 0 {
        // SAFETY: plain calls.
        let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        let at = (
            (i64::from(x) * i64::from(w) / 65535) as i32,
            (i64::from(y) * i64::from(h) / 65535) as i32,
        );
        let before = state(|s| s.place.replace(at));
        (x, y) = before.map_or((0, 0), |b| (at.0 - b.0, at.1 - b.1));
    }
    if (x, y) != (0, 0) {
        emit(E_RELATIVE, id, x, y, 0);
    }
}
