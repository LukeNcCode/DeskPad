use std::collections::HashMap;
use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows::core::{s, w, Interface};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED,
    D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_INTERPOLATION_MODE_MULTI_SAMPLE_LINEAR, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_ROUNDED_RECT, D2D1_UNIT_MODE_DIPS, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext,
    ID2D1Factory1, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_BUFFER_DESC, D3D11_CPU_ACCESS_WRITE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_FILTER_MIN_MAG_MIP_LINEAR, D3D11_MAP_WRITE_DISCARD,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_VIEWPORT,
    ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice3, IDCompositionDesktopDevice, IDCompositionTarget,
    IDCompositionTranslateTransform, IDCompositionVisual2, IDCompositionVisual3,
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
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_OUTDUPL_FRAME_INFO, DXGI_PRESENT,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter, IDXGIDevice,
    IDXGIDevice3, IDXGIFactory1, IDXGIFactory2, IDXGIOutput1, IDXGIOutputDuplication, IDXGISurface,
    IDXGISwapChain1,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
};

use crate::graphics::icon_loader::IconPixels;
use crate::graphics::renderer::{mat_identity, rgba};

/// Hardware-bilinear 5-tap separable Gaussian blur (= exact 9-tap Gaussian!) run ONLY when the
/// underlying desktop strip actually changes (0 blur passes during static-desktop Dock hover/reveal!).
const SEPARABLE_BLUR_HLSL: &str = r#"
cbuffer BlurParams : register(b0) {
    float2 texel_step;
    float2 _pad;
};

Texture2D    src_tex  : register(t0);
SamplerState src_samp : register(s0);

struct VSOut {
    float4 pos : SV_POSITION;
    float2 uv  : TEXCOORD0;
};

float4 ps_blur(VSOut inp) : SV_TARGET {
    float2 uv = inp.uv;
    float3 sum = src_tex.Sample(src_samp, uv).rgb * 0.22702703;
    sum += src_tex.Sample(src_samp, clamp(uv + texel_step * 1.38461538, float2(0.001, 0.001), float2(0.999, 0.999))).rgb * 0.31621622;
    sum += src_tex.Sample(src_samp, clamp(uv - texel_step * 1.38461538, float2(0.001, 0.001), float2(0.999, 0.999))).rgb * 0.31621622;
    sum += src_tex.Sample(src_samp, clamp(uv + texel_step * 3.23076923, float2(0.001, 0.001), float2(0.999, 0.999))).rgb * 0.07027027;
    sum += src_tex.Sample(src_samp, clamp(uv - texel_step * 3.23076923, float2(0.001, 0.001), float2(0.999, 0.999))).rgb * 0.07027027;
    return float4(sum, 1.0);
}
"#;

/// HLSL Crystal-Clear Liquid Glass shader:
/// - Samples two pre-blurred cached textures (`bg_rim_tex` at 1/2-res sigma≈2.1 + `bg_body_tex` at
///   1/4-res sigma≈5.6), dropping per-frame shader load from 125 taps/px to 1–6 taps/px (~21x faster!)
/// - True transparent optical refraction along the curved capsule bevel (zero milky gray haze!)
/// - Balanced 5-band continuous radial spectral prism dispersion on the curved optical bevel
/// - Razor-thin dual-side Fresnel specular rim with delicate prismatic sheen + cursor caustic glint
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
    float  mouse_glow;
    float  tint_boost;
    float  dark_mix;
    float3 _pad_dark;
};

Texture2D    bg_rim_tex  : register(t0);
Texture2D    bg_body_tex : register(t1);
SamplerState bg_samp     : register(s0);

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

