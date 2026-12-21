mod hook;
mod instance;
mod tray;
pub(crate) mod tray_menu;

pub use hook::{
    EMERGENCY_QUIT_ID, action_from_wparam, action_wparam, apply_bindings, arm_long_double_click,
    disarm_long_double_click, hook_target, install_ll_hook, register_emergency_quit,
    register_fallback_hotkeys, set_hook_target, start_recording, stop_recording, uninstall_ll_hook,
    unpack_hotkey, unregister_fallback_hotkeys,
};
pub use instance::SingleInstance;
pub use tray::{
    TrayCommand, add_tray_icon, handle_tray, load_app_icon, remove_tray_icon,
    taskbar_created_message,
};

use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

pub fn set_dpi_aware() {
    // SAFETY: FFI only; the argument is a predefined DPI_AWARENESS_CONTEXT constant.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

use windows::Win32::UI::WindowsAndMessaging::WM_APP;

/// Carries a `HotkeyAction` in WPARAM. Posted (never sent) from the LL hook, the
/// RegisterHotKey fallback, and the tray menu, so the capture never runs inside a
/// hook callback or a TrackPopupMenu modal loop.
pub const WM_FASTPIN_HOTKEY: u32 = WM_APP;
pub const WM_TRAYICON: u32 = WM_APP + 1;
/// Posted from the tray menu so the settings window never opens inside the
/// TrackPopupMenu modal loop.
pub const WM_FASTPIN_SETTINGS: u32 = WM_APP + 2;
/// Posted by the recording hook with a packed `Hotkey` in WPARAM.
pub const WM_FASTPIN_HOTKEY_RECORDED: u32 = WM_APP + 3;
/// Posted by a pin window on right-click with the pin id in WPARAM. The
/// hidden window runs the popup menu's modal loop, where no gpui window is
/// mid-update, then hands the chosen command back to the pin.
pub const WM_FASTPIN_PIN_MENU: u32 = WM_APP + 4;
/// Posted (never sent) from `WM_TRAYICON` with the callback's LPARAM, so the
/// shell's synchronous `SendMessage` returns immediately instead of waiting
/// out our popup's modal loop — which is what leaves explorer's "busy" cursor
/// (hourglass) stuck on screen for the whole menu.
pub const WM_FASTPIN_TRAY_MENU: u32 = WM_APP + 5;
/// Posted by the long-capture mouse hook when the user double-clicks inside
/// the click-through selection; the overlay then finishes the stitch.
pub const WM_FASTPIN_LONG_DOUBLE_CLICK: u32 = WM_APP + 6;
/// Overlay-interactive sentinel. The value is fixed by the vendored gpui patch
/// (`Window::on_app_ready_sentinel`) — changing it here alone breaks the T7 mark.
pub const WM_APP_READY_SENTINEL: u32 = WM_APP + 32;

/// Native Win32 HWND of a gpui window.
///
/// Replaces the gpui 0.2.2 patch's `Window::win32_hwnd`. gpui-pre 0.3.9 does
/// not expose the raw handle from the `Window` wrapper, but `Window` implements
/// `HasWindowHandle`, whose raw handle on Windows is the HWND as an isize.
pub fn hwnd_of(window: &gpui::Window) -> windows::Win32::Foundation::HWND {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    // `Window::window_handle` (returning AnyWindowHandle) shadows the trait
    // method, so call the trait explicitly.
    let raw = HasWindowHandle::window_handle(window)
        .expect("gpui window handle")
        .as_raw();
    match raw {
        RawWindowHandle::Win32(handle) => {
            windows::Win32::Foundation::HWND(handle.hwnd.get() as *mut std::ffi::c_void)
        }
        _ => unreachable!("gpui window on Windows is always a Win32 window"),
    }
}
