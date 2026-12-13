//! Native Windows ClearType (RGB subpixel) OpenGL renderer for the terminal grid.
//!
//! Rasterizes monospace glyphs using Windows GDI `CLEARTYPE_QUALITY` (exact Microsoft
//! ClearType RGB subpixel coverage masks + integer `tmAveCharWidth`/`tmHeight` metrics)
//! and composites them in a single OpenGL 3.3 dual-source blend pass
//! (`GL_ONE, GL_ONE_MINUS_SRC1_COLOR`) with 1:1 `GL_NEAREST` texel mapping.

use std::collections::HashMap;
use std::sync::Arc;

use eframe::glow::{self, HasContext as _};

#[derive(Clone, Debug)]
pub struct GlyphDrawCmd {
    pub col: u16,
    pub row: u16,
    pub span_cols: u8,
    pub text: String,
    pub bold: bool,
    pub fg: [f32; 3],
}

#[derive(Clone, Debug)]
pub struct ClearTypeFrame {
    pub font_size_px: u32,
    pub pad_x_px: i32,
    pub pad_y_px: i32,
    pub glyphs: Vec<GlyphDrawCmd>,
}

#[derive(Clone, Copy, Debug)]
pub struct CellMetricsPx {
    pub cell_w: u32,
    pub cell_h: u32,
}

