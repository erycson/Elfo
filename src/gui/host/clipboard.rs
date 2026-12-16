//! The clipboard of Windows: text, and images as PNG. Hidden windows (the tests) have one of
//! their own, and leave the user's alone.

use super::{hidden, wide};
use crate::gui::{CLIP_IMAGE, CLIP_TEXT, MAX_CLIPBOARD};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::{GlobalFree, HWND};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDC, GetDIBits, GetObjectW,
    HBITMAP, ReleaseDC,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};

const CF_BITMAP: u32 = 2;
const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
/// The largest side and number of pixels of an image.
const MAX_SIDE: u32 = 16384;
const MAX_PIXELS: u64 = 64 << 20;

static PRIVATE: Mutex<(String, Vec<u8>)> = Mutex::new((String::new(), Vec::new()));

fn private() -> std::sync::MutexGuard<'static, (String, Vec<u8>)> {
    PRIVATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The format programs of Windows use for PNG, which keeps transparency.
fn png_format() -> u32 {
    let name = wide("PNG");
    // SAFETY: a terminated name.
    unsafe { RegisterClipboardFormatW(name.as_ptr()) }
}

/// Opens the clipboard, which another program may be holding for a moment.
fn open(owner: HWND) -> bool {
    for _ in 0..20 {
        // SAFETY: no preconditions.
        if unsafe { OpenClipboard(owner) } != 0 {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    false
}

fn available(format: u32) -> bool {
    // SAFETY: no preconditions.
    unsafe { IsClipboardFormatAvailable(format) != 0 }
}

/// What there is in the clipboard: `CLIP_TEXT` and `CLIP_IMAGE`.
pub fn kinds() -> u32 {
    let (text, image) = if hidden() {
        let p = private();
        (!p.0.is_empty(), !p.1.is_empty())
    } else {
        (
            available(CF_UNICODETEXT),
            available(CF_BITMAP) || available(png_format()),
        )
    };
    u32::from(text) * CLIP_TEXT + u32::from(image) * CLIP_IMAGE
}

/// The bytes of a memory object of the open clipboard.
///
/// # Safety
/// The clipboard must be open, and `format` one whose data is global memory.
unsafe fn bytes(format: u32) -> Option<Vec<u8>> {
    // SAFETY: the data is read while the clipboard stays open, up to its size.
    unsafe {
        let data = GetClipboardData(format);
        if data.is_null() {
            return None;
        }
        let at = GlobalLock(data);
        if at.is_null() {
            return None;
        }
        let size = GlobalSize(data);
        let copy = (size <= MAX_CLIPBOARD)
            .then(|| std::slice::from_raw_parts(at.cast::<u8>(), size).to_vec());
        GlobalUnlock(data);
        copy
    }
}

/// The text of the clipboard, with the line ends of Linux.
pub fn text() -> String {
    if hidden() {
        return private().0.clone();
    }
    if !open(std::ptr::null_mut()) {
        return String::new();
    }
    // SAFETY: the clipboard is open.
    let data = unsafe { bytes(CF_UNICODETEXT) };
    // SAFETY: opened above.
    unsafe { CloseClipboard() };
    let units: Vec<u16> = data
        .unwrap_or_default()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&c| u16::from_le_bytes(c))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units).replace("\r\n", "\n")
}

/// The image of the clipboard as PNG; empty if there is none.
pub fn png() -> Vec<u8> {
    if hidden() {
        return private().1.clone();
    }
    if !open(std::ptr::null_mut()) {
        return Vec::new();
    }
    let format = png_format();
    let found = if available(format) {
        // SAFETY: the clipboard is open.
        unsafe { bytes(format) }
    } else {
        // SAFETY: the clipboard is open; the bitmap is read while it stays so.
        unsafe { bitmap_png(GetClipboardData(CF_BITMAP) as HBITMAP) }
    };
    // SAFETY: opened above.
    unsafe { CloseClipboard() };
    found.unwrap_or_default()
}