float4 ps_main(VSOut inp) : SV_TARGET {
    float s = max(dpi_scale, 0.5);
    float dark = saturate(dark_mix);
    float2 p = inp.uv * canvas_size;
    float2 rel = p - pill_center;
    float d = sdRoundedBox(rel, pill_half, pill_radius);

    // 1. Clean tight floating ambient drop shadow (deeper, richer elevation shadow in obsidian dark mode)
    float d_sh = sdRoundedBox(rel - float2(0.0, lerp(5.0, 6.5, dark) * s), pill_half, pill_radius);
    float shadow_spread = lerp(9.0, 14.0, dark) * s;
    float shadow_a = exp(-max(d_sh, 0.0) / shadow_spread) * lerp(0.30, 0.62, dark) * glass_alpha;
    float4 out_col = float4(0.0, 0.0, 0.0, shadow_a);

    // Anti-aliased capsule coverage
    float mask = saturate(0.5 - d);
    if (mask <= 0.001 || glass_alpha <= 0.001) {
        return out_col;
    }

    float edge = max(-d, 0.0);
    float2 n = gradRoundedBox(rel, pill_half, pill_radius);

    // 2. Curved liquid-lens rim refraction + 5-band continuous optical prism dispersion
    //    Samples pre-blurred Gaussian pyramid (1 tap in body, 6 taps on bevel vs 125 previously!)
    float rim_w = 18.0 * s;
    float rim_t = saturate(1.0 - edge / rim_w);
    float lens_curve = pow(rim_t, 2.0) * (1.0 + 0.38 * rim_t);
    float2 refract_px = -n * (16.5 * s) * lens_curve;
    float2 lens_sample = p + refract_px;

    float3 glass_rgb;
    if (has_bg > 0.5) {
        float2 inv = 1.0 / max(bg_size, float2(1.0, 1.0));
        float2 uv_c = clamp(lens_sample * inv, float2(0.001, 0.001), float2(0.999, 0.999));
        float3 body_rgb = bg_body_tex.Sample(bg_samp, uv_c).rgb;
        if (rim_t < 0.02) {
            glass_rgb = body_rgb;
        } else {
            float2 disp_uv = (-n * (5.2 * s * pow(rim_t, 1.35))) * inv;
            float3 c0 = bg_rim_tex.Sample(bg_samp, clamp(uv_c - disp_uv,       float2(0.001, 0.001), float2(0.999, 0.999))).rgb;
            float3 c1 = bg_rim_tex.Sample(bg_samp, clamp(uv_c - disp_uv * 0.5, float2(0.001, 0.001), float2(0.999, 0.999))).rgb;
            float3 c2 = bg_rim_tex.Sample(bg_samp, uv_c).rgb;
            float3 c3 = bg_rim_tex.Sample(bg_samp, clamp(uv_c + disp_uv * 0.5, float2(0.001, 0.001), float2(0.999, 0.999))).rgb;
            float3 c4 = bg_rim_tex.Sample(bg_samp, clamp(uv_c + disp_uv,       float2(0.001, 0.001), float2(0.999, 0.999))).rgb;
            float3 rim_rgb = float3(
                c0.r * 0.62 + c1.r * 0.38,
                c1.g * 0.32 + c2.g * 0.36 + c3.g * 0.32,
                c3.b * 0.38 + c4.b * 0.62
            );
            glass_rgb = lerp(body_rgb, rim_rgb, smoothstep(0.02, 0.88, rim_t));
        }
    } else {
        glass_rgb = lerp(float3(0.09, 0.12, 0.18), float3(0.032, 0.037, 0.048), dark);
    }

    // 3. Crystal optical vibrancy vs. perceptual smoked-obsidian transmission
    float g_avg = dot(glass_rgb, float3(0.333, 0.333, 0.333));
    float vib = lerp(lerp(1.20, 1.34, rim_t), lerp(1.14, 1.24, rim_t), dark);
    glass_rgb = saturate(lerp(g_avg.xxx, glass_rgb, vib));

    float luma = dot(glass_rgb, float3(0.299, 0.587, 0.114));

    // Branch A: Crystal Clear mode (`dark = 0`) — exact original transparent water-glass math
    float3 clear_rgb = glass_rgb;
    float3 clear_dark = float3(0.05, 0.07, 0.11);
    float clear_darken = saturate(smoothstep(0.52, 0.96, luma) * 0.24 + tint_boost);
    clear_rgb = lerp(clear_rgb, clear_dark, clear_darken);
    clear_rgb = saturate(clear_rgb + float3(0.012, 0.020, 0.032) * (1.0 - luma) * (0.45 + 0.55 * rim_t));

    // Branch B: Obsidian Smoked Dark Glass (`dark = 1`) — sRGB gamma-aware neutral-density glass
    //   - Over white pages: deep smoked charcoal (~#262930) instead of washed-out mid-gray!
    //   - Over colorful wallpapers: rich midnight sapphire/bronze refraction shines subtly through!
    //   - Over dark wallpapers: tangible smoked-obsidian glass chassis (~#12151C) with clean elevation!
    float3 smoked_bg = pow(max(glass_rgb, float3(0.0001, 0.0001, 0.0001)), 1.80);
    float3 obsidian_base = float3(0.026, 0.030, 0.042);
    float obsidian_mix = saturate(0.76 + smoothstep(0.38, 0.95, luma) * 0.10 + tint_boost);
    float3 dark_rgb = lerp(smoked_bg, obsidian_base, obsidian_mix);
    // Subtle dark-graphite glass body floor + delicate top-to-bottom sculptural obsidian sheen
    float dark_floor_k = smoothstep(0.42, 0.04, luma);
    dark_rgb += float3(0.044, 0.049, 0.062) * dark_floor_k;
    float vert_grad = saturate(0.5 - rel.y / max(pill_half.y * 2.0, 1.0));
    dark_rgb = saturate(dark_rgb + float3(0.028, 0.033, 0.046) * pow(vert_grad, 1.35));

    glass_rgb = lerp(clear_rgb, dark_rgb, dark);

    // 4. Razor-sharp thin Fresnel glass specular rim + smooth continuous chromatic bevel dispersion
    float inner_rim = smoothstep(2.0 * s, 0.0, edge);
    float hairline_rim = smoothstep(1.35 * s, 0.0, edge);
    float micro_bevel = smoothstep(8.0 * s, 0.0, edge) * (1.0 - inner_rim);

    // Directional top-left highlight & secondary bottom-right refractive caustic bounce
    float top_light = saturate(-n.y * 0.78 - n.x * 0.22);
    float bot_bounce = saturate(n.y * 0.65 + n.x * 0.25);

    // True C-infinity Gaussian cursor optics modulated by smooth proximity + temporal `mouse_glow`
    float2 m_delta = (p - mouse_pos) / s;
    float m_dist2 = dot(m_delta, m_delta);
    float g_halo = exp(-m_dist2 / (155.0 * 155.0)) * mouse_glow;
    float g_core = exp(-m_dist2 / (68.0 * 68.0)) * mouse_glow;

    // Crystal: sparkling glass rim; Dark Obsidian: precision cool-titanium hairline + sleek cursor glint
    float clear_rim_spec = inner_rim * (
        0.12 + 0.54 * pow(top_light, 1.4) + 0.22 * pow(bot_bounce, 1.8)
        + 0.60 * g_halo + 0.56 * g_core
    );
    float dark_rim_spec = hairline_rim * (
        0.13 + 0.22 * pow(top_light, 1.3) + 0.07 * pow(bot_bounce, 1.8)
        + 0.36 * g_halo + 0.32 * g_core
    );
    float rim_spec = lerp(clear_rim_spec, dark_rim_spec, dark);

    float bevel_glint = micro_bevel * (
        0.045 * top_light * lerp(1.0, 0.45, dark)
        + (0.24 * g_halo + 0.22 * g_core) * lerp(1.0, 0.52, dark)
    );

    // Luminous Liquid Glass surface sweep across the capsule body (Gaussian caustic pool + angled sheen)
    float2 m_ellip = float2(m_delta.x * 0.68, m_delta.y * 1.15);
    float body_glow = exp(-dot(m_ellip, m_ellip) / (108.0 * 108.0)) * mouse_glow;
    float diag_d = m_delta.x * 0.55 + m_delta.y * 0.84;
    float diag_sweep = exp(-(diag_d * diag_d) / (34.0 * 34.0)) * g_halo;
    float sheen_adapt = lerp(1.0, 0.56, smoothstep(0.66, 0.96, luma));
    float cursor_sheen = (0.17 * body_glow + 0.16 * diag_sweep) * lerp(sheen_adapt, 0.65, dark);

    // Continuous smooth thin-film optical spectrum (vivid prism in clear; subtle titanium-blue in dark)
    float prism_phase = n.x * 1.65 - n.y * 0.95 + (rel.x / max(pill_half.x, 1.0)) * 1.1 + m_delta.x * 0.006 * g_halo;
    float3 prism_tint = float3(
        0.92 + 0.13 * sin(prism_phase + 0.4),
        0.97 + 0.05 * cos(prism_phase),
        1.00 - 0.13 * sin(prism_phase + 0.4)
    );
    prism_tint = lerp(prism_tint, float3(0.76, 0.84, 0.96), 0.58 * dark);
    float3 bevel_spectrum = float3(
        0.55 + 0.45 * sin(prism_phase),
        0.55 + 0.45 * sin(prism_phase + 2.094),
        0.55 + 0.45 * sin(prism_phase + 4.188)
    );
    float bevel_prism_str = micro_bevel * (
        0.085 + 0.075 * top_light + 0.055 * bot_bounce + 0.22 * g_halo + 0.14 * g_core
    ) * lerp(1.0, 0.26, dark);
    float3 sheen_col = lerp(prism_tint, float3(0.88, 0.94, 1.0), 0.52);
    glass_rgb = saturate(
        glass_rgb
        + prism_tint * (rim_spec + bevel_glint)
        + bevel_spectrum * bevel_prism_str
        + sheen_col * cursor_sheen
    );

    // Crisp 1px outer glass refraction edge so the capsule separates cleanly on white & dark backgrounds
    float outer_line = smoothstep(1.15 * s, 0.0, edge);
    glass_rgb *= (1.0 - outer_line * lerp(0.16, 0.52, dark));

    float pill_a = mask * glass_alpha;
    float3 final_rgb = glass_rgb * pill_a + out_col.rgb * (1.0 - pill_a);
    float  final_a   = pill_a + out_col.a * (1.0 - pill_a);
    return float4(final_rgb, final_a);
}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct BlurParamsCBuffer {
    texel_step: [f32; 2],
    _pad: [f32; 2],
}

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
    mouse_glow: f32,
    tint_boost: f32,
    dark_mix: f32,
    _pad_dark: [f32; 3],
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
    pub is_integrated_gpu: bool,
    pub dxgi_factory: IDXGIFactory2,
    pub d2d_factory: ID2D1Factory1,
    pub d2d_device: ID2D1Device,
    pub dcomp_device: IDCompositionDesktopDevice,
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

thread_local! {
    static RECOVERED_SHARED_GPU: std::cell::RefCell<Option<SharedGpuContext>> =
        const { std::cell::RefCell::new(None) };
}

fn sanitize_dpi(dpi: f32) -> f32 {
    if dpi.is_finite() {
        dpi.clamp(48.0, 480.0)
    } else {
        96.0
    }
}

#[inline]
fn sanitize_f32(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        fallback
    }
}