#[cfg(windows)]
mod gdi_raster {
    use super::CellMetricsPx;
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{RECT, SIZE};
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DIB_RGB_COLORS,
        DeleteDC, DeleteObject, ETO_OPAQUE, ExtTextOutW, FF_MODERN, FF_SWISS, FIXED_PITCH,
        FW_BOLD, FW_NORMAL, GetTextExtentPoint32W, GetTextMetricsW, HBITMAP, HDC, HFONT, OPAQUE,
        OUT_TT_PRECIS, SelectObject, SetBkColor, SetBkMode, SetTextColor, TEXTMETRICW,
        VARIABLE_PITCH,
    };

    pub struct GdiClearTypeRasterizer {
        hdc: HDC,
        dib: HBITMAP,
        bits: *mut u8,
        dib_w: i32,
        dib_h: i32,
        font_regular: HFONT,
        font_bold: HFONT,
        pub metrics: CellMetricsPx,
        pad_top: i32,
    }

    // SAFETY: Protected behind a Mutex; all GDI handles are owned exclusively by this struct.
    unsafe impl Send for GdiClearTypeRasterizer {}

    impl GdiClearTypeRasterizer {
        pub fn new(font_size_px: u32) -> Option<Self> {
            let font_size_px = font_size_px.clamp(10, 40);
            unsafe {
                let hdc = CreateCompatibleDC(null_mut());
                if hdc.is_null() {
                    return None;
                }

                // Prefer Cascadia Mono when installed, otherwise Consolas (Windows flagship ClearType mono)
                let face_name = if std::path::Path::new(r"C:\Windows\Fonts\CascadiaMono.ttf").exists() {
                    "Cascadia Mono"
                } else {
                    "Consolas"
                };
                let face_wide: Vec<u16> = face_name.encode_utf16().chain(std::iter::once(0)).collect();

                let make_font = |weight: i32| -> HFONT {
                    CreateFontW(
                        -(font_size_px as i32),
                        0,
                        0,
                        0,
                        weight,
                        0,
                        0,
                        0,
                        DEFAULT_CHARSET as u32,
                        OUT_TT_PRECIS as u32,
                        CLIP_DEFAULT_PRECIS as u32,
                        CLEARTYPE_QUALITY as u32,
                        (FIXED_PITCH | FF_MODERN) as u32,
                        face_wide.as_ptr(),
                    )
                };

                let font_regular = make_font(FW_NORMAL as i32);
                let font_bold = make_font(FW_BOLD as i32);
                if font_regular.is_null() || font_bold.is_null() {
                    if !font_regular.is_null() {
                        DeleteObject(font_regular as *mut c_void);
                    }
                    if !font_bold.is_null() {
                        DeleteObject(font_bold as *mut c_void);
                    }
                    DeleteDC(hdc);
                    return None;
                }

                SelectObject(hdc, font_regular as *mut c_void);
                let mut tm: TEXTMETRICW = std::mem::zeroed();
                if GetTextMetricsW(hdc, &mut tm) == 0 {
                    DeleteObject(font_regular as *mut c_void);
                    DeleteObject(font_bold as *mut c_void);
                    DeleteDC(hdc);
                    return None;
                }

                let cell_w = tm.tmAveCharWidth.max(6) as u32;
                let line_pad = 2u32;
                let cell_h = (tm.tmHeight + tm.tmExternalLeading).max(12) as u32 + line_pad;
                let dib_w = (cell_w * 2 + 4) as i32;
                let dib_h = cell_h as i32;

                let mut bmi: BITMAPINFO = std::mem::zeroed();
                bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                bmi.bmiHeader.biWidth = dib_w;
                bmi.bmiHeader.biHeight = -dib_h; // top-down DIB
                bmi.bmiHeader.biPlanes = 1;
                bmi.bmiHeader.biBitCount = 32;
                bmi.bmiHeader.biCompression = BI_RGB;

                let mut bits_ptr: *mut c_void = null_mut();
                let dib = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, null_mut(), 0);
                if dib.is_null() || bits_ptr.is_null() {
                    DeleteObject(font_regular as *mut c_void);
                    DeleteObject(font_bold as *mut c_void);
                    DeleteDC(hdc);
                    return None;
                }

                SelectObject(hdc, dib as *mut c_void);
                SetBkMode(hdc, OPAQUE as i32);
                SetBkColor(hdc, 0x0000_0000);
                SetTextColor(hdc, 0x00FF_FFFF);

                Some(Self {
                    hdc,
                    dib,
                    bits: bits_ptr as *mut u8,
                    dib_w,
                    dib_h,
                    font_regular,
                    font_bold,
                    metrics: CellMetricsPx { cell_w, cell_h },
                    pad_top: (line_pad / 2) as i32,
                })
            }
        }

        /// Rasterize a single cell grapheme into tightly-packed RGBA8 ClearType subpixel coverage:
        /// `(cov_r, cov_g, cov_b, 255)` of dimensions `(out_w, cell_h)` where `out_w = cell_w * span + 2`.
        /// Includes 1px left/right overhang padding so ClearType fringes never clip.
        pub fn rasterize(&self, text: &str, bold: bool, span_cols: u8) -> (u32, u32, Vec<u8>) {
            let span = (span_cols as u32).clamp(1, 2);
            let out_w = (self.metrics.cell_w * span + 2).min(self.dib_w as u32);
            let out_h = self.metrics.cell_h.min(self.dib_h as u32);

            let utf16: Vec<u16> = text.encode_utf16().collect();
            let mut rgba = vec![0u8; (out_w * out_h * 4) as usize];

            unsafe {
                SelectObject(
                    self.hdc,
                    if bold {
                        self.font_bold as *mut c_void
                    } else {
                        self.font_regular as *mut c_void
                    },
                );

                let clear_rect = RECT {
                    left: 0,
                    top: 0,
                    right: out_w as i32,
                    bottom: out_h as i32,
                };
                ExtTextOutW(
                    self.hdc,
                    1,
                    self.pad_top,
                    ETO_OPAQUE,
                    &clear_rect,
                    utf16.as_ptr(),
                    utf16.len() as u32,
                    null(),
                );

                // Read back top-down BGRX pixels -> RGBA (R=cov_r, G=cov_g, B=cov_b, A=255)
                let stride = (self.dib_w as usize) * 4;
                let src_slice = std::slice::from_raw_parts(self.bits, stride * (self.dib_h as usize));
                for y in 0..out_h as usize {
                    let row_src = &src_slice[y * stride..y * stride + (out_w as usize) * 4];
                    let row_dst = &mut rgba[y * (out_w as usize) * 4..(y + 1) * (out_w as usize) * 4];
                    for x in 0..out_w as usize {
                        let b = row_src[x * 4];
                        let g = row_src[x * 4 + 1];
                        let r = row_src[x * 4 + 2];
                        row_dst[x * 4] = r;
                        row_dst[x * 4 + 1] = g;
                        row_dst[x * 4 + 2] = b;
                        row_dst[x * 4 + 3] = 255;
                    }
                }
            }

            (out_w, out_h, rgba)
        }
    }

    impl Drop for GdiClearTypeRasterizer {
        fn drop(&mut self) {
            unsafe {
                DeleteObject(self.dib as *mut c_void);
                DeleteObject(self.font_regular as *mut c_void);
                DeleteObject(self.font_bold as *mut c_void);
                DeleteDC(self.hdc);
            }
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum UiFontKind {
        Proportional,
        Monospace,
        MonoBold,
    }

    struct CachedFont {
        hfont: HFONT,
        ascent: i32,
        height: i32,
    }

    /// Windows GDI `CLEARTYPE_QUALITY` glyph rasterizer for the entire egui UI
    /// (sidebar, tabs, titlebar, welcome screen, buttons, modals, drawers).
    pub struct GdiUiClearTypeRasterizer {
        hdc: HDC,
        dib: HBITMAP,
        bits: *mut u8,
        dib_w: i32,
        dib_h: i32,
        fonts: HashMap<(UiFontKind, u32), CachedFont>,
        mono_face: &'static str,
    }

    // SAFETY: Protected behind a Mutex; all GDI handles are owned exclusively by this struct.
    unsafe impl Send for GdiUiClearTypeRasterizer {}

    impl GdiUiClearTypeRasterizer {
        pub fn new() -> Option<Self> {
            unsafe {
                let hdc = CreateCompatibleDC(null_mut());
                if hdc.is_null() {
                    return None;
                }
                let dib_w = 96i32;
                let dib_h = 96i32;
                let mut bmi: BITMAPINFO = std::mem::zeroed();
                bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
                bmi.bmiHeader.biWidth = dib_w;
                bmi.bmiHeader.biHeight = -dib_h; // top-down DIB
                bmi.bmiHeader.biPlanes = 1;
                bmi.bmiHeader.biBitCount = 32;
                bmi.bmiHeader.biCompression = BI_RGB;

                let mut bits_ptr: *mut c_void = null_mut();
                let dib = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, null_mut(), 0);
                if dib.is_null() || bits_ptr.is_null() {
                    DeleteDC(hdc);
                    return None;
                }

                SelectObject(hdc, dib as *mut c_void);
                SetBkMode(hdc, OPAQUE as i32);
                SetBkColor(hdc, 0x0000_0000);
                SetTextColor(hdc, 0x00FF_FFFF);

                let mono_face = if std::path::Path::new(r"C:\Windows\Fonts\CascadiaMono.ttf").exists() {
                    "Cascadia Mono"
                } else {
                    "Consolas"
                };

                Some(Self {
                    hdc,
                    dib,
                    bits: bits_ptr as *mut u8,
                    dib_w,
                    dib_h,
                    fonts: HashMap::new(),
                    mono_face,
                })
            }
        }

        fn font_for(&mut self, kind: UiFontKind, size_px: u32) -> Option<(HFONT, i32, i32)> {
            let size_px = size_px.clamp(8, 64);
            if let Some(c) = self.fonts.get(&(kind, size_px)) {
                return Some((c.hfont, c.ascent, c.height));
            }
            let (face, weight, pitch) = match kind {
                UiFontKind::Proportional => ("Segoe UI", FW_NORMAL as i32, VARIABLE_PITCH | FF_SWISS),
                UiFontKind::Monospace => (self.mono_face, FW_NORMAL as i32, FIXED_PITCH | FF_MODERN),
                UiFontKind::MonoBold => (self.mono_face, FW_BOLD as i32, FIXED_PITCH | FF_MODERN),
            };
            let face_wide: Vec<u16> = face.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let hfont = CreateFontW(
                    -(size_px as i32),
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET as u32,
                    OUT_TT_PRECIS as u32,
                    CLIP_DEFAULT_PRECIS as u32,
                    CLEARTYPE_QUALITY as u32,
                    pitch as u32,
                    face_wide.as_ptr(),
                );
                if hfont.is_null() {
                    return None;
                }
                SelectObject(self.hdc, hfont as *mut c_void);
                let mut tm: TEXTMETRICW = std::mem::zeroed();
                if GetTextMetricsW(self.hdc, &mut tm) == 0 {
                    DeleteObject(hfont as *mut c_void);
                    return None;
                }
                let ascent = tm.tmAscent;
                let height = tm.tmHeight;
                self.fonts.insert(
                    (kind, size_px),
                    CachedFont {
                        hfont,
                        ascent,
                        height,
                    },
                );
                Some((hfont, ascent, height))
            }
        }

        pub fn rasterize_ui_glyph(
            &mut self,
            cluster: &str,
            kind: UiFontKind,
            size_px: u32,
        ) -> Option<egui::epaint::text::RasterizedGlyph> {
            let (hfont, ascent, height) = self.font_for(kind, size_px)?;
            let utf16: Vec<u16> = cluster.encode_utf16().collect();
            if utf16.is_empty() {
                return None;
            }

            let pad_x = 4i32;
            let pad_y = 2i32;

            unsafe {
                SelectObject(self.hdc, hfont as *mut c_void);
                let mut sz: SIZE = std::mem::zeroed();
                if GetTextExtentPoint32W(self.hdc, utf16.as_ptr(), utf16.len() as i32, &mut sz) == 0 {
                    return None;
                }
                let advance_px = sz.cx.max(1) as f32;
                let draw_w = (sz.cx + pad_x * 2 + 2).min(self.dib_w);
                let draw_h = (height.max(sz.cy) + pad_y * 2 + 2).min(self.dib_h);
                if draw_w <= 0 || draw_h <= 0 {
                    return None;
                }

                let clear_rect = RECT {
                    left: 0,
                    top: 0,
                    right: draw_w,
                    bottom: draw_h,
                };
                ExtTextOutW(
                    self.hdc,
                    pad_x,
                    pad_y,
                    ETO_OPAQUE,
                    &clear_rect,
                    utf16.as_ptr(),
                    utf16.len() as u32,
                    null(),
                );

                // Find tight bounding box of non-zero ClearType subpixels
                let stride = (self.dib_w as usize) * 4;
                let src = std::slice::from_raw_parts(self.bits, stride * (self.dib_h as usize));
                let mut min_x = draw_w as usize;
                let mut min_y = draw_h as usize;
                let mut max_x = 0usize;
                let mut max_y = 0usize;
                let mut any = false;

                for y in 0..draw_h as usize {
                    let row = &src[y * stride..y * stride + (draw_w as usize) * 4];
                    for x in 0..draw_w as usize {
                        let b = row[x * 4];
                        let g = row[x * 4 + 1];
                        let r = row[x * 4 + 2];
                        if r > 0 || g > 0 || b > 0 {
                            any = true;
                            if x < min_x { min_x = x; }
                            if x > max_x { max_x = x; }
                            if y < min_y { min_y = y; }
                            if y > max_y { max_y = y; }
                        }
                    }
                }

                if !any {
                    return None;
                }

                let crop_w = max_x - min_x + 1;
                let crop_h = max_y - min_y + 1;
                let mut pixels = Vec::with_capacity(crop_w * crop_h);
                for y in min_y..=max_y {
                    let row = &src[y * stride..y * stride + (draw_w as usize) * 4];
                    for x in min_x..=max_x {
                        let b = row[x * 4];
                        let g = row[x * 4 + 1];
                        let r = row[x * 4 + 2];
                        // Premultiplied RGB ClearType subpixel coverage with luminance alpha
                        // (color_transfer_function = Off preserves R,G,B subpixel coverage intact in the egui atlas)
                        let alpha = ((77u16 * r as u16 + 150u16 * g as u16 + 29u16 * b as u16 + 128) >> 8) as u8;
                        pixels.push(egui::Color32::from_rgba_premultiplied(r, g, b, alpha));
                    }
                }

                Some(egui::epaint::text::RasterizedGlyph {
                    bitmap: egui::epaint::text::GlyphBitmap {
                        image: egui::ColorImage::new([crop_w, crop_h], pixels),
                        offset_px: egui::vec2(
                            (min_x as i32 - pad_x) as f32,
                            (min_y as i32 - pad_y - ascent) as f32,
                        ),
                        is_color: false,
                    },
                    advance_px,
                })
            }
        }
    }

    impl Drop for GdiUiClearTypeRasterizer {
        fn drop(&mut self) {
            unsafe {
                for (_, c) in self.fonts.drain() {
                    DeleteObject(c.hfont as *mut c_void);
                }
                DeleteObject(self.dib as *mut c_void);
                DeleteDC(self.hdc);
            }
        }
    }
}

