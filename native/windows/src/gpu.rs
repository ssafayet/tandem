//! GPU export pipeline pieces: one Direct3D 11 device shared by the hardware video decoder,
//! a Direct2D compositor, the video processor (BGRA → NV12) and, when it can take GPU frames,
//! the hardware H.264 encoder.
//!
//! The compositor draws exactly what `tandem_media::compose::Compositor` draws, using the same
//! `RenderPlan::layers_at` rectangles, corner radius rule, mirroring, opacity and ink path
//! rule; only the rasterizer differs (anti-aliasing and resampling may differ by a few levels).
//!
//! Everything here is optional: `Gpu::new` refuses software adapters and devices without
//! video support, and every later step can fail, in which case export falls back to the CPU.

use std::mem::ManuallyDrop;

use tandem_media::compose::hex_rgb;
use tandem_protocol::{InkStroke, Layer, LayerSource, RenderPlan};
use windows::core::Interface;
use windows::Win32::Foundation::{HMODULE, LUID};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::*;
use windows_numerics::{Matrix3x2, Vector2};

use crate::output::log;
use crate::util::{err, Context, Result};

/// Microsoft Basic Render Driver (software): no faster than the CPU path.
const MICROSOFT_VENDOR: u32 = 0x1414;

pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    multithread: ID3D11Multithread,
    pub manager: IMFDXGIDeviceManager,
    pub luid: LUID,
    pub adapter_name: String,
    d2d: ID2D1DeviceContext,
    factory: ID2D1Factory1,
}

/// Holds the device's multithread lock: Media Foundation uses the device from its own threads.
struct Locked<'a>(&'a ID3D11Multithread);

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        unsafe { self.0.Leave() };
    }
}

impl Gpu {
    pub fn new() -> Result<Self> {
        unsafe {
            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_10_0];
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
            let (mut device, mut context) = (None, None);
            // 11.1 is unknown to plain Windows 10 runtimes without the platform update: retry
            // from 11.0 down.
            let created = D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), flags, Some(&levels), D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context))
                .or_else(|_| D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), flags, Some(&levels[1..]), D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context)));
            created.ctx("gpuUnavailable", "Direct3D 11 device with video support")?;
            let (device, context): (ID3D11Device, ID3D11DeviceContext) = (device.unwrap(), context.unwrap());

            let dxgi: IDXGIDevice = device.cast().ctx("gpuUnavailable", "DXGI device")?;
            let desc = dxgi.GetAdapter().and_then(|a| a.GetDesc()).ctx("gpuUnavailable", "adapter")?;
            let adapter_name = crate::util::from_wide(&desc.Description);
            if desc.VendorId == MICROSOFT_VENDOR {
                return Err(err("gpuUnavailable", format!("{adapter_name} is a software adapter")));
            }

            let multithread: ID3D11Multithread = device.cast().ctx("gpuUnavailable", "multithread protection")?;
            let _ = multithread.SetMultithreadProtected(true);

            let mut token = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager).ctx("gpuUnavailable", "DXGI device manager")?;
            let manager = manager.ok_or_else(|| err("gpuUnavailable", "DXGI device manager"))?;
            manager.ResetDevice(&device, token).ctx("gpuUnavailable", "DXGI device manager")?;

            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_MULTI_THREADED, None).ctx("gpuUnavailable", "Direct2D")?;
            let d2d_device = factory.CreateDevice(&dxgi).ctx("gpuUnavailable", "Direct2D device")?;
            let d2d = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE).ctx("gpuUnavailable", "Direct2D context")?;
            d2d.SetUnitMode(D2D1_UNIT_MODE_PIXELS);

            Ok(Self { device, context, multithread, manager, luid: desc.AdapterLuid, adapter_name, d2d, factory })
        }
    }

    fn lock(&self) -> Locked<'_> {
        unsafe { self.multithread.Enter() };
        Locked(&self.multithread)
    }

    fn texture(&self, width: u32, height: u32, format: DXGI_FORMAT, bind: D3D11_BIND_FLAG) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut t = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut t)) }.ctx("gpuFailed", "texture")?;
        t.ok_or_else(|| err("gpuFailed", "texture"))
    }

    fn staging(&self, like: &ID3D11Texture2D) -> Result<ID3D11Texture2D> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { like.GetDesc(&mut desc) };
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        desc.MiscFlags = 0;
        let mut t = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut t)) }.ctx("gpuFailed", "staging texture")?;
        t.ok_or_else(|| err("gpuFailed", "staging texture"))
    }

    fn bitmap(&self, tex: &ID3D11Texture2D, format: DXGI_FORMAT, target: bool) -> Result<ID2D1Bitmap1> {
        let surface: IDXGISurface = tex.cast().ctx("gpuFailed", "texture surface")?;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format,
                // Sources are opaque (their alpha is ignored, as in the CPU compositor); the
                // canvas is premultiplied, which for opaque pixels is the same thing.
                alphaMode: if target { D2D1_ALPHA_MODE_PREMULTIPLIED } else { D2D1_ALPHA_MODE_IGNORE },
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: if target { D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW } else { D2D1_BITMAP_OPTIONS_NONE },
            colorContext: ManuallyDrop::new(None),
        };
        unsafe { self.d2d.CreateBitmapFromDxgiSurface(&surface, Some(&props)) }.ctx("gpuFailed", "Direct2D bitmap")
    }
}