impl SharedGpuContext {
    /// Returns `true` if the underlying D3D11 device has been removed/reset (TDR, driver update,
    /// dock/eGPU disconnect) so callers like `ScreenshotManager` can transparently recreate it.
    pub fn is_device_lost(&self) -> bool {
        unsafe { self.d3d_device.GetDeviceRemovedReason().is_err() }
    }

    /// Reuses a single healthy recovered `SharedGpuContext` across all UI windows on this thread
    /// when a TDR / device-loss storm triggers concurrent recreations.
    pub fn acquire_recovered(failed_device: &ID3D11Device) -> windows::core::Result<Self> {
        let failed_raw = failed_device.as_raw();
        if let Some(existing) = RECOVERED_SHARED_GPU.with(|cell| {
            cell.borrow()
                .as_ref()
                .filter(|ctx| ctx.d3d_device.as_raw() != failed_raw && !ctx.is_device_lost())
                .cloned()
        }) {
            return Ok(existing);
        }
        let fresh = Self::new()?;
        RECOVERED_SHARED_GPU.with(|cell| {
            *cell.borrow_mut() = Some(fresh.clone());
        });
        Ok(fresh)
    }
}

/// Selects the hardware DXGI adapter that actually drives the primary desktop display (`(0, 0)`).
/// On hybrid Optimus / AMD Switchable laptops (built-in display wired to iGPU while dGPU has no
/// attached outputs), pinning D3D11 to the display-owning adapter prevents cross-GPU DirectComposition
/// copies and allows `IDXGIOutput1::DuplicateOutput` to succeed natively instead of falling back to GDI!
fn pick_primary_display_adapter() -> Option<IDXGIAdapter> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut fallback: Option<IDXGIAdapter> = None;
        let mut i = 0u32;
        while let Ok(adapter1) = factory.EnumAdapters1(i) {
            i += 1;
            let Ok(desc) = adapter1.GetDesc1() else {
                continue;
            };
            if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
                continue;
            }
            let mut out_idx = 0u32;
            let mut has_any_output = false;
            while let Ok(output) = adapter1.EnumOutputs(out_idx) {
                out_idx += 1;
                has_any_output = true;
                if let Ok(odesc) = output.GetDesc() {
                    let rc = odesc.DesktopCoordinates;
                    if odesc.AttachedToDesktop.as_bool()
                        && rc.left <= 0
                        && rc.right > 0
                        && rc.top <= 0
                        && rc.bottom > 0
                    {
                        return adapter1.cast::<IDXGIAdapter>().ok();
                    }
                }
            }
            if has_any_output && fallback.is_none() {
                fallback = adapter1.cast::<IDXGIAdapter>().ok();
            }
        }
        fallback
    }
}

/// Classifies whether the display-owning DXGI adapter is a shared-memory integrated GPU
/// (e.g. Intel UHD/Iris/Arc iGPU or AMD Radeon 680M/780M/890M APU in hybrid/Optimus laptops)
/// rather than a discrete GPU (NVIDIA RTX, AMD RX, Intel Arc dGPU with dedicated VRAM).
fn classify_integrated_gpu(
    vendor_id: u32,
    dedicated_vram_bytes: usize,
    shared_mem_bytes: usize,
) -> bool {
    const GIB: usize = 1024 * 1024 * 1024;
    const MIB_768: usize = 768 * 1024 * 1024;
    // Intel (0x8086), AMD (0x1002), Qualcomm/ARM (0x5143 / 0x4D4F) integrated GPUs report
    // <= 512 MiB dedicated VRAM while sharing system RAM; discrete GPUs report >= 2 GiB VRAM.
    if matches!(vendor_id, 0x8086 | 0x1002 | 0x5143 | 0x4D4F) && dedicated_vram_bytes < GIB {
        return true;
    }
    dedicated_vram_bytes < MIB_768 && shared_mem_bytes > dedicated_vram_bytes
}

/// Exponential retry backoff for `IDXGIOutput1::DuplicateOutput` failures so transient MPO / UAC
/// handoffs recover swiftly while unsupported virtual/RDP/hybrid outputs never hammer DWM!
fn duplication_retry_backoff_ms(fail_streak: u8) -> u64 {
    match fail_streak {
        0 | 1 => 250,
        2 => 1_000,
        3 => 3_000,
        _ => 10_000,
    }
}

