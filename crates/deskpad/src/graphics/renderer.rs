use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::core::{w, Interface};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BORDER_MODE_HARD, D2D1_COLOR_F,
    D2D1_COMPOSITE_MODE_SOURCE_OVER, D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1GaussianBlur, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_ELLIPSE, D2D1_GAUSSIANBLUR_OPTIMIZATION_SPEED,
    D2D1_GAUSSIANBLUR_PROP_BORDER_MODE, D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION,
    D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_INTERPOLATION_MODE_MULTI_SAMPLE_LINEAR, D2D1_PROPERTY_TYPE_ENUM,
    D2D1_PROPERTY_TYPE_FLOAT, D2D1_ROUNDED_RECT, D2D1_UNIT_MODE_DIPS, ID2D1Bitmap1, ID2D1Device,
    ID2D1DeviceContext, ID2D1Effect, ID2D1Factory1, ID2D1SolidColorBrush,
};
#[cfg(test)]
use windows::Win32::Graphics::Direct2D::{D2D1CreateFactory, D2D1_FACTORY_TYPE_SINGLE_THREADED};
#[cfg(test)]
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::ID3D11Device;
#[cfg(test)]
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
#[cfg(test)]
use windows::Win32::Graphics::DirectComposition::DCompositionCreateDevice3;
use windows::Win32::Graphics::DirectComposition::{
    DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR, IDCompositionAnimation,
    IDCompositionDesktopDevice, IDCompositionScaleTransform, IDCompositionSurface,
    IDCompositionTarget, IDCompositionVisual2, IDCompositionVisual3,
};
#[cfg(test)]
use windows::Win32::Graphics::DirectWrite::{DWriteCreateFactory, DWRITE_FACTORY_TYPE_SHARED};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWRITE_WORD_WRAPPING_WRAP, IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_PRESENT_PARAMETERS, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
    IDXGIDevice, IDXGIDevice3, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
};

use crate::graphics::icon_loader::IconPixels;
use crate::graphics::liquid_glass::SharedGpuContext;

/// Two-layer hardware DirectComposition renderer for Launchpad:
/// - **Layer 1 (`wallpaper_visual`)**: Pre-baked 1/4-res blurred + adaptive-tinted desktop wallpaper
///   living on a tiny `IDCompositionSurface` (~1 MB VRAM), stretched hardware-bilinearly by DWM.
/// - **Layer 2 (`ui_visual`)**: Transparent premultiplied `IDXGISwapChain1` holding icons, search
///   pill, corner controls, and page dots — NEVER redraws the fullscreen background!
///
/// During Launchpad Opening & Closing, `ui_visual` is rendered ONCE and animated purely via
/// DirectComposition `SetOpacity` + `SetScale` (`Commit()`), eliminating ~90% of fullscreen GPU spikes!
pub struct Renderer {
    hwnd: HWND,
    _d3d_device: ID3D11Device,
    _d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    pub ctx: ID2D1DeviceContext,
    pub dwrite: IDWriteFactory,
    swap_chain: Option<IDXGISwapChain1>,

    dcomp_device: Option<IDCompositionDesktopDevice>,
    dcomp_target: Option<IDCompositionTarget>,
    _root_visual: Option<IDCompositionVisual2>,
    wallpaper_visual: Option<IDCompositionVisual2>,
    wallpaper_visual3: Option<IDCompositionVisual3>,
    wallpaper_surface: Option<IDCompositionSurface>,
    wallpaper_stretch: Option<IDCompositionScaleTransform>,
    wallpaper_w: u32,
    wallpaper_h: u32,
    wallpaper_loaded: bool,

    ui_visual: Option<IDCompositionVisual2>,
    ui_visual3: Option<IDCompositionVisual3>,
    ui_scale: Option<IDCompositionScaleTransform>,

    target_bitmap: Option<ID2D1Bitmap1>,
    brush: ID2D1SolidColorBrush,

    pub fmt_label: IDWriteTextFormat,
    pub fmt_search: IDWriteTextFormat,
    pub fmt_menu: IDWriteTextFormat,
    pub fmt_hint: IDWriteTextFormat,
    pub fmt_empty: IDWriteTextFormat,

    blur_effect: Option<ID2D1Effect>,
    icon_bitmaps: HashMap<String, ID2D1Bitmap1>,
    label_layouts: HashMap<String, (String, u32, IDWriteTextLayout)>,

    pub width_px: u32,
    pub height_px: u32,
    pub dpi: f32,
    needs_recreate: bool,
    last_recreate_attempt: Option<Instant>,
    reset_since_last_draw: bool,
}

