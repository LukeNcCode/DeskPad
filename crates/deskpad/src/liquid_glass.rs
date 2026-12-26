use std::collections::HashMap;
use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows::core::{s, w, Interface};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F,
    D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_NONE,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
    D2D1_ROUNDED_RECT, D2D1_UNIT_MODE_DIPS, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext,
    ID2D1Factory1, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX,
    D3D11_BUFFER_DESC, D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SAMPLER_DESC, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_VIEWPORT, ID3D11Buffer, ID3D11Device,
    ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_LIGHT, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_WORD_WRAPPING_NO_WRAP, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_OUTDUPL_FRAME_INFO, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
    IDXGIAdapter, IDXGIDevice, IDXGIDevice3, IDXGIFactory2, IDXGIOutput1,
    IDXGIOutputDuplication, IDXGISurface, IDXGISwapChain1,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
};

use crate::icon_loader::IconPixels;
use crate::renderer::{mat_identity, rgba};

/// HLSL Crystal-Clear Liquid Glass shader:
/// - True transparent optical refraction along the curved capsule bevel (zero milky gray haze!)
/// - Subtle RGB prism chromatic dispersion strictly on the curved rim
/// - Crisp optical clarity blur + vibrancy boost so wallpaper colors shine straight through
/// - Razor-thin dual-side Fresnel specular rim + localized cursor-following caustic glint
const LIQUID_GLASS_HLSL: &str = r#"
cbuffer GlassParams : register(b0) {
    float2 canvas_size;
    float2 pill_center;
    float2 pill_half;
    float  pill_radius;
    float  glass_alpha;
    float2 mouse_pos;
    float2 bg_size;
    float  dpi_scale;
    float  has_bg;
    float  blur_scale;
    float  tint_boost;
};

Texture2D    bg_tex  : register(t0);
SamplerState bg_samp : register(s0);

struct VSOut {
    float4 pos : SV_POSITION;
    float2 uv  : TEXCOORD0;
};

VSOut vs_main(uint vid : SV_VertexID) {
    float2 verts[3] = {
        float2(-1.0, -1.0),
        float2(-1.0,  3.0),
        float2( 3.0, -1.0)
    };
    VSOut o;
    o.pos = float4(verts[vid], 0.0, 1.0);
    o.uv  = float2(verts[vid].x * 0.5 + 0.5, 0.5 - verts[vid].y * 0.5);
    return o;
}

