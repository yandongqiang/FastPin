# Vendored gpui deltas

`third_party/gpui`, `third_party/gpui-platform-windows` and
`third_party/gpui-renderer-d3d11` are **gpui 0.3.0**,
**gpui_platform_windows 0.3.0** and **gpui_renderer_d3d11 0.3.0** from crates.io,
each with a local FastPin patch and wired in through `[patch.crates-io]` in the
workspace `Cargo.toml`.

FastPin depends on `gpui-kit = "=1.1.0"` and `gpui-component = "=1.1.0"`. The
`gpui-pre` feature name on `gpui-kit` is historical: in 1.1.0 it selects the
official `gpui 0.3.0` platform stack (`gpui`, `gpui_platform`,
`gpui_platform_windows`, `gpui_renderer_d3d11`), not `gpui-fast`. Enabling it
explicitly matters because FastPin turns off default features. The patched
crates are therefore what the app actually compiles against.

The previous `third_party/gpui-pre*` trees and their `patches/gpui-pre-*.patch`
files were removed when the app moved to gpui-kit 1.1.0 / gpui 0.3.0. The old
gpui 0.2.2 patch was already removed earlier; all of it remains in git history.

## What the patches add

`gpui-0.3.0-fastpin-overlay.patch` (257 added, 1 removed) — the platform-neutral
surface:

| File | Change |
| --- | --- |
| `Cargo.toml` | Renamed `windows61` dependency (`windows 0.61`) so the patched public API signatures use the same `windows` major that applications compile against. Type identity comes from the crate version, so `windows61::ID3D11Device` **is** the app's `windows::ID3D11Device`. |
| `src/platform.rs` | `Platform` trait: `gpu_generation`, `adapter_luid`, `with_gpu_context`, `on_gpu_reset_begin`, `on_gpu_reset_end` (windows-only, default no-op) and `release_gpu_devices`. `PlatformWindow` trait: `set_background_swap_chain`, `wait_for_commit_completion`, `on_app_ready_sentinel` (windows-only, default no-op). |
| `src/app.rs` | `App::gpu_generation / adapter_luid / with_gpu_context / on_gpu_reset_begin / on_gpu_reset_end / release_gpu_devices`. Thread-local `APP_BORROW_DEPTH` tracking on `AppRef`/`AppRefMut`, exported as `gpui::app_is_borrowed()`, plus the two regression tests (`async_try_update_backs_off_while_app_is_borrowed`, `app_borrow_flag_tracks_guards`). Also makes `App::open_window_sync` public for FastPin's synchronous window-open paths. |
| `src/app/async_context.rs` | `AsyncApp::try_update` and `AsyncApp::is_borrowed`. |
| `src/window.rs` | `Window::set_background_swap_chain / wait_for_commit_completion / on_app_ready_sentinel`. |

`gpui-platform-windows-0.3.0-fastpin-overlay.patch` (275 added, 28 removed) —
the Windows implementation:

| File | Change |
| --- | --- |
| `Cargo.toml` | Same renamed `windows61` dependency. |
| `src/dispatcher.rs` | `WindowsDispatcher::repost_wake_later`: re-posts the foreground wake message after 8 ms when the first one arrived while an `App` borrow was held. |
| `src/events.rs` | `WM_GPUI_GPU_RESET_BEGIN` (after `WM_GPUI_PRESENTABILITY_CHANGED`), the `WM_APP + 32` (0x8020) overlay-ready sentinel arm and handler, and the `handle_timer_msg` foreground-task guard. |
| `src/graphics.rs` | `unavailable` stub methods for `device_monitor_with_reset_begin`, `adapter_luid`, `with_gpu_context`, `set_background_swap_chain` and `wait_for_commit_completion` so the crate still builds without the `d3d11` feature. |
| `src/platform.rs` | `WindowsPlatformInner.gpu_generation` (bumped on the main thread next to each device swap), `PlatformCallbacks.gpu_reset_begin/end`, `WM_GPUI_GPU_RESET_BEGIN` handling, the vsync path signals reset-begin before device recreation via `device_monitor_with_reset_begin`, `with_gpu_context` (borrows the COM pointers across the 0.61/0.62 boundary via `as_raw` + `ManuallyDrop::from_raw` — no reference-count changes), `release_gpu_devices` → `detach_gpu`, and the `run_foreground_task` borrow guard. `gpu_reset_end` fires only after `state.graphics.replace(...)` and `broadcast_recovery_message(WM_GPUI_GPU_DEVICE_LOST, ...)` have completed. |
| `src/window.rs` | `Callbacks.app_ready_sentinel`, `set_background_swap_chain` (converts the 0.61 swap chain to the renderer's 0.62 type), `wait_for_commit_completion`, `on_app_ready_sentinel`. |

`gpui-renderer-d3d11-0.3.0-fastpin-overlay.patch` (144 added, 5 removed) — the
renderer:

| File | Change |
| --- | --- |
| `Cargo.toml` | Same renamed `windows61` dependency. |
| `src/directx_devices.rs` | `DirectXDevices::adapter_luid()`, `is_available()`. |
| `src/directx_renderer.rs` | **DirectComposition dual visuals**: `root_visual` contains a `freeze_visual` (below) and a `ui_visual` (above, inserted with an explicit reference to the freeze visual); `set_freeze_swap_chain(Option<&IDXGISwapChain1>)`, `wait_for_commit_completion`. Renderer-level `set_background_swap_chain` and `wait_for_commit_completion`. |
| `src/gpui_renderer_d3d11.rs` | `D3D11Session::adapter_luid`, `is_available`, `with_gpu_context` (0.61 callback types borrowed from the 0.62 COM pointers via `as_raw` + `ManuallyDrop::from_raw`), `device_monitor_with_reset_begin` (calls `on_reset_begin` after the 350 ms settle delay and before `DirectXDevices::new()`; `device_monitor` forwards an empty callback to stay API-compatible). |

`AddVisual` z-order in `directx_renderer.rs` is load-bearing and easy to get
backwards: with `referenceVisual = NULL` the meaning of `insertAbove` inverts, so
the UI visual is added with an explicit reference to the freeze visual instead.
Getting this wrong puts the opaque freeze frame on top and hides every piece of
overlay UI while every automated gate still passes.

## Why each hook exists

FastPin depends on all of it: the freeze frame is DComp visual 0 under GPUI's own
UI visual, capture shares GPUI's `ID3D11Device` (borrowed through
`App::with_gpu_context`), and the T7 perf mark is the `WM_APP+32` sentinel.
`crate::platform::WM_APP_READY_SENTINEL` must stay equal to the value in
`events.rs`.

- **GPU reset ordering** — `on_gpu_reset_begin` runs on the main thread before
  the replacement device set exists so the overlay can release device-bound
  resources (including the freeze swap chain). `on_gpu_reset_end(generation)`
  runs on the main thread after the platform installed the new `GraphicsSession`
  and broadcast `WM_GPUI_GPU_DEVICE_LOST` to every window (which rebuilds each
  renderer's DirectComposition tree), so re-attaching the freeze swap chain
  targets the new composition.
- **Re-entrant app borrow guard** — a modal Win32 loop (`MessageBoxW`,
  `TrackPopupMenu`, the tray popup loop) started inside an `App` callback can
  dispatch posted wake messages while that callback still holds the `App`
  borrow. Running foreground tasks through `AsyncApp` from there would
  double-borrow the `RefCell` and panic (aborting release builds). The platform
  checks `gpui::app_is_borrowed()` before polling foreground tasks and re-posts
  the wake later instead; `AsyncApp::try_update`/`is_borrowed` give FastPin's
  timer callbacks the same escape hatch.
- **Synchronous window creation** — upstream gpui 0.3.0's `App::open_window`
  spawns a foreground task and returns `Task<Result<WindowHandle<V>>>`. FastPin's
  overlay and pin windows must exist and have drawn their first frame before the
  opening update returns, so the patch exposes the existing synchronous
  `open_window_sync` path and FastPin calls it directly.

Deliberate omissions relative to the old gpui 0.2.2 patch:

- `WindowOptions.topmost` no longer exists; gpui 0.3.0 creates every
  `WindowKind::PopUp` with `WS_EX_TOPMOST` unconditionally, which covers all
  FastPin popup windows (overlay, pins, pin edit toolbar).
- `App::set_quit_on_last_window_close(false)` is replaced by upstream's
  `App::set_quit_mode(QuitMode::Explicit)`.
- `Window::win32_hwnd` was not re-added; FastPin derives the HWND itself via
  `crate::platform::hwnd_of` (`HasWindowHandle` → `Win32WindowHandle.hwnd`).

`App::release_gpu_devices` is currently unused by FastPin; it exists because the
plan requires an app-side release path, and maps to `detach_gpu` (vsync stop +
device drop).

## Regenerating the patches

Run from the repo root after changing anything under `third_party/gpui*`:

```bash
bash patches/regen.sh
```

The pristine crates must be in the cargo registry cache (they are: FastPin pulls
the same versions).