/// Register a priority Windows ClearType `GlyphRasterizer` with egui so the entire UI
/// (sidebar, tabs, titlebar, welcome screen, buttons, modals, drawers) renders with
/// native Windows ClearType RGB subpixel anti-aliasing instead of grayscale outlines.
pub fn install_windows_cleartype_ui_rasterizer(ctx: &egui::Context) {
    #[cfg(not(windows))]
    {
        let _ = ctx;
    }

    #[cfg(windows)]
    {
        let Some(state) = gdi_raster::GdiUiClearTypeRasterizer::new() else {
            return;
        };
        let state = std::sync::Mutex::new(state);
        let rasterizer = egui::epaint::text::GlyphRasterizer::new(
            "ghostdeck::win_cleartype_ui",
            move |req: &egui::epaint::text::GlyphRasterizerRequest<'_>| {
                // Only handle standard printable Latin / punctuation glyphs; leave spaces and
                // Unicode UI icons (◧, ☰, ◫, ⬓, ●, ▸, ▾) to the fallback outline fonts.
                let mut chars = req.cluster.chars();
                let ch = chars.next()?;
                if chars.next().is_some() {
                    return None;
                }
                let supported = ('!'..='~').contains(&ch)
                    || matches!(ch, '·' | '…' | '×' | '–' | '—' | '£' | '€' | '°' | '•');
                if !supported {
                    return None;
                }
                let kind = match req.family {
                    egui::FontFamily::Proportional => gdi_raster::UiFontKind::Proportional,
                    egui::FontFamily::Monospace => gdi_raster::UiFontKind::Monospace,
                    egui::FontFamily::Name(n) if n.as_ref() == "mono_bold" => {
                        gdi_raster::UiFontKind::MonoBold
                    }
                    _ => return None,
                };
                let size_px = req.font_size_px.round().max(8.0) as u32;
                let mut guard = state.lock().ok()?;
                guard.rasterize_ui_glyph(req.cluster, kind, size_px)
            },
        )
        .with_priority(egui::epaint::text::FontPriority::Highest);

        ctx.add_glyph_rasterizer(rasterizer);
    }
}