impl Renderer {
    /// Creates the fullscreen Launchpad renderer reusing the process-wide shared D3D11/D2D/DComp
    /// device so DeskPad never spawns duplicate GPU devices at Windows boot!
    pub fn new_with_shared(
        shared: &SharedGpuContext,
        hwnd: HWND,
        width_px: u32,
        height_px: u32,
        dpi: f32,
    ) -> windows::core::Result<Self> {
        let w = width_px.max(64);
        let h = height_px.max(64);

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

            let ctx = shared
                .d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            ctx.SetUnitMode(D2D1_UNIT_MODE_DIPS);
            ctx.SetDpi(dpi, dpi);

            let (
                dcomp_target,
                root_visual,
                wallpaper_visual,
                wallpaper_visual3,
                wallpaper_stretch,
                ui_visual,
                ui_visual3,
                ui_scale,
            ) = build_dcomp_tree(&shared.dcomp_device, hwnd, &swap_chain, w, h)?;

            let dwrite = shared.dwrite.clone();
            let fmt_label = create_text_format(
                &dwrite,
                13.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                DWRITE_WORD_WRAPPING_WRAP,
            )?;
            let fmt_search = create_text_format(
                &dwrite,
                15.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_NO_WRAP,
            )?;
            let fmt_menu = create_text_format(
                &dwrite,
                13.5,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_NO_WRAP,
            )?;
            let fmt_hint = create_text_format(
                &dwrite,
                12.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_NO_WRAP,
            )?;
            let fmt_empty = create_text_format(
                &dwrite,
                18.0,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_WRAP,
            )?;

            let brush = ctx.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 1.0), None)?;
            let blur_effect = create_cached_blur_effect(&ctx);

            let mut renderer = Self {
                hwnd,
                _d3d_device: shared.d3d_device.clone(),
                _d2d_factory: shared.d2d_factory.clone(),
                _d2d_device: shared.d2d_device.clone(),
                ctx,
                dwrite,
                swap_chain: Some(swap_chain),
                dcomp_device: Some(shared.dcomp_device.clone()),
                dcomp_target: Some(dcomp_target),
                _root_visual: Some(root_visual),
                wallpaper_visual: Some(wallpaper_visual),
                wallpaper_visual3: Some(wallpaper_visual3),
                wallpaper_surface: None,
                wallpaper_stretch: Some(wallpaper_stretch),
                wallpaper_w: 1,
                wallpaper_h: 1,
                wallpaper_loaded: false,
                ui_visual: Some(ui_visual),
                ui_visual3: Some(ui_visual3),
                ui_scale: Some(ui_scale),
                target_bitmap: None,
                brush,
                fmt_label,
                fmt_search,
                fmt_menu,
                fmt_hint,
                fmt_empty,
                blur_effect,
                icon_bitmaps: HashMap::new(),
                label_layouts: HashMap::new(),
                width_px: w,
                height_px: h,
                dpi,
                needs_recreate: false,
                last_recreate_attempt: None,
                reset_since_last_draw: false,
            };
            renderer.bind_swapchain_target()?;
            Ok(renderer)
        }
    }

    #[cfg(test)]
    pub fn new(hwnd: HWND, width_px: u32, height_px: u32, dpi: f32) -> windows::core::Result<Self> {
        let w = width_px.max(64);
        let h = height_px.max(64);

        unsafe {
            let mut d3d_device: Option<ID3D11Device> = None;
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
            let hw_res = D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d_device),
                None,
                None,
            );
            if hw_res.is_err() {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    None,
                    flags,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut d3d_device),
                    None,
                    None,
                )?;
            }
            let d3d_device = d3d_device.unwrap();
            let dxgi_device: IDXGIDevice = d3d_device.cast()?;
            let adapter = dxgi_device.GetAdapter()?;
            let dxgi_factory: IDXGIFactory2 = adapter.GetParent()?;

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
            let swap_chain =
                dxgi_factory.CreateSwapChainForComposition(&d3d_device, &swap_desc, None)?;

            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d_device = d2d_factory.CreateDevice(&dxgi_device)?;
            let ctx = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            ctx.SetUnitMode(D2D1_UNIT_MODE_DIPS);
            ctx.SetDpi(dpi, dpi);

            let dcomp_device: IDCompositionDesktopDevice = DCompositionCreateDevice3(&dxgi_device)?;
            let (
                dcomp_target,
                root_visual,
                wallpaper_visual,
                wallpaper_visual3,
                wallpaper_stretch,
                ui_visual,
                ui_visual3,
                ui_scale,
            ) = build_dcomp_tree(&dcomp_device, hwnd, &swap_chain, w, h)?;

            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;

            let fmt_label = create_text_format(
                &dwrite,
                13.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                DWRITE_WORD_WRAPPING_WRAP,
            )?;
            let fmt_search = create_text_format(
                &dwrite,
                15.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_NO_WRAP,
            )?;
            let fmt_menu = create_text_format(
                &dwrite,
                13.5,
                DWRITE_FONT_WEIGHT_MEDIUM,
                DWRITE_TEXT_ALIGNMENT_LEADING,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_NO_WRAP,
            )?;
            let fmt_hint = create_text_format(
                &dwrite,
                12.0,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_NO_WRAP,
            )?;
            let fmt_empty = create_text_format(
                &dwrite,
                18.0,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                DWRITE_WORD_WRAPPING_WRAP,
            )?;

            let brush = ctx.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 1.0), None)?;
            let blur_effect = create_cached_blur_effect(&ctx);

            let mut renderer = Self {
                hwnd,
                _d3d_device: d3d_device,
                _d2d_factory: d2d_factory,
                _d2d_device: d2d_device,
                ctx,
                dwrite,
                swap_chain: Some(swap_chain),
                dcomp_device: Some(dcomp_device),
                dcomp_target: Some(dcomp_target),
                _root_visual: Some(root_visual),
                wallpaper_visual: Some(wallpaper_visual),
                wallpaper_visual3: Some(wallpaper_visual3),
                wallpaper_surface: None,
                wallpaper_stretch: Some(wallpaper_stretch),
                wallpaper_w: 1,
                wallpaper_h: 1,
                wallpaper_loaded: false,
                ui_visual: Some(ui_visual),
                ui_visual3: Some(ui_visual3),
                ui_scale: Some(ui_scale),
                target_bitmap: None,
                brush,
                fmt_label,
                fmt_search,
                fmt_menu,
                fmt_hint,
                fmt_empty,
                blur_effect,
                icon_bitmaps: HashMap::new(),
                label_layouts: HashMap::new(),
                width_px: w,
                height_px: h,
                dpi,
                needs_recreate: false,
                last_recreate_attempt: None,
                reset_since_last_draw: false,
            };
            renderer.bind_swapchain_target()?;
            Ok(renderer)
        }
    }

    pub fn width_dip(&self) -> f32 {
        self.width_px as f32 * 96.0 / self.dpi
    }

    pub fn height_dip(&self) -> f32 {
        self.height_px as f32 * 96.0 / self.dpi
    }

    pub fn has_wallpaper_surface(&self) -> bool {
        self.wallpaper_loaded && self.wallpaper_surface.is_some()
    }

    #[cfg(test)]
    pub fn has_swapchain(&self) -> bool {
        self.swap_chain.is_some()
    }

    #[cfg(test)]
    pub fn label_layout_count(&self) -> usize {
        self.label_layouts.len()
    }

    /// Releases heavy idle resources when Launchpad is hidden (DirectWrite `label_layouts`,
    /// cached blur effect, `target_bitmap`, and the full-screen double-buffered SwapChain) while
    /// preserving the tiny ~1 MiB 1/4-res `wallpaper_surface` and icon atlas for instant reopen.
    pub fn release_idle_resources(&mut self) {
        self.label_layouts.clear();
        self.label_layouts.shrink_to_fit();
        self.icon_bitmaps.shrink_to_fit();
        self.blur_effect = None;
        unsafe {
            self.ctx.SetTarget(None);
        }
        self.target_bitmap = None;
        if let Some(ref ui_v) = self.ui_visual {
            unsafe {
                let _ = ui_v.SetContent(None);
            }
        }
        self.swap_chain = None;
        unsafe {
            if let Ok(d3d_ctx) = self._d3d_device.GetImmediateContext() {
                d3d_ctx.OMSetRenderTargets(None, None);
                d3d_ctx.Flush();
            }
            if let Some(ref dc) = self.dcomp_device {
                let _ = dc.Commit();
            }
            if let Ok(dxgi3) = self._d3d_device.cast::<IDXGIDevice3>() {
                dxgi3.Trim();
            }
        }
    }

    fn ensure_swapchain(&mut self) -> windows::core::Result<()> {
        if self.swap_chain.is_some() {
            if self.target_bitmap.is_none() {
                self.bind_swapchain_target()?;
            }
            return Ok(());
        }
        let w = self.width_px.max(64);
        let h = self.height_px.max(64);
        unsafe {
            let dxgi_device: IDXGIDevice = self._d3d_device.cast()?;
            let adapter = dxgi_device.GetAdapter()?;
            let dxgi_factory: IDXGIFactory2 = adapter.GetParent()?;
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
            let swap_chain =
                dxgi_factory.CreateSwapChainForComposition(&self._d3d_device, &swap_desc, None)?;
            if let Some(ref ui_v) = self.ui_visual {
                ui_v.SetContent(&swap_chain)?;
            }
            self.swap_chain = Some(swap_chain);
        }
        self.bind_swapchain_target()?;
        self.sync_dcomp_geometry();
        Ok(())
    }

    pub fn resize(&mut self, width_px: u32, height_px: u32, dpi: f32) -> windows::core::Result<()> {
        let w = width_px.max(64);
        let h = height_px.max(64);
        let dpi = if dpi.is_finite() {
            dpi.clamp(48.0, 480.0)
        } else {
            96.0
        };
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
            self.ctx.SetDpi(dpi, dpi);
        }
        if self.swap_chain.is_none() {
            self.width_px = w;
            self.height_px = h;
            if let Err(e) = self.ensure_swapchain() {
                if is_device_lost_hr(e.code().0 as u32) {
                    self.needs_recreate = true;
                    if self.try_recreate_with_backoff() {
                        self.reset_since_last_draw = true;
                        return Ok(());
                    }
                }
                return Err(e);
            }
            return Ok(());
        }
        if w == self.width_px && h == self.height_px && self.target_bitmap.is_some() {
            return Ok(());
        }
        unsafe {
            self.ctx.SetTarget(None);
            self.target_bitmap = None;
            if let Ok(d3d_ctx) = self._d3d_device.GetImmediateContext() {
                d3d_ctx.OMSetRenderTargets(None, None);
                d3d_ctx.Flush();
            }
            let resize_res = self.swap_chain.as_ref().unwrap().ResizeBuffers(
                2,
                w,
                h,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(0),
            );
            if let Err(e) = resize_res {
                let code = e.code().0 as u32;
                if is_device_lost_hr(code) {
                    self.width_px = w;
                    self.height_px = h;
                    self.needs_recreate = true;
                    if self.try_recreate_with_backoff() {
                        self.reset_since_last_draw = true;
                        return Ok(());
                    }
                    return Err(e);
                }
                let _ = self.bind_swapchain_target();
                return Err(e);
            }
        }
        self.width_px = w;
        self.height_px = h;
        self.bind_swapchain_target()?;
        self.sync_dcomp_geometry();
        Ok(())
    }

    fn sync_dcomp_geometry(&self) {
        unsafe {
            if let Some(ref sc) = self.ui_scale {
                let _ = sc.SetCenterX2(self.width_px as f32 * 0.5);
                let _ = sc.SetCenterY2(self.height_px as f32 * 0.52);
            }
            if let Some(ref st) = self.wallpaper_stretch {
                let sx = self.width_px as f32 / self.wallpaper_w.max(1) as f32;
                let sy = self.height_px as f32 / self.wallpaper_h.max(1) as f32;
                let _ = st.SetScaleX2(sx);
                let _ = st.SetScaleY2(sy);
            }
            if let Some(ref dc) = self.dcomp_device {
                let _ = dc.Commit();
            }
        }
    }

    fn bind_swapchain_target(&mut self) -> windows::core::Result<()> {
        let Some(ref sc) = self.swap_chain else {
            return Err(windows::core::Error::from(
                windows::Win32::Foundation::E_FAIL,
            ));
        };
        unsafe {
            let surface: IDXGISurface = sc.GetBuffer(0)?;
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
            let bmp = self.ctx.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
            self.ctx.SetTarget(&bmp);
            self.target_bitmap = Some(bmp);
            Ok(())
        }
    }

    /// Snaps hardware DirectComposition opacity & scale instantaneously using `IDCompositionVisual3`
    /// (single-pass direct blend — ZERO intermediate offscreen render targets in DWM!).
    pub fn set_presentation_state(
        &self,
        wallpaper_opacity: f32,
        ui_opacity: f32,
        ui_scale: f32,
    ) {
        let wp_a = wallpaper_opacity.clamp(0.0, 1.0);
        let ui_a = ui_opacity.clamp(0.0, 1.0);
        let sc = ui_scale.clamp(0.8, 1.25);
        unsafe {
            if let Some(ref v3) = self.wallpaper_visual3 {
                let _ = v3.SetOpacity2(wp_a);
            }
            if let Some(ref v3) = self.ui_visual3 {
                let _ = v3.SetOpacity2(ui_a);
            }
            if let Some(ref tx) = self.ui_scale {
                let _ = tx.SetScaleX2(sc);
                let _ = tx.SetScaleY2(sc);
            }
            if let Some(ref dc) = self.dcomp_device {
                let _ = dc.Commit();
            }
        }
    }

    /// Launches a native 100%-GPU DirectComposition curve animation (`IDCompositionAnimation`)
    /// directly inside `dwm.exe` at locked native monitor refresh rate (e.g. exact 240.00Hz)!
    /// `deskpad.exe` executes ZERO wakeups, ZERO D2D calls, and ZERO `Commit()` roundtrips
    /// for the entire Opening / Closing duration!
    pub fn animate_presentation(
        &self,
        from_alpha: f32,
        to_alpha: f32,
        from_scale: f32,
        to_scale: f32,
        duration_sec: f32,
        ease_in_out: bool,
    ) {
        let Some(ref dc) = self.dcomp_device else {
            return;
        };
        let dur = duration_sec.max(0.01);
        unsafe {
            let fade_anim = if ease_in_out {
                build_ease_in_out_cubic_anim(dc, from_alpha, to_alpha, dur)
            } else {
                build_ease_out_cubic_anim(dc, from_alpha, to_alpha, dur)
            };
            let scale_anim = if ease_in_out {
                build_ease_in_out_cubic_anim(dc, from_scale, to_scale, dur)
            } else {
                build_ease_out_cubic_anim(dc, from_scale, to_scale, dur)
            };

            if let (Ok(fa), Ok(sa)) = (fade_anim, scale_anim) {
                if let Some(ref v3) = self.wallpaper_visual3 {
                    let _ = v3.SetOpacity(&fa);
                }
                if let Some(ref v3) = self.ui_visual3 {
                    let _ = v3.SetOpacity(&fa);
                }
                if let Some(ref tx) = self.ui_scale {
                    let _ = tx.SetScaleX(&sa);
                    let _ = tx.SetScaleY(&sa);
                }
                let _ = dc.Commit();
            } else {
                self.set_presentation_state(to_alpha, to_alpha, to_scale);
            }
        }
    }

    /// Bakes a pre-scaled 1/4-res desktop wallpaper (premultiplied BGRA) with creamy macOS
    /// Launchpad Gaussian blur + adaptive dark glass tint ONCE onto a persistent 1 MB
    /// `IDCompositionSurface` in VRAM! Subsequent Launchpad opens reuse this surface with 0ms cost.
    pub fn set_blurred_wallpaper_from_bgra(
        &mut self,
        w: u32,
        h: u32,
        bgra: &[u8],
    ) -> windows::core::Result<()> {
        if w < 16 || h < 16 || bgra.len() < (w as usize) * (h as usize) * 4 {
            return Ok(());
        }
        let Some(ref dcomp_device) = self.dcomp_device.clone() else {
            return Ok(());
        };
        let Some(ref wp_visual) = self.wallpaper_visual.clone() else {
            return Ok(());
        };

        // Adaptive glass veil: keeps dark wallpapers rich while guaranteeing crisp white text over bright ones
        let avg_luma = estimate_bgra_luma(bgra);
        let veil_alpha = (0.30 + avg_luma * 0.28).clamp(0.32, 0.56);

        unsafe {
            let src_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                ..Default::default()
            };
            let src_bmp = self.ctx.CreateBitmap(
                D2D_SIZE_U {
                    width: w,
                    height: h,
                },
                Some(bgra.as_ptr() as *const _),
                w * 4,
                &src_props,
            )?;

            // Reuse existing IDCompositionSurface if dimensions match, else allocate fresh (~1 MB VRAM)
            let need_new_surface = self.wallpaper_surface.is_none()
                || self.wallpaper_w != w
                || self.wallpaper_h != h;
            if need_new_surface {
                let surf = dcomp_device.CreateSurface(
                    w,
                    h,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )?;
                wp_visual.SetContent(&surf)?;
                self.wallpaper_surface = Some(surf);
                self.wallpaper_w = w;
                self.wallpaper_h = h;
            }

            if self.blur_effect.is_none() {
                self.blur_effect = create_cached_blur_effect(&self.ctx);
            }

            if let Some(ref surf) = self.wallpaper_surface {
                let mut offset = POINT::default();
                let dxgi_surf: IDXGISurface = surf.BeginDraw(None, &mut offset)?;
                // Always close `BeginDraw` cleanly even if `CreateBitmapFromDxgiSurface` fails,
                // and unbind `self.ctx` before releasing `dxgi_surf` so the DComp device is NEVER locked!
                let draw_res: windows::core::Result<()> = (|| {
                    let surf_props = D2D1_BITMAP_PROPERTIES1 {
                        pixelFormat: D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                        },
                        dpiX: 96.0,
                        dpiY: 96.0,
                        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                        ..Default::default()
                    };
                    let surf_bmp = self
                        .ctx
                        .CreateBitmapFromDxgiSurface(&dxgi_surf, Some(&surf_props))?;

                    let ox = offset.x as f32;
                    let oy = offset.y as f32;
                    let dst = rect(ox, oy, ox + w as f32, oy + h as f32);

                    self.ctx.SetTarget(&surf_bmp);
                    self.ctx.SetDpi(96.0, 96.0);
                    self.ctx.BeginDraw();
                    self.ctx.SetTransform(&mat_identity());
                    self.ctx.PushAxisAlignedClip(&dst, D2D1_ANTIALIAS_MODE_ALIASED);

                    if let Some(ref effect) = self.blur_effect {
                        effect.SetInput(0, &src_bmp, true);
                        if let Ok(output) = effect.GetOutput() {
                            let target_pt = D2D_POINT_2F { x: ox, y: oy };
                            let src_rect = rect(0.0, 0.0, w as f32, h as f32);
                            self.ctx.DrawImage(
                                &output,
                                Some(&target_pt),
                                Some(&src_rect),
                                D2D1_INTERPOLATION_MODE_LINEAR,
                                D2D1_COMPOSITE_MODE_SOURCE_OVER,
                            );
                        }
                        effect.SetInput(0, None, true);
                    } else {
                        self.ctx.DrawBitmap(
                            &src_bmp,
                            Some(&dst),
                            1.0,
                            D2D1_INTERPOLATION_MODE_LINEAR,
                            None,
                            None,
                        );
                    }

                    // Bake adaptive dark-glass tint ONCE into the wallpaper surface
                    self.fill_rect(dst, rgba(0.05, 0.07, 0.12, veil_alpha));

                    self.ctx.PopAxisAlignedClip();
                    let _ = self.ctx.EndDraw(None, None);

                    self.ctx.SetTransform(&mat_identity());
                    self.ctx.SetDpi(self.dpi, self.dpi);
                    self.ctx.SetTarget(None);
                    drop(surf_bmp);
                    Ok(())
                })();

                // Always unbind `ctx` and release `dxgi_surf` BEFORE `surf.EndDraw()`!
                self.ctx.SetTransform(&mat_identity());
                self.ctx.SetDpi(self.dpi, self.dpi);
                if let Some(ref target) = self.target_bitmap {
                    self.ctx.SetTarget(target);
                } else {
                    self.ctx.SetTarget(None);
                }
                drop(dxgi_surf);
                let end_res = surf.EndDraw();
                draw_res?;
                end_res?;
            }

            self.wallpaper_loaded = true;
            self.sync_dcomp_geometry();
            Ok(())
        }
    }

    pub fn retain_icons<F: Fn(&str) -> bool>(&mut self, keep: F) {
        self.icon_bitmaps.retain(|k, _| keep(k));
        self.icon_bitmaps.shrink_to_fit();
        self.label_layouts.retain(|k, _| keep(k));
        self.label_layouts.shrink_to_fit();
    }

    /// Returns a cached DirectWrite `IDWriteTextLayout` for an app tile label so pagination and
    /// hover interactions perform ZERO per-frame DirectWrite shaping or COM allocations!
    pub fn get_or_create_label_layout(
        &mut self,
        id: &str,
        text: &str,
        max_w: f32,
        max_h: f32,
    ) -> Option<IDWriteTextLayout> {
        let w_key = (max_w.max(1.0) * 10.0).round() as u32;
        if let Some((cached_txt, cached_w, layout)) = self.label_layouts.get(id) {
            if cached_txt == text && *cached_w == w_key {
                return Some(layout.clone());
            }
        }
        let layout = self.create_layout(text, &self.fmt_label, max_w, max_h)?;
        self.label_layouts
            .insert(id.to_string(), (text.to_string(), w_key, layout.clone()));
        Some(layout)
    }

    pub fn ensure_icon(&mut self, id: &str, pixels: &IconPixels) -> Option<&ID2D1Bitmap1> {
        if !self.icon_bitmaps.contains_key(id) {
            if pixels.width == 0 || pixels.height == 0 {
                return None;
            }
            let stride = pixels.width.checked_mul(4)?;
            let needed = (stride as usize).checked_mul(pixels.height as usize)?;
            if pixels.bgra.len() < needed {
                return None;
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
                let max_dim = self.ctx.GetMaximumBitmapSize();
                if max_dim > 0 && (pixels.width > max_dim || pixels.height > max_dim) {
                    return None;
                }
                if let Ok(bmp) = self.ctx.CreateBitmap(
                    D2D_SIZE_U {
                        width: pixels.width,
                        height: pixels.height,
                    },
                    Some(pixels.bgra.as_ptr() as *const _),
                    stride,
                    &props,
                ) {
                    self.icon_bitmaps.insert(id.to_string(), bmp);
                }
            }
        }
        self.icon_bitmaps.get(id)
    }

    pub fn set_icon(&mut self, id: &str, pixels: &IconPixels) -> Option<&ID2D1Bitmap1> {
        self.icon_bitmaps.remove(id);
        self.ensure_icon(id, pixels)
    }

    pub fn get_icon(&self, id: &str) -> Option<&ID2D1Bitmap1> {
        self.icon_bitmaps.get(id)
    }

    pub fn begin_frame(&self) {
        unsafe {
            self.ctx.BeginDraw();
            self.ctx.SetTransform(&mat_identity());
            self.ctx.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
        }
    }

    /// Starts a partial dirty-rect frame WITHOUT clearing the full 2560x1600 backbuffer!
    /// Caller must call `begin_dirty_clip(r)` / `end_dirty_clip()` for each integer-aligned rect
    /// and finish with `end_frame_dirty(dirty_px_rects)`.
    pub fn begin_partial_frame(&self) {
        unsafe {
            self.ctx.BeginDraw();
            self.ctx.SetTransform(&mat_identity());
        }
    }

    /// Pushes an exact pixel-aligned clip rect and clears ONLY that tiny sub-region to transparent.
    pub fn begin_dirty_clip(&self, clip_dip: D2D_RECT_F) {
        unsafe {
            self.ctx
                .PushAxisAlignedClip(&clip_dip, D2D1_ANTIALIAS_MODE_ALIASED);
            self.ctx.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));
        }
    }

    pub fn end_dirty_clip(&self) {
        unsafe {
            self.ctx.PopAxisAlignedClip();
        }
    }

    /// Ends the frame and presents non-blockingly (`Present(0, 0)` — DirectComposition flip-model
    /// is always VSync-composited by DWM with zero tearing).
    /// Returns `true` if a GPU device reset (`D2DERR_RECREATE_TARGET` / `DXGI_ERROR_DEVICE_REMOVED`)
    /// occurred and the renderer was transparently recreated.
    pub fn end_frame(&mut self) -> bool {
        self.end_frame_dirty(&[])
    }

    /// Ends the frame and presents via `IDXGISwapChain1::Present1` with optional `dirty_px_rects`
    /// so Windows DWM only re-composites the tiny modified icon tiles instead of all 4.1M pixels!
    pub fn end_frame_dirty(&mut self, dirty_px_rects: &[RECT]) -> bool {
        let reset_by_resize = std::mem::take(&mut self.reset_since_last_draw);
        if self.needs_recreate || self.target_bitmap.is_none() || self.swap_chain.is_none() {
            unsafe {
                let _ = self.ctx.EndDraw(None, None);
            }
            self.needs_recreate = true;
            return self.try_recreate_with_backoff();
        }
        let mut device_lost = false;
        unsafe {
            if let Err(e) = self.ctx.EndDraw(None, None) {
                if is_device_lost_hr(e.code().0 as u32) {
                    device_lost = true;
                }
            }
            if !device_lost {
                let sc = self.swap_chain.as_ref().unwrap();
                let hr = if dirty_px_rects.is_empty() {
                    sc.Present(0, DXGI_PRESENT(0))
                } else {
                    let mut rects: Vec<RECT> = dirty_px_rects
                        .iter()
                        .copied()
                        .filter(|r| {
                            r.left >= 0
                                && r.top >= 0
                                && r.right <= self.width_px as i32
                                && r.bottom <= self.height_px as i32
                                && r.right > r.left
                                && r.bottom > r.top
                        })
                        .collect();
                    if rects.is_empty() {
                        sc.Present(0, DXGI_PRESENT(0))
                    } else {
                        let params = DXGI_PRESENT_PARAMETERS {
                            DirtyRectsCount: rects.len() as u32,
                            pDirtyRects: rects.as_mut_ptr(),
                            pScrollRect: std::ptr::null_mut(),
                            pScrollOffset: std::ptr::null_mut(),
                        };
                        let res = sc.Present1(0, DXGI_PRESENT(0), &params);
                        if res.is_err() && !is_device_lost_hr(res.0 as u32) {
                            // Graceful fallback if driver rejects dirty rects on a cold/mode-changed buffer
                            sc.Present(0, DXGI_PRESENT(0))
                        } else {
                            res
                        }
                    }
                };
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
        // Release old DirectComposition tree FIRST so CreateTargetForHwnd succeeds cleanly
        self.blur_effect = None;
        self.icon_bitmaps.clear();
        self.label_layouts.clear();
        self.wallpaper_surface = None;
        self.wallpaper_loaded = false;
        unsafe {
            self.ctx.SetTarget(None);
        }
        self.target_bitmap = None;
        self.ui_visual = None;
        self.ui_visual3 = None;
        self.ui_scale = None;
        self.wallpaper_visual = None;
        self.wallpaper_visual3 = None;
        self.wallpaper_stretch = None;
        self._root_visual = None;
        self.dcomp_target = None;
        if let Some(ref dc) = self.dcomp_device {
            let _ = unsafe { dc.Commit() };
        }
        self.dcomp_device = None;

        // Reuse a single healthy recovered `SharedGpuContext` across all UI windows on TDR!
        if let Ok(fresh_shared) = SharedGpuContext::acquire_recovered(&self._d3d_device) {
            if let Ok(fresh) = Self::new_with_shared(
                &fresh_shared,
                self.hwnd,
                self.width_px,
                self.height_px,
                self.dpi,
            ) {
                *self = fresh;
                return true;
            }
        }
        false
    }

    pub fn set_transform(&self, m: &Matrix3x2) {
        unsafe {
            self.ctx.SetTransform(m);
        }
    }

    pub fn fill_rect(&self, r: D2D_RECT_F, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            self.ctx.FillRectangle(&r, &self.brush);
        }
    }

    pub fn fill_rounded_rect(&self, r: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            let rr = D2D1_ROUNDED_RECT {
                rect: r,
                radiusX: radius,
                radiusY: radius,
            };
            self.ctx.FillRoundedRectangle(&rr, &self.brush);
        }
    }

    pub fn stroke_rounded_rect(&self, r: D2D_RECT_F, radius: f32, stroke: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            let rr = D2D1_ROUNDED_RECT {
                rect: r,
                radiusX: radius,
                radiusY: radius,
            };
            self.ctx.DrawRoundedRectangle(&rr, &self.brush, stroke, None);
        }
    }

    pub fn fill_circle(&self, cx: f32, cy: f32, radius: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            let el = D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: radius,
                radiusY: radius,
            };
            self.ctx.FillEllipse(&el, &self.brush);
        }
    }

    pub fn stroke_circle(&self, cx: f32, cy: f32, radius: f32, stroke: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            let el = D2D1_ELLIPSE {
                point: D2D_POINT_2F { x: cx, y: cy },
                radiusX: radius,
                radiusY: radius,
            };
            self.ctx.DrawEllipse(&el, &self.brush, stroke, None);
        }
    }

    pub fn draw_line(&self, x1: f32, y1: f32, x2: f32, y2: f32, stroke: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            self.ctx.DrawLine(
                D2D_POINT_2F { x: x1, y: y1 },
                D2D_POINT_2F { x: x2, y: y2 },
                &self.brush,
                stroke,
                None,
            );
        }
    }

    pub fn draw_bitmap(&self, bmp: &ID2D1Bitmap1, dest: D2D_RECT_F, opacity: f32) {
        unsafe {
            self.ctx.DrawBitmap(
                bmp,
                Some(&dest),
                opacity,
                D2D1_INTERPOLATION_MODE_MULTI_SAMPLE_LINEAR,
                None,
                None,
            );
        }
    }

    pub fn draw_text_in_rect(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        r: D2D_RECT_F,
        color: D2D1_COLOR_F,
    ) {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            self.brush.SetColor(&color);
            self.ctx.DrawText(
                &wide,
                fmt,
                &r,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    pub fn push_clip(&self, clip_dip: D2D_RECT_F) {
        unsafe {
            self.ctx
                .PushAxisAlignedClip(&clip_dip, D2D1_ANTIALIAS_MODE_ALIASED);
        }
    }

    pub fn pop_clip(&self) {
        unsafe {
            self.ctx.PopAxisAlignedClip();
        }
    }

    pub fn create_layout_no_trim(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        max_w: f32,
        max_h: f32,
    ) -> Option<IDWriteTextLayout> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = self
                .dwrite
                .CreateTextLayout(&wide, fmt, max_w.max(1.0), max_h.max(1.0))
                .ok()?;
            let _ = layout.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            Some(layout)
        }
    }

    pub fn create_layout(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        max_w: f32,
        max_h: f32,
    ) -> Option<IDWriteTextLayout> {
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let layout = self
                .dwrite
                .CreateTextLayout(&wide, fmt, max_w.max(1.0), max_h.max(1.0))
                .ok()?;
            if let Ok(ellipsis) = self.dwrite.CreateEllipsisTrimmingSign(fmt) {
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = layout.SetTrimming(&trimming, &ellipsis);
            }
            Some(layout)
        }
    }

    pub fn draw_layout(&self, layout: &IDWriteTextLayout, x: f32, y: f32, color: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&color);
            self.ctx.DrawTextLayout(
                D2D_POINT_2F { x, y },
                layout,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
        }
    }
}