float sdRoundedBox(float2 p, float2 b, float r) {
    float2 q = abs(p) - b + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

float2 gradRoundedBox(float2 p, float2 b, float r) {
    float eps = 0.75;
    float dx = sdRoundedBox(p + float2(eps, 0.0), b, r) - sdRoundedBox(p - float2(eps, 0.0), b, r);
    float dy = sdRoundedBox(p + float2(0.0, eps), b, r) - sdRoundedBox(p - float2(0.0, eps), b, r);
    float2 g = float2(dx, dy);
    float len = length(g);
    return (len > 1e-4) ? (g / len) : float2(0.0, -1.0);
}

float3 sampleCrystalBlur(float2 px_pos, float blur_r) {
    float2 inv = 1.0 / max(bg_size, float2(1.0, 1.0));
    float2 uv = clamp(px_pos * inv, float2(0.001, 0.001), float2(0.999, 0.999));
    float3 sum = bg_tex.Sample(bg_samp, uv).rgb * 0.28;
    static const float2 dirs[8] = {
        float2( 1.0,  0.0), float2(-1.0,  0.0),
        float2( 0.0,  1.0), float2( 0.0, -1.0),
        float2( 0.707,  0.707), float2(-0.707,  0.707),
        float2( 0.707, -0.707), float2(-0.707, -0.707)
    };
    [unroll]
    for (int i = 0; i < 8; i++) {
        float2 u1 = clamp(uv + dirs[i] * blur_r * inv, float2(0.001, 0.001), float2(0.999, 0.999));
        float2 u2 = clamp(uv + dirs[i] * (blur_r * 1.75) * inv, float2(0.001, 0.001), float2(0.999, 0.999));
        sum += bg_tex.Sample(bg_samp, u1).rgb * 0.06;
        sum += bg_tex.Sample(bg_samp, u2).rgb * 0.03;
    }
    return sum;
}

float4 ps_main(VSOut inp) : SV_TARGET {
    float2 p = inp.uv * canvas_size;
    float2 rel = p - pill_center;
    float d = sdRoundedBox(rel, pill_half, pill_radius);

    // 1. Clean tight floating ambient drop shadow
    float d_sh = sdRoundedBox(rel - float2(0.0, 5.0 * dpi_scale), pill_half, pill_radius);
    float shadow_a = exp(-max(d_sh, 0.0) / (9.0 * dpi_scale)) * 0.30 * glass_alpha;
    float4 out_col = float4(0.0, 0.0, 0.0, shadow_a);

    // Anti-aliased capsule coverage
    float mask = saturate(0.5 - d);
    if (mask <= 0.001 || glass_alpha <= 0.001) {
        return out_col;
    }

    float edge = max(-d, 0.0);
    float2 n = gradRoundedBox(rel, pill_half, pill_radius);

    // 2. Curved liquid-lens rim refraction + subtle convex magnification + prism RGB dispersion
    float rim_w = 16.0 * dpi_scale;
    float rim_t = saturate(1.0 - edge / rim_w);
    float lens_curve = pow(rim_t, 2.2) * (1.0 + 0.4 * rim_t);
    float2 refract_px = -n * (14.5 * dpi_scale) * lens_curve;

    // Gentle convex water-lens pull near the curved edge
    float2 lens_sample = p + refract_px;

    float3 glass_rgb;
    if (has_bg > 0.5) {
        // Ultra-clear crystal blur (much clearer than muddy acrylic!)
        float base_blur = lerp(2.3, 1.0, rim_t) * max(blur_scale, 0.5) * dpi_scale;
        // Subtle RGB chromatic dispersion strictly on the curved glass bevel
        float disp = rim_t * 0.16;
        float r_ch = sampleCrystalBlur(p + refract_px * (1.0 - disp), base_blur).r;
        float g_ch = sampleCrystalBlur(lens_sample, base_blur).g;
        float b_ch = sampleCrystalBlur(p + refract_px * (1.0 + disp), base_blur).b;
        glass_rgb = float3(r_ch, g_ch, b_ch);
    } else {
        glass_rgb = float3(0.09, 0.12, 0.18);
    }

    // 3. Crystal optical vibrancy — NEVER add milky gray-white wash on dark wallpapers!
    float g_avg = dot(glass_rgb, float3(0.333, 0.333, 0.333));
    glass_rgb = saturate(lerp(g_avg.xxx, glass_rgb, 1.24));

    float luma = dot(glass_rgb, float3(0.299, 0.587, 0.114));
    // Over dark/rich wallpapers: keep near-100% pure crystal transparency!
    // Over pure white pages/windows: apply sleek cool smoked-glass tint so white icons stay crisp.
    float3 dark_crystal = float3(0.05, 0.07, 0.11);
    float bright_contrast = smoothstep(0.52, 0.96, luma) * 0.24;
    float total_darken = saturate(bright_contrast + tint_boost);
    glass_rgb = lerp(glass_rgb, dark_crystal, total_darken);

    // Subtle cool water-glass optical refraction depth (tiny crystal tint, zero milkiness)
    glass_rgb = saturate(glass_rgb + float3(0.012, 0.020, 0.032) * (1.0 - luma) * (0.45 + 0.55 * rim_t));

    // 4. Razor-sharp thin Fresnel glass specular rim (top light + delicate bottom internal bounce)
    float inner_rim = smoothstep(1.85 * dpi_scale, 0.0, edge);
    float micro_bevel = smoothstep(5.5 * dpi_scale, 0.0, edge) * (1.0 - inner_rim);

    // Directional top-left highlight & secondary bottom-right refractive caustic bounce
    float top_light = saturate(-n.y * 0.78 - n.x * 0.22);
    float bot_bounce = saturate(n.y * 0.65 + n.x * 0.25);
    float mouse_prox = exp(-length(p - mouse_pos) / (105.0 * dpi_scale));

    float rim_spec = inner_rim * (0.12 + 0.56 * pow(top_light, 1.4) + 0.24 * pow(bot_bounce, 1.8) + 0.34 * mouse_prox);
    float bevel_glint = micro_bevel * (0.045 * top_light + 0.075 * mouse_prox);
    glass_rgb = saturate(glass_rgb + float3(0.92, 0.97, 1.0) * (rim_spec + bevel_glint));

    // Crisp 1px outer glass refraction edge so the capsule separates cleanly on white backgrounds
    float outer_line = smoothstep(1.15 * dpi_scale, 0.0, edge);
    glass_rgb *= (1.0 - outer_line * 0.16);

    float pill_a = mask * glass_alpha;
    float3 final_rgb = glass_rgb * pill_a + out_col.rgb * (1.0 - pill_a);
    float  final_a   = pill_a + out_col.a * (1.0 - pill_a);
    return float4(final_rgb, final_a);
}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct GlassParamsCBuffer {
    canvas_size: [f32; 2],
    pill_center: [f32; 2],
    pill_half: [f32; 2],
    pill_radius: f32,
    glass_alpha: f32,
    mouse_pos: [f32; 2],
    bg_size: [f32; 2],
    dpi_scale: f32,
    has_bg: f32,
    blur_scale: f32,
    tint_boost: f32,
}

/// Process-wide shared D3D11 + Direct2D + DirectComposition + DirectWrite context.
/// Sharing ONE GPU device across Dock, TopMenuBar, StatusFlyout, ContextMenu, and Launchpad
/// avoids 5x cold GPU driver initializations (especially slow on Optimus/hybrid laptops after reboot)
/// and cuts VRAM usage dramatically.
#[derive(Clone)]
pub struct SharedGpuContext {
    pub d3d_device: ID3D11Device,
    pub d3d_ctx: ID3D11DeviceContext,
    pub adapter: IDXGIAdapter,
    pub dxgi_factory: IDXGIFactory2,
    pub d2d_factory: ID2D1Factory1,
    pub d2d_device: ID2D1Device,
    pub dcomp_device: IDCompositionDevice,
    pub dwrite: IDWriteFactory,
    pub fmt_clock: IDWriteTextFormat,
    pub fmt_tip: IDWriteTextFormat,
    pub fmt_title: IDWriteTextFormat,
    pub fmt_body: IDWriteTextFormat,
    pub fmt_body_right: IDWriteTextFormat,
    pub fmt_small: IDWriteTextFormat,
    pub fmt_small_center: IDWriteTextFormat,
    pub fmt_hero_clock: IDWriteTextFormat,
}

impl SharedGpuContext {
    pub fn new() -> windows::core::Result<Self> {
        unsafe {
            let mut d3d_device: Option<ID3D11Device> = None;
            let mut d3d_ctx: Option<ID3D11DeviceContext> = None;
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            if D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d_device),
                None,
                Some(&mut d3d_ctx),
            )
            .is_err()
            {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    None,
                    flags,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut d3d_device),
                    None,
                    Some(&mut d3d_ctx),
                )?;
            }
            let d3d_device = d3d_device.unwrap();
            let d3d_ctx = d3d_ctx.unwrap();
            let dxgi_device: IDXGIDevice = d3d_device.cast()?;
            let adapter = dxgi_device.GetAdapter()?;
            let dxgi_factory: IDXGIFactory2 = adapter.GetParent()?;
            let dcomp_device: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)?;
            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d_device = d2d_factory.CreateDevice(&dxgi_device)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let fmt_clock = make_text_fmt(
                &dwrite,
                13.5,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?;
            let fmt_tip = make_text_fmt(
                &dwrite,
                12.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?;
            let fmt_title = make_text_fmt(
                &dwrite,
                14.5,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?;
            let fmt_body = make_text_fmt(
                &dwrite,
                13.0,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?;
            let fmt_body_right = make_text_fmt(
                &dwrite,
                13.0,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
            )?;
            let fmt_small = make_text_fmt(
                &dwrite,
                11.5,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?;
            let fmt_small_center = make_text_fmt(
                &dwrite,
                11.5,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?;
            let fmt_hero_clock = make_text_fmt(
                &dwrite,
                34.0,
                DWRITE_FONT_WEIGHT_LIGHT,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?;

            Ok(Self {
                d3d_device,
                d3d_ctx,
                adapter,
                dxgi_factory,
                d2d_factory,
                d2d_device,
                dcomp_device,
                dwrite,
                fmt_clock,
                fmt_tip,
                fmt_title,
                fmt_body,
                fmt_body_right,
                fmt_small,
                fmt_small_center,
                fmt_hero_clock,
            })
        }
    }
}

pub struct LiquidGlassRenderer {
    hwnd: HWND,
    d3d_device: ID3D11Device,
    d3d_ctx: ID3D11DeviceContext,
    adapter: IDXGIAdapter,
    swap_chain: IDXGISwapChain1,
    rtv: Option<ID3D11RenderTargetView>,
    enable_glass_shader: bool,
    vs: Option<ID3D11VertexShader>,
    ps: Option<ID3D11PixelShader>,
    cbuffer: Option<ID3D11Buffer>,
    sampler: Option<ID3D11SamplerState>,

    // Live DXGI Desktop Duplication (created ONLY while Dock is visible; released when hidden = 0% GPU!)
    dupl: Option<IDXGIOutputDuplication>,
    dupl_failed: bool,
    dupl_retry_at: Option<Instant>,
    dupl_output_rect: RECT,
    bg_tex: Option<ID3D11Texture2D>,
    bg_srv: Option<ID3D11ShaderResourceView>,
    has_bg_frame: bool,

    // Shared Direct2D 1.1 + DirectWrite overlay on the exact same DXGI backbuffer
    _d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    pub d2d_ctx: ID2D1DeviceContext,
    _dwrite: IDWriteFactory,
    target_bitmap: Option<ID2D1Bitmap1>,
    brush: ID2D1SolidColorBrush,

    dcomp_device: Option<IDCompositionDevice>,
    dcomp_target: Option<IDCompositionTarget>,
    dcomp_visual: Option<IDCompositionVisual>,

    pub fmt_clock: IDWriteTextFormat,
    pub fmt_tip: IDWriteTextFormat,
    pub fmt_title: IDWriteTextFormat,
    pub fmt_body: IDWriteTextFormat,
    pub fmt_body_right: IDWriteTextFormat,
    pub fmt_small: IDWriteTextFormat,
    pub fmt_small_center: IDWriteTextFormat,
    pub fmt_hero_clock: IDWriteTextFormat,
    icon_bitmaps: HashMap<String, ID2D1Bitmap1>,

    pub width_px: u32,
    pub height_px: u32,
    pub dpi: f32,
}

impl LiquidGlassRenderer {
    #[cfg(test)]
    pub fn new(hwnd: HWND, width_px: u32, height_px: u32, dpi: f32) -> windows::core::Result<Self> {
        let shared = SharedGpuContext::new()?;
        Self::new_with_shared(&shared, hwnd, width_px, height_px, dpi, true)
    }

    /// Creates a composition renderer reusing `shared` D3D11/D2D/DComp/DirectWrite devices.
    /// Set `enable_glass_shader = true` ONLY for the bottom Liquid Glass Dock; DWM Acrylic windows
    /// (`TopMenuBar`, `StatusFlyout`, `AcrylicContextMenu`) pass `false` to skip HLSL compilation completely!
    pub fn new_with_shared(
        shared: &SharedGpuContext,
        hwnd: HWND,
        width_px: u32,
        height_px: u32,
        dpi: f32,
        enable_glass_shader: bool,
    ) -> windows::core::Result<Self> {
        let w = width_px.max(8);
        let h = height_px.max(8);

        unsafe {
            let swap_desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            let swap_chain = shared
                .dxgi_factory
                .CreateSwapChainForComposition(&shared.d3d_device, &swap_desc, None)?;

            let dcomp_target = shared.dcomp_device.CreateTargetForHwnd(hwnd, true)?;
            let dcomp_visual = shared.dcomp_device.CreateVisual()?;
            dcomp_visual.SetContent(&swap_chain)?;
            dcomp_target.SetRoot(&dcomp_visual)?;
            shared.dcomp_device.Commit()?;

            let (vs, ps, cbuffer, sampler) = if enable_glass_shader {
                let vs_blob = compile_hlsl(LIQUID_GLASS_HLSL, s!("vs_main"), s!("vs_5_0"))?;
                let ps_blob = compile_hlsl(LIQUID_GLASS_HLSL, s!("ps_main"), s!("ps_5_0"))?;
                let vs_bytes = std::slice::from_raw_parts(
                    vs_blob.GetBufferPointer() as *const u8,
                    vs_blob.GetBufferSize(),
                );
                let ps_bytes = std::slice::from_raw_parts(
                    ps_blob.GetBufferPointer() as *const u8,
                    ps_blob.GetBufferSize(),
                );

                let mut vs_out: Option<ID3D11VertexShader> = None;
                shared
                    .d3d_device
                    .CreateVertexShader(vs_bytes, None, Some(&mut vs_out))?;
                let mut ps_out: Option<ID3D11PixelShader> = None;
                shared
                    .d3d_device
                    .CreatePixelShader(ps_bytes, None, Some(&mut ps_out))?;

                let cb_desc = D3D11_BUFFER_DESC {
                    ByteWidth: std::mem::size_of::<GlassParamsCBuffer>() as u32,
                    Usage: D3D11_USAGE_DYNAMIC,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                    ..Default::default()
                };
                let mut cb_out: Option<ID3D11Buffer> = None;
                shared
                    .d3d_device
                    .CreateBuffer(&cb_desc, None, Some(&mut cb_out))?;

                let samp_desc = D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    MaxLOD: f32::MAX,
                    ..Default::default()
                };
                let mut samp_out: Option<ID3D11SamplerState> = None;
                shared
                    .d3d_device
                    .CreateSamplerState(&samp_desc, Some(&mut samp_out))?;

                (vs_out, ps_out, cb_out, samp_out)
            } else {
                (None, None, None, None)
            };

            let d2d_ctx = shared
                .d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            d2d_ctx.SetUnitMode(D2D1_UNIT_MODE_DIPS);
            d2d_ctx.SetDpi(dpi, dpi);
            let brush = d2d_ctx.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 1.0), None)?;

            let mut r = Self {
                hwnd,
                d3d_device: shared.d3d_device.clone(),
                d3d_ctx: shared.d3d_ctx.clone(),
                adapter: shared.adapter.clone(),
                swap_chain,
                rtv: None,
                enable_glass_shader,
                vs,
                ps,
                cbuffer,
                sampler,
                dupl: None,
                dupl_failed: false,
                dupl_retry_at: None,
                dupl_output_rect: RECT::default(),
                bg_tex: None,
                bg_srv: None,
                has_bg_frame: false,
                _d2d_factory: shared.d2d_factory.clone(),
                _d2d_device: shared.d2d_device.clone(),
                d2d_ctx,
                _dwrite: shared.dwrite.clone(),
                target_bitmap: None,
                brush,
                dcomp_device: Some(shared.dcomp_device.clone()),
                dcomp_target: Some(dcomp_target),
                dcomp_visual: Some(dcomp_visual),
                fmt_clock: shared.fmt_clock.clone(),
                fmt_tip: shared.fmt_tip.clone(),
                fmt_title: shared.fmt_title.clone(),
                fmt_body: shared.fmt_body.clone(),
                fmt_body_right: shared.fmt_body_right.clone(),
                fmt_small: shared.fmt_small.clone(),
                fmt_small_center: shared.fmt_small_center.clone(),
                fmt_hero_clock: shared.fmt_hero_clock.clone(),
                icon_bitmaps: HashMap::new(),
                width_px: w,
                height_px: h,
                dpi,
            };
            r.bind_targets()?;
            Ok(r)
        }
    }

    pub fn width_dip(&self) -> f32 {
        self.width_px as f32 * 96.0 / self.dpi
    }

    pub fn height_dip(&self) -> f32 {
        self.height_px as f32 * 96.0 / self.dpi
    }

    pub fn resize(&mut self, width_px: u32, height_px: u32, dpi: f32) -> windows::core::Result<()> {
        let w = width_px.max(8);
        let h = height_px.max(8);
        self.dpi = dpi;
        unsafe {
            self.d2d_ctx.SetDpi(dpi, dpi);
        }
        if w == self.width_px && h == self.height_px && self.rtv.is_some() {
            return Ok(());
        }
        unsafe {
            self.d2d_ctx.SetTarget(None);
            self.target_bitmap = None;
            self.rtv = None;
            self.bg_srv = None;
            self.bg_tex = None;
            self.has_bg_frame = false;
            self.swap_chain.ResizeBuffers(
                2,
                w,
                h,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(0),
            )?;
        }
        self.width_px = w;
        self.height_px = h;
        self.bind_targets()
    }

    fn bind_targets(&mut self) -> windows::core::Result<()> {
        unsafe {
            let backbuf: ID3D11Texture2D = self.swap_chain.GetBuffer(0)?;
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            self.d3d_device
                .CreateRenderTargetView(&backbuf, None, Some(&mut rtv))?;
            self.rtv = rtv;

            let surface: IDXGISurface = self.swap_chain.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: self.dpi,
                dpiY: self.dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let bmp = self
                .d2d_ctx
                .CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
            self.d2d_ctx.SetTarget(&bmp);
            self.target_bitmap = Some(bmp);
            Ok(())
        }
    }

    fn ensure_bg_texture(&mut self) -> bool {
        if self.bg_tex.is_some() {
            return true;
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: self.width_px,
            Height: self.height_px,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        unsafe {
            let mut tex: Option<ID3D11Texture2D> = None;
            if self
                .d3d_device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .is_err()
            {
                return false;
            }
            let tex = tex.unwrap();
            let mut srv: Option<ID3D11ShaderResourceView> = None;
            if self
                .d3d_device
                .CreateShaderResourceView(&tex, None, Some(&mut srv))
                .is_err()
            {
                return false;
            }
            self.bg_tex = Some(tex);
            self.bg_srv = srv;
            true
        }
    }

    /// Starts real-time DXGI Desktop Duplication for the target monitor (Scheme A),
    /// with seamless single-frame GDI capture fallback (Scheme B) so Liquid Glass ALWAYS works.
    pub fn begin_capture_session(&mut self, win_left: i32, win_top: i32) {
        self.dupl_failed = false;
        self.dupl_retry_at = None;
        self.has_bg_frame = false;

        // First seed 1 clean background frame immediately so the very first reveal frame has
        // zero blank/flash delay even before Desktop Duplication delivers its first delta!
        self.capture_gdi_fallback(win_left, win_top);
        if self.attach_duplication(win_left, win_top) {
            // Attempt one immediate non-blocking grab in case DWM already has a composited frame ready
            let _ = self.update_live_backdrop(win_left, win_top);
        }
    }

    fn attach_duplication(&mut self, win_left: i32, win_top: i32) -> bool {
        self.dupl = None;
        let cx = win_left + (self.width_px as i32) / 2;
        let cy = win_top + (self.height_px as i32) / 2;
        unsafe {
            let mut idx = 0u32;
            while let Ok(output) = self.adapter.EnumOutputs(idx) {
                idx += 1;
                if let Ok(desc) = output.GetDesc() {
                    let rc = desc.DesktopCoordinates;
                    if cx >= rc.left && cx < rc.right && cy >= rc.top && cy < rc.bottom {
                        if let Ok(out1) = output.cast::<IDXGIOutput1>() {
                            if let Ok(dupl) = out1.DuplicateOutput(&self.d3d_device) {
                                self.dupl = Some(dupl);
                                self.dupl_output_rect = rc;
                                self.dupl_failed = false;
                                self.dupl_retry_at = None;
                                return true;
                            }
                        }
                    }
                }
            }
        }
        self.dupl_failed = true;
        // Fast retry (180ms): if DWM/NVIDIA MPO was still releasing the previous duplication handle
        // asynchronously, we recover live DXGI capture almost instantaneously instead of stalling 1.8s!
        self.dupl_retry_at = Some(Instant::now() + Duration::from_millis(180));
        false
    }

    pub fn has_backdrop(&self) -> bool {
        self.has_bg_frame && self.bg_tex.is_some() && self.bg_srv.is_some()
    }

    /// Acquires the latest GPU desktop frame (non-blocking 0ms) and copies ONLY the small Dock
    /// strip directly inside GPU VRAM — zero CPU readback! Returns `true` iff the desktop changed.
    pub fn update_live_backdrop(&mut self, win_left: i32, win_top: i32) -> bool {
        // Auto-recover DXGI Desktop Duplication after display switch, UAC, lock screen, or 3D game exit
        if self.dupl.is_none() && self.dupl_failed {
            if let Some(retry_at) = self.dupl_retry_at {
                if Instant::now() >= retry_at {
                    if !self.attach_duplication(win_left, win_top) {
                        self.capture_gdi_fallback(win_left, win_top);
                        return true;
                    }
                }
            }
        }
        let Some(dupl) = self.dupl.clone() else {
            return false;
        };
        if !self.ensure_bg_texture() {
            return false;
        }
        let mut updated = false;
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            match dupl.AcquireNextFrame(0, &mut info, &mut resource) {
                Ok(()) => {
                    // CRITICAL Microsoft DXGI Desktop Duplication spec invariant:
                    // On a freshly created IDXGIOutputDuplication, mouse-only updates return Ok(())
                    // with LastPresentTime == 0 && AccumulatedFrames == 0 while the acquired surface
                    // is UNINITIALIZED ALL-BLACK (0,0,0,0)! Only copy when a real desktop present occurred!
                    if info.LastPresentTime != 0 && info.AccumulatedFrames > 0 {
                        if let Some(res) = resource {
                            if let Ok(desktop_tex) = res.cast::<ID3D11Texture2D>() {
                                let mut ddesc = D3D11_TEXTURE2D_DESC::default();
                                desktop_tex.GetDesc(&mut ddesc);

                                let rel_x = (win_left - self.dupl_output_rect.left).max(0) as u32;
                                let rel_y = (win_top - self.dupl_output_rect.top).max(0) as u32;
                                let copy_w = self.width_px.min(ddesc.Width.saturating_sub(rel_x));
                                let copy_h = self.height_px.min(ddesc.Height.saturating_sub(rel_y));

                                if copy_w > 0 && copy_h > 0 {
                                    if let Some(ref bg_tex) = self.bg_tex {
                                        let src_box = D3D11_BOX {
                                            left: rel_x,
                                            top: rel_y,
                                            front: 0,
                                            right: rel_x + copy_w,
                                            bottom: rel_y + copy_h,
                                            back: 1,
                                        };
                                        self.d3d_ctx.CopySubresourceRegion(
                                            bg_tex,
                                            0,
                                            0,
                                            0,
                                            0,
                                            &desktop_tex,
                                            0,
                                            Some(&src_box),
                                        );
                                        self.has_bg_frame = true;
                                        updated = true;
                                    }
                                }
                            }
                        }
                    }
                    let _ = dupl.ReleaseFrame();
                }
                Err(e) => {
                    // DXGI_ERROR_WAIT_TIMEOUT (0x887A0027) simply means screen hasn't changed -> reuse last texture!
                    if e.code().0 as u32 != 0x887A_0027 {
                        // Access lost (MPO video switch / display mode change / UAC): drop & fast-retry in 200ms
                        self.dupl = None;
                        self.dupl_failed = true;
                        self.dupl_retry_at = Some(Instant::now() + Duration::from_millis(200));
                    }
                }
            }
        }
        updated
    }

    /// Releases DXGI Desktop Duplication and backdrop textures immediately when Dock hides -> 0% GPU!
    /// Deliberately avoids calling `IDXGIDevice3::Trim()` on every rapid auto-hide cycle so NVIDIA/DWM
    /// does not purge GPU shader/residency state between consecutive Dock reveals.
    pub fn end_capture_session(&mut self) {
        self.dupl = None;
        self.dupl_failed = false;
        self.dupl_retry_at = None;
        self.bg_srv = None;
        self.bg_tex = None;
        self.has_bg_frame = false;
    }

    pub fn trim_gpu(&self) {
        unsafe {
            if let Ok(dxgi3) = self.d3d_device.cast::<IDXGIDevice3>() {
                dxgi3.Trim();
            }
        }
    }

    fn capture_gdi_fallback(&mut self, win_left: i32, win_top: i32) {
        if !self.ensure_bg_texture() {
            return;
        }
        let w = self.width_px;
        let h = self.height_px;
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return;
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_invalid() {
                ReleaseDC(None, screen_dc);
                return;
            }
            let hbmp = CreateCompatibleBitmap(screen_dc, w as i32, h as i32);
            if hbmp.is_invalid() {
                let _ = DeleteDC(mem_dc);
                ReleaseDC(None, screen_dc);
                return;
            }
            let old = SelectObject(mem_dc, hbmp);
            let ok = BitBlt(mem_dc, 0, 0, w as i32, h as i32, screen_dc, win_left, win_top, SRCCOPY)
                .is_ok();
            SelectObject(mem_dc, old);

            if ok {
                let mut buf = vec![0u8; (w * h * 4) as usize];
                let mut bi = BITMAPINFO::default();
                bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                bi.bmiHeader.biWidth = w as i32;
                bi.bmiHeader.biHeight = -(h as i32);
                bi.bmiHeader.biPlanes = 1;
                bi.bmiHeader.biBitCount = 32;
                bi.bmiHeader.biCompression = BI_RGB.0;
                if GetDIBits(
                    mem_dc,
                    hbmp,
                    0,
                    h,
                    Some(buf.as_mut_ptr() as *mut _),
                    &mut bi,
                    DIB_RGB_COLORS,
                ) > 0
                {
                    if let Some(ref bg_tex) = self.bg_tex {
                        self.d3d_ctx.UpdateSubresource(
                            bg_tex,
                            0,
                            None,
                            buf.as_ptr() as *const c_void,
                            w * 4,
                            0,
                        );
                        self.has_bg_frame = true;
                    }
                }
            }
            let _ = DeleteObject(hbmp);
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
        }
    }

    pub fn ensure_icon(&mut self, key: &str, pixels: &IconPixels) {
        if self.icon_bitmaps.contains_key(key) {
            return;
        }
        self.set_icon(key, pixels);
    }

    /// Uploads or replaces a cached icon bitmap (used for live animated tray icons like WeChat/Clash).
    pub fn set_icon(&mut self, key: &str, pixels: &IconPixels) {
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            ..Default::default()
        };
        unsafe {
            if let Ok(bmp) = self.d2d_ctx.CreateBitmap(
                D2D_SIZE_U {
                    width: pixels.width,
                    height: pixels.height,
                },
                Some(pixels.bgra.as_ptr() as *const _),
                pixels.width * 4,
                &props,
            ) {
                self.icon_bitmaps.insert(key.to_string(), bmp);
            }
        }
    }

    pub fn retain_icons<F: Fn(&str) -> bool>(&mut self, keep: F) {
        self.icon_bitmaps.retain(|k, _| keep(k));
    }

    pub fn get_icon(&self, key: &str) -> Option<&ID2D1Bitmap1> {
        self.icon_bitmaps.get(key)
    }

    /// Pure transparent Direct2D overlay pass (clears swapchain to 100% alpha=0) for windows
    /// backed by genuine Windows 11 native DWM real-time Acrylic transparent blur — zero screenshots!
    pub fn begin_transparent_overlay_frame(&self) {
        unsafe {
            self.d2d_ctx.BeginDraw();
            self.d2d_ctx.SetTransform(&mat_identity());
            self.d2d_ctx.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
        }
    }

    /// Pass 1: Renders the D3D11 Crystal Liquid Glass capsule onto the DXGI swapchain backbuffer,
    /// then opens Direct2D for Pass 2 foreground icons & text!
    pub fn begin_liquid_glass_frame(
        &self,
        pill_rect_dip: D2D_RECT_F,
        pill_radius_dip: f32,
        glass_alpha: f32,
        mouse_dip: (f32, f32),
    ) {
        self.begin_liquid_glass_frame_styled(
            pill_rect_dip,
            pill_radius_dip,
            glass_alpha,
            mouse_dip,
            1.0,
            0.0,
        );
    }

    pub fn begin_liquid_glass_frame_styled(
        &self,
        pill_rect_dip: D2D_RECT_F,
        pill_radius_dip: f32,
        glass_alpha: f32,
        mouse_dip: (f32, f32),
        blur_scale: f32,
        tint_boost: f32,
    ) {
        let scale = self.dpi / 96.0;
        let cx = ((pill_rect_dip.left + pill_rect_dip.right) * 0.5) * scale;
        let cy = ((pill_rect_dip.top + pill_rect_dip.bottom) * 0.5) * scale;
        let hw = ((pill_rect_dip.right - pill_rect_dip.left) * 0.5).max(1.0) * scale;
        let hh = ((pill_rect_dip.bottom - pill_rect_dip.top) * 0.5).max(1.0) * scale;

        let params = GlassParamsCBuffer {
            canvas_size: [self.width_px as f32, self.height_px as f32],
            pill_center: [cx, cy],
            pill_half: [hw, hh],
            pill_radius: pill_radius_dip * scale,
            glass_alpha: glass_alpha.clamp(0.0, 1.0),
            mouse_pos: [mouse_dip.0 * scale, mouse_dip.1 * scale],
            bg_size: [self.width_px as f32, self.height_px as f32],
            dpi_scale: scale,
            has_bg: if self.has_bg_frame && self.bg_srv.is_some() {
                1.0
            } else {
                0.0
            },
            blur_scale,
            tint_boost,
        };

        unsafe {
            if let (Some(rtv), Some(vs), Some(ps), Some(cbuffer), Some(sampler)) = (
                self.rtv.as_ref(),
                self.vs.as_ref(),
                self.ps.as_ref(),
                self.cbuffer.as_ref(),
                self.sampler.as_ref(),
            ) {
                // Reset D3D11 pipeline state that Direct2D leaves bound on the shared immediate context
                // after EndDraw() (blend state, scissor rasterizer, input layout, auxiliary shader stages).
                self.d3d_ctx.OMSetBlendState(None, None, 0xFFFF_FFFF);
                self.d3d_ctx.OMSetDepthStencilState(None, 0);
                self.d3d_ctx.RSSetState(None);
                self.d3d_ctx.IASetInputLayout(None);
                self.d3d_ctx.GSSetShader(None, None);
                self.d3d_ctx.HSSetShader(None, None);
                self.d3d_ctx.DSSetShader(None, None);

                let clear = [0.0f32, 0.0, 0.0, 0.0];
                self.d3d_ctx.ClearRenderTargetView(rtv, &clear);
                self.d3d_ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);

                let vp = D3D11_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: self.width_px as f32,
                    Height: self.height_px as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                };
                self.d3d_ctx.RSSetViewports(Some(&[vp]));

                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                if self
                    .d3d_ctx
                    .Map(cbuffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                    .is_ok()
                {
                    std::ptr::copy_nonoverlapping(
                        &params as *const GlassParamsCBuffer as *const u8,
                        mapped.pData as *mut u8,
                        std::mem::size_of::<GlassParamsCBuffer>(),
                    );
                    self.d3d_ctx.Unmap(cbuffer, 0);
                }

                self.d3d_ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                self.d3d_ctx.VSSetShader(vs, None);
                self.d3d_ctx.PSSetShader(ps, None);
                self.d3d_ctx
                    .PSSetConstantBuffers(0, Some(&[Some(cbuffer.clone())]));
                self.d3d_ctx
                    .PSSetSamplers(0, Some(&[Some(sampler.clone())]));
                if let Some(ref srv) = self.bg_srv {
                    self.d3d_ctx
                        .PSSetShaderResources(0, Some(&[Some(srv.clone())]));
                }
                self.d3d_ctx.Draw(3, 0);
                // Unbind SRV/RTV cleanly before Direct2D draws on top
                self.d3d_ctx.PSSetShaderResources(0, Some(&[None]));
                self.d3d_ctx.OMSetRenderTargets(None, None);
            }

            // Pass 2: Begin Direct2D foreground drawing directly over our Liquid Glass shader output!
            self.d2d_ctx.BeginDraw();
            self.d2d_ctx.SetTransform(&mat_identity());
        }
    }

    /// Presents non-blockingly (`Present(0, 0)` — DirectComposition flip-model is VSync-composited
    /// tear-free by DWM and never blocks high-polling-rate `WM_MOUSEMOVE` or starves `WM_TIMER`!).
    /// Returns `true` if GPU device loss (`D2DERR_RECREATE_TARGET` / `DXGI_ERROR_DEVICE_REMOVED`)
    /// triggered an automatic self-healing device recreation.
    pub fn end_frame(&mut self) -> bool {
        let mut needs_recreate = false;
        unsafe {
            if let Err(e) = self.d2d_ctx.EndDraw(None, None) {
                if is_device_lost_hr(e.code().0 as u32) {
                    needs_recreate = true;
                }
            }
            if !needs_recreate {
                let hr = self.swap_chain.Present(0, DXGI_PRESENT(0));
                if is_device_lost_hr(hr.0 as u32) {
                    needs_recreate = true;
                }
            }
        }
        if needs_recreate {
            return self.recreate_device();
        }
        false
    }

    fn recreate_device(&mut self) -> bool {
        self.dupl = None;
        self.bg_srv = None;
        self.bg_tex = None;
        self.has_bg_frame = false;
        self.icon_bitmaps.clear();
        unsafe {
            self.d2d_ctx.SetTarget(None);
        }
        self.target_bitmap = None;
        self.rtv = None;
        self.dcomp_visual = None;
        self.dcomp_target = None;
        if let Some(ref dc) = self.dcomp_device {
            let _ = unsafe { dc.Commit() };
        }
        self.dcomp_device = None;

        if let Ok(fresh_shared) = SharedGpuContext::new() {
            if let Ok(fresh) = Self::new_with_shared(
                &fresh_shared,
                self.hwnd,
                self.width_px,
                self.height_px,
                self.dpi,
                self.enable_glass_shader,
            ) {
                *self = fresh;
                return true;
            }
        }
        false
    }

    pub fn fill_rr(&self, r: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            self.d2d_ctx.FillRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: r,
                    radiusX: radius,
                    radiusY: radius,
                },
                &self.brush,
            );
        }
    }

    pub fn stroke_rr(&self, r: D2D_RECT_F, radius: f32, width: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            self.d2d_ctx.DrawRoundedRectangle(
                &D2D1_ROUNDED_RECT {
                    rect: r,
                    radiusX: radius,
                    radiusY: radius,
                },
                &self.brush,
                width,
                None,
            );
        }
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, r: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            self.d2d_ctx.FillEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: r,
                    radiusY: r,
                },
                &self.brush,
            );
        }
    }

    /// Draws a smooth anti-aliased circular arc (angles in degrees, 0° = right, -90° = up).
    pub fn draw_arc(
        &self,
        cx: f32,
        cy: f32,
        radius: f32,
        start_deg: f32,
        end_deg: f32,
        width: f32,
        color: D2D1_COLOR_F,
    ) {
        let span = (end_deg - start_deg).abs();
        if span < 0.25 {
            return;
        }
        let steps = ((span / 5.5).ceil() as usize).clamp(4, 72);
        let mut prev_x = cx + radius * start_deg.to_radians().cos();
        let mut prev_y = cy + radius * start_deg.to_radians().sin();
        unsafe {
            self.brush.SetColor(&color);
            for i in 1..=steps {
                let t = i as f32 / steps as f32;
                let rad = (start_deg + (end_deg - start_deg) * t).to_radians();
                let nx = cx + radius * rad.cos();
                let ny = cy + radius * rad.sin();
                self.d2d_ctx.DrawLine(
                    D2D_POINT_2F { x: prev_x, y: prev_y },
                    D2D_POINT_2F { x: nx, y: ny },
                    &self.brush,
                    width,
                    None,
                );
                prev_x = nx;
                prev_y = ny;
            }
        }
    }

    pub fn draw_line(&self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            self.d2d_ctx.DrawLine(
                D2D_POINT_2F { x: x1, y: y1 },
                D2D_POINT_2F { x: x2, y: y2 },
                &self.brush,
                width,
                None,
            );
        }
    }

    pub fn draw_bitmap(&self, bmp: &ID2D1Bitmap1, dest: D2D_RECT_F, opacity: f32) {
        unsafe {
            self.d2d_ctx.DrawBitmap(
                bmp,
                Some(&dest),
                opacity,
                D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                None,
                None,
            );
        }
    }

    /// Measures the exact DirectWrite rendered width (in DIPs) of a single-line string using `fmt`,
    /// enabling pixel-accurate symmetric button/capsule sizing and centering on TopBar & Flyouts.
    pub fn measure_text_width(&self, text: &str, fmt: &IDWriteTextFormat, max_w: f32) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            if let Ok(layout) = self._dwrite.CreateTextLayout(&wide, fmt, max_w.max(1.0), 40.0) {
                let mut metrics =
                    windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
                if layout.GetMetrics(&mut metrics).is_ok() {
                    return metrics.widthIncludingTrailingWhitespace.ceil();
                }
            }
        }
        text.chars()
            .map(|c| if c.is_ascii() { 6.0 } else { 11.5 })
            .sum()
    }

    pub fn draw_text(&self, text: &str, fmt: &IDWriteTextFormat, r: D2D_RECT_F, color: D2D1_COLOR_F) {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            self.brush.SetColor(&color);
            self.d2d_ctx.DrawText(
                &wide,
                fmt,
                &r,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
}

fn is_device_lost_hr(code: u32) -> bool {
    matches!(
        code,
        0x8899_000C // D2DERR_RECREATE_TARGET
            | 0x887A_0005 // DXGI_ERROR_DEVICE_REMOVED
            | 0x887A_0006 // DXGI_ERROR_DEVICE_HUNG
            | 0x887A_0007 // DXGI_ERROR_DEVICE_RESET
            | 0x887A_0020 // DXGI_ERROR_DRIVER_INTERNAL_ERROR
    )
}

fn compile_hlsl(
    src: &str,
    entry: windows::core::PCSTR,
    target: windows::core::PCSTR,
) -> windows::core::Result<ID3DBlob> {
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        let mut errs: Option<ID3DBlob> = None;
        let res = D3DCompile(
            src.as_ptr() as *const c_void,
            src.len(),
            None,
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut blob,
            Some(&mut errs),
        );
        if let Err(e) = res {
            if let Some(err_blob) = errs {
                let msg = std::slice::from_raw_parts(
                    err_blob.GetBufferPointer() as *const u8,
                    err_blob.GetBufferSize(),
                );
                eprintln!(
                    "HLSL compile error: {}",
                    String::from_utf8_lossy(msg)
                );
            }
            return Err(e);
        }
        Ok(blob.unwrap())
    }
}

