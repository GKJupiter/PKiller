//! Taskbar / alt-tab icon: applies an embedded .ico to a native window via WM_SETICON.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, HICON, LoadImageW, SendMessageW, IMAGE_ICON, LR_DEFAULTSIZE, LR_LOADFROMFILE,
    WM_SETICON,
};

/// Apply `ico_bytes` (a .ico file image) as the window's taskbar/alt-tab icon.
/// `hwnd_raw` is the raw HWND pointer from the platform layer (raw-window-handle).
/// LoadImageW only accepts a file path, so the bytes land in a temp file, get loaded,
/// and the file is removed — the HICON lives on inside the window after DestroyIcon.
pub fn set_taskbar_icon(hwnd_raw: isize, ico_bytes: &[u8]) -> bool {
    let path = std::env::temp_dir().join("pkiller-taskbar-icon.ico");
    if std::fs::write(&path, ico_bytes).is_err() {
        return false;
    }
    // NUL-terminated wide path kept alive for the duration of the unsafe block.
    let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0]).collect();
    // SAFETY: `wide` outlives the PCWSTR borrow; hwnd is gpui's live window handle;
    // the temp file exists for the load and is removed right after.
    let result = unsafe {
        let hicon = LoadImageW(
            None,
            PCWSTR(wide.as_ptr()),
            IMAGE_ICON,
            0,
            0,
            LR_LOADFROMFILE | LR_DEFAULTSIZE,
        );
        let Ok(hicon) = hicon else {
            let _ = std::fs::remove_file(&path);
            return false;
        };
        if hicon.0.is_null() {
            let _ = std::fs::remove_file(&path);
            return false;
        }
        let hwnd = HWND(hwnd_raw as *mut _);
        // ICON_SMALL = 0, ICON_BIG = 1 (WM_SETICON wParam).
        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(0)), Some(LPARAM(hicon.0 as isize)));
        SendMessageW(hwnd, WM_SETICON, Some(WPARAM(1)), Some(LPARAM(hicon.0 as isize)));
        let _ = DestroyIcon(HICON(hicon.0));
        let _ = std::fs::remove_file(&path);
        true
    };
    result
}