#[allow(clippy::type_complexity)]
unsafe fn build_dcomp_tree(
    dcomp_device: &IDCompositionDesktopDevice,
    hwnd: HWND,
    swap_chain: &IDXGISwapChain1,
    width_px: u32,
    height_px: u32,
) -> windows::core::Result<(
    IDCompositionTarget,
    IDCompositionVisual2,
    IDCompositionVisual2,
    IDCompositionVisual3,
    IDCompositionScaleTransform,
    IDCompositionVisual2,
    IDCompositionVisual3,
    IDCompositionScaleTransform,
)> {
    let dcomp_target = dcomp_device.CreateTargetForHwnd(hwnd, true)?;
    let root_visual = dcomp_device.CreateVisual()?;

    // Layer 1: Stationary pre-baked blurred desktop wallpaper (direct Visual3 opacity — ZERO intermediate RT!)
    let wallpaper_visual = dcomp_device.CreateVisual()?;
    let wallpaper_visual3: IDCompositionVisual3 = wallpaper_visual.cast()?;
    let wallpaper_stretch = dcomp_device.CreateScaleTransform()?;
    wallpaper_stretch.SetScaleX2(width_px as f32)?;
    wallpaper_stretch.SetScaleY2(height_px as f32)?;
    wallpaper_visual.SetTransform(&wallpaper_stretch)?;
    wallpaper_visual.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
    wallpaper_visual3.SetOpacity2(0.0)?;

    // Layer 2: Transparent Launchpad icon/HUD swapchain (direct Visual3 opacity + scale transform)
    let ui_visual = dcomp_device.CreateVisual()?;
    let ui_visual3: IDCompositionVisual3 = ui_visual.cast()?;
    ui_visual.SetContent(swap_chain)?;
    let ui_scale = dcomp_device.CreateScaleTransform()?;
    ui_scale.SetCenterX2(width_px as f32 * 0.5)?;
    ui_scale.SetCenterY2(height_px as f32 * 0.52)?;
    ui_scale.SetScaleX2(1.0)?;
    ui_scale.SetScaleY2(1.0)?;
    ui_visual.SetTransform(&ui_scale)?;
    ui_visual.SetBitmapInterpolationMode(DCOMPOSITION_BITMAP_INTERPOLATION_MODE_LINEAR)?;
    ui_visual3.SetOpacity2(0.0)?;

    root_visual.AddVisual(&wallpaper_visual, false, None)?;
    root_visual.AddVisual(&ui_visual, true, &wallpaper_visual)?;
    dcomp_target.SetRoot(&root_visual)?;
    dcomp_device.Commit()?;

    Ok((
        dcomp_target,
        root_visual,
        wallpaper_visual,
        wallpaper_visual3,
        wallpaper_stretch,
        ui_visual,
        ui_visual3,
        ui_scale,
    ))
}