/// A decoded video frame on the GPU, owned by its source's small pool.
pub struct GpuFrame {
    tex: ID3D11Texture2D,
    bitmap: ID2D1Bitmap1,
    format: DXGI_FORMAT,
    pub width: u32,
    pub height: u32,
}

impl GpuFrame {
    pub fn new(gpu: &Gpu, width: u32, height: u32, format: DXGI_FORMAT) -> Result<Self> {
        let tex = gpu.texture(width, height, format, D3D11_BIND_SHADER_RESOURCE)?;
        let bitmap = gpu.bitmap(&tex, format, false)?;
        Ok(Self { tex, bitmap, format, width, height })
    }

    pub fn matches(&self, width: u32, height: u32, format: DXGI_FORMAT) -> bool {
        self.width == width && self.height == height && self.format == format
    }

    /// Copy the top-left `width × height` of a decoder texture (one slice of a texture array).
    pub fn copy_from(&self, gpu: &Gpu, src: &ID3D11Texture2D, subresource: u32) {
        let area = D3D11_BOX { left: 0, top: 0, front: 0, right: self.width, bottom: self.height, back: 1 };
        let _l = gpu.lock();
        unsafe { gpu.context.CopySubresourceRegion(&self.tex, 0, 0, 0, 0, src, subresource, Some(&area)) };
    }

    /// Upload BGRA/BGRX pixels from system memory (software decoders).
    pub fn upload(&self, gpu: &Gpu, data: &[u8], pitch: u32) {
        let _l = gpu.lock();
        unsafe { gpu.context.UpdateSubresource(&self.tex, 0, None, data.as_ptr() as *const _, pitch, 0) };
    }
}

/// The output canvas, drawn by Direct2D.
pub struct Canvas {
    pub width: u32,
    pub height: u32,
    pub tex: ID3D11Texture2D,
    target: ID2D1Bitmap1,
    stroke_style: ID2D1StrokeStyle,
    staging: Option<ID3D11Texture2D>,
}

impl Canvas {
    pub fn new(gpu: &Gpu, width: u32, height: u32) -> Result<Self> {
        let tex = gpu.texture(width, height, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE)?;
        let target = gpu.bitmap(&tex, DXGI_FORMAT_B8G8R8A8_UNORM, true)?;
        let props = D2D1_STROKE_STYLE_PROPERTIES1 {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            dashCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            miterLimit: 10.0,
            dashStyle: D2D1_DASH_STYLE_SOLID,
            dashOffset: 0.0,
            transformType: D2D1_STROKE_TRANSFORM_TYPE_NORMAL,
        };
        let stroke_style = unsafe { gpu.factory.CreateStrokeStyle(&props, None) }.ctx("gpuFailed", "stroke style")?;
        Ok(Self { width, height, tex, target, stroke_style: stroke_style.into(), staging: None })
    }