impl SharedGpuContext {
    pub fn new() -> windows::core::Result<Self> {
        unsafe {
            let mut d3d_device: Option<ID3D11Device> = None;
            let mut d3d_ctx: Option<ID3D11DeviceContext> = None;
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            let preferred_adapter = pick_primary_display_adapter();
            let created_preferred = if let Some(ref adapter) = preferred_adapter {
                D3D11CreateDevice(
                    adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    None,
                    flags,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut d3d_device),
                    None,
                    Some(&mut d3d_ctx),
                )
                .is_ok()
            } else {
                false
            };
            let mut used_warp = false;
            if !created_preferred
                && D3D11CreateDevice(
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
                used_warp = true;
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
            let adapter_desc = adapter.GetDesc().ok();
            let is_integrated_gpu = adapter_desc
                .as_ref()
                .map(|d| {
                    classify_integrated_gpu(
                        d.VendorId,
                        d.DedicatedVideoMemory,
                        d.SharedSystemMemory,
                    )
                })
                .unwrap_or(false);
            if let Some(ref d) = adapter_desc {
                let name_len = d
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(d.Description.len());
                let gpu_name = String::from_utf16_lossy(&d.Description[..name_len]);
                let vram_mb = d.DedicatedVideoMemory / (1024 * 1024);
                let msg = format!(
                    "D3D11 adapter=\"{}\" vendor=0x{:04X} vram={}MiB igpu={} warp={}",
                    gpu_name, d.VendorId, vram_mb, is_integrated_gpu, used_warp
                );
                if used_warp {
                    crate::core::logger::log_warn("gpu", &msg);
                } else {
                    crate::core::logger::log_info("gpu", &msg);
                }
            }
            let dxgi_factory: IDXGIFactory2 = adapter.GetParent()?;
            let dcomp_device: IDCompositionDesktopDevice = DCompositionCreateDevice3(&dxgi_device)?;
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
                is_integrated_gpu,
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
    ps_blur: Option<ID3D11PixelShader>,
    cbuffer: Option<ID3D11Buffer>,
    blur_cbuffer: Option<ID3D11Buffer>,
    sampler: Option<ID3D11SamplerState>,

    // Live DXGI Desktop Duplication (created lazily after reveal settles; skipped on battery eco -> 0 VRAM churn!)
    dupl: Option<IDXGIOutputDuplication>,
    dupl_deferred: bool,
    static_backdrop_only: bool,
    is_integrated_gpu: bool,
    dupl_failed: bool,
    dupl_fail_streak: u8,
    dupl_retry_at: Option<Instant>,
    last_dupl_grab: Instant,
    dupl_output_rect: RECT,
    bg_tex: Option<ID3D11Texture2D>,
    bg_srv: Option<ID3D11ShaderResourceView>,
    // Cached 2-level separable Gaussian blur pyramid (rebuilt ONLY when `bg_tex` updates!)
    bg_rim_tmp: Option<(ID3D11Texture2D, ID3D11RenderTargetView, ID3D11ShaderResourceView)>,
    bg_rim_tex: Option<(ID3D11Texture2D, ID3D11RenderTargetView, ID3D11ShaderResourceView)>,
    bg_body_tmp: Option<(ID3D11Texture2D, ID3D11RenderTargetView, ID3D11ShaderResourceView)>,
    bg_body_tex: Option<(ID3D11Texture2D, ID3D11RenderTargetView, ID3D11ShaderResourceView)>,
    rim_w: u32,
    rim_h: u32,
    body_w: u32,
    body_h: u32,
    bg_blur_dirty: bool,
    last_blur_scale: f32,
    has_bg_frame: bool,

    // Shared Direct2D 1.1 + DirectWrite overlay on the exact same DXGI backbuffer
    _d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    pub d2d_ctx: ID2D1DeviceContext,
    _dwrite: IDWriteFactory,
    target_bitmap: Option<ID2D1Bitmap1>,
    brush: ID2D1SolidColorBrush,

    dcomp_device: Option<IDCompositionDesktopDevice>,
    dcomp_target: Option<IDCompositionTarget>,
    dcomp_visual: Option<IDCompositionVisual2>,
    dcomp_visual3: Option<IDCompositionVisual3>,
    dcomp_translate: Option<IDCompositionTranslateTransform>,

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
    needs_recreate: bool,
    last_recreate_attempt: Option<Instant>,
    reset_since_last_draw: bool,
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
        let dpi = sanitize_dpi(dpi);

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
            let dcomp_visual3 = dcomp_visual.cast::<IDCompositionVisual3>().ok();
            let dcomp_translate = shared.dcomp_device.CreateTranslateTransform().ok();
            if let Some(ref tr) = dcomp_translate {
                let _ = tr.SetOffsetX2(0.0);
                let _ = tr.SetOffsetY2(0.0);
                let _ = dcomp_visual.SetTransform(tr);
            }
            if let Some(ref v3) = dcomp_visual3 {
                let _ = v3.SetOpacity2(1.0);
            }
            dcomp_visual.SetContent(&swap_chain)?;
            dcomp_target.SetRoot(&dcomp_visual)?;
            shared.dcomp_device.Commit()?;

            let (vs, ps, ps_blur, cbuffer, blur_cbuffer, sampler) = if enable_glass_shader {
                let vs_blob = compile_hlsl(LIQUID_GLASS_HLSL, s!("vs_main"), s!("vs_5_0"))?;
                let ps_blob = compile_hlsl(LIQUID_GLASS_HLSL, s!("ps_main"), s!("ps_5_0"))?;
                let blur_blob = compile_hlsl(SEPARABLE_BLUR_HLSL, s!("ps_blur"), s!("ps_5_0"))?;
                let vs_bytes = std::slice::from_raw_parts(
                    vs_blob.GetBufferPointer() as *const u8,
                    vs_blob.GetBufferSize(),
                );
                let ps_bytes = std::slice::from_raw_parts(
                    ps_blob.GetBufferPointer() as *const u8,
                    ps_blob.GetBufferSize(),
                );
                let blur_bytes = std::slice::from_raw_parts(
                    blur_blob.GetBufferPointer() as *const u8,
                    blur_blob.GetBufferSize(),
                );

                let mut vs_out: Option<ID3D11VertexShader> = None;
                shared
                    .d3d_device
                    .CreateVertexShader(vs_bytes, None, Some(&mut vs_out))?;
                let mut ps_out: Option<ID3D11PixelShader> = None;
                shared
                    .d3d_device
                    .CreatePixelShader(ps_bytes, None, Some(&mut ps_out))?;
                let mut ps_blur_out: Option<ID3D11PixelShader> = None;
                shared
                    .d3d_device
                    .CreatePixelShader(blur_bytes, None, Some(&mut ps_blur_out))?;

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

                let blur_cb_desc = D3D11_BUFFER_DESC {
                    ByteWidth: std::mem::size_of::<BlurParamsCBuffer>() as u32,
                    Usage: D3D11_USAGE_DYNAMIC,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                    ..Default::default()
                };
                let mut blur_cb_out: Option<ID3D11Buffer> = None;
                shared
                    .d3d_device
                    .CreateBuffer(&blur_cb_desc, None, Some(&mut blur_cb_out))?;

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

                (vs_out, ps_out, ps_blur_out, cb_out, blur_cb_out, samp_out)
            } else {
                (None, None, None, None, None, None)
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
                ps_blur,
                cbuffer,
                blur_cbuffer,
                sampler,
                dupl: None,
                dupl_deferred: false,
                static_backdrop_only: false,
                is_integrated_gpu: shared.is_integrated_gpu,
                dupl_failed: false,
                dupl_fail_streak: 0,
                dupl_retry_at: None,
                last_dupl_grab: Instant::now() - Duration::from_secs(1),
                dupl_output_rect: RECT::default(),
                bg_tex: None,
                bg_srv: None,
                bg_rim_tmp: None,
                bg_rim_tex: None,
                bg_body_tmp: None,
                bg_body_tex: None,
                rim_w: 0,
                rim_h: 0,
                body_w: 0,
                body_h: 0,
                bg_blur_dirty: true,
                last_blur_scale: 1.0,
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
                dcomp_visual3,
                dcomp_translate,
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
                needs_recreate: false,
                last_recreate_attempt: None,
                reset_since_last_draw: false,
            };
            r.bind_targets()?;
            Ok(r)
        }
    }

    /// Updates hardware DirectComposition vertical slide offset (in DIPs) and opacity in ~4µs
    /// using `IDCompositionVisual3` (single-pass hardware blend, ZERO intermediate render targets,
    /// ZERO D3D11/D2D redraws, ZERO SwapChain flips!).
    pub fn set_visual_slide(&self, offset_y_dip: f32, opacity: f32) {
        let offset_y_px = offset_y_dip * (self.dpi / 96.0);
        let alpha = opacity.clamp(0.0, 1.0);
        unsafe {
            if let Some(ref tr) = self.dcomp_translate {
                let _ = tr.SetOffsetY2(offset_y_px);
            }
            if let Some(ref v3) = self.dcomp_visual3 {
                let _ = v3.SetOpacity2(alpha);
            }
            if let Some(ref dc) = self.dcomp_device {
                let _ = dc.Commit();
            }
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
        let dpi = sanitize_dpi(dpi);
        self.dpi = dpi;
        if self.needs_recreate {
            self.width_px = w;
            self.height_px = h;
            if self.try_recreate_with_backoff() {
                self.reset_since_last_draw = true;
                return Ok(());
            }
            return Err(windows::core::Error::from(
                windows::Win32::Foundation::E_FAIL,
            ));
        }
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
            self.clear_blur_pyramid();
            self.has_bg_frame = false;
            // Flush deferred D3D11/D2D backbuffer references BEFORE ResizeBuffers (prevents DXGI_ERROR_INVALID_CALL)
            self.d3d_ctx.OMSetRenderTargets(None, None);
            self.d3d_ctx.Flush();
            if let Err(e) = self.swap_chain.ResizeBuffers(
                2,
                w,
                h,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(0),
            ) {
                if is_device_lost_hr(e.code().0 as u32) {
                    self.width_px = w;
                    self.height_px = h;
                    self.needs_recreate = true;
                    if self.try_recreate_with_backoff() {
                        self.reset_since_last_draw = true;
                        return Ok(());
                    }
                    return Err(e);
                }
                // Re-bind existing backbuffer so target_bitmap is NEVER left permanently `None`!
                let _ = self.bind_targets();
                return Err(e);
            }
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

    fn clear_blur_pyramid(&mut self) {
        self.bg_rim_tmp = None;
        self.bg_rim_tex = None;
        self.bg_body_tmp = None;
        self.bg_body_tex = None;
        self.rim_w = 0;
        self.rim_h = 0;
        self.body_w = 0;
        self.body_h = 0;
        self.bg_blur_dirty = true;
    }

    fn create_rt_srv_tex(
        &self,
        w: u32,
        h: u32,
    ) -> Option<(ID3D11Texture2D, ID3D11RenderTargetView, ID3D11ShaderResourceView)> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w.max(4),
            Height: h.max(4),
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            ..Default::default()
        };
        unsafe {
            let mut tex: Option<ID3D11Texture2D> = None;
            self.d3d_device
                .CreateTexture2D(&desc, None, Some(&mut tex))
                .ok()?;
            let tex = tex?;
            let mut rtv: Option<ID3D11RenderTargetView> = None;
            self.d3d_device
                .CreateRenderTargetView(&tex, None, Some(&mut rtv))
                .ok()?;
            let mut srv: Option<ID3D11ShaderResourceView> = None;
            self.d3d_device
                .CreateShaderResourceView(&tex, None, Some(&mut srv))
                .ok()?;
            Some((tex, rtv?, srv?))
        }
    }