fn header(width: u32, height: i32) -> BITMAPINFOHEADER {
    BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width as i32,
        biHeight: height,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        biSizeImage: 0,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    }
}

/// A bitmap of Windows as PNG. Its fourth byte is no reliable alpha: it is opaque.
///
/// # Safety
/// `bitmap` must be a bitmap or null.
unsafe fn bitmap_png(bitmap: HBITMAP) -> Option<Vec<u8>> {
    if bitmap.is_null() {
        return None;
    }
    // SAFETY: a zeroed structure the call fills.
    let mut info: BITMAP = unsafe { std::mem::zeroed() };
    let size = size_of::<BITMAP>() as i32;
    // SAFETY: a bitmap, and room of the size given.
    if unsafe { GetObjectW(bitmap.cast(), size, (&raw mut info).cast()) } == 0 {
        return None;
    }
    let (w, h) = (info.bmWidth as u32, info.bmHeight.unsigned_abs());
    if !fits(w, h) {
        return None;
    }
    let mut pixels = vec![0u8; w as usize * h as usize * 4];
    // SAFETY: a zeroed structure whose header is set.
    let mut wanted: BITMAPINFO = unsafe { std::mem::zeroed() };
    // A negative height: the first row is the top one.
    wanted.bmiHeader = header(w, -(h as i32));
    // SAFETY: the screen's context, and room for `h` rows of `w` pixels of 4 bytes.
    let rows = unsafe {
        let dc = GetDC(std::ptr::null_mut());
        let rows = GetDIBits(
            dc,
            bitmap,
            0,
            h,
            pixels.as_mut_ptr().cast(),
            &mut wanted,
            DIB_RGB_COLORS,
        );
        ReleaseDC(std::ptr::null_mut(), dc);
        rows
    };
    if rows != h as i32 {
        return None;
    }
    let rgb: Vec<u8> = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[b, g, r, _]| [r, g, b])
        .collect();
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, w, h);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder.write_header().ok()?.write_image_data(&rgb).ok()?;
    Some(out)
}

fn fits(w: u32, h: u32) -> bool {
    w > 0 && h > 0 && w <= MAX_SIDE && h <= MAX_SIDE && u64::from(w) * u64::from(h) <= MAX_PIXELS
}

/// A PNG as the device-independent bitmap of the programs that read no PNG, which ignore
/// transparency: what shows through is white.
fn dib(png: &[u8]) -> Option<Vec<u8>> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let (w, h) = (reader.info().width, reader.info().height);
    if !fits(w, h) {
        return None;
    }
    let mut pixels = vec![0; reader.output_buffer_size()?];
    let frame = reader.next_frame(&mut pixels).ok()?;
    let channels = frame.color_type.samples();
    let head = header(w, h as i32);
    // SAFETY: a structure of integers, read as its bytes.
    let head =
        unsafe { std::slice::from_raw_parts((&raw const head).cast::<u8>(), size_of_val(&head)) };
    let mut out = head.to_vec();
    out.reserve(w as usize * h as usize * 4);
    // Bottom row first.
    for row in pixels[..frame.buffer_size()]
        .chunks_exact(frame.line_size)
        .rev()
    {
        for p in row.chunks_exact(channels) {
            let (r, g, b, a) = match *p {
                [v] => (v, v, v, 255),
                [v, a] => (v, v, v, a),
                [r, g, b] => (r, g, b, 255),
                [r, g, b, a] => (r, g, b, a),
                _ => return None,
            };
            let over =
                |c: u8| ((u32::from(c) * u32::from(a) + 255 * (255 - u32::from(a))) / 255) as u8;
            out.extend_from_slice(&[over(b), over(g), over(r), 0]);
        }
    }
    Some(out)
}