/// Builds a native DWM hardware cubic ease-out curve `a + (b-a)*(1 - (1 - t/D)^3)` evaluated at
/// exact native monitor refresh rate (e.g. 240.00Hz) inside `dwm.exe`.
unsafe fn build_ease_out_cubic_anim(
    dc: &IDCompositionDesktopDevice,
    from: f32,
    to: f32,
    duration_sec: f32,
) -> windows::core::Result<IDCompositionAnimation> {
    let anim = dc.CreateAnimation()?;
    let d = duration_sec.max(0.01);
    let delta = to - from;
    let c0 = from;
    let c1 = delta * 3.0 / d;
    let c2 = delta * -3.0 / (d * d);
    let c3 = delta / (d * d * d);
    anim.AddCubic(0.0, c0, c1, c2, c3)?;
    anim.End(d as f64, to)?;
    Ok(anim)
}

/// Builds a native DWM hardware cubic ease-in-out S-curve evaluated at exact native monitor Hz.
unsafe fn build_ease_in_out_cubic_anim(
    dc: &IDCompositionDesktopDevice,
    from: f32,
    to: f32,
    duration_sec: f32,
) -> windows::core::Result<IDCompositionAnimation> {
    let anim = dc.CreateAnimation()?;
    let d = duration_sec.max(0.01);
    let half = d * 0.5;
    let delta = to - from;
    let d3 = d * d * d;
    // Segment 1 [0 .. D/2]: from + delta * 4*(t/D)^3
    anim.AddCubic(0.0, from, 0.0, 0.0, delta * 4.0 / d3)?;
    // Segment 2 [D/2 .. D]: from + delta * (0.5 + 3s/D - 6s^2/D^2 + 4s^3/D^3)
    anim.AddCubic(
        half as f64,
        from + delta * 0.5,
        delta * 3.0 / d,
        delta * -6.0 / (d * d),
        delta * 4.0 / d3,
    )?;
    anim.End(d as f64, to)?;
    Ok(anim)
}

