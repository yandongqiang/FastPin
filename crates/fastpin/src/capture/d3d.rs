//! Shared D3D11 helpers, GPU copies, HDR tonemap pass, staging readback.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows::core::{Interface, PCSTR};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL3};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SAMPLER_DESC,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIFactory1};
use windows::Win32::System::WinRT::Direct3D11::CreateDirect3D11DeviceFromDXGIDevice;

use crate::error::{Error, Result};

/// `RowPitch * height` in u64, with the shared image ceiling. A wrapped u32
/// product would hand `from_raw_parts` a tiny slice of a much larger mapping
/// (silent corruption) or run past the mapping (an access violation that is
/// fatal with `panic = "abort"`).
fn mapped_bytes(stride: u32, height: u32) -> Result<usize> {
    let bytes = (stride as u64)
        .checked_mul(height as u64)
        .ok_or_else(|| Error::new("readback size overflow"))?;
    if bytes == 0 {
        return Ok(0);
    }
    crate::image_budget::BUDGET
        .checked_len(bytes)
        .map_err(|e| Error::new(e.to_string()))
}

const TONEMAP_HLSL: &str = r#"
Texture2D<float4> g_tex : register(t0);
SamplerState g_samp : register(s0);
cbuffer CB : register(b0) { float sdrWhite; float3 pad; }

float oetf(float c) {
    float x = abs(c);
    if (x <= 0.0031308) return c * 12.92;
    return sign(c) * (1.055 * pow(x, 1.0/2.4) - 0.055);
}

struct VSOut { float4 pos : SV_Position; float2 uv : TEXCOORD0; };

VSOut vs_main(uint id : SV_VertexID) {
    VSOut o;
    o.uv = float2((id << 1) & 2, id & 2);
    o.pos = float4(o.uv * float2(2, -2) + float2(-1, 1), 0, 1);
    return o;
}

float4 ps_main(VSOut i) : SV_Target {
    float4 c = g_tex.Sample(g_samp, i.uv);
    float scale = 80.0 / max(sdrWhite, 1.0);
    float3 l = c.rgb * scale;
    return float4(saturate(oetf(l.r)), saturate(oetf(l.g)), saturate(oetf(l.b)), 1);
}

float4 ps_copy(VSOut i) : SV_Target {
    // Alpha is forced opaque: desktop sources can hand back 0 and the PNG encoder
    // writes straight-alpha BGRA, which would save a fully transparent image.
    return float4(g_tex.Sample(g_samp, i.uv).rgb, 1);
}

float4 ps_white_lift(VSOut i) : SV_Target {
    float4 c = g_tex.Sample(g_samp, i.uv);
    float scale = sdrWhite / 80.0;
    return float4(c.rgb * scale, 1);
}
"#;

enum BlitMode {
    Copy,
    Tonemap,
    WhiteLift,
}

static GPU_SHADERS: Mutex<Option<GpuShaders>> = Mutex::new(None);

#[derive(Clone)]
pub struct GpuShaders {
    generation: u64,
    vs: ID3D11VertexShader,
    ps_tonemap: ID3D11PixelShader,
    ps_copy: ID3D11PixelShader,
    ps_white_lift: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
}

impl GpuShaders {
    pub fn get_or_compile(generation: u64, device: &ID3D11Device) -> Result<Self> {
        let mut slot = GPU_SHADERS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(existing) = slot.as_ref() {
            if existing.generation == generation {
                return Ok(existing.clone());
            }
        }
        let compiled = Self::compile(generation, device)?;
        *slot = Some(compiled.clone());
        Ok(compiled)
    }

    fn compile(generation: u64, device: &ID3D11Device) -> Result<Self> {
        let vs = compile_vs(device)?;
        let ps_tonemap = compile_ps(device, "ps_main")?;
        let ps_copy = compile_ps(device, "ps_copy")?;
        let ps_white_lift = compile_ps(device, "ps_white_lift")?;
        // SAFETY: `device` is a live ID3D11Device borrowed from the caller; `desc` is a fully
        // initialised local and `s` an out-param local that outlives the synchronous call.
        let sampler = unsafe {
            let desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: windows::Win32::Graphics::Direct3D11::D3D11_TEXTURE_ADDRESS_CLAMP,
                ComparisonFunc: windows::Win32::Graphics::Direct3D11::D3D11_COMPARISON_NEVER,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut s = None;
            device.CreateSamplerState(&desc, Some(&mut s))?;
            s.ok_or_else(|| Error::new("CreateSamplerState"))?
        };
        Ok(Self {
            generation,
            vs,
            ps_tonemap,
            ps_copy,
            ps_white_lift,
            sampler,
        })
    }
}

pub fn drop_gpu_resources() {
    *GPU_SHADERS.lock().unwrap_or_else(|p| p.into_inner()) = None;
}

/// RAII guard for the shared (GPUI) immediate context. It saves the render
/// target and PS SRV slot 0 it found, clears only those slots for the duration
/// of the D3D work, and puts them back on drop. `ClearState()` used to be called
/// here, which wiped shaders/viewports/samplers GPUI still believed were bound.
pub struct RestoreGpu<'a> {
    ctx: &'a ID3D11DeviceContext,
    target: Option<ID3D11RenderTargetView>,
    srv: Option<ID3D11ShaderResourceView>,
}

impl<'a> RestoreGpu<'a> {
    pub fn new(ctx: &'a ID3D11DeviceContext) -> Self {
        let mut target: Option<ID3D11RenderTargetView> = None;
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        // SAFETY: `ctx` is a live context borrowed for 'a (the GPUI immediate context, used
        // inside `with_gpu_context`). Each getter gets a one-element slice over a local
        // `Option`, matching the single slot it fills.
        unsafe {
            ctx.OMGetRenderTargets(Some(std::slice::from_mut(&mut target)), None);
            ctx.PSGetShaderResources(0, Some(std::slice::from_mut(&mut srv)));
        }
        Self { ctx, target, srv }
    }
}