    fn ensure_blur_pyramid(&mut self) -> bool {
        let rw = (self.width_px / 2).max(4);
        let rh = (self.height_px / 2).max(4);
        let bw = (self.width_px / 4).max(4);
        let bh = (self.height_px / 4).max(4);
        if self.bg_rim_tex.is_some()
            && self.bg_body_tex.is_some()
            && self.rim_w == rw
            && self.rim_h == rh
            && self.body_w == bw
            && self.body_h == bh
        {
            return true;
        }
        let Some(rim_tmp) = self.create_rt_srv_tex(rw, rh) else {
            return false;
        };
        let Some(rim_tex) = self.create_rt_srv_tex(rw, rh) else {
            return false;
        };
        let Some(body_tmp) = self.create_rt_srv_tex(bw, bh) else {
            return false;
        };
        let Some(body_tex) = self.create_rt_srv_tex(bw, bh) else {
            return false;
        };
        self.bg_rim_tmp = Some(rim_tmp);
        self.bg_rim_tex = Some(rim_tex);
        self.bg_body_tmp = Some(body_tmp);
        self.bg_body_tex = Some(body_tex);
        self.rim_w = rw;
        self.rim_h = rh;
        self.body_w = bw;
        self.body_h = bh;
        self.bg_blur_dirty = true;
        true
    }

    /// Rebuilds the cached 2-level separable Gaussian blur pyramid (`bg_rim_tex` sigma≈2.1 +
    /// `bg_body_tex` sigma≈5.6) ONLY when `bg_tex` actually received new desktop pixels!
    fn rebuild_blur_pyramid_if_needed(&mut self, blur_scale: f32) {
        let bs = blur_scale.max(0.5);
        if !self.has_bg_frame || self.bg_srv.is_none() {
            return;
        }
        if !self.bg_blur_dirty && (self.last_blur_scale - bs).abs() < 0.01 && self.bg_body_tex.is_some() {
            return;
        }
        if !self.ensure_blur_pyramid() {
            return;
        }
        let (Some(vs), Some(ps_blur), Some(blur_cb), Some(sampler), Some(bg_srv)) = (
            self.vs.clone(),
            self.ps_blur.clone(),
            self.blur_cbuffer.clone(),
            self.sampler.clone(),
            self.bg_srv.clone(),
        ) else {
            return;
        };
        let (Some((_, rim_tmp_rtv, rim_tmp_srv)), Some((_, rim_rtv, rim_srv)), Some((_, body_tmp_rtv, body_tmp_srv)), Some((_, body_rtv, _))) = (
            self.bg_rim_tmp.clone(),
            self.bg_rim_tex.clone(),
            self.bg_body_tmp.clone(),
            self.bg_body_tex.clone(),
        ) else {
            return;
        };

        let scale = self.dpi / 96.0;
        let inv_w = 1.0 / (self.width_px.max(1) as f32);
        let inv_h = 1.0 / (self.height_px.max(1) as f32);
        // 5-tap bilinear kernel has sigma_0 ≈ 1.637 steps -> rim sigma=2.1, cumulative body sigma=5.6
        let rim_step_px = 1.28 * scale * bs;
        let body_step_px = 3.17 * scale * bs;

        let run_pass = |src: &ID3D11ShaderResourceView,
                        dst_rtv: &ID3D11RenderTargetView,
                        dst_w: u32,
                        dst_h: u32,
                        step_x: f32,
                        step_y: f32| {
            unsafe {
                let vp = D3D11_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: dst_w as f32,
                    Height: dst_h as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                };
                self.d3d_ctx.RSSetViewports(Some(&[vp]));
                self.d3d_ctx
                    .OMSetRenderTargets(Some(&[Some(dst_rtv.clone())]), None);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                if self
                    .d3d_ctx
                    .Map(&blur_cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                    .is_ok()
                {
                    let params = BlurParamsCBuffer {
                        texel_step: [step_x, step_y],
                        _pad: [0.0, 0.0],
                    };
                    std::ptr::copy_nonoverlapping(
                        &params as *const BlurParamsCBuffer as *const u8,
                        mapped.pData as *mut u8,
                        std::mem::size_of::<BlurParamsCBuffer>(),
                    );
                    self.d3d_ctx.Unmap(&blur_cb, 0);
                }
                self.d3d_ctx
                    .PSSetShaderResources(0, Some(&[Some(src.clone())]));
                self.d3d_ctx.Draw(3, 0);
                self.d3d_ctx.PSSetShaderResources(0, Some(&[None]));
                self.d3d_ctx.OMSetRenderTargets(None, None);
            }
        };

        unsafe {
            self.d3d_ctx.OMSetBlendState(None, None, 0xFFFF_FFFF);
            self.d3d_ctx.OMSetDepthStencilState(None, 0);
            self.d3d_ctx.RSSetState(None);
            self.d3d_ctx.IASetInputLayout(None);
            self.d3d_ctx.GSSetShader(None, None);
            self.d3d_ctx.HSSetShader(None, None);
            self.d3d_ctx.DSSetShader(None, None);
            self.d3d_ctx
                .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.d3d_ctx.VSSetShader(&vs, None);
            self.d3d_ctx.PSSetShader(&ps_blur, None);
            self.d3d_ctx
                .PSSetConstantBuffers(0, Some(&[Some(blur_cb.clone())]));
            self.d3d_ctx
                .PSSetSamplers(0, Some(&[Some(sampler.clone())]));
        }

        // Level 1 (1/2 res): bg_tex -> bg_rim_tmp (H) -> bg_rim_tex (V)
        run_pass(&bg_srv, &rim_tmp_rtv, self.rim_w, self.rim_h, rim_step_px * inv_w, 0.0);
        run_pass(&rim_tmp_srv, &rim_rtv, self.rim_w, self.rim_h, 0.0, rim_step_px * inv_h);
        // Level 2 (1/4 res): bg_rim_tex -> bg_body_tmp (H) -> bg_body_tex (V)
        run_pass(&rim_srv, &body_tmp_rtv, self.body_w, self.body_h, body_step_px * inv_w, 0.0);
        run_pass(&body_tmp_srv, &body_rtv, self.body_w, self.body_h, 0.0, body_step_px * inv_h);

        self.bg_blur_dirty = false;
        self.last_blur_scale = bs;
    }

    pub fn is_integrated_gpu(&self) -> bool {
        self.is_integrated_gpu
    }

    pub fn is_static_backdrop_only(&self) -> bool {
        self.static_backdrop_only
    }