fn make_text_fmt(
    dwrite: &IDWriteFactory,
    size: f32,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
) -> windows::core::Result<IDWriteTextFormat> {
    unsafe {
        let fmt = dwrite.CreateTextFormat(
            w!("Segoe UI Variable Display"),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("zh-CN"),
        )?;
        fmt.SetTextAlignment(align)?;
        fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        Ok(fmt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_USAGE_STAGING,
    };

    /// Reads back `bg_tex` via a temporary staging texture to verify non-black pixel data across
    /// multiple reveal/hide cycles (`begin_capture_session` -> `update_live_backdrop` -> `end_capture_session`).
    fn sample_bg_tex_nonzero_ratio(r: &LiquidGlassRenderer) -> f32 {
        let Some(ref bg) = r.bg_tex else {
            return -1.0;
        };
        unsafe {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: r.width_px,
                Height: r.height_px,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging: Option<ID3D11Texture2D> = None;
            if r.d3d_device.CreateTexture2D(&desc, None, Some(&mut staging)).is_err() {
                return -2.0;
            }
            let staging = staging.unwrap();
            r.d3d_ctx.CopyResource(&staging, bg);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if r.d3d_ctx.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).is_err() {
                return -3.0;
            }
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData as *const u8;
            let mut nonzero = 0usize;
            let mut total = 0usize;
            for y in (0..r.height_px as usize).step_by(4) {
                let row = base.add(y * pitch);
                for x in (0..r.width_px as usize).step_by(4) {
                    let b = *row.add(x * 4);
                    let g = *row.add(x * 4 + 1);
                    let red = *row.add(x * 4 + 2);
                    if b > 2 || g > 2 || red > 2 {
                        nonzero += 1;
                    }
                    total += 1;
                }
            }
            r.d3d_ctx.Unmap(&staging, 0);
            if total == 0 { 0.0 } else { nonzero as f32 / total as f32 }
        }
    }

    #[test]
    fn preserves_non_black_backdrop_across_repeated_capture_sessions() {
        use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, SW_HIDE,
            SW_SHOWNOACTIVATE, SetWindowDisplayAffinity, ShowWindow, WDA_EXCLUDEFROMCAPTURE,
            WDA_NONE, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
            WS_EX_TOPMOST, WS_POPUP,
        };
        unsafe extern "system" fn test_wnd_proc(
            hwnd: HWND,
            msg: u32,
            wp: WPARAM,
            lp: LPARAM,
        ) -> LRESULT {
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap();
            let cls = w!("DeskPad_GlassTest_v4");
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(test_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: cls,
                ..Default::default()
            });
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                cls,
                w!(""),
                WS_POPUP,
                400,
                400,
                400,
                120,
                None,
                None,
                hinst,
                None,
            )
            .unwrap();
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);

            let mut r = LiquidGlassRenderer::new(hwnd, 400, 120, 144.0).unwrap();
            let pill = crate::renderer::rect(20.0, 20.0, 240.0, 68.0);
            for cycle in 1..=5 {
                // Capture BEFORE showing, show window, then re-assert WDA_EXCLUDEFROMCAPTURE (0ms sleep!)
                // to work around Win11 DWM bug where SW_HIDE -> SW_SHOW degrades WDA_EXCLUDEFROMCAPTURE into a black mask!
                r.begin_capture_session(400, 400);
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let _ = SetWindowDisplayAffinity(hwnd, WDA_NONE);
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                r.begin_liquid_glass_frame(pill, 20.0, 1.0, (100.0, 40.0));
                let _ = r.end_frame();

                let seed_ratio = sample_bg_tex_nonzero_ratio(&r);
                let mut dupl_updates = 0;
                for _ in 0..10 {
                    if r.update_live_backdrop(400, 400) {
                        dupl_updates += 1;
                    }
                    r.begin_liquid_glass_frame(pill, 20.0, 1.0, (100.0, 40.0));
                    let _ = r.end_frame();
                    std::thread::sleep(Duration::from_millis(10));
                }
                let post_ratio = sample_bg_tex_nonzero_ratio(&r);
                println!(
                    "Cycle #{cycle} (0ms ReassertWDA): dupl_updates={dupl_updates} seed={seed_ratio:.3} post={post_ratio:.3}"
                );
                assert!(
                    post_ratio > 0.05 || seed_ratio <= 0.05,
                    "Cycle #{cycle} degraded into black WDA mask! seed={seed_ratio:.3} post={post_ratio:.3}"
                );
                let _ = ShowWindow(hwnd, SW_HIDE);
                r.end_capture_session();
                std::thread::sleep(Duration::from_millis(30));
            }
            let _ = DestroyWindow(hwnd);
        }
    }
}
