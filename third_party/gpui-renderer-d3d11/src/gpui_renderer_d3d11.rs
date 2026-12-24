#![cfg(target_os = "windows")]

mod directx_atlas;
mod directx_devices;
mod directx_renderer;

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use anyhow::{Context, Result};
use windows::Win32::Foundation::HWND;

use directx_devices::{DirectXDevices, try_to_recover_from_device_lost};
pub use directx_renderer::D3D11Renderer;

/// Text rendering preferences used by the D3D11 glyph shaders.
#[derive(Clone, Copy)]
pub struct FontRenderingParams {
    pub gamma_ratios: [f32; 4],
    pub grayscale_enhanced_contrast: f32,
    pub subpixel_enhanced_contrast: f32,
    pub is_bgr: bool,
}

/// Shared D3D11 devices for windows in one graphics session.
#[derive(Clone)]
pub struct D3D11Session {
    devices: DirectXDevices,
    disable_direct_composition: bool,
    invalidate_devices: Arc<AtomicBool>,
}

impl D3D11Session {
    /// Creates the device set shared by the windows of a platform instance.
    pub fn new(disable_direct_composition: bool) -> Result<Self> {
        Ok(Self {
            devices: DirectXDevices::new().context("Creating DirectX devices")?,
            disable_direct_composition,
            invalidate_devices: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Whether windows need a DirectComposition presentation target.
    pub fn uses_direct_composition(&self) -> bool {
        !self.disable_direct_composition
    }

    /// Creates the renderer for a window with the platform's font preferences.
    pub fn create_renderer(
        &self,
        hwnd: HWND,
        font_params: FontRenderingParams,
    ) -> Result<D3D11Renderer> {
        D3D11Renderer::new(
            hwnd,
            &self.devices,
            self.disable_direct_composition,
            font_params,
            self.invalidate_devices.clone(),
        )
        .context("Creating DirectX renderer")
    }

    /// Rebuilds one window's resources using the recovered session's devices.
    pub fn recover_renderer(&self, renderer: &mut D3D11Renderer) -> Result<()> {
        renderer.handle_device_lost(&self.devices)
    }

    /// True for snapshots of the same session, including after device replacement.
    pub fn same_session(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.invalidate_devices, &other.invalidate_devices)
    }

    // FastPin overlay patch: GPU introspection used by the app-facing
    // with_gpu_context/adapter_luid API. The callback types come from the
    // renamed `windows61` dependency so they unify with applications that
    // compile against `windows` 0.61; the COM pointers are borrowed across via
    // as_raw/from_raw with ManuallyDrop so no reference counts change.
    pub fn adapter_luid(&self) -> Option<(u32, i32)> {
        self.devices.adapter_luid()
    }

    pub fn is_available(&self) -> bool {
        self.devices.is_available()
    }

    pub fn with_gpu_context(
        &self,
        f: &mut dyn FnMut(
            &windows61::Win32::Graphics::Direct3D11::ID3D11Device,
            &windows61::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
        ),
    ) -> bool {
        if !self.devices.is_available() {
            return false;
        }
        let device_raw = windows::core::Interface::as_raw(&self.devices.device);
        let context_raw = windows::core::Interface::as_raw(&self.devices.device_context);
        // `from_raw` transfers ownership of the reference (no AddRef) and the
        // wrapper releases it on drop, so pin them for the duration of the
        // borrow and let the platform's own references keep the objects alive.
        let device = std::mem::ManuallyDrop::new(unsafe {
            <windows61::Win32::Graphics::Direct3D11::ID3D11Device as windows61::core::Interface>::from_raw(device_raw)
        });
        let context = std::mem::ManuallyDrop::new(unsafe {
            <windows61::Win32::Graphics::Direct3D11::ID3D11DeviceContext as windows61::core::Interface>::from_raw(
                context_raw,
            )
        });
        f(&device, &context);
        true
    }

    /// Returns a check for the frame thread. On device loss the callback receives
    /// the replacement session snapshot to install before drawing again.
    pub fn device_monitor(
        &self,
        on_recovered: impl Fn(&D3D11Session) + Send + 'static,
    ) -> impl FnMut() -> Result<()> + Send + 'static {
        self.device_monitor_with_reset_begin(|| {}, on_recovered)
    }

    /// FastPin overlay patch: like [`Self::device_monitor`], but calls
    /// `on_reset_begin` before the replacement devices are created so the app
    /// can release device-dependent state (e.g. DirectComposition freeze frame)
    /// on the main thread.
    pub fn device_monitor_with_reset_begin(
        &self,
        mut on_reset_begin: impl FnMut() + Send + 'static,
        on_recovered: impl Fn(&D3D11Session) + Send + 'static,
    ) -> impl FnMut() -> Result<()> + Send + 'static {
        let mut graphics = self.clone();
        move || {
            let device_lost = unsafe { graphics.devices.device.GetDeviceRemovedReason() };
            if let Err(error) = device_lost {
                log::error!("DirectX device lost detected: {error:?}");
            } else if !graphics.invalidate_devices.swap(false, Ordering::Acquire) {
                return Ok(());
            }

            // Recreating the device too soon after loss can leave windows blank.
            std::thread::sleep(Duration::from_millis(350));
            on_reset_begin();
            graphics.devices = try_to_recover_from_device_lost(|| {
                DirectXDevices::new()
                    .context("Failed to recreate new DirectX devices after device lost")
            })?;
            log::info!("DirectX devices successfully recreated.");

            on_recovered(&graphics);
            Ok(())
        }
    }
}