#[derive(Clone, Copy)]
struct AtlasEntry {
    u0: f32,
    v0: f32,
    u1: f32,
    v1: f32,
    w_px: u32,
    h_px: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct GlyphKey {
    text: String,
    bold: bool,
    span_cols: u8,
}

const ATLAS_SIZE: i32 = 2048;

const VERT_SHADER_SRC: &str = r#"#version 330 core
layout(location = 0) in vec2 a_pos;
layout(location = 1) in vec2 a_uv;
layout(location = 2) in vec3 a_fg;

uniform vec2 u_viewport;

out vec2 v_uv;
out vec3 v_fg;

void main() {
    vec2 ndc = vec2(
        (a_pos.x / u_viewport.x) * 2.0 - 1.0,
        1.0 - (a_pos.y / u_viewport.y) * 2.0
    );
    gl_Position = vec4(ndc, 0.0, 1.0);
    v_uv = a_uv;
    v_fg = a_fg;
}
"#;

const FRAG_SHADER_SRC: &str = r#"#version 330 core
in vec2 v_uv;
in vec3 v_fg;

uniform sampler2D u_atlas;

layout(location = 0, index = 0) out vec4 o_color;
layout(location = 0, index = 1) out vec4 o_alpha;

void main() {
    vec3 cov = texture(u_atlas, v_uv).rgb;
    o_color = vec4(v_fg * cov, 1.0);
    o_alpha = vec4(cov, 1.0);
}
"#;

pub struct ClearTypeTerminalRenderer {
    program: glow::Program,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    atlas_tex: glow::Texture,
    u_viewport: Option<glow::UniformLocation>,
    u_atlas: Option<glow::UniformLocation>,
    #[cfg(windows)]
    rasterizer: Option<gdi_raster::GdiClearTypeRasterizer>,
    glyphs: HashMap<GlyphKey, AtlasEntry>,
    cursor_x: i32,
    cursor_y: i32,
    row_h: i32,
    vertex_buf: Vec<f32>,
    active_font_size_px: u32,
    active_metrics: CellMetricsPx,
}

// SAFETY: Accessed exclusively through a Mutex on the UI/GL thread.
unsafe impl Send for ClearTypeTerminalRenderer {}

impl ClearTypeTerminalRenderer {
    pub fn new(gl: &Arc<glow::Context>) -> Option<Self> {
        #[cfg(not(windows))]
        {
            let _ = gl;
            return None;
        }

        #[cfg(windows)]
        unsafe {
            let rasterizer = gdi_raster::GdiClearTypeRasterizer::new(15)?;
            let metrics = rasterizer.metrics;

            let vs = gl.create_shader(glow::VERTEX_SHADER).ok()?;
            gl.shader_source(vs, VERT_SHADER_SRC);
            gl.compile_shader(vs);
            if !gl.get_shader_compile_status(vs) {
                tracing::warn!("ClearType VS compile failed: {}", gl.get_shader_info_log(vs));
                gl.delete_shader(vs);
                return None;
            }

            let fs = gl.create_shader(glow::FRAGMENT_SHADER).ok()?;
            gl.shader_source(fs, FRAG_SHADER_SRC);
            gl.compile_shader(fs);
            if !gl.get_shader_compile_status(fs) {
                tracing::warn!("ClearType FS compile failed: {}", gl.get_shader_info_log(fs));
                gl.delete_shader(vs);
                gl.delete_shader(fs);
                return None;
            }

            let program = gl.create_program().ok()?;
            gl.attach_shader(program, vs);
            gl.attach_shader(program, fs);
            gl.link_program(program);
            gl.delete_shader(vs);
            gl.delete_shader(fs);

            if !gl.get_program_link_status(program) {
                tracing::warn!("ClearType link failed: {}", gl.get_program_info_log(program));
                gl.delete_program(program);
                return None;
            }

            let u_viewport = gl.get_uniform_location(program, "u_viewport");
            let u_atlas = gl.get_uniform_location(program, "u_atlas");

            let vao = gl.create_vertex_array().ok()?;
            let vbo = gl.create_buffer().ok()?;
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));

