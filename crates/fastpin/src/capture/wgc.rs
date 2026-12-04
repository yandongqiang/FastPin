use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use windows::core::{IInspectable, Interface};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Graphics::Direct3D11::{ID3D11DeviceContext, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::IDirect3DDxgiInterfaceAccess;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use crate::error::{Error, Result};

use super::d3d::{texture_desc, Gpu, RestoreGpu, TextureSlot};
use super::monitors::MonitorInfo;
use super::FRAME_WAIT;

pub struct WgcFrame {
    pub texture: ID3D11Texture2D,
    pub hdr: bool,
}

/// Free-threaded capture session waiting on its frame channel (no GPU context held).
pub struct WgcPending {
    pool: Option<Direct3D11CaptureFramePool>,
    session: Option<GraphicsCaptureSession>,
    token: i64,
    /// Option so `wait_frame` can hand the receiver to `WgcReady` even though
    /// `WgcPending` implements `Drop` (moving a field out directly is illegal).
    rx: Option<mpsc::Receiver<Direct3D11CaptureFrame>>,
    hdr: bool,
}

/// Frame arrived; still owns the pool/session until the frame is copied off the
/// GPU context. A near-black frame can be discarded and the next one taken.
pub struct WgcReady {
    frame: Option<Direct3D11CaptureFrame>,
    /// Kept alive after the first frame so a near-black frame can be discarded
    /// and the next one taken before the capture is committed.
    rx: mpsc::Receiver<Direct3D11CaptureFrame>,
    pool: Option<Direct3D11CaptureFramePool>,
    session: Option<GraphicsCaptureSession>,
    token: i64,
    hdr: bool,
}

pub fn start_monitor(
    gpu: &Gpu,
    mon: &MonitorInfo,
    want_hdr: bool,
    show_cursor: bool,
) -> Result<WgcPending> {
    gpu.ensure_current()?;
    let item = create_item_for_monitor(mon.handle)?;
    let size = item.Size()?;
    if size.Width <= 0 || size.Height <= 0 {
        return Err(Error::new("WGC item has empty size"));
    }
    let format = if want_hdr {
        DirectXPixelFormat::R16G16B16A16Float
    } else {
        DirectXPixelFormat::B8G8R8A8UIntNormalized
    };
    let device: IDirect3DDevice = gpu.winrt_device()?;
    start_item(&item, &device, format, mon.hdr && want_hdr, show_cursor)
}

pub fn wait_frame(mut pending: WgcPending) -> Result<WgcReady> {
    let rx = pending
        .rx
        .take()
        .ok_or_else(|| Error::new("WGC frame channel already taken"))?;
    let frame = rx
        .recv_timeout(FRAME_WAIT)
        .map_err(|_| Error::new("WGC produced no frame before the deadline"))?;
    Ok(WgcReady {
        frame: Some(frame),
        rx,
        pool: pending.pool.take(),
        session: pending.session.take(),
        token: pending.token,
        hdr: pending.hdr,
    })
}

impl WgcReady {
    /// Copies the next queued frame into an owned texture. The frame pool and
    /// capture session stay open, so `capture_for_action` can throw away a
    /// near-black frame and ask for another one instead of immediately falling
    /// back to DXGI (whose first present can be black too). Dropping `self`
    /// closes the session and pool.
    pub fn next_owned(
        &mut self,
        gpu: &Gpu,
        ctx: &ID3D11DeviceContext,
        timeout: Duration,
    ) -> Result<WgcFrame> {
        let frame = match self.frame.take() {
            Some(frame) => frame,
            None => self
                .rx
                .recv_timeout(timeout)
                .map_err(|_| Error::new("WGC produced no further frame before the deadline"))?,
        };
        let surface = frame.Surface()?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
        // SAFETY: `access` is a live IDirect3DDxgiInterfaceAccess cast from the frame's
        // surface; `frame` (and so the texture) stays alive until after the copy below.
        let src: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let owned = gpu.copy_to_owned(ctx, &src)?;
        drop(frame);
        Ok(WgcFrame {
            texture: owned,
            hdr: self.hdr,
        })
    }
}

impl Drop for WgcPending {
    fn drop(&mut self) {
        if let (Some(pool), Some(session)) = (self.pool.take(), self.session.take()) {
            let _ = pool.RemoveFrameArrived(self.token);
            let _ = session.Close();
            let _ = pool.Close();
        }
    }
}

impl Drop for WgcReady {
    fn drop(&mut self) {
        let _ = self.frame.take();
        if let (Some(pool), Some(session)) = (self.pool.take(), self.session.take()) {
            let _ = pool.RemoveFrameArrived(self.token);
            let _ = session.Close();
            let _ = pool.Close();
        }
    }
}

/// One long-lived capture session for a monitor, used by long-capture polling
/// instead of starting a fresh WGC item + session every tick. `latest` always
/// holds the newest frame WGC delivered; an older undelivered frame is simply
/// replaced, so the size-1 pool never starves waiting for a consumer.
pub struct WgcLive {
    pool: Option<Direct3D11CaptureFramePool>,
    session: Option<GraphicsCaptureSession>,
    token: i64,
    latest: Arc<Mutex<Option<Direct3D11CaptureFrame>>>,
    /// Device generation the WinRT device was created on. After a reset the
    /// session must be restarted; `read_latest_region` fails fast instead of handing
    /// old-device frames to the new device.
    generation: u64,
    /// Full-frame textures reused by the non-BGRA8 (HDR) tick.
    scratch: Mutex<LiveScratch>,
}

/// Tight-or-strided BGRA8 crop: pixels, width, height, row stride.
pub type Region = (Vec<u8>, u32, u32, u32);

#[derive(Default)]
struct LiveScratch {
    owned: TextureSlot,
    sdr: TextureSlot,
}

/// Starts a persistent session on `mon`, same pool/session setup as
/// `start_item` but keeping every delivered frame in `latest` instead of a
/// one-shot channel.
pub fn start_live(
    gpu: &Gpu,
    mon: &MonitorInfo,
    want_hdr: bool,
    show_cursor: bool,
) -> Result<WgcLive> {
    gpu.ensure_current()?;
    let item = create_item_for_monitor(mon.handle)?;
    let size: SizeInt32 = item.Size()?;
    if size.Width <= 0 || size.Height <= 0 {
        return Err(Error::new("WGC item has empty size"));
    }
    let format = if want_hdr {
        DirectXPixelFormat::R16G16B16A16Float
    } else {
        DirectXPixelFormat::B8G8R8A8UIntNormalized
    };
    let device: IDirect3DDevice = gpu.winrt_device()?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, format, 1, size)?;
    let session: GraphicsCaptureSession = pool.CreateCaptureSession(&item)?;
    let _ = session.SetIsBorderRequired(false);
    let _ = session.SetIsCursorCaptureEnabled(show_cursor);
    let _ = session.SetIncludeSecondaryWindows(true);

    let latest: Arc<Mutex<Option<Direct3D11CaptureFrame>>> = Arc::new(Mutex::new(None));
    let latest_handler = latest.clone();
    let token = pool.FrameArrived(
        &TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |pool, _| {
            if let Some(pool) = pool.as_ref() {
                if let Ok(frame) = pool.TryGetNextFrame() {
                    *latest_handler.lock().unwrap_or_else(|p| p.into_inner()) = Some(frame);
                }
            }
            Ok(())
        }),
    )?;

    session.StartCapture()?;
    Ok(WgcLive {
        pool: Some(pool),
        session: Some(session),
        token,
        latest,
        generation: gpu.generation(),
        scratch: Mutex::new(LiveScratch::default()),
    })
}