    /// Draw the plan at output time `t` (ns); same rules as the CPU compositor.
    pub fn render(&self, gpu: &Gpu, plan: &RenderPlan, t: i64, screen: Option<&GpuFrame>, camera: Option<&GpuFrame>) -> Result<()> {
        let _l = gpu.lock();
        let dc = &gpu.d2d;
        unsafe {
            dc.SetTarget(&self.target);
            dc.BeginDraw();
            dc.SetTransform(&Matrix3x2::identity());
            let [r, g, b] = hex_rgb(&plan.background);
            dc.Clear(Some(&color(r, g, b, 1.0)));
            let layers = plan.layers_at(t);
            let mut drawn = Ok(());
            for layer in layers.iter().filter(|l| l.opacity > 0.001) {
                let src = match layer.source {
                    LayerSource::Screen => screen,
                    LayerSource::Camera => camera,
                };
                if let Some(src) = src {
                    drawn = drawn.and(self.draw_layer(gpu, layer, src));
                }
            }
            if !plan.ink.is_empty() {
                if let Some(s) = layers.iter().find(|l| l.source == LayerSource::Screen && l.opacity > 0.001) {
                    drawn = drawn.and(self.draw_ink(gpu, &plan.ink, s, t));
                }
            }
            let ended = dc.EndDraw(None, None);
            dc.SetTarget(None);
            drawn?;
            ended.ctx("gpuFailed", "draw frame")
        }
    }

    fn dst_px(&self, layer: &Layer) -> (f32, f32, f32, f32) {
        let (w, h) = (self.width as f64, self.height as f64);
        ((layer.dst.x * w) as f32, (layer.dst.y * h) as f32, (layer.dst.w * w) as f32, (layer.dst.h * h) as f32)
    }

    /// The layer's rounded rectangle (radius clamped to half the shorter side), as a mask.
    fn mask(&self, gpu: &Gpu, layer: &Layer) -> Result<Option<ID2D1Geometry>> {
        let (x, y, w, h) = self.dst_px(layer);
        if !(w > 0.0 && h > 0.0) {
            return Ok(None);
        }
        let r = ((layer.corner_radius * w.min(h) as f64) as f32).clamp(0.0, w.min(h) / 2.0);
        let rr = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }, radiusX: r, radiusY: r };
        let g = unsafe { gpu.factory.CreateRoundedRectangleGeometry(&rr) }.ctx("gpuFailed", "layer shape")?;
        Ok(Some(g.cast().ctx("gpuFailed", "layer shape")?))
    }

    fn push_mask(&self, gpu: &Gpu, mask: &ID2D1Geometry, opacity: f32) {
        let params = D2D1_LAYER_PARAMETERS1 {
            contentBounds: D2D_RECT_F { left: f32::MIN, top: f32::MIN, right: f32::MAX, bottom: f32::MAX },
            geometricMask: ManuallyDrop::new(Some(mask.clone())),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity,
            opacityBrush: ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        unsafe { gpu.d2d.PushLayer(&params, None) };
        // PushLayer took its own reference.
        drop(ManuallyDrop::into_inner(params.geometricMask));
    }

    fn draw_layer(&self, gpu: &Gpu, layer: &Layer, src: &GpuFrame) -> Result<()> {
        let (dx, dy, dw, dh) = self.dst_px(layer);
        let (sw, sh) = (src.width as f64, src.height as f64);
        let crop = D2D_RECT_F {
            left: (layer.src.x * sw) as f32,
            top: (layer.src.y * sh) as f32,
            right: ((layer.src.x + layer.src.w) * sw) as f32,
            bottom: ((layer.src.y + layer.src.h) * sh) as f32,
        };
        if !(crop.right > crop.left && crop.bottom > crop.top) {
            return Ok(());
        }
        let Some(mask) = self.mask(gpu, layer)? else { return Ok(()) };
        self.push_mask(gpu, &mask, layer.opacity.clamp(0.0, 1.0) as f32);
        unsafe {
            if layer.mirror {
                // x → 2·dx + dw − x maps dst onto itself, flipped.
                gpu.d2d.SetTransform(&Matrix3x2 { M11: -1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: 2.0 * dx + dw, M32: 0.0 });
            }
            let dst = D2D_RECT_F { left: dx, top: dy, right: dx + dw, bottom: dy + dh };
            gpu.d2d.DrawBitmap(&src.bitmap, Some(&dst), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, Some(&crop), None);
            gpu.d2d.SetTransform(&Matrix3x2::identity());
            gpu.d2d.PopLayer();
        }
        Ok(())
    }

    fn draw_ink(&self, gpu: &Gpu, strokes: &[InkStroke], screen: &Layer, t: i64) -> Result<()> {
        let mut visible = strokes.iter().filter(|s| s.opacity_at(t) > 0.001 && s.visible_points(t) > 0).peekable();
        if visible.peek().is_none() || !(screen.src.w > 0.0 && screen.src.h > 0.0) {
            return Ok(());
        }
        let Some(mask) = self.mask(gpu, screen)? else { return Ok(()) };
        let (dx, dy, dw, dh) = self.dst_px(screen);
        let (dx, dy, dw, dh) = (dx as f64, dy as f64, dw as f64, dh as f64);
        let map = |x: f64, y: f64| Vector2 {
            X: (dx + (x - screen.src.x) / screen.src.w * dw) as f32,
            Y: (dy + (y - screen.src.y) / screen.src.h * dh) as f32,
        };
        self.push_mask(gpu, &mask, 1.0);
        let result = (|| -> Result<()> {
            for s in visible {
                let pts: Vec<Vector2> = s.points[..s.visible_points(t)].iter().map(|p| map(p.x, p.y)).collect();
                let alpha = (s.alpha() * s.opacity_at(t) * screen.opacity).clamp(0.0, 1.0) as f32;
                let width = (s.width * dh / screen.src.h).max(1.0) as f32;
                let [r, g, b] = hex_rgb(&s.color);
                let brush = unsafe { gpu.d2d.CreateSolidColorBrush(&color(r, g, b, alpha), None) }.ctx("gpuFailed", "ink brush")?;
                let first = pts[0];
                if pts.iter().all(|p| *p == first) {
                    // A dot: what a zero-length segment with round caps draws.
                    let dot = D2D1_ELLIPSE { point: first, radiusX: width / 2.0, radiusY: width / 2.0 };
                    unsafe { gpu.d2d.FillEllipse(&dot, &brush) };
                    continue;
                }
                let path = ink_path(gpu, &pts)?;
                unsafe { gpu.d2d.DrawGeometry(&path, &brush, width, &self.stroke_style) };
            }
            Ok(())
        })();
        unsafe { gpu.d2d.PopLayer() };
        result
    }

    /// The canvas as BGRA bytes (`width * 4` per row), for a CPU colour conversion.
    pub fn read_bgra(&mut self, gpu: &Gpu, out: &mut Vec<u8>) -> Result<()> {
        if self.staging.is_none() {
            self.staging = Some(gpu.staging(&self.tex)?);
        }
        let staging = self.staging.as_ref().unwrap();
        let (w, h) = (self.width as usize, self.height as usize);
        out.resize(w * h * 4, 0);
        let _l = gpu.lock();
        unsafe {
            gpu.context.CopyResource(staging, &self.tex);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            gpu.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m)).ctx("gpuFailed", "read frame")?;
            for y in 0..h {
                let src = std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), w * 4);
                out[y * w * 4..(y + 1) * w * 4].copy_from_slice(src);
            }
            gpu.context.Unmap(staging, 0);
        }
        Ok(())
    }
}