    /// Quietly refreshes the single-frame Liquid Glass backdrop once after a window transition
    /// settles (used in zero-handle static glass mode on iGPU / battery eco so DWM keeps MPO!).
    pub fn refresh_static_backdrop(&mut self, win_left: i32, win_top: i32) {
        if self.static_backdrop_only {
            self.capture_gdi_fallback(win_left, win_top);
        }
    }

    /// Enables or disables battery eco / iGPU zero-handle static-backdrop mode:
    /// - When `true` (laptop on battery with power-saver ON): immediately drops the ~19 MiB
    ///   full-screen `IDXGIOutputDuplication` mirror while keeping the single-frame GDI Liquid
    ///   Glass refraction + cached blur pyramid 100% intact (ZERO `+19 MiB` VRAM churn!).
    /// - When `false` (plugged into AC power): permits live DXGI desktop refraction normally.
    pub fn set_static_backdrop_only(&mut self, static_only: bool) {
        let was_static = self.static_backdrop_only;
        self.static_backdrop_only = static_only;
        if static_only {
            self.dupl = None;
            self.dupl_deferred = false;
            self.dupl_failed = false;
            self.dupl_fail_streak = 0;
            self.dupl_retry_at = None;
        } else if was_static && self.has_bg_frame && self.dupl.is_none() {
            // Re-plugged AC while Dock is already open: lazily promote live DXGI refraction
            self.dupl_deferred = true;
        }
    }

    /// Starts real-time DXGI Desktop Duplication for the target monitor (Scheme A),
    /// with seamless single-frame GDI capture fallback (Scheme B) so Liquid Glass ALWAYS works.
    /// Set `defer_duplication = true` during auto-hide Dock reveal so spinning up DWM's
    /// `IDXGIOutputDuplication` mirror pipeline never causes a frame-0 GPU spike!
    pub fn begin_capture_session(
        &mut self,
        win_left: i32,
        win_top: i32,
        defer_duplication: bool,
    ) {
        self.dupl_failed = false;
        self.dupl_fail_streak = 0;
        self.dupl_retry_at = None;
        self.has_bg_frame = false;
        self.bg_blur_dirty = true;
        self.dupl_deferred = defer_duplication && !self.static_backdrop_only;

        // First seed 1 clean background strip immediately (~0.4ms) so frame 0 has live refraction
        // with zero blank/flash delay and zero DWM mirror spin-up spike!
        self.capture_gdi_fallback(win_left, win_top);
        self.last_dupl_grab = Instant::now();
        if !self.static_backdrop_only
            && !defer_duplication
            && self.attach_duplication(win_left, win_top)
        {
            self.last_dupl_grab = Instant::now() - Duration::from_millis(50);
            let _ = self.update_live_backdrop(win_left, win_top);
        }
    }

