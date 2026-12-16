//! Windows that are not rectangles: the shape of a window becomes its window region, and where
//! it takes no pointer the pointer goes to what is under it.

use super::*;
use windows_sys::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, RGN_DIFF, RGN_OR, ScreenToClient, SetWindowRgn,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetCapture;

/// Timer of the windows with an input shape.
pub(super) const TIMER: usize = 1;
/// How often the pointer is looked at over them, in milliseconds.
const EVERY: u32 = 30;

/// The shape and input rectangles of a window: left, top, right, bottom inside its content.
pub(super) fn set(id: u32, kind: u32, rects: Option<Vec<[i32; 4]>>) {
    let Some(hwnd) = state(|s| {
        let w = s.windows.get_mut(&id)?;
        if kind == 0 {
            w.shape = rects;
        } else {
            w.input = rects;
        }
        Some(w.hwnd as HWND)
    }) else {
        return;
    };
    if kind == 0 {
        apply(id, hwnd);
    } else {
        watch(id, hwnd);
    }
}

fn region(rects: &[[i32; 4]], x: i32, y: i32) -> windows_sys::Win32::Graphics::Gdi::HRGN {
    // SAFETY: regions made here; the parts are freed once combined.
    unsafe {
        let all = CreateRectRgn(0, 0, 0, 0);
        for r in rects {
            let part = CreateRectRgn(r[0] + x, r[1] + y, r[2] + x, r[3] + y);
            CombineRgn(all, all, part, RGN_OR);
            DeleteObject(part);
        }
        all
    }
}

/// Gives a window the region of its shape. A window with the frame of Windows keeps the frame.
pub(super) fn apply(id: u32, hwnd: HWND) {
    let Some((shape, flags, shaped)) = state(|s| {
        let w = s.windows.get_mut(&id)?;
        let shaped = w.shape.is_some() || w.region;
        w.region = w.shape.is_some();
        Some((w.shape.clone(), w.flags, shaped))
    }) else {
        return;
    };
    if !shaped {
        return;
    }
    // SAFETY: a window of this thread; SetWindowRgn takes the region.
    unsafe {
        let Some(shape) = shape else {
            SetWindowRgn(hwnd, std::ptr::null_mut(), 1);
            return;
        };
        let mut outer: RECT = std::mem::zeroed();
        let mut content = POINT { x: 0, y: 0 };
        GetWindowRect(hwnd, &mut outer);
        ClientToScreen(hwnd, &mut content);
        let (x, y) = (content.x - outer.left, content.y - outer.top);
        let all = region(&shape, x, y);
        if flags & (POPUP | BORDERLESS) == 0 {
            let (w, h) = client_size(hwnd);
            let frame = CreateRectRgn(0, 0, outer.right - outer.left, outer.bottom - outer.top);
            let inside = CreateRectRgn(x, y, x + w as i32, y + h as i32);
            CombineRgn(frame, frame, inside, RGN_DIFF);
            CombineRgn(all, all, frame, RGN_OR);
            DeleteObject(frame);
            DeleteObject(inside);
        }
        SetWindowRgn(hwnd, all, 1);
    }
}

/// Whether the content of a window takes the pointer at a point of the screen; none outside
/// the content, where the frame of Windows decides.
pub(super) fn takes(id: u32, hwnd: HWND, mut at: POINT) -> Option<bool> {
    let input = state(|s| s.windows.get(&id).and_then(|w| w.input.clone()))?;
    // SAFETY: a window of this thread.
    unsafe { ScreenToClient(hwnd, &mut at) };
    let (w, h) = client_size(hwnd);
    if at.x < 0 || at.y < 0 || at.x >= w as i32 || at.y >= h as i32 {
        return None;
    }
    Some(
        input
            .iter()
            .any(|r| at.x >= r[0] && at.y >= r[1] && at.x < r[2] && at.y < r[3]),
    )
}

/// Starts or stops looking at the pointer: only a transparent layered window lets the pointer
/// through to the programs of Windows.
fn watch(id: u32, hwnd: HWND) {
    let watched = state(|s| s.windows.get(&id).is_some_and(|w| w.input.is_some()));
    // SAFETY: a window of this thread.
    unsafe {
        if watched {
            SetTimer(hwnd, TIMER, EVERY, None);
        } else {
            KillTimer(hwnd, TIMER);
        }
    }
    follow(id, hwnd);
}

/// Makes a window transparent to the pointer while it is where the window takes none.
pub(super) fn follow(id: u32, hwnd: HWND) {
    let mut at = POINT { x: 0, y: 0 };
    let nowhere = state(|s| {
        s.windows
            .get(&id)
            .is_some_and(|w| w.input.as_ref().is_some_and(Vec::is_empty))
    });
    // SAFETY: a window of this thread.
    unsafe {
        GetCursorPos(&mut at);
        let through = GetCapture() != hwnd && (nowhere || takes(id, hwnd, at) == Some(false));
        let old = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let mut new = old & !WS_EX_TRANSPARENT;
        if through {
            new |= WS_EX_TRANSPARENT | WS_EX_LAYERED;
        }
        if new != old {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new as isize);
            if old & WS_EX_LAYERED == 0 {
                SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
            }
        }
    }
}