impl WgcLive {
    /// Polls for the first frame, only used right after `start_live`.
    pub fn wait_first(&self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if self
                .latest
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .is_some()
            {
                return true;
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Long-capture tick: crops the newest frame (if one arrived since the
    /// last call) to `(x, y, w, h)` as BGRA8. `Ok(None)` means nothing on
    /// screen changed -- not an error.
    ///
    /// SDR (BGRA8) frames: only the region is copied off the frame surface
    /// and alpha is forced opaque on the CPU, which is what the old
    /// full-frame copy + `ps_copy` blit produced. Other formats (FP16) still
    /// go through a full-frame copy and tonemap, but into two textures kept
    /// for the whole session instead of two new ones per tick.
    #[allow(clippy::too_many_arguments)]
    pub fn read_latest_region(
        &self,
        gpu: &Gpu,
        ctx: &ID3D11DeviceContext,
        sdr_white_nits: f32,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
    ) -> Result<Option<Region>> {
        if self.generation != gpu.generation() || !crate::gpu_lifecycle::is_usable(self.generation)
        {
            return Err(Error::new(format!(
                "stale WGC live session: generation {} is no longer usable",
                self.generation
            )));
        }
        let frame = self.latest.lock().unwrap_or_else(|p| p.into_inner()).take();
        let Some(frame) = frame else {
            return Ok(None);
        };
        let surface = frame.Surface()?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
        // SAFETY: `access` is a live IDirect3DDxgiInterfaceAccess cast from the frame's
        // surface; `frame` is only dropped after the texture has been read or copied.
        let src: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let _restore = RestoreGpu::new(ctx);
        if texture_desc(&src).Format == DXGI_FORMAT_B8G8R8A8_UNORM {
            // The readback maps the staging copy before returning, so the
            // region is off the surface before the frame goes back to the pool.
            let cropped = gpu.read_bgra_region_opaque(ctx, &src, x, y, w, h)?;
            drop(frame);
            return Ok(Some(cropped));
        }
        let mut scratch = self.scratch.lock().unwrap_or_else(|p| p.into_inner());
        let LiveScratch { owned, sdr } = &mut *scratch;
        let owned = gpu.copy_to_slot(ctx, &src, owned)?;
        drop(frame);
        let display = gpu.to_sdr_bgra_reusing(ctx, &owned, sdr, sdr_white_nits)?;
        gpu.read_bgra_region(ctx, &display, x, y, w, h).map(Some)
    }
}

impl Drop for WgcLive {
    fn drop(&mut self) {
        if let (Some(pool), Some(session)) = (self.pool.take(), self.session.take()) {
            let _ = pool.RemoveFrameArrived(self.token);
            let _ = session.Close();
            let _ = pool.Close();
        }
    }
}

fn create_item_for_monitor(monitor: HMONITOR) -> Result<GraphicsCaptureItem> {
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    // SAFETY: `interop` is a live activation factory; an invalid HMONITOR makes
    // CreateForMonitor return an error, not UB.
    unsafe { interop.CreateForMonitor(monitor).map_err(Into::into) }
}

fn start_item(
    item: &GraphicsCaptureItem,
    device: &IDirect3DDevice,
    format: DirectXPixelFormat,
    hdr: bool,
    show_cursor: bool,
) -> Result<WgcPending> {
    let size: SizeInt32 = item.Size()?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(device, format, 1, size)?;
    let session: GraphicsCaptureSession = pool.CreateCaptureSession(item)?;
    let _ = session.SetIsBorderRequired(false);
    let _ = session.SetIsCursorCaptureEnabled(show_cursor);
    let _ = session.SetIncludeSecondaryWindows(true);

    let (tx, rx) = mpsc::channel::<Direct3D11CaptureFrame>();
    let token = pool.FrameArrived(
        &TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |pool, _| {
            if let Some(pool) = pool.as_ref() {
                if let Ok(frame) = pool.TryGetNextFrame() {
                    let _ = tx.send(frame);
                }
            }
            Ok(())
        }),
    )?;

    session.StartCapture()?;
    Ok(WgcPending {
        pool: Some(pool),
        session: Some(session),
        token,
        rx: Some(rx),
        hdr,
    })
}