    /// Promotes a deferred DXGI Desktop Duplication session once the Dock reveal slide settles.
    pub fn promote_deferred_duplication(&mut self, win_left: i32, win_top: i32) {
        if self.static_backdrop_only {
            self.dupl_deferred = false;
            return;
        }
        if self.dupl_deferred && self.dupl.is_none() {
            self.dupl_deferred = false;
            let _ = self.attach_duplication(win_left, win_top);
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
        self.dupl_fail_streak = self.dupl_fail_streak.saturating_add(1);
        let backoff = duplication_retry_backoff_ms(self.dupl_fail_streak);
        self.dupl_retry_at = Some(Instant::now() + Duration::from_millis(backoff));
        false
    }

    pub fn has_backdrop(&self) -> bool {
        self.has_bg_frame && self.bg_tex.is_some() && self.bg_srv.is_some()
    }

    /// Acquires the latest GPU desktop frame (non-blocking 0ms, throttled to <=30Hz so high-Hz
    /// hover/reveal animations over video never churn DXGI/blur passes) and copies ONLY the small
    /// Dock strip inside GPU VRAM! Returns `true` iff the desktop changed.
    pub fn update_live_backdrop(&mut self, win_left: i32, win_top: i32) -> bool {
        if self.dupl_deferred || self.static_backdrop_only {
            return false;
        }
        // Cap live glass backdrop recapture to ~30Hz (33ms): visually indistinguishable behind
        // sigma=5.6 frosted glass, while slashing GPU duplication + blur bandwidth by 4-8x!
        if self.last_dupl_grab.elapsed() < Duration::from_millis(33) {
            return false;
        }
        self.last_dupl_grab = Instant::now();

        // Re-attach duplication cleanly if the window moved onto a different monitor!
        let cx = win_left + (self.width_px as i32) / 2;
        let cy = win_top + (self.height_px as i32) / 2;
        if self.dupl.is_some()
            && !(cx >= self.dupl_output_rect.left
                && cx < self.dupl_output_rect.right
                && cy >= self.dupl_output_rect.top
                && cy < self.dupl_output_rect.bottom)
        {
            self.dupl = None;
            let _ = self.attach_duplication(win_left, win_top);
        }

        // Auto-recover DXGI Desktop Duplication after display switch, UAC, lock screen, or 3D game exit.
        if self.dupl.is_none() && self.dupl_failed {
            if let Some(retry_at) = self.dupl_retry_at {
                if Instant::now() >= retry_at {
                    if !self.attach_duplication(win_left, win_top) && !self.has_bg_frame {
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
                    // Only clear exponential failure streak once a real AcquireNextFrame succeeds!
                    self.dupl_fail_streak = 0;
                    if info.LastPresentTime != 0 && info.AccumulatedFrames > 0 {
                        if let Some(res) = resource.take() {
                            if let Ok(desktop_tex) = res.cast::<ID3D11Texture2D>() {
                                let mut ddesc = D3D11_TEXTURE2D_DESC::default();
                                desktop_tex.GetDesc(&mut ddesc);

                                let rel_x = (win_left - self.dupl_output_rect.left).max(0) as u32;
                                let rel_y = (win_top - self.dupl_output_rect.top).max(0) as u32;
                                let dst_x = (self.dupl_output_rect.left - win_left).max(0) as u32;
                                let dst_y = (self.dupl_output_rect.top - win_top).max(0) as u32;
                                let copy_w = self
                                    .width_px
                                    .saturating_sub(dst_x)
                                    .min(ddesc.Width.saturating_sub(rel_x));
                                let copy_h = self
                                    .height_px
                                    .saturating_sub(dst_y)
                                    .min(ddesc.Height.saturating_sub(rel_y));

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
                                            dst_x,
                                            dst_y,
                                            0,
                                            &desktop_tex,
                                            0,
                                            Some(&src_box),
                                        );
                                        self.has_bg_frame = true;
                                        self.bg_blur_dirty = true;
                                        updated = true;
                                    }
                                }
                            }
                        }
                    }
                    // DXGI contract: release the acquired frame resource BEFORE ReleaseFrame()
                    // even on pointer-only updates where `LastPresentTime == 0`.
                    drop(resource.take());
                    let _ = dupl.ReleaseFrame();
                }
                Err(e) => {
                    if e.code().0 as u32 != 0x887A_0027 {
                        // Exponential backoff on persistent AcquireNextFrame errors (DRM/MPO)
                        self.dupl = None;
                        self.dupl_failed = true;
                        self.dupl_fail_streak = self.dupl_fail_streak.saturating_add(1);
                        let backoff = duplication_retry_backoff_ms(self.dupl_fail_streak);
                        self.dupl_retry_at = Some(Instant::now() + Duration::from_millis(backoff));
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
        self.dupl_deferred = false;
        self.dupl_failed = false;
        self.dupl_fail_streak = 0;
        self.dupl_retry_at = None;
        self.bg_srv = None;
        self.bg_tex = None;
        self.clear_blur_pyramid();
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
                        self.bg_blur_dirty = true;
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

    /// Uploads or replaces a cached icon bitmap from a borrowed BGRA slice (zero extra clone!).
    pub fn set_icon_bgra(&mut self, key: &str, width: u32, height: u32, bgra: &[u8]) -> bool {
        let Some(needed) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
        else {
            return false;
        };
        if width == 0 || height == 0 || bgra.len() < needed {
            return false;
        }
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
            let max_dim = self.d2d_ctx.GetMaximumBitmapSize();
            if max_dim > 0 && (width > max_dim || height > max_dim) {
                return false;
            }
            if let Ok(bmp) = self.d2d_ctx.CreateBitmap(
                D2D_SIZE_U { width, height },
                Some(bgra.as_ptr() as *const _),
                width * 4,
                &props,
            ) {
                self.icon_bitmaps.insert(key.to_string(), bmp);
                return true;
            }
        }
        false
    }

    /// Uploads or replaces a cached icon bitmap (used for live animated tray icons like WeChat/Clash).
    pub fn set_icon(&mut self, key: &str, pixels: &IconPixels) {
        let _ = self.set_icon_bgra(key, pixels.width, pixels.height, &pixels.bgra);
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
    #[cfg(test)]
    pub fn begin_liquid_glass_frame(
        &mut self,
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
            1.0,
            0.0,
            0.0,
        );
    }

    #[allow(dead_code)]
    pub fn begin_liquid_glass_frame_with_glow(
        &mut self,
        pill_rect_dip: D2D_RECT_F,
        pill_radius_dip: f32,
        glass_alpha: f32,
        mouse_dip: (f32, f32),
        mouse_glow: f32,
    ) {
        self.begin_liquid_glass_frame_styled(
            pill_rect_dip,
            pill_radius_dip,
            glass_alpha,
            mouse_dip,
            mouse_glow,
            1.0,
            0.0,
            0.0,
        );
    }

    pub fn begin_liquid_glass_frame_with_glow_and_dark(
        &mut self,
        pill_rect_dip: D2D_RECT_F,
        pill_radius_dip: f32,
        glass_alpha: f32,
        mouse_dip: (f32, f32),
        mouse_glow: f32,
        dark_mix: f32,
    ) {
        // Silky smoked-obsidian blur (`1.65`) when dark vs crisp crystal refraction (`1.0`) when clear.
        // Snaps cleanly once at midpoint so blur pyramid rebuilds at most once per theme transition.
        let blur_scale = if dark_mix >= 0.5 { 1.65 } else { 1.0 };
        self.begin_liquid_glass_frame_styled(
            pill_rect_dip,
            pill_radius_dip,
            glass_alpha,
            mouse_dip,
            mouse_glow,
            blur_scale,
            0.0,
            dark_mix,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn begin_liquid_glass_frame_styled(
        &mut self,
        pill_rect_dip: D2D_RECT_F,
        pill_radius_dip: f32,
        glass_alpha: f32,
        mouse_dip: (f32, f32),
        mouse_glow: f32,
        blur_scale: f32,
        tint_boost: f32,
        dark_mix: f32,
    ) {
        // Re-blur the tiny 1/2 & 1/4 res cached pyramid ONLY if `bg_tex` actually updated!
        let blur_scale = sanitize_f32(blur_scale, 1.0).clamp(0.5, 4.0);
        self.rebuild_blur_pyramid_if_needed(blur_scale);

        let scale = (sanitize_dpi(self.dpi) / 96.0).max(0.5);
        let left = sanitize_f32(pill_rect_dip.left, 0.0);
        let top = sanitize_f32(pill_rect_dip.top, 0.0);
        let right = sanitize_f32(pill_rect_dip.right, left + 2.0);
        let bottom = sanitize_f32(pill_rect_dip.bottom, top + 2.0);
        let cx = ((left + right) * 0.5) * scale;
        let cy = ((top + bottom) * 0.5) * scale;
        let hw = ((right - left) * 0.5).max(1.0) * scale;
        let hh = ((bottom - top) * 0.5).max(1.0) * scale;
        let rim_srv = self.bg_rim_tex.as_ref().map(|(_, _, s)| s.clone());
        let body_srv = self.bg_body_tex.as_ref().map(|(_, _, s)| s.clone());
        let have_blurred = self.has_bg_frame && rim_srv.is_some() && body_srv.is_some();

        let params = GlassParamsCBuffer {
            canvas_size: [self.width_px as f32, self.height_px as f32],
            pill_center: [cx, cy],
            pill_half: [hw, hh],
            pill_radius: sanitize_f32(pill_radius_dip, 16.0).max(0.0) * scale,
            glass_alpha: sanitize_f32(glass_alpha, 1.0).clamp(0.0, 1.0),
            mouse_pos: [
                sanitize_f32(mouse_dip.0, -9999.0) * scale,
                sanitize_f32(mouse_dip.1, -9999.0) * scale,
            ],
            bg_size: [self.width_px as f32, self.height_px as f32],
            dpi_scale: scale,
            has_bg: if have_blurred { 1.0 } else { 0.0 },
            mouse_glow: sanitize_f32(mouse_glow, 0.0).clamp(0.0, 1.0),
            tint_boost: sanitize_f32(tint_boost, 0.0).clamp(-0.5, 1.0),
            dark_mix: sanitize_f32(dark_mix, 0.0).clamp(0.0, 1.0),
            _pad_dark: [0.0; 3],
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
                if let (Some(r_srv), Some(b_srv)) = (rim_srv, body_srv) {
                    self.d3d_ctx
                        .PSSetShaderResources(0, Some(&[Some(r_srv), Some(b_srv)]));
                }
                self.d3d_ctx.Draw(3, 0);
                // Unbind SRVs/RTV cleanly before Direct2D draws on top
                self.d3d_ctx.PSSetShaderResources(0, Some(&[None, None]));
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
        let reset_by_resize = std::mem::take(&mut self.reset_since_last_draw);
        if self.needs_recreate || self.target_bitmap.is_none() || self.rtv.is_none() {
            unsafe {
                let _ = self.d2d_ctx.EndDraw(None, None);
            }
            self.needs_recreate = true;
            return self.try_recreate_with_backoff();
        }
        let mut device_lost = false;
        unsafe {
            if let Err(e) = self.d2d_ctx.EndDraw(None, None) {
                if is_device_lost_hr(e.code().0 as u32) {
                    device_lost = true;
                }
            }
            if !device_lost {
                let hr = self.swap_chain.Present(0, DXGI_PRESENT(0));
                if is_device_lost_hr(hr.0 as u32) {
                    device_lost = true;
                }
            }
        }
        if device_lost {
            self.needs_recreate = true;
            return self.try_recreate_with_backoff();
        }
        reset_by_resize
    }

    fn try_recreate_with_backoff(&mut self) -> bool {
        if let Some(last) = self.last_recreate_attempt {
            if last.elapsed() < Duration::from_millis(250) {
                return false;
            }
        }
        self.last_recreate_attempt = Some(Instant::now());
        if self.recreate_device() {
            true
        } else {
            self.needs_recreate = true;
            false
        }
    }

    fn recreate_device(&mut self) -> bool {
        self.needs_recreate = true;
        self.dupl = None;
        self.dupl_deferred = false;
        self.bg_srv = None;
        self.bg_tex = None;
        self.clear_blur_pyramid();
        self.has_bg_frame = false;
        self.icon_bitmaps.clear();
        unsafe {
            self.d2d_ctx.SetTarget(None);
        }
        self.target_bitmap = None;
        self.rtv = None;
        self.dcomp_visual = None;
        self.dcomp_visual3 = None;
        self.dcomp_translate = None;
        self.dcomp_target = None;
        if let Some(ref dc) = self.dcomp_device {
            let _ = unsafe { dc.Commit() };
        }
        self.dcomp_device = None;

        let saved_static_backdrop = self.static_backdrop_only;
        if let Ok(fresh_shared) = SharedGpuContext::acquire_recovered(&self.d3d_device) {
            if let Ok(mut fresh) = Self::new_with_shared(
                &fresh_shared,
                self.hwnd,
                self.width_px,
                self.height_px,
                self.dpi,
                self.enable_glass_shader,
            ) {
                fresh.static_backdrop_only = saved_static_backdrop;
                *self = fresh;
                return true;
            }
        }
        false
    }

    pub fn push_clip(&self, r: D2D_RECT_F) {
        unsafe {
            self.d2d_ctx
                .PushAxisAlignedClip(&r, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
    }

    pub fn pop_clip(&self) {
        unsafe {
            self.d2d_ctx.PopAxisAlignedClip();
        }
    }

    pub fn fill_rect(&self, r: D2D_RECT_F, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            self.d2d_ctx.FillRectangle(&r, &self.brush);
        }
    }

    pub fn stroke_rect(&self, r: D2D_RECT_F, width: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            self.d2d_ctx.DrawRectangle(&r, &self.brush, width, None);
        }
    }

    pub fn stroke_ellipse(&self, r: D2D_RECT_F, width: f32, color: D2D1_COLOR_F) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let rx = ((r.right - r.left) * 0.5).abs();
        let ry = ((r.bottom - r.top) * 0.5).abs();
        unsafe {
            self.brush.SetColor(&color);
            self.d2d_ctx.DrawEllipse(
                &D2D1_ELLIPSE {
                    point: D2D_POINT_2F { x: cx, y: cy },
                    radiusX: rx,
                    radiusY: ry,
                },
                &self.brush,
                width,
                None,
            );
        }
    }

    pub fn fill_triangle(&self, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), color: D2D1_COLOR_F) {
        unsafe {
            let Ok(geo) = self._d2d_factory.CreatePathGeometry() else {
                return;
            };
            let Ok(sink) = geo.Open() else {
                return;
            };
            sink.BeginFigure(D2D_POINT_2F { x: p0.0, y: p0.1 }, D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(D2D_POINT_2F { x: p1.0, y: p1.1 });
            sink.AddLine(D2D_POINT_2F { x: p2.0, y: p2.1 });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            if sink.Close().is_ok() {
                self.brush.SetColor(&color);
                self.d2d_ctx.FillGeometry(&geo, &self.brush, None);
            }
        }
    }

    pub fn draw_bitmap_src_nearest(
        &self,
        bmp: &ID2D1Bitmap1,
        dest: D2D_RECT_F,
        src: D2D_RECT_F,
        opacity: f32,
    ) {
        unsafe {
            self.d2d_ctx.DrawBitmap(
                bmp,
                Some(&dest),
                opacity,
                D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                Some(&src),
                None,
            );
        }
    }

    pub fn create_text_format_px(&self, size: f32) -> Option<IDWriteTextFormat> {
        unsafe {
            let fmt = self
                ._dwrite
                .CreateTextFormat(
                    w!("Segoe UI Variable Display"),
                    None,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size.clamp(10.0, 72.0),
                    w!("zh-CN"),
                )
                .ok()?;
            let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = fmt.SetParagraphAlignment(
                windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
            );
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            Some(fmt)
        }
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
                D2D1_INTERPOLATION_MODE_MULTI_SAMPLE_LINEAR,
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
                crate::core::logger::log_error(
                    "hlsl",
                    &format!("HLSL compile error: {}", String::from_utf8_lossy(msg)),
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
            let pill = crate::graphics::renderer::rect(20.0, 20.0, 240.0, 68.0);
            for cycle in 1..=5 {
                // Capture BEFORE showing, show window, then re-assert WDA_EXCLUDEFROMCAPTURE (0ms sleep!)
                // to work around Win11 DWM bug where SW_HIDE -> SW_SHOW degrades WDA_EXCLUDEFROMCAPTURE into a black mask!
                r.begin_capture_session(400, 400, false);
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                let _ = SetWindowDisplayAffinity(hwnd, WDA_NONE);
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
                r.begin_liquid_glass_frame(pill, 20.0, 1.0, (100.0, 40.0));
                assert!(
                    r.bg_rim_tex.is_some() && r.bg_body_tex.is_some() && !r.bg_blur_dirty,
                    "Cached 2-level separable blur pyramid must be built cleanly on frame 0"
                );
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

    #[test]
    fn duplication_retry_backs_off_exponentially_to_protect_igpu_dwm() {
        assert_eq!(duplication_retry_backoff_ms(1), 250);
        assert_eq!(duplication_retry_backoff_ms(2), 1_000);
        assert_eq!(duplication_retry_backoff_ms(3), 3_000);
        assert_eq!(duplication_retry_backoff_ms(4), 10_000);
        assert_eq!(duplication_retry_backoff_ms(20), 10_000);
        // Live display adapter probe must succeed cleanly on desktop Windows
        assert!(pick_primary_display_adapter().is_some());
    }

    #[test]
    fn classifies_integrated_igpus_vs_discrete_gpus_accurately() {
        const MIB: usize = 1024 * 1024;
        const GIB: usize = 1024 * MIB;
        // Intel UHD/Iris/Arc iGPU (128 MiB dedicated, 16 GiB shared) -> integrated
        assert!(classify_integrated_gpu(0x8086, 128 * MIB, 16 * GIB));
        // AMD Radeon 680M/780M/890M iGPU (512 MiB dedicated, 16 GiB shared) -> integrated
        assert!(classify_integrated_gpu(0x1002, 512 * MIB, 16 * GIB));
        // NVIDIA RTX 4070 Laptop / Desktop (8 GiB dedicated) -> discrete
        assert!(!classify_integrated_gpu(0x10DE, 8 * GIB, 16 * GIB));
        // AMD RX 7800 XT (16 GiB dedicated) -> discrete
        assert!(!classify_integrated_gpu(0x1002, 16 * GIB, 16 * GIB));
        // Intel Arc A770 dGPU (16 GiB dedicated) -> discrete
        assert!(!classify_integrated_gpu(0x8086, 16 * GIB, 16 * GIB));
    }

    #[test]
    fn liquid_glass_dark_theme_shader_compiles_and_cbuffer_is_16_byte_aligned() {
        assert_eq!(
            std::mem::size_of::<GlassParamsCBuffer>() % 16,
            0,
            "D3D11 constant buffers MUST be 16-byte aligned"
        );
        let vs = compile_hlsl(LIQUID_GLASS_HLSL, s!("vs_main"), s!("vs_5_0"))
            .expect("LIQUID_GLASS_HLSL vs_main must compile");
        let ps = compile_hlsl(LIQUID_GLASS_HLSL, s!("ps_main"), s!("ps_5_0"))
            .expect("LIQUID_GLASS_HLSL ps_main with obsidian dark_mix must compile");
        let blur = compile_hlsl(SEPARABLE_BLUR_HLSL, s!("ps_blur"), s!("ps_5_0"))
            .expect("SEPARABLE_BLUR_HLSL ps_blur must compile");
        unsafe {
            assert!(vs.GetBufferSize() > 0);
            assert!(ps.GetBufferSize() > 0);
            assert!(blur.GetBufferSize() > 0);
        }
    }
}