/// Quadratic curves through the midpoints of consecutive points (the shared ink path rule).
fn ink_path(gpu: &Gpu, pts: &[Vector2]) -> Result<ID2D1PathGeometry> {
    unsafe {
        let path = gpu.factory.CreatePathGeometry().ctx("gpuFailed", "ink path")?;
        let sink = path.Open().ctx("gpuFailed", "ink path")?;
        sink.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_HOLLOW);
        for i in 1..pts.len().saturating_sub(1) {
            let (p, q) = (pts[i], pts[i + 1]);
            sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: p, point2: Vector2 { X: (p.X + q.X) / 2.0, Y: (p.Y + q.Y) / 2.0 } });
        }
        sink.AddLine(pts[pts.len() - 1]);
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close().ctx("gpuFailed", "ink path")?;
        Ok(path.into())
    }
}

fn color(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a }
}

/// BGRA canvas → NV12 (BT.709, limited range, like `tandem_media::color`) with the GPU's
/// video processor.
pub struct Nv12Converter {
    video: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    input: ID3D11VideoProcessorInputView,
    width: u32,
    height: u32,
    /// Encoder-ready textures need this bind flag on some drivers and cannot have it on others.
    bind: D3D11_BIND_FLAG,
    /// Reused when frames are read back to system memory.
    scratch: Option<(ID3D11Texture2D, ID3D11VideoProcessorOutputView, ID3D11Texture2D)>,
}