fn estimate_bgra_luma(bgra: &[u8]) -> f32 {
    let pixel_count = bgra.len() / 4;
    if pixel_count == 0 {
        return 0.25;
    }
    let step = (pixel_count / 1024).max(1);
    let mut sum = 0.0f64;
    let mut samples = 0usize;
    let mut i = 0usize;
    while i < pixel_count {
        let base = i * 4;
        let b = bgra[base] as f64 / 255.0;
        let g = bgra[base + 1] as f64 / 255.0;
        let r = bgra[base + 2] as f64 / 255.0;
        sum += 0.299 * r + 0.587 * g + 0.114 * b;
        samples += 1;
        i += step;
    }
    if samples == 0 {
        0.25
    } else {
        (sum / samples as f64).clamp(0.0, 1.0) as f32
    }
}

fn create_cached_blur_effect(ctx: &ID2D1DeviceContext) -> Option<ID2D1Effect> {
    unsafe {
        let effect = ctx.CreateEffect(&CLSID_D2D1GaussianBlur).ok()?;
        // Applied at 1/4 resolution -> visually equivalent to creamy full-res sigma 30.0 macOS blur!
        let std_dev: f32 = 7.5;
        let _ = effect.SetValue(
            D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32,
            D2D1_PROPERTY_TYPE_FLOAT,
            &std_dev.to_le_bytes(),
        );
        let border = D2D1_BORDER_MODE_HARD.0 as u32;
        let _ = effect.SetValue(
            D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32,
            D2D1_PROPERTY_TYPE_ENUM,
            &border.to_le_bytes(),
        );
        let opt = D2D1_GAUSSIANBLUR_OPTIMIZATION_SPEED.0 as u32;
        let _ = effect.SetValue(
            D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0 as u32,
            D2D1_PROPERTY_TYPE_ENUM,
            &opt.to_le_bytes(),
        );
        Some(effect)
    }
}