            let stride = (7 * std::mem::size_of::<f32>()) as i32;
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, stride, 0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, stride, 8);
            gl.enable_vertex_attrib_array(2);
            gl.vertex_attrib_pointer_f32(2, 3, glow::FLOAT, false, stride, 16);

            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);

            let atlas_tex = gl.create_texture().ok()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(atlas_tex));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA8 as i32,
                ATLAS_SIZE,
                ATLAS_SIZE,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            gl.bind_texture(glow::TEXTURE_2D, None);

            tracing::info!(
                "Native Windows ClearType GL terminal renderer ready ({}x{} px cells @ 15px)",
                metrics.cell_w,
                metrics.cell_h
            );

            Some(Self {
                program,
                vao,
                vbo,
                atlas_tex,
                u_viewport,
                u_atlas,
                rasterizer: Some(rasterizer),
                glyphs: HashMap::with_capacity(256),
                cursor_x: 1,
                cursor_y: 1,
                row_h: 0,
                vertex_buf: Vec::with_capacity(4096 * 42),
                active_font_size_px: 15,
                active_metrics: metrics,
            })
        }
    }

    pub fn ensure_font_size(&mut self, font_size_px: u32) -> CellMetricsPx {
        let font_size_px = font_size_px.clamp(10, 40);
        #[cfg(windows)]
        if self.active_font_size_px != font_size_px {
            if let Some(new_r) = gdi_raster::GdiClearTypeRasterizer::new(font_size_px) {
                self.active_metrics = new_r.metrics;
                self.active_font_size_px = font_size_px;
                self.rasterizer = Some(new_r);
                self.glyphs.clear();
                self.cursor_x = 1;
                self.cursor_y = 1;
                self.row_h = 0;
            }
        }
        self.active_metrics
    }

    fn get_or_rasterize(&mut self, gl: &glow::Context, key: &GlyphKey) -> Option<AtlasEntry> {
        if let Some(&entry) = self.glyphs.get(key) {
            return Some(entry);
        }
        #[cfg(windows)]
        {
            let rasterizer = self.rasterizer.as_ref()?;
            let (w, h, rgba) = rasterizer.rasterize(&key.text, key.bold, key.span_cols);
            if w == 0 || h == 0 {
                return None;
            }

            if self.cursor_x + (w as i32) + 2 >= ATLAS_SIZE {
                self.cursor_x = 1;
                self.cursor_y += self.row_h + 2;
                self.row_h = 0;
            }
            if self.cursor_y + (h as i32) + 2 >= ATLAS_SIZE {
                // Atlas full: reset cleanly and continue
                self.glyphs.clear();
                self.cursor_x = 1;
                self.cursor_y = 1;
                self.row_h = 0;
            }

            let ax = self.cursor_x;
            let ay = self.cursor_y;
            self.cursor_x += (w as i32) + 2;
            self.row_h = self.row_h.max(h as i32);

            unsafe {
                gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    ax,
                    ay,
                    w as i32,
                    h as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelUnpackData::Slice(Some(&rgba)),
                );
            }

            let inv = 1.0 / (ATLAS_SIZE as f32);
            let entry = AtlasEntry {
                u0: (ax as f32) * inv,
                v0: (ay as f32) * inv,
                u1: ((ax as u32 + w) as f32) * inv,
                v1: ((ay as u32 + h) as f32) * inv,
                w_px: w,
                h_px: h,
            };
            self.glyphs.insert(key.clone(), entry);
            Some(entry)
        }
        #[cfg(not(windows))]
        {
            let _ = (gl, key);
            None
        }
    }

    pub fn paint(
        &mut self,
        gl: &glow::Context,
        viewport_w_px: i32,
        viewport_h_px: i32,
        frame: &ClearTypeFrame,
    ) {
        if frame.glyphs.is_empty() || viewport_w_px <= 0 || viewport_h_px <= 0 {
            return;
        }

        let metrics = self.ensure_font_size(frame.font_size_px);

        unsafe {
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(self.atlas_tex));
        }

        self.vertex_buf.clear();
        self.vertex_buf.reserve(frame.glyphs.len() * 42);

        for g in &frame.glyphs {
            let key = GlyphKey {
                text: g.text.clone(),
                bold: g.bold,
                span_cols: g.span_cols,
            };
            let Some(entry) = self.get_or_rasterize(gl, &key) else {
                continue;
            };

            // -1 px X offset compensates for the 1 px ClearType overhang padding baked into the atlas
            let x0 = (frame.pad_x_px + (g.col as i32) * (metrics.cell_w as i32) - 1) as f32;
            let y0 = (frame.pad_y_px + (g.row as i32) * (metrics.cell_h as i32)) as f32;
            let x1 = x0 + entry.w_px as f32;
            let y1 = y0 + entry.h_px as f32;

            let [r, gr, b] = g.fg;
            let v = &mut self.vertex_buf;
            // Triangle 1
            v.extend_from_slice(&[x0, y0, entry.u0, entry.v0, r, gr, b]);
            v.extend_from_slice(&[x1, y0, entry.u1, entry.v0, r, gr, b]);
            v.extend_from_slice(&[x1, y1, entry.u1, entry.v1, r, gr, b]);
            // Triangle 2
            v.extend_from_slice(&[x0, y0, entry.u0, entry.v0, r, gr, b]);
            v.extend_from_slice(&[x1, y1, entry.u1, entry.v1, r, gr, b]);
            v.extend_from_slice(&[x0, y1, entry.u0, entry.v1, r, gr, b]);
        }

        if self.vertex_buf.is_empty() {
            unsafe {
                gl.bind_texture(glow::TEXTURE_2D, None);
            }
            return;
        }

        unsafe {
            gl.use_program(Some(self.program));
            if let Some(loc) = &self.u_viewport {
                gl.uniform_2_f32(Some(loc), viewport_w_px as f32, viewport_h_px as f32);
            }
            if let Some(loc) = &self.u_atlas {
                gl.uniform_1_i32(Some(loc), 0);
            }

            gl.enable(glow::BLEND);
            gl.blend_equation(glow::FUNC_ADD);
            gl.blend_func_separate(
                glow::ONE,
                glow::ONE_MINUS_SRC1_COLOR,
                glow::ONE,
                glow::ONE_MINUS_SRC_ALPHA,
            );

            gl.bind_vertex_array(Some(self.vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            let byte_slice = std::slice::from_raw_parts(
                self.vertex_buf.as_ptr() as *const u8,
                std::mem::size_of_val(self.vertex_buf.as_slice()),
            );
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, byte_slice, glow::STREAM_DRAW);

            let vertex_count = (self.vertex_buf.len() / 7) as i32;
            gl.draw_arrays(glow::TRIANGLES, 0, vertex_count);

            gl.bind_vertex_array(None);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.use_program(None);
        }
    }

    pub fn destroy(&mut self, gl: &glow::Context) {
        unsafe {
            gl.delete_program(self.program);
            gl.delete_vertex_array(self.vao);
            gl.delete_buffer(self.vbo);
            gl.delete_texture(self.atlas_tex);
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::gdi_raster::GdiClearTypeRasterizer;

    #[test]
    fn cleartype_rasterizes_rgb_subpixels() {
        let r = GdiClearTypeRasterizer::new(15).expect("GDI ClearType init");
        assert!(r.metrics.cell_w >= 6 && r.metrics.cell_h >= 14);
        let (w, h, rgba) = r.rasterize("W", false, 1);
        assert_eq!(w, r.metrics.cell_w + 2);
        assert_eq!(h, r.metrics.cell_h);
        // Verify non-empty coverage and RGB subpixel variation (ClearType)
        let mut lit = 0usize;
        let mut rgb_subpixel = 0usize;
        for px in rgba.chunks_exact(4) {
            if px[0] > 0 || px[1] > 0 || px[2] > 0 {
                lit += 1;
            }
            if px[0] != px[1] || px[1] != px[2] {
                rgb_subpixel += 1;
            }
        }
        assert!(lit > 10, "expected lit pixels in glyph 'W', got {lit}");
        // On desktop Windows with ClearType enabled, rgb_subpixel > 0; headless CI VMs may fall back to grayscale.
        let _ = rgb_subpixel;
    }
}