impl Nv12Converter {
    pub fn new(gpu: &Gpu, canvas: &Canvas, fps: u32) -> Result<Self> {
        unsafe {
            let video: ID3D11VideoDevice = gpu.device.cast().ctx("gpuUnavailable", "video device")?;
            let context: ID3D11VideoContext = gpu.context.cast().ctx("gpuUnavailable", "video context")?;
            let (w, h) = (canvas.width, canvas.height);
            let rate = DXGI_RATIONAL { Numerator: fps.max(1), Denominator: 1 };
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: w,
                InputHeight: h,
                OutputFrameRate: rate,
                OutputWidth: w,
                OutputHeight: h,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
            };
            let enumerator = video.CreateVideoProcessorEnumerator(&desc).ctx("gpuUnavailable", "video processor")?;
            let support = enumerator.CheckVideoProcessorFormat(DXGI_FORMAT_NV12).ctx("gpuUnavailable", "NV12 output")?;
            if support & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_OUTPUT.0 as u32 == 0 {
                return Err(err("gpuUnavailable", "the video processor cannot write NV12"));
            }
            let in_support = enumerator.CheckVideoProcessorFormat(DXGI_FORMAT_B8G8R8A8_UNORM).ctx("gpuUnavailable", "BGRA input")?;
            if in_support & D3D11_VIDEO_PROCESSOR_FORMAT_SUPPORT_INPUT.0 as u32 == 0 {
                return Err(err("gpuUnavailable", "the video processor cannot read BGRA"));
            }
            let processor = video.CreateVideoProcessor(&enumerator, 0).ctx("gpuUnavailable", "video processor")?;
            let in_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
            };
            let mut input = None;
            video.CreateVideoProcessorInputView(&canvas.tex, &enumerator, &in_desc, Some(&mut input)).ctx("gpuUnavailable", "video processor input")?;
            let input = input.ok_or_else(|| err("gpuUnavailable", "video processor input"))?;

            // Full-range RGB in, BT.709 studio-range YCbCr out; no "enhancements".
            // Bitfield: Usage:1, RGB_Range:1 (0 = full), YCbCr_Matrix:1 (1 = BT.709),
            // YCbCr_xvYCC:1, Nominal_Range:2 (1 = 16–235).
            let rgb_full = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 1 << 2 };
            let yuv_709_studio = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) };
            context.VideoProcessorSetStreamColorSpace(&processor, 0, &rgb_full);
            context.VideoProcessorSetOutputColorSpace(&processor, &yuv_709_studio);
            if let Ok(c1) = context.cast::<ID3D11VideoContext1>() {
                c1.VideoProcessorSetStreamColorSpace1(&processor, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
                c1.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
            }
            context.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);

            let mut conv = Self { video, context, enumerator, processor, input, width: w, height: h, bind: D3D11_BIND_RENDER_TARGET | D3D11_BIND_VIDEO_ENCODER, scratch: None };
            if conv.target(gpu).is_err() {
                conv.bind = D3D11_BIND_RENDER_TARGET;
                conv.target(gpu)?;
            }
            Ok(conv)
        }
    }

    /// A new NV12 texture with its output view.
    fn target(&self, gpu: &Gpu) -> Result<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)> {
        let tex = gpu.texture(self.width, self.height, DXGI_FORMAT_NV12, self.bind)?;
        let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
        };
        let mut view = None;
        unsafe { self.video.CreateVideoProcessorOutputView(&tex, &self.enumerator, &desc, Some(&mut view)) }.ctx("gpuFailed", "NV12 target")?;
        Ok((tex, view.ok_or_else(|| err("gpuFailed", "NV12 target"))?))
    }

    fn blt(&self, gpu: &Gpu, view: &ID3D11VideoProcessorOutputView) -> Result<()> {
        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(self.input.clone())),
            ..Default::default()
        };
        let streams = [stream];
        let _l = gpu.lock();
        let r = unsafe { self.context.VideoProcessorBlt(&self.processor, view, 0, &streams) };
        let [stream] = streams;
        drop(ManuallyDrop::into_inner(stream.pInputSurface));
        r.ctx("gpuFailed", "convert to NV12")
    }

    /// Convert the canvas into a fresh NV12 texture for a GPU encoder. A new texture per frame:
    /// the encoder may still be reading earlier ones.
    pub fn convert(&self, gpu: &Gpu) -> Result<ID3D11Texture2D> {
        let (tex, view) = self.target(gpu)?;
        self.blt(gpu, &view)?;
        Ok(tex)
    }

    /// Convert the canvas and read the NV12 planes back (`width * height * 3 / 2` bytes).
    pub fn convert_to_memory(&mut self, gpu: &Gpu, out: &mut [u8]) -> Result<()> {
        if self.scratch.is_none() {
            let (tex, view) = self.target(gpu)?;
            let staging = gpu.staging(&tex)?;
            self.scratch = Some((tex, view, staging));
        }
        let (tex, view, staging) = self.scratch.as_ref().unwrap();
        self.blt(gpu, view)?;
        let (w, h) = (self.width as usize, self.height as usize);
        let _l = gpu.lock();
        unsafe {
            gpu.context.CopyResource(staging, tex);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            gpu.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m)).ctx("gpuFailed", "read NV12")?;
            let pitch = m.RowPitch as usize;
            let base = m.pData as *const u8;
            // Luma rows, then the interleaved chroma plane right after `height` rows.
            for y in 0..h + h / 2 {
                let src = std::slice::from_raw_parts(base.add(y * pitch), w);
                out[y * w..(y + 1) * w].copy_from_slice(src);
            }
            gpu.context.Unmap(staging, 0);
        }
        Ok(())
    }

    /// Black NV12 textures for the encoder trial.
    pub fn black(&self, gpu: &Gpu) -> Result<ID3D11Texture2D> {
        let (w, h) = (self.width as usize, self.height as usize);
        let mut data = vec![16u8; w * h + w * h / 2];
        data[w * h..].fill(128);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: self.width,
            Height: self.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: self.bind.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA { pSysMem: data.as_ptr() as *const _, SysMemPitch: self.width, SysMemSlicePitch: 0 };
        let mut t = None;
        unsafe { gpu.device.CreateTexture2D(&desc, Some(&init), Some(&mut t)) }.ctx("gpuFailed", "black frame")?;
        t.ok_or_else(|| err("gpuFailed", "black frame"))
    }
}