fn create_text_format(
    dwrite: &IDWriteFactory,
    size: f32,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    align: windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT,
    para: windows::Win32::Graphics::DirectWrite::DWRITE_PARAGRAPH_ALIGNMENT,
    wrap: windows::Win32::Graphics::DirectWrite::DWRITE_WORD_WRAPPING,
) -> windows::core::Result<IDWriteTextFormat> {
    unsafe {
        let fmt = dwrite.CreateTextFormat(
            w!("Microsoft YaHei UI"),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("zh-CN"),
        )?;
        fmt.SetTextAlignment(align)?;
        fmt.SetParagraphAlignment(para)?;
        fmt.SetWordWrapping(wrap)?;
        Ok(fmt)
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

pub fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

pub fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

pub fn point_in_rect(x: f32, y: f32, r: D2D_RECT_F) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

pub fn mat_identity() -> Matrix3x2 {
    Matrix3x2 {
        M11: 1.0,
        M12: 0.0,
        M21: 0.0,
        M22: 1.0,
        M31: 0.0,
        M32: 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, WNDCLASSW,
        WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_POPUP,
    };

    unsafe extern "system" fn test_proc(
        hwnd: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
    ) -> LRESULT {
        DefWindowProcW(hwnd, msg, wp, lp)
    }

    #[test]
    fn live_dcomp_visual3_and_present1_dirty_rects_succeed() {
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap();
            let cls = w!("DeskPad_RendererPresent1Test_v1");
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(test_proc),
                hInstance: hinst.into(),
                lpszClassName: cls,
                ..Default::default()
            });
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                cls,
                w!(""),
                WS_POPUP,
                -2000,
                -2000,
                640,
                400,
                None,
                None,
                hinst,
                None,
            )
            .unwrap();

            let mut r = Renderer::new(hwnd, 640, 400, 96.0).expect("Visual3 Renderer::new");
            // Two initial full frames to synchronize both FLIP_SEQUENTIAL backbuffers
            for _ in 0..2 {
                r.begin_frame();
                r.fill_rounded_rect(rect(20.0, 20.0, 120.0, 120.0), 12.0, rgba(1.0, 1.0, 1.0, 0.2));
                assert!(!r.end_frame(), "full frame must succeed without device reset");
            }
            // Partial dirty-rect frame via Present1
            let dirty = [RECT {
                left: 16,
                top: 16,
                right: 140,
                bottom: 140,
            }];
            r.begin_partial_frame();
            r.begin_dirty_clip(rect(16.0, 16.0, 140.0, 140.0));
            r.fill_rounded_rect(rect(20.0, 20.0, 120.0, 120.0), 12.0, rgba(1.0, 1.0, 1.0, 0.35));
            r.end_dirty_clip();
            assert!(
                !r.end_frame_dirty(&dirty),
                "Present1 dirty-rect frame must succeed cleanly on real GPU"
            );

            // Native DWM GPU curve animation commit
            r.animate_presentation(0.0, 1.0, 1.055, 1.0, 0.22, false);
            r.set_presentation_state(1.0, 1.0, 1.0);

            let _ = DestroyWindow(hwnd);
        }
    }
}