impl Drop for RestoreGpu<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.ctx` is still borrowed for 'a, so the context is alive; the slices
        // hold one view each (or `None`) for the single slot being restored.
        unsafe {
            self.ctx
                .PSSetShaderResources(0, Some(&[None::<ID3D11ShaderResourceView>]));
            self.ctx.OMSetRenderTargets(None, None);
            self.ctx.PSSetShaderResources(0, Some(&[self.srv.take()]));
            self.ctx
                .OMSetRenderTargets(Some(&[self.target.take()]), None);
        }
    }
}

/// CPU-readable staging texture reused across readbacks. Recreated only when
/// the requested region size (or format) changes.
struct Staging {
    tex: ID3D11Texture2D,
    w: u32,
    h: u32,
    format: DXGI_FORMAT,
    /// Raw `IUnknown` of the device this texture lives on. A staging texture can
    /// only be copied into by a context on the same device, and that copy fails
    /// silently, so a cached staging texture must never outlive its device.
    device: usize,
}

/// One reusable GPU texture (shader resource + render target, default usage),
/// recreated only when the size, format or device changes. Long capture keeps
/// two of these for its HDR tick instead of allocating two full-screen
/// textures every 150 ms.
#[derive(Default)]
pub(crate) struct TextureSlot {
    tex: Option<(ID3D11Texture2D, u32, u32, DXGI_FORMAT, usize)>,
}

// TEMP-DIAG (remove): one-shot device-identity log plus a 1 s throttle for the
// independent readback path (it copies a whole 4K texture per run).
static DIAG_DEVICE_LOGGED: AtomicBool = AtomicBool::new(false);
static DIAG_INDEPENDENT_AT: Mutex<Option<std::time::Instant>> = Mutex::new(None);

#[derive(Clone)]
pub struct Gpu {
    pub device: ID3D11Device,
    /// Device generation this handle was bound on. Never mix resources across
    /// generations: after a reset the old COM pointers fail on the new device.
    generation: u64,
    vs: ID3D11VertexShader,
    ps_tonemap: ID3D11PixelShader,
    ps_copy: ID3D11PixelShader,
    ps_white_lift: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    /// One dynamic cbuffer reused for every tonemap/white-lift blit. Creating
    /// a 16-byte buffer per capture per monitor was pure GPU allocation churn.
    /// Shared across clones; a device reset rebuilds `Gpu` with a fresh slot.
    cbuffer: Arc<Mutex<Option<windows::Win32::Graphics::Direct3D11::ID3D11Buffer>>>,
    /// Private readback staging texture, cached by region size/format so the
    /// mouse-move magnifier path does not allocate a texture per call.
    staging: Arc<Mutex<Option<Staging>>>,
}

impl Gpu {
    pub fn bind(device: &ID3D11Device, shaders: &GpuShaders) -> Self {
        Self {
            device: device.clone(),
            generation: shaders.generation,
            vs: shaders.vs.clone(),
            ps_tonemap: shaders.ps_tonemap.clone(),
            ps_copy: shaders.ps_copy.clone(),
            ps_white_lift: shaders.ps_white_lift.clone(),
            sampler: shaders.sampler.clone(),
            cbuffer: Arc::new(Mutex::new(None)),
            staging: Arc::new(Mutex::new(None)),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Rejects a handle created on a device generation that has since been
    /// replaced. Every public GPU operation starts with this check.
    pub fn ensure_current(&self) -> Result<()> {
        if crate::gpu_lifecycle::is_usable(self.generation) {
            Ok(())
        } else {
            Err(Error::new(format!(
                "stale GPU resource: generation {} is no longer usable",
                self.generation
            )))
        }
    }

    /// Called on a failed D3D call: distinguishes a lost device from an
    /// ordinary bad-argument failure and drives the reset state machine.
    fn note_failure(&self) {
        let _ = crate::gpu_lifecycle::note_failed_device_operation(&self.device);
    }

    pub fn winrt_device(&self) -> Result<windows::Graphics::DirectX::Direct3D11::IDirect3DDevice> {
        let dxgi: IDXGIDevice = self.device.cast()?;
        // SAFETY: `dxgi` is a valid IDXGIDevice just obtained by `cast()` from our live
        // D3D11 device; the WinRT wrapper takes its own reference.
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? };
        inspectable.cast().map_err(Into::into)
    }

    pub fn copy_to_owned(
        &self,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
    ) -> Result<ID3D11Texture2D> {
        self.ensure_current()?;
        let desc = texture_desc(src);
        let owned = match create_texture(
            &self.device,
            desc.Width,
            desc.Height,
            desc.Format,
            D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET,
            D3D11_USAGE_DEFAULT,
            0,
        ) {
            Ok(tex) => tex,
            Err(e) => {
                self.note_failure();
                return Err(e);
            }
        };
        // SAFETY: `owned` was just created on `self.device` with `src`'s size and format,
        // as CopyResource requires; `ctx` is the caller's live context for that device.
        unsafe {
            ctx.CopyResource(&owned, src);
        }
        Ok(owned)
    }

    /// GPU tonemap FP16 scRGB → BGRA8. SDR BGRA sources are GPU-copied, never a CPU round-trip.
    pub fn to_sdr_bgra(
        &self,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        sdr_white_nits: f32,
    ) -> Result<ID3D11Texture2D> {
        self.ensure_current()?;
        let desc = texture_desc(src);
        let dest = match create_texture(
            &self.device,
            desc.Width,
            desc.Height,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET,
            D3D11_USAGE_DEFAULT,
            0,
        ) {
            Ok(tex) => tex,
            Err(e) => {
                self.note_failure();
                return Err(e);
            }
        };
        self.sdr_blit(ctx, src, &dest, sdr_white_nits)?;
        Ok(dest)
    }

    /// `to_sdr_bgra` into a reused destination: the texture in `slot` is kept
    /// across calls and only recreated when the source size changes.
    pub(crate) fn to_sdr_bgra_reusing(
        &self,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        slot: &mut TextureSlot,
        sdr_white_nits: f32,
    ) -> Result<ID3D11Texture2D> {
        self.ensure_current()?;
        let desc = texture_desc(src);
        let dest = self.slot_texture(slot, desc.Width, desc.Height, DXGI_FORMAT_B8G8R8A8_UNORM)?;
        self.sdr_blit(ctx, src, &dest, sdr_white_nits)?;
        Ok(dest)
    }

    /// `copy_to_owned` into a reused texture (see `TextureSlot`).
    pub(crate) fn copy_to_slot(
        &self,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        slot: &mut TextureSlot,
    ) -> Result<ID3D11Texture2D> {
        self.ensure_current()?;
        let desc = texture_desc(src);
        let owned = self.slot_texture(slot, desc.Width, desc.Height, desc.Format)?;
        // SAFETY: `slot_texture` returns a texture on `self.device` matching `src`'s
        // width, height and format, so CopyResource's same-size/format rule holds.
        unsafe {
            ctx.CopyResource(&owned, src);
        }
        Ok(owned)
    }

    fn slot_texture(
        &self,
        slot: &mut TextureSlot,
        w: u32,
        h: u32,
        format: DXGI_FORMAT,
    ) -> Result<ID3D11Texture2D> {
        let device = self.device.as_raw() as usize;
        if let Some((tex, sw, sh, sf, sd)) = &slot.tex {
            if (*sw, *sh, *sf, *sd) == (w, h, format, device) {
                return Ok(tex.clone());
            }
        }
        slot.tex = None;
        let tex = match create_texture(
            &self.device,
            w,
            h,
            format,
            D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET,
            D3D11_USAGE_DEFAULT,
            0,
        ) {
            Ok(tex) => tex,
            Err(e) => {
                self.note_failure();
                return Err(e);
            }
        };
        slot.tex = Some((tex.clone(), w, h, format, device));
        Ok(tex)
    }

    /// Full-size blit of `src` into the BGRA8 `dest`: tonemap for FP16,
    /// opaque copy (`ps_copy`) otherwise.
    fn sdr_blit(
        &self,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        dest: &ID3D11Texture2D,
        sdr_white_nits: f32,
    ) -> Result<()> {
        let desc = texture_desc(src);
        let hdr = desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
        let mode = if hdr {
            BlitMode::Tonemap
        } else {
            BlitMode::Copy
        };
        self.blit(
            ctx,
            src,
            dest,
            (0, 0, desc.Width, desc.Height),
            mode,
            sdr_white_nits,
        )?;
        // TEMP-DIAG (remove): confirms which blit ran for this capture.
        crate::perf::log_diag(&format!(
            "[diag] to_sdr_bgra src={}x{} src_fmt={:?} hdr={hdr} mode={} -> dest {}x{}",
            desc.Width,
            desc.Height,
            desc.Format,
            if hdr { "tonemap" } else { "ps_copy" },
            desc.Width,
            desc.Height
        ));
        Ok(())
    }

    /// Draw SDR BGRA8 (or FP16 SDR) into an FP16 composite with `rgb * (sdrWhite/80)`.
    /// Must not CopySubresourceRegion across formats.
    pub(super) fn white_lift_into(
        &self,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        dest: &ID3D11Texture2D,
        dst_x: u32,
        dst_y: u32,
        sdr_white: f32,
    ) -> Result<()> {
        self.ensure_current()?;
        let desc = texture_desc(src);
        self.blit(
            ctx,
            src,
            dest,
            (dst_x, dst_y, desc.Width, desc.Height),
            BlitMode::WhiteLift,
            sdr_white,
        )
    }

    fn blit(
        &self,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        dest: &ID3D11Texture2D,
        dest_rect: (u32, u32, u32, u32),
        mode: BlitMode,
        sdr_white: f32,
    ) -> Result<()> {
        let _restore = RestoreGpu::new(ctx);
        let (dst_x, dst_y, w, h) = dest_rect;
        // SAFETY: `src`/`dest` are live textures and every view/state is created on
        // `self.device` and checked before use. The cbuffer is 16 bytes and Map succeeded,
        // so writing one f32 to `pData` is in bounds. `_restore` puts GPUI's slots back.
        unsafe {
            let mut srv = None;
            if let Err(e) = self
                .device
                .CreateShaderResourceView(src, None, Some(&mut srv))
            {
                self.note_failure();
                return Err(e.into());
            }
            let srv = srv.ok_or_else(|| Error::new("SRV"))?;
            let mut rtv = None;
            if let Err(e) = self
                .device
                .CreateRenderTargetView(dest, None, Some(&mut rtv))
            {
                self.note_failure();
                return Err(e.into());
            }
            let rtv: ID3D11RenderTargetView = rtv.ok_or_else(|| Error::new("RTV"))?;

            let vp = D3D11_VIEWPORT {
                TopLeftX: dst_x as f32,
                TopLeftY: dst_y as f32,
                Width: w as f32,
                Height: h as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            };
            ctx.RSSetViewports(Some(&[vp]));
            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            ctx.VSSetShader(&self.vs, None);
            let ps = match mode {
                BlitMode::Tonemap => &self.ps_tonemap,
                BlitMode::WhiteLift => &self.ps_white_lift,
                BlitMode::Copy => &self.ps_copy,
            };
            ctx.PSSetShader(ps, None);
            // GPUI 和我们共用这个 context，它画完一帧后会把自己的混合/深度状态
            // 留在上面。最后一次若画的是 subpixel 文字，混合状态是双源
            // SRC1_COLOR 且不写 alpha：我们的 ps_copy 没有第二个输出，结果就是
            // 新建的全零目标纹理原封不动，整张 sdr_display 全零（diag.log 里
            // composite nonzero 正常、sdr_display nonzero=0 正是这样）。
            // 所以每次 blit 都显式设成不混合、全通道写、不做深度测试。
            // GPUI 每次 draw 前都会通过 set_pipeline_state 重设这两项，不需要恢复。
            {
                use windows::Win32::Graphics::Direct3D11::{
                    D3D11_BLEND_DESC, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD, D3D11_BLEND_ZERO,
                    D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_COMPARISON_ALWAYS,
                    D3D11_DEFAULT_STENCIL_READ_MASK, D3D11_DEFAULT_STENCIL_WRITE_MASK,
                    D3D11_DEPTH_STENCILOP_DESC, D3D11_DEPTH_STENCIL_DESC,
                    D3D11_DEPTH_WRITE_MASK_ZERO, D3D11_STENCIL_OP_KEEP,
                };
                let mut bd = D3D11_BLEND_DESC::default();
                bd.RenderTarget[0].BlendEnable = false.into();
                bd.RenderTarget[0].SrcBlend = D3D11_BLEND_ONE;
                bd.RenderTarget[0].DestBlend = D3D11_BLEND_ZERO;
                bd.RenderTarget[0].BlendOp = D3D11_BLEND_OP_ADD;
                bd.RenderTarget[0].SrcBlendAlpha = D3D11_BLEND_ONE;
                bd.RenderTarget[0].DestBlendAlpha = D3D11_BLEND_ZERO;
                bd.RenderTarget[0].BlendOpAlpha = D3D11_BLEND_OP_ADD;
                bd.RenderTarget[0].RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;
                let mut blend = None;
                if let Err(e) = self.device.CreateBlendState(&bd, Some(&mut blend)) {
                    self.note_failure();
                    return Err(e.into());
                }
                let blend = blend.ok_or_else(|| Error::new("blend state"))?;
                let op = D3D11_DEPTH_STENCILOP_DESC {
                    StencilFailOp: D3D11_STENCIL_OP_KEEP,
                    StencilDepthFailOp: D3D11_STENCIL_OP_KEEP,
                    StencilPassOp: D3D11_STENCIL_OP_KEEP,
                    StencilFunc: D3D11_COMPARISON_ALWAYS,
                };
                let dd = D3D11_DEPTH_STENCIL_DESC {
                    DepthEnable: false.into(),
                    DepthWriteMask: D3D11_DEPTH_WRITE_MASK_ZERO,
                    DepthFunc: D3D11_COMPARISON_ALWAYS,
                    StencilEnable: false.into(),
                    StencilReadMask: D3D11_DEFAULT_STENCIL_READ_MASK as u8,
                    StencilWriteMask: D3D11_DEFAULT_STENCIL_WRITE_MASK as u8,
                    FrontFace: op,
                    BackFace: op,
                };
                let mut depth = None;
                if let Err(e) = self.device.CreateDepthStencilState(&dd, Some(&mut depth)) {
                    self.note_failure();
                    return Err(e.into());
                }
                let depth = depth.ok_or_else(|| Error::new("depth state"))?;
                ctx.OMSetBlendState(&blend, None, 0xFFFFFFFF);
                ctx.OMSetDepthStencilState(&depth, 0);
            }
            if !matches!(mode, BlitMode::Copy) {
                // Reuse one dynamic cbuffer and just rewrite sdrWhite; the old
                // path created (and destroyed) a buffer for every single blit.
                let cb = {
                    let mut slot = self.cbuffer.lock().unwrap_or_else(|e| e.into_inner());
                    if slot.is_none() {
                        *slot = Some(create_cbuffer(&self.device, &[1.0; 4])?);
                    }
                    slot.as_ref().cloned().expect("cbuffer just created")
                };
                {
                    use windows::Win32::Graphics::Direct3D11::{
                        D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_WRITE_DISCARD,
                    };
                    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                    ctx.Map(&cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
                    *(mapped.pData as *mut f32) = sdr_white.max(1.0);
                    ctx.Unmap(&cb, 0);
                }
                ctx.PSSetConstantBuffers(0, Some(&[Some(cb)]));
            }
            ctx.PSSetShaderResources(0, Some(&[Some(srv)]));
            ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            ctx.IASetPrimitiveTopology(
                windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
            );
            ctx.Draw(3, 0);
        }
        Ok(())
    }

    /// 近黑检测：沿整张图均匀取 16 条单行条带，每条再横向均匀取 64 点，
    /// 组成 64×16 的样本图交给 [`crate::black`] 的探测器。以前只读左上角
    /// 64×64（1080p 下只覆盖 0.2% 画面）：第一帧全黑但左上角恰好有个亮点时
    /// 会被误判成正常帧，这就是「偶尔复制出黑图、重新截图就好了」的来源。
    ///
    /// 读回失败按「不可用」处理（返回 true → 调用方重试 / 走兜底），绝不能像
    /// 以前那样 fail-open 直接把未知帧当成好帧。
    pub fn texture_is_near_black(&self, ctx: &ID3D11DeviceContext, src: &ID3D11Texture2D) -> bool {
        const ROWS: u32 = 16;
        const COLS: u32 = 64;
        let desc = texture_desc(src);
        if desc.Width == 0 || desc.Height == 0 {
            return true;
        }
        let hdr = desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
        let bpp = if hdr { 8usize } else { 4usize };
        let cols = desc.Width.min(COLS);
        let mut packed = vec![0u8; (cols as usize * ROWS as usize) * bpp];
        for row in 0..ROWS {
            let y = if ROWS > 1 {
                row * (desc.Height - 1) / (ROWS - 1)
            } else {
                0
            };
            // One scanline per strip: 16 small readbacks instead of a full
            // 4K map, while still covering every row band of the frame.
            let (px, _, _, _) = match self.read_raw_region(ctx, src, 0, y, desc.Width, 1) {
                Ok(v) => v,
                Err(_) => return true,
            };
            for col in 0..cols {
                let x = if cols > 1 {
                    col * (desc.Width - 1) / (cols - 1)
                } else {
                    0
                } as usize
                    * bpp;
                if x + bpp > px.len() {
                    return true;
                }
                let dst = ((row * cols + col) as usize) * bpp;
                packed[dst..dst + bpp].copy_from_slice(&px[x..x + bpp]);
            }
        }
        let stride = cols as usize * bpp;
        // 逐条投票而不是整幅求平均：一条亮的任务栏 / 通知不该让其余 15 条
        // 全黑的失败帧被当成正常画面。允许 2 条例外，避免暗色桌面误判。
        let mut dark_rows = 0;
        for row in 0..ROWS {
            let start = row as usize * stride;
            let row_px = &packed[start..];
            let dark = if hdr {
                crate::black::is_near_black_fp16(row_px, cols, 1, stride)
            } else {
                crate::black::is_near_black_bgra(row_px, cols, 1, stride)
            };
            if dark {
                dark_rows += 1;
            }
        }
        dark_rows >= ROWS.saturating_sub(2)
    }

    // TEMP-DIAG (remove): prove whether the device our resources live on is the
    // same object as the one behind `ctx`. `CopySubresourceRegion` returns `()`
    // and drops a cross-device copy silently, so this is the first thing to check
    // when a readback comes back all zero. Logs once per process.
    fn diag_log_device(&self, ctx: &ID3D11DeviceContext) {
        if DIAG_DEVICE_LOGGED.swap(true, Ordering::Relaxed) {
            return;
        }
        // SAFETY: `ctx` is a live context borrowed from the caller; GetDevice only
        // returns an AddRef'd interface.
        let ctx_ptr = match unsafe { ctx.GetDevice() } {
            Ok(dev) => dev.as_raw() as usize,
            Err(_) => 0,
        };
        let self_ptr = self.device.as_raw() as usize;
        // SAFETY: plain query on the live `ctx`; no pointer arguments.
        let ctx_type = unsafe { ctx.GetType() };
        crate::perf::log_diag(&format!(
            "[diag] readback devices: ctx_dev=0x{ctx_ptr:x} self_dev=0x{self_ptr:x} same={} ctx_type={:?}",
            ctx_ptr == self_ptr,
            ctx_type
        ));
    }

    // TEMP-DIAG (remove): independent readback on a throwaway staging texture
    // created from `ctx`'s own device. Copies the whole texture with
    // `CopyResource` (not a boxed `CopySubresourceRegion`) and counts nonzero
    // bytes. If the cached-staging path returns zero while this returns nonzero,
    // the copy is the culprit rather than a zeroed source texture. Throttled to
    // once a second because it stages the full texture.
    fn diag_independent_readback(
        &self,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
    ) -> Option<usize> {
        let desc = texture_desc(src);
        if desc.Width == 0 || desc.Height == 0 {
            return None;
        }
        {
            let mut last = DIAG_INDEPENDENT_AT
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let now = std::time::Instant::now();
            if let Some(prev) = *last {
                if now.duration_since(prev) < std::time::Duration::from_secs(1) {
                    return None;
                }
            }
            *last = Some(now);
        }
        // SAFETY: `ctx` is a live context borrowed from the caller; GetDevice only
        // returns an AddRef'd interface.
        let device = unsafe { ctx.GetDevice() }.ok()?;
        let bpp = if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            8
        } else {
            4
        };
        let staging = create_texture(
            &device,
            desc.Width,
            desc.Height,
            desc.Format,
            Default::default(),
            D3D11_USAGE_STAGING,
            D3D11_CPU_ACCESS_READ.0 as u32,
        )
        .ok()?;
        // SAFETY: `staging` was created on `ctx`'s own device with `src`'s size/format.
        // The mapped slice is RowPitch*Height bytes (null/zero checked), each row read is
        // bounds-checked against it, and Unmap runs on every path after a successful Map.
        unsafe {
            ctx.CopyResource(&staging, src);
            ctx.Flush();
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if ctx
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .is_err()
            {
                return None;
            }
            let row_pitch = mapped.RowPitch as usize;
            let size = mapped_bytes(mapped.RowPitch, desc.Height).unwrap_or(0);
            let mut nonzero = 0usize;
            if size != 0 && !mapped.pData.is_null() {
                let slice = std::slice::from_raw_parts(mapped.pData as *const u8, size);
                let tight = desc.Width as usize * bpp;
                for row in 0..desc.Height as usize {
                    let start = row * row_pitch;
                    if start + tight > size {
                        break;
                    }
                    nonzero += slice[start..start + tight]
                        .iter()
                        .filter(|&&b| b != 0)
                        .count();
                }
            }
            ctx.Unmap(&staging, 0);
            Some(nonzero)
        }
    }

    fn read_raw_region(
        &self,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
    ) -> Result<(Vec<u8>, u32, u32, u32)> {
        self.ensure_current()?;
        self.diag_log_device(ctx);
        let desc = texture_desc(src);
        // 越界请求必须报错：静默裁剪会产出尺寸不符的图，调用方（尤其是长截图
        // 与显示器热插拔后的裁剪）无从知道画面缺了一块。image_budget 的其它
        // 路径同样要求拒绝而非 clamp，这里保持一致。
        if !readback_region_fits(x, y, w, h, desc.Width, desc.Height) {
            return Err(Error::new(format!(
                "readback region ({x}, {y}, {w}, {h}) is outside texture {}x{}",
                desc.Width, desc.Height
            )));
        }
        let bpp = if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            8
        } else {
            4
        };
        // Reuse one staging texture per region size/format: the magnifier reads
        // a new rectangle on every mouse-move, and a per-call CreateTexture2D was
        // GPU allocation churn. The guard is held across copy+map so concurrent
        // readbacks cannot map the same staging texture.
        let mut slot = self.staging.lock().unwrap_or_else(|p| p.into_inner());
        let device_id = self.device.as_raw() as usize;
        let stale = !matches!(
            slot.as_ref(),
            Some(s) if s.w == w && s.h == h && s.format == desc.Format && s.device == device_id
        );
        if stale {
            let tex = match create_texture(
                &self.device,
                w,
                h,
                desc.Format,
                Default::default(),
                D3D11_USAGE_STAGING,
                D3D11_CPU_ACCESS_READ.0 as u32,
            ) {
                Ok(tex) => tex,
                Err(e) => {
                    drop(slot);
                    self.note_failure();
                    return Err(e);
                }
            };
            *slot = Some(Staging {
                tex,
                w,
                h,
                format: desc.Format,
                device: device_id,
            });
        }
        let staging = slot.as_ref().map(|s| s.tex.clone()).expect("staging");
        // Only the requested crop rectangle is copied, not the whole 4K texture.
        let (pixels, all_zero) = self.copy_region_and_map(ctx, &staging, src, x, y, w, h, bpp)?;
        if !all_zero {
            return Ok((pixels, w, h, (w as usize * bpp) as u32));
        }
        // TEMP-DIAG (remove): first crop copy was all zero — record src identity.
        crate::perf::log_diag(&format!(
            "[diag] readback zero: region=({x},{y},{w},{h}) src={}x{} fmt={:?}",
            desc.Width, desc.Height, desc.Format
        ));
        // TEMP-DIAG (remove): compare against an independent whole-texture
        // readback on the context's own device.
        if let Some(n) = self.diag_independent_readback(ctx, src) {
            crate::perf::log_diag(&format!("[diag] independent readback nonzero={n}"));
        }
        // 共享上下文上区域拷贝偶尔落空（暂存纹理保持初始的全零）。Flush 后
        // 重试一次；只重试一次，免得真正的全黑画面变成死循环。
        let (pixels, retry_zero) = self.copy_region_and_map(ctx, &staging, src, x, y, w, h, bpp)?;
        crate::perf::log_diag(&format!("[diag] readback retry zero={retry_zero}"));
        Ok((pixels, w, h, (w as usize * bpp) as u32))
    }

    /// Copy one rectangle into `staging`, commit it, map it back and repack the
    /// tightly packed rows (the mapped row pitch is 256-byte aligned). Returns
    /// the pixels plus whether every byte was zero.
    #[allow(clippy::too_many_arguments)]
    fn copy_region_and_map(
        &self,
        ctx: &ID3D11DeviceContext,
        staging: &ID3D11Texture2D,
        src: &ID3D11Texture2D,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        bpp: usize,
    ) -> Result<(Vec<u8>, bool)> {
        // SAFETY: the caller checked the box with `readback_region_fits` and `staging` is
        // w x h in `src`'s format. The mapped slice covers RowPitch*h bytes and is null/size
        // checked; rows of w*bpp <= RowPitch are copied, and every exit after Map unmaps.
        unsafe {
            let src_box = D3D11_BOX {
                left: x,
                top: y,
                front: 0,
                right: x + w,
                bottom: y + h,
                back: 1,
            };
            ctx.CopySubresourceRegion(staging, 0, 0, 0, 0, src, 0, Some(&src_box));
            // 提交拷贝：不 Flush 时 Map 可能读到尚未写入的全零暂存纹理。
            ctx.Flush();
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if let Err(e) = ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) {
                self.note_failure();
                return Err(e.into());
            }
            let row_pitch = mapped.RowPitch as usize;
            let size = match mapped_bytes(mapped.RowPitch, h) {
                Ok(size) => size,
                Err(e) => {
                    ctx.Unmap(staging, 0);
                    return Err(e);
                }
            };
            if size == 0 || mapped.pData.is_null() {
                ctx.Unmap(staging, 0);
                return Err(Error::new("readback mapping is empty"));
            }
            let mapped_slice = std::slice::from_raw_parts(mapped.pData as *const u8, size);
            let tight = w as usize * bpp;
            let mut pixels = vec![0u8; tight * h as usize];
            for row in 0..h as usize {
                let start = row * row_pitch;
                pixels[row * tight..(row + 1) * tight]
                    .copy_from_slice(&mapped_slice[start..start + tight]);
            }
            ctx.Unmap(staging, 0);
            let all_zero = pixels.iter().all(|&b| b == 0);
            Ok((pixels, all_zero))
        }
    }

    /// BGRA8 only — every caller reads back `CapturedDesktop::sdr_display`, which
    /// `to_sdr_bgra` has already tonemapped.
    #[cfg(test)]
    pub fn read_bgra(
        &self,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
    ) -> Result<(Vec<u8>, u32, u32, u32)> {
        self.ensure_current()?;
        let desc = texture_desc(src);
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(Error::new("read_bgra expects a BGRA8 texture"));
        }
        self.read_raw_region(ctx, src, 0, 0, desc.Width, desc.Height)
    }

    /// 诊断用：从源帧抽 4 条整行横带统计非零字节，用来区分「源帧本身全是 0」
    /// 与「区域拷贝把内容丢了」。4 行的读回量很小，且横跨整帧而不是只取角落。
    pub fn sample_frame_nonzero(
        &self,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
    ) -> Result<usize> {
        let desc = texture_desc(src);
        if desc.Width == 0 || desc.Height == 0 {
            return Ok(0);
        }
        let mut nonzero = 0;
        for i in 0..4u32 {
            let y = if desc.Height > 1 {
                i * (desc.Height - 1) / 3
            } else {
                0
            };
            let (px, _, _, _) = self.read_raw_region(ctx, src, 0, y, desc.Width, 1)?;
            nonzero += px.iter().filter(|&&b| b != 0).count();
        }
        Ok(nonzero)
    }

    /// One staging texture, one copy. Called per mouse-move for the magnifier and
    /// once per export for the full crop, so a second round-trip is not free.
    pub fn read_bgra_region(
        &self,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
    ) -> Result<(Vec<u8>, u32, u32, u32)> {
        if texture_desc(src).Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(Error::new("read_bgra_region expects a BGRA8 texture"));
        }
        self.read_raw_region(ctx, src, x, y, w, h)
    }

    /// `read_bgra_region` with alpha forced to 255 on the CPU: the same pixels
    /// `to_sdr_bgra` (`ps_copy`) + `read_bgra_region` produce for a BGRA8
    /// source, without the full-frame GPU copy in between. Only the region is
    /// copied off `src`.
    pub(crate) fn read_bgra_region_opaque(
        &self,
        ctx: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
    ) -> Result<(Vec<u8>, u32, u32, u32)> {
        let (mut px, w, h, stride) = self.read_bgra_region(ctx, src, x, y, w, h)?;
        force_opaque(&mut px);
        Ok((px, w, h, stride))
    }
}

/// Sets every pixel's alpha byte (BGRA, tight 4-byte pixels) to 255.
fn force_opaque(px: &mut [u8]) {
    for a in px.iter_mut().skip(3).step_by(4) {
        *a = 255;
    }
}

/// 只读回弹必须完整落在纹理内；任何越界、零尺寸或加法溢出都拒绝，绝不
/// 静默裁剪成更小的图。
fn readback_region_fits(x: u32, y: u32, w: u32, h: u32, tex_w: u32, tex_h: u32) -> bool {
    if w == 0 || h == 0 || x >= tex_w || y >= tex_h {
        return false;
    }
    x.checked_add(w).is_some_and(|right| right <= tex_w)
        && y.checked_add(h).is_some_and(|bottom| bottom <= tex_h)
}

pub fn texture_desc(tex: &ID3D11Texture2D) -> D3D11_TEXTURE2D_DESC {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `tex` is a live texture reference; `desc` is a local out-param.
    unsafe { tex.GetDesc(&mut desc) };
    desc
}

pub fn create_texture(
    device: &ID3D11Device,
    w: u32,
    h: u32,
    format: DXGI_FORMAT,
    bind: windows::Win32::Graphics::Direct3D11::D3D11_BIND_FLAG,
    usage: windows::Win32::Graphics::Direct3D11::D3D11_USAGE,
    cpu: u32,
) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: usage,
        BindFlags: bind.0 as u32,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    };
    let mut tex = None;
    // SAFETY: `device` is live; `desc` is a fully initialised local, no initial data
    // is passed, and `tex` is a local out-param.
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex))? };
    tex.ok_or_else(|| Error::new("CreateTexture2D"))
}

fn compile_vs(device: &ID3D11Device) -> Result<ID3D11VertexShader> {
    let blob = compile("vs_main", "vs_5_0")?;
    let mut vs = None;
    // SAFETY: `blob` is a live ID3DBlob from D3DCompile, so pointer+size describe its
    // buffer; `blob` is kept alive until after CreateVertexShader has copied the bytecode.
    unsafe {
        let slice =
            std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize());
        device.CreateVertexShader(slice, None, Some(&mut vs))?;
    }
    let _blob = blob; // drop after Create*Shader
    vs.ok_or_else(|| Error::new("CreateVertexShader"))
}

fn compile_ps(device: &ID3D11Device, entry: &str) -> Result<ID3D11PixelShader> {
    let blob = compile(entry, "ps_5_0")?;
    let mut ps = None;
    // SAFETY: `blob` is a live ID3DBlob from D3DCompile, so pointer+size describe its
    // buffer; `blob` is kept alive until after CreatePixelShader has copied the bytecode.
    unsafe {
        let slice =
            std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize());
        device.CreatePixelShader(slice, None, Some(&mut ps))?;
    }
    let _blob = blob; // drop after Create*Shader
    ps.ok_or_else(|| Error::new("CreatePixelShader"))
}

fn compile(entry: &str, target: &str) -> Result<windows::Win32::Graphics::Direct3D::ID3DBlob> {
    let mut blob = None;
    let mut err = None;
    let entry_z = std::ffi::CString::new(entry).unwrap();
    let target_z = std::ffi::CString::new(target).unwrap();
    // SAFETY: the source pointer/len come from the 'static HLSL str; entry/target are
    // NUL-terminated CStrings alive for the call; the error blob's pointer+size describe
    // its own buffer while `err` is alive.
    unsafe {
        D3DCompile(
            TONEMAP_HLSL.as_ptr() as *const _,
            TONEMAP_HLSL.len(),
            None,
            None,
            None,
            PCSTR(entry_z.as_ptr() as *const u8),
            PCSTR(target_z.as_ptr() as *const u8),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut blob,
            Some(&mut err),
        )
        .map_err(|e| {
            let msg = if let Some(err) = err {
                let s = std::slice::from_raw_parts(
                    err.GetBufferPointer() as *const u8,
                    err.GetBufferSize(),
                );
                String::from_utf8_lossy(s).into_owned()
            } else {
                e.to_string()
            };
            Error::new(format!("D3DCompile {entry}: {msg}"))
        })?;
    }
    blob.ok_or_else(|| Error::new("D3DCompile blob"))
}

fn create_cbuffer(
    device: &ID3D11Device,
    data: &[f32; 4],
) -> Result<windows::Win32::Graphics::Direct3D11::ID3D11Buffer> {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_CONSTANT_BUFFER, D3D11_BUFFER_DESC, D3D11_CPU_ACCESS_WRITE,
        D3D11_SUBRESOURCE_DATA, D3D11_USAGE_DYNAMIC,
    };
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: 16,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        ..Default::default()
    };
    let srd = D3D11_SUBRESOURCE_DATA {
        pSysMem: data.as_ptr() as *const _,
        SysMemPitch: 0,
        SysMemSlicePitch: 0,
    };
    let mut buf = None;
    // SAFETY: `srd.pSysMem` points at `data`, a 16-byte `[f32; 4]` matching
    // ByteWidth, borrowed for the whole call; `buf` is a local out-param.
    unsafe { device.CreateBuffer(&desc, Some(&srd), Some(&mut buf))? };
    buf.ok_or_else(|| Error::new("cbuffer"))
}

pub fn dxgi_factory() -> Result<IDXGIFactory1> {
    use windows::Win32::Graphics::Dxgi::CreateDXGIFactory1;
    // SAFETY: FFI factory constructor with no arguments.
    unsafe { CreateDXGIFactory1().map_err(Into::into) }
}

#[cfg(test)]
mod golden {
    use super::*;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
        D3D11_SUBRESOURCE_DATA,
    };
    use windows::Win32::Graphics::Dxgi::IDXGIAdapter;

    fn try_warp_device() -> Option<(ID3D11Device, ID3D11DeviceContext)> {
        let mut device = None;
        let mut ctx = None;
        // SAFETY: test-only WARP device creation; the feature-level slice and out-params
        // are locals that outlive the synchronous call.
        unsafe {
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .ok()?;
        }
        Some((device?, ctx?))
    }

    fn solid_bgra(device: &ID3D11Device, b: u8, g: u8, r: u8, a: u8) -> Result<ID3D11Texture2D> {
        let pixels = [b, g, r, a];
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 1,
            Height: 1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let srd = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr() as *const _,
            SysMemPitch: 4,
            SysMemSlicePitch: 0,
        };
        let mut tex = None;
        // SAFETY: `pixels` is a live 4-byte local matching the 1x1 BGRA desc and
        // SysMemPitch 4; `tex` is a local out-param.
        unsafe { device.CreateTexture2D(&desc, Some(&srd), Some(&mut tex))? };
        tex.ok_or_else(|| Error::new("CreateTexture2D"))
    }

    #[test]
    fn gpu_golden_sdr_lift_channel_error_le_1() {
        // WARP ships with Windows; a silent `return` here would let this pass
        // without ever running the shader.
        let (device, ctx) = try_warp_device().expect("WARP device unavailable");
        let shaders = GpuShaders::compile(0, &device).expect("compile shaders");
        let gpu = Gpu::bind(&device, &shaders);
        let src = solid_bgra(&device, 40, 80, 200, 255).expect("src");
        let composite = create_texture(
            &device,
            1,
            1,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET,
            D3D11_USAGE_DEFAULT,
            0,
        )
        .expect("fp16 composite");
        let sdr_white = 203.0;
        gpu.white_lift_into(&ctx, &src, &composite, 0, 0, sdr_white)
            .expect("white lift");
        let display = gpu
            .to_sdr_bgra(&ctx, &composite, sdr_white)
            .expect("tonemap");
        let (px, _, _, _) = gpu.read_bgra(&ctx, &display).expect("readback");
        let lift = |c: u8| {
            crate::hdr::white_level_adjust(
                c as f32 / 255.0,
                sdr_white,
                crate::hdr::REFERENCE_WHITE_NITS,
            )
        };
        let expected = [
            crate::hdr::tonemap_srgb8(lift(40), sdr_white),
            crate::hdr::tonemap_srgb8(lift(80), sdr_white),
            crate::hdr::tonemap_srgb8(lift(200), sdr_white),
        ];
        for i in 0..3 {
            let err = (px[i] as i16 - expected[i] as i16).abs();
            assert!(
                err <= 1,
                "channel {i}: got={} expected={} err={err}",
                px[i],
                expected[i]
            );
        }
    }

    /// 37×23 BGRA8 texture with varied colours and alpha (including 0), so a
    /// copy that dropped, shifted or kept alpha would show.
    fn pattern_bgra(device: &ID3D11Device, w: u32, h: u32) -> Result<ID3D11Texture2D> {
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                pixels.extend_from_slice(&[
                    (x * 7 + y) as u8,
                    (y * 11 + 3) as u8,
                    (x * y + 5) as u8,
                    ((x + y) * 29 % 256) as u8,
                ]);
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let srd = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr() as *const _,
            SysMemPitch: w * 4,
            SysMemSlicePitch: 0,
        };
        let mut tex = None;
        // SAFETY: `pixels` holds w*h*4 bytes, matching the w x h BGRA desc with
        // SysMemPitch w*4, and outlives the call; `tex` is a local out-param.
        unsafe { device.CreateTexture2D(&desc, Some(&srd), Some(&mut tex))? };
        tex.ok_or_else(|| Error::new("CreateTexture2D"))
    }

    /// C6: the long-capture SDR tick now reads the region straight off the
    /// frame and forces alpha on the CPU. It must return exactly what the old
    /// full-frame `ps_copy` + region readback returned.
    #[test]
    fn opaque_region_read_matches_the_full_frame_copy() {
        let (device, ctx) = try_warp_device().expect("WARP device unavailable");
        let shaders = GpuShaders::compile(0, &device).expect("compile shaders");
        let gpu = Gpu::bind(&device, &shaders);
        let src = pattern_bgra(&device, 37, 23).expect("src");
        for (x, y, w, h) in [(0, 0, 37, 23), (5, 3, 20, 11), (36, 22, 1, 1)] {
            let display = gpu.to_sdr_bgra(&ctx, &src, 80.0).expect("old copy");
            let old = gpu
                .read_bgra_region(&ctx, &display, x, y, w, h)
                .expect("old read");
            let new = gpu
                .read_bgra_region_opaque(&ctx, &src, x, y, w, h)
                .expect("new read");
            assert_eq!(old, new, "region ({x},{y},{w},{h})");
            assert!(new.0.chunks(4).all(|p| p[3] == 255));
        }
    }

    /// C6: reused textures give the same result as fresh ones and are only
    /// recreated when the size changes.
    #[test]
    fn texture_slots_are_reused_until_the_size_changes() {
        let (device, ctx) = try_warp_device().expect("WARP device unavailable");
        let shaders = GpuShaders::compile(0, &device).expect("compile shaders");
        let gpu = Gpu::bind(&device, &shaders);
        let src = pattern_bgra(&device, 37, 23).expect("src");
        let mut owned_slot = TextureSlot::default();
        let mut sdr_slot = TextureSlot::default();
        let fresh = gpu.to_sdr_bgra(&ctx, &src, 80.0).expect("fresh");
        let want = gpu.read_bgra(&ctx, &fresh).expect("fresh read");
        let mut raws = Vec::new();
        for _ in 0..3 {
            let owned = gpu.copy_to_slot(&ctx, &src, &mut owned_slot).expect("copy");
            let sdr = gpu
                .to_sdr_bgra_reusing(&ctx, &owned, &mut sdr_slot, 80.0)
                .expect("reuse");
            assert_eq!(gpu.read_bgra(&ctx, &sdr).expect("read"), want);
            raws.push((owned.as_raw() as usize, sdr.as_raw() as usize));
        }
        assert!(
            raws.windows(2).all(|w| w[0] == w[1]),
            "slots must be reused"
        );
        let smaller = pattern_bgra(&device, 10, 9).expect("smaller");
        let owned = gpu
            .copy_to_slot(&ctx, &smaller, &mut owned_slot)
            .expect("copy");
        assert_eq!(
            (texture_desc(&owned).Width, texture_desc(&owned).Height),
            (10, 9)
        );
        let sdr = gpu
            .to_sdr_bgra_reusing(&ctx, &owned, &mut sdr_slot, 80.0)
            .expect("reuse");
        assert_eq!(
            (texture_desc(&sdr).Width, texture_desc(&sdr).Height),
            (10, 9)
        );
    }

    #[test]
    fn readback_regions_are_rejected_instead_of_clamped() {
        assert!(readback_region_fits(0, 0, 64, 64, 1920, 1080));
        assert!(readback_region_fits(1919, 1079, 1, 1, 1920, 1080));
        assert!(!readback_region_fits(1900, 0, 64, 64, 1920, 1080));
        assert!(!readback_region_fits(0, 1070, 64, 64, 1920, 1080));
        assert!(!readback_region_fits(0, 0, 0, 64, 1920, 1080));
        assert!(!readback_region_fits(1920, 0, 1, 1, 1920, 1080));
        assert!(!readback_region_fits(u32::MAX, 0, 2, 1, 1920, 1080));
    }
}