/// A Media Foundation sample wrapping a GPU texture.
pub fn texture_sample(tex: &ID3D11Texture2D, pts: i64, duration: i64) -> Result<IMFSample> {
    unsafe {
        let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, false).ctx("gpuFailed", "GPU sample")?;
        if let Ok(len) = buffer.cast::<IMF2DBuffer>().and_then(|b| b.GetContiguousLength()) {
            let _ = buffer.SetCurrentLength(len);
        }
        let sample = MFCreateSample().ctx("gpuFailed", "GPU sample")?;
        sample.AddBuffer(&buffer).ctx("gpuFailed", "GPU sample")?;
        let _ = sample.SetSampleTime(crate::util::nanos_to_hns(pts));
        let _ = sample.SetSampleDuration(crate::util::nanos_to_hns(duration));
        Ok(sample)
    }
}

/// The texture and slice behind a decoded sample, when the decoder ran on the GPU.
pub fn sample_texture(sample: &IMFSample) -> Option<(ID3D11Texture2D, u32, DXGI_FORMAT, u32, u32)> {
    unsafe {
        let buffer = sample.GetBufferByIndex(0).ok()?;
        let dxgi: IMFDXGIBuffer = buffer.cast().ok()?;
        let mut raw = std::ptr::null_mut();
        dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw).ok()?;
        let tex = ID3D11Texture2D::from_raw(raw);
        let index = dxgi.GetSubresourceIndex().ok()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut desc);
        Some((tex, index, desc.Format, desc.Width, desc.Height))
    }
}

/// Attributes for a source reader that decodes on this GPU.
pub fn reader_attributes(gpu: &Gpu) -> Result<IMFAttributes> {
    let attrs = crate::mf::attributes(3)?;
    unsafe {
        attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &gpu.manager).ctx("gpuFailed", "decoder device")?;
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1).ctx("gpuFailed", "hardware decoding")?;
        // Colour conversion to RGB32 on the GPU (the plain video processing is CPU-only).
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1).ctx("gpuFailed", "GPU colour conversion")?;
    }
    Ok(attrs)
}

pub fn describe(gpu: &Gpu) {
    log(format!("export on the GPU: {}", gpu.adapter_name));
}