/// Puts the bytes in the open clipboard.
///
/// # Safety
/// The clipboard must be open and emptied by this thread.
unsafe fn put(format: u32, data: &[u8]) {
    // SAFETY: movable memory of the size copied into it; the clipboard takes it over.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, data.len());
        if memory.is_null() {
            return;
        }
        let at = GlobalLock(memory);
        if !at.is_null() {
            std::ptr::copy_nonoverlapping(data.as_ptr(), at.cast::<u8>(), data.len());
            GlobalUnlock(memory);
            if !SetClipboardData(format, memory).is_null() {
                return;
            }
        }
        GlobalFree(memory);
    }
}

/// `\n` alone becomes the line end of Windows.
fn windows_lines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

/// `owner`, a window of this thread, becomes the owner of the clipboard, with a text, an image
/// or both.
pub fn set(owner: HWND, text: &str, png: &[u8]) {
    if hidden() {
        *private() = (text.to_string(), png.to_vec());
        return;
    }
    if !open(owner) {
        return;
    }
    // SAFETY: the clipboard is open, and emptied before anything is put.
    unsafe {
        EmptyClipboard();
        if !text.is_empty() {
            let units: Vec<u8> = wide(&windows_lines(text))
                .iter()
                .flat_map(|u| u.to_le_bytes())
                .collect();
            put(CF_UNICODETEXT, &units);
        }
        if let Some(dib) = dib(png) {
            put(png_format(), png);
            put(CF_DIB, &dib);
        }
        CloseClipboard();
    }
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::StationsAndDesktops::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, HWND_MESSAGE,
    };

    /// A PNG of 2 x 1 pixels: red, and green half seen through.
    fn image() -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = png::Encoder::new(&mut out, 2, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&[255, 0, 0, 255, 0, 255, 0, 128])
            .unwrap();
        out
    }

    #[test]
    fn line_ends_are_those_of_windows() {
        assert_eq!(super::windows_lines("a\nb\r\nc"), "a\r\nb\r\nc");
    }

    #[test]
    fn a_png_becomes_a_bitmap_over_white() {
        let dib = super::dib(&image()).unwrap();
        assert_eq!(dib.len(), 40 + 8);
        assert_eq!(&dib[40..], [0, 0, 255, 0, 127, 255, 127, 0]);
    }

    /// In a window station of its own, whose clipboard is not the user's: the test runs itself
    /// again for that, as the station is one of the whole process.
    #[test]
    fn text_and_images_go_through_the_clipboard() {
        const CHILD: &str = "ELFO_CLIPBOARD_TEST";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "gui::host::clipboard::tests::text_and_images_go_through_the_clipboard",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        const ALL: u32 = 0x1000_0000;
        // SAFETY: a new station and desktop for this process, and a window used here only.
        unsafe {
            let station = CreateWindowStationW(std::ptr::null(), 0, ALL, std::ptr::null());
            assert!(!station.is_null());
            assert!(SetProcessWindowStation(station) != 0);
            let name = super::wide("elfo-test");
            let desktop = CreateDesktopW(
                name.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                ALL,
                std::ptr::null(),
            );
            assert!(!desktop.is_null());
            assert!(SetThreadDesktop(desktop) != 0);
            let class = super::wide("STATIC");
            let owner = CreateWindowExW(
                0,
                class.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            assert!(!owner.is_null());
            super::set(owner, "first line\nação ✓", &[]);
            assert_eq!(super::kinds(), super::CLIP_TEXT);
            assert_eq!(super::text(), "first line\nação ✓");

            super::set(owner, "", &image());
            assert_eq!(super::kinds(), super::CLIP_IMAGE);
            assert_eq!(super::png(), image());

            // What a program that knows no PNG puts: Windows makes the bitmap of it.
            assert!(super::open(owner));
            super::EmptyClipboard();
            super::put(super::CF_DIB, &super::dib(&image()).unwrap());
            super::CloseClipboard();
            let png = super::png();
            assert_eq!(super::dib(&png).unwrap(), super::dib(&image()).unwrap());
            DestroyWindow(owner);
        }
    }
}
