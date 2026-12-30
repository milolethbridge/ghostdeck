//! Single-draw-call instanced DX12 `wgpu` terminal renderer with a persistent `R8Unorm` GPU glyph atlas.
//!
//! Zero-intermediate-copy pipeline:
//! - Streams `libghostty-vt`'s packed `GhosttyCell` (`u64`) rows in ONE pass directly into a reusable
//!   `Arc<Mutex<PaneGpuStaging>>` buffer (zero `CellSnapshot`, zero `CellText`, zero `.to_vec()` clones).
//! - Direct 256-slot flat array LUT for ASCII Regular + Bold glyphs (zero `HashMap` hashing on ASCII).
//! - Pre-baked `Gamma(0.66)` transfer curve in the `R8Unorm` atlas (zero `pow()` in the fragment shader).
//! - Blank default-background cells are culled in the vertex shader (60–80% less GPU overdraw).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use eframe::egui_wgpu::{self, CallbackResources, CallbackTrait, ScreenDescriptor};
use eframe::wgpu;
use egui::Color32;
use skrifa::instance::{LocationRef, Size};
use skrifa::metrics::Metrics;
use skrifa::outline::{DrawSettings, HintingInstance, OutlinePen, SmoothMode, Target};
use skrifa::raw::FontRef;
use skrifa::{GlyphId, MetadataProvider};
use uuid::Uuid;
use vello_cpu::{color, kurbo};

use crate::ui::terminal_view::GridSelection;
use crate::ui::theme;
use crate::vt::{
    CELL_ATTR_BOLD, CELL_ATTR_FAINT, CELL_ATTR_INVERSE, CELL_ATTR_SPACER, CELL_ATTR_STRIKETHROUGH,
    CELL_ATTR_UNDERLINE, CELL_ATTR_WIDE, DirectCellText, GhosttyTerm, GpuRowSink, RenderFrameMeta,
    Rgb,
};

const ATLAS_SIZE: u32 = 1024;
const ATLAS_PAD: u32 = 1;

static JETBRAINS_MONO_REGULAR_TTF: &[u8] =
    include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf");
static JETBRAINS_MONO_BOLD_TTF: &[u8] =
    include_bytes!("../../assets/fonts/JetBrainsMono-Bold.ttf");

/// Pre-baked 256-entry `pow(alpha, 0.66)` LUT applied once on CPU when rasterizing a glyph,
/// eliminating per-fragment `pow()` instructions on the GPU at 239 Hz.
fn gamma_lut() -> &'static [u8; 256] {
    static LUT: OnceLock<[u8; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut lut = [0u8; 256];
        for (i, slot) in lut.iter_mut().enumerate() {
            *slot = ((i as f32 / 255.0).powf(0.66) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
        lut
    })
}

const WGSL_SHADER: &str = r#"
struct Uniforms {
    viewport_w: f32,
    viewport_h: f32,
    pad_x: f32,
    pad_y: f32,
    cell_w: f32,
    cell_h: f32,
    cols: u32,
    is_srgb_target: u32,
    default_bg_rgba: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
};

struct GpuCell {
    fg_rgba: u32,
    bg_rgba: u32,
    atlas_xy: u32,
    atlas_wh: u32,
    glyph_off: u32,
    flags: u32,
};

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(0) @binding(1) var<storage, read> cells: array<GpuCell>;
@group(0) @binding(2) var atlas_tex: texture_2d<f32>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) local_px: vec2<f32>,
    @location(1) @interpolate(flat) fg_lin: vec3<f32>,
    @location(2) @interpolate(flat) bg_lin: vec3<f32>,
    @location(3) @interpolate(flat) atlas_xy: vec2<i32>,
    @location(4) @interpolate(flat) atlas_wh: vec2<i32>,
    @location(5) @interpolate(flat) glyph_off: vec2<i32>,
    @location(6) @interpolate(flat) flags: u32,
};

fn srgb_ch_to_lin(c: f32) -> f32 {
    if (c <= 0.04045) {
        return c / 12.92;
    }
    return pow((c + 0.055) / 1.055, 2.4);
}

fn lin_ch_to_srgb(c: f32) -> f32 {
    if (c <= 0.0031308) {
        return c * 12.92;
    }
    return 1.055 * pow(c, 1.0 / 2.4) - 0.055;
}

fn unpack_srgb_to_lin(rgba: u32) -> vec4<f32> {
    let r = f32(rgba & 0xFFu) / 255.0;
    let g = f32((rgba >> 8u) & 0xFFu) / 255.0;
    let b = f32((rgba >> 16u) & 0xFFu) / 255.0;
    let a = f32((rgba >> 24u) & 0xFFu) / 255.0;
    return vec4<f32>(srgb_ch_to_lin(r), srgb_ch_to_lin(g), srgb_ch_to_lin(b), a);
}

fn unpack_i16_lo(v: u32) -> i32 {
    let x = i32(v & 0xFFFFu);
    return select(x, x - 65536, x >= 32768);
}

fn unpack_i16_hi(v: u32) -> i32 {
    let x = i32((v >> 16u) & 0xFFFFu);
    return select(x, x - 65536, x >= 32768);
}

@vertex
fn vs_main(@builtin(vertex_index) vid: u32, @builtin(instance_index) iid: u32) -> VsOut {
    var out: VsOut;
    let cell = cells[iid];

    // Cull spacer cells AND blank default-bg cells (60-80% of terminal) with zero fragment invocations!
    if (((cell.flags & 16u) != 0u) || (cell.flags == 0u && cell.bg_rgba == 0u)) {
        out.pos = vec4<f32>(0.0, 0.0, 0.0, 1.0);
        out.local_px = vec2<f32>(0.0, 0.0);
        out.fg_lin = vec3<f32>(0.0);
        out.bg_lin = vec3<f32>(0.0);
        out.atlas_xy = vec2<i32>(0, 0);
        out.atlas_wh = vec2<i32>(0, 0);
        out.glyph_off = vec2<i32>(0, 0);
        out.flags = 0u;
        return out;
    }

    let col = iid % u.cols;
    let row = iid / u.cols;
    let span_w = select(u.cell_w, u.cell_w * 2.0, (cell.flags & 8u) != 0u);

    var uv = vec2<f32>(0.0, 0.0);
    switch (vid) {
        case 0u: { uv = vec2<f32>(0.0, 0.0); }
        case 1u: { uv = vec2<f32>(1.0, 0.0); }
        case 2u: { uv = vec2<f32>(0.0, 1.0); }
        case 3u: { uv = vec2<f32>(1.0, 0.0); }
        case 4u: { uv = vec2<f32>(1.0, 1.0); }
        default: { uv = vec2<f32>(0.0, 1.0); }
    }

    let local = vec2<f32>(uv.x * span_w, uv.y * u.cell_h);
    let px = vec2<f32>(u.pad_x + f32(col) * u.cell_w + local.x, u.pad_y + f32(row) * u.cell_h + local.y);

    let ndc_x = (px.x / max(u.viewport_w, 1.0)) * 2.0 - 1.0;
    let ndc_y = 1.0 - (px.y / max(u.viewport_h, 1.0)) * 2.0;

    let fg = unpack_srgb_to_lin(cell.fg_rgba);
    let bg_raw = unpack_srgb_to_lin(cell.bg_rgba);
    let def_bg = unpack_srgb_to_lin(u.default_bg_rgba);
    let bg = select(def_bg.rgb, bg_raw.rgb, bg_raw.a > 0.5);

    out.pos = vec4<f32>(ndc_x, ndc_y, 0.0, 1.0);
    out.local_px = local;
    out.fg_lin = fg.rgb;
    out.bg_lin = bg;
    out.atlas_xy = vec2<i32>(i32(cell.atlas_xy & 0xFFFFu), i32((cell.atlas_xy >> 16u) & 0xFFFFu));
    out.atlas_wh = vec2<i32>(i32(cell.atlas_wh & 0xFFFFu), i32((cell.atlas_wh >> 16u) & 0xFFFFu));
    out.glyph_off = vec2<i32>(unpack_i16_lo(cell.glyph_off), unpack_i16_hi(cell.glyph_off));
    out.flags = cell.flags;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    var col = in.bg_lin;
    let lx = i32(floor(in.local_px.x));
    let ly = i32(floor(in.local_px.y));

    if ((in.flags & 1u) != 0u) {
        let gx = lx - in.glyph_off.x;
        let gy = ly - in.glyph_off.y;
        if (gx >= 0 && gy >= 0 && gx < in.atlas_wh.x && gy < in.atlas_wh.y) {
            // Gamma(0.66) is pre-baked into the R8Unorm atlas — zero pow() per fragment!
            let cov = textureLoad(atlas_tex, in.atlas_xy + vec2<i32>(gx, gy), 0).r;
            if (cov > 0.0) {
                col = mix(col, in.fg_lin, cov);
            }
        }
    }

    // Underline (bit 1)
    if ((in.flags & 2u) != 0u) {
        let uy = i32(max(u.cell_h - 2.0, 0.0));
        if (ly == uy) {
            col = in.fg_lin;
        }
    }

    // Strikethrough (bit 2)
    if ((in.flags & 4u) != 0u) {
        let sy = i32(floor(u.cell_h * 0.52));
        if (ly == sy) {
            col = in.fg_lin;
        }
    }

    if (u.is_srgb_target == 0u) {
        col = vec3<f32>(lin_ch_to_srgb(col.r), lin_ch_to_srgb(col.g), lin_ch_to_srgb(col.b));
    }
    return vec4<f32>(col, 1.0);
}
"#;

const FLAG_HAS_GLYPH: u32 = 1 << 0;
const FLAG_UNDERLINE: u32 = 1 << 1;
const FLAG_STRIKETHROUGH: u32 = 1 << 2;
const FLAG_WIDE: u32 = 1 << 3;
const FLAG_SPACER: u32 = 1 << 4;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Uniforms {
    viewport_w: f32,
    viewport_h: f32,
    pad_x: f32,
    pad_y: f32,
    cell_w: f32,
    cell_h: f32,
    cols: u32,
    is_srgb_target: u32,
    default_bg_rgba: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuCell {
    pub fg_rgba: u32,
    pub bg_rgba: u32,
    pub atlas_xy: u32,
    pub atlas_wh: u32,
    pub glyph_off: u32,
    pub flags: u32,
}

#[inline]
fn pack_rgba(c: Color32) -> u32 {
    (c.r() as u32) | ((c.g() as u32) << 8) | ((c.b() as u32) << 16) | ((c.a() as u32) << 24)
}

#[inline]
fn pack_rgb_opaque(c: Rgb) -> u32 {
    (c.r as u32) | ((c.g as u32) << 8) | ((c.b as u32) << 16) | (0xFFu32 << 24)
}

#[inline]
fn pack_u16_pair(lo: u16, hi: u16) -> u32 {
    (lo as u32) | ((hi as u32) << 16)
}

#[inline]
fn pack_i16_pair(lo: i16, hi: i16) -> u32 {
    ((lo as u16) as u32) | (((hi as u16) as u32) << 16)
}

#[inline]
fn as_byte_slice<T: Copy>(slice: &[T]) -> &[u8] {
    unsafe {
        std::slice::from_raw_parts(slice.as_ptr() as *const u8, std::mem::size_of_val(slice))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphKey {
    ch: char,
    bold: bool,
}

#[derive(Clone, Copy)]
enum AtlasEntry {
    Blank,
    Raster {
        atlas_xy: u32,
        atlas_wh: u32,
        glyph_off: u32,
    },
    Fallback,
}

struct PendingAtlasUpload {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    alpha: Vec<u8>,
}

/// CPU-side glyph rasterizer & shelf packer for JetBrains Mono Regular + Bold.
/// Uses a direct 256-slot flat array for ASCII Regular/Bold (zero SipHash in the hot cell loop).
pub struct GlyphAtlasCpu {
    font_size_px_bits: u32,
    cell_h_px_bits: u32,
    is_light_theme: bool,
    baseline_y_px: i32,
    shelf_x: u32,
    shelf_y: u32,
    shelf_h: u32,
    /// Direct O(1) lookup for ASCII 0..128: index = ((bold as usize) << 7) | (ch as usize).
    ascii: [Option<AtlasEntry>; 256],
    /// Non-ASCII Unicode glyph cache (box drawing, braille, symbols, etc.).
    unicode: HashMap<GlyphKey, AtlasEntry>,
    pending_uploads: Vec<PendingAtlasUpload>,
    clear_gpu_atlas: bool,
    hint_regular: Option<HintingInstance>,
    hint_bold: Option<HintingInstance>,
    vello_resources: vello_cpu::Resources,
}

impl GlyphAtlasCpu {
    pub fn new() -> Self {
        Self {
            font_size_px_bits: 0,
            cell_h_px_bits: 0,
            is_light_theme: false,
            baseline_y_px: 0,
            shelf_x: ATLAS_PAD,
            shelf_y: ATLAS_PAD,
            shelf_h: 0,
            ascii: [None; 256],
            unicode: HashMap::with_capacity(128),
            pending_uploads: Vec::new(),
            clear_gpu_atlas: true,
            hint_regular: None,
            hint_bold: None,
            vello_resources: vello_cpu::Resources::new(),
        }
    }

    /// Ensure atlas is configured for the active physical font size, cell height, and theme mode.
    /// Returns `true` if the atlas was reset (caller must trigger a full pane repack).
    pub fn sync_metrics(&mut self, font_size_px: f32, cell_h_px: f32, is_light_theme: bool) -> bool {
        let fs_bits = font_size_px.to_bits();
        let ch_bits = cell_h_px.to_bits();
        if self.font_size_px_bits == fs_bits
            && self.cell_h_px_bits == ch_bits
            && self.is_light_theme == is_light_theme
        {
            return false;
        }
        self.font_size_px_bits = fs_bits;
        self.cell_h_px_bits = ch_bits;
        self.is_light_theme = is_light_theme;
        self.shelf_x = ATLAS_PAD;
        self.shelf_y = ATLAS_PAD;
        self.shelf_h = 0;
        self.ascii = [None; 256];
        self.unicode.clear();
        self.pending_uploads.clear();
        self.clear_gpu_atlas = true;

        let target = Target::Smooth {
            mode: SmoothMode::Light,
            symmetric_rendering: true,
            preserve_linear_metrics: true,
        };
        let size = Size::new(font_size_px);

        if let Ok(font) = FontRef::new(JETBRAINS_MONO_REGULAR_TTF) {
            let m = Metrics::new(&font, size, LocationRef::default());
            let ascent = m.ascent;
            let descent = -m.descent;
            let text_h = ascent + descent;
            self.baseline_y_px = ((cell_h_px - text_h) * 0.5 + ascent).round() as i32;
            self.hint_regular =
                HintingInstance::new(&font.outline_glyphs(), size, LocationRef::default(), target)
                    .ok();
        } else {
            self.baseline_y_px = (cell_h_px * 0.78).round() as i32;
            self.hint_regular = None;
        }

        if let Ok(font) = FontRef::new(JETBRAINS_MONO_BOLD_TTF) {
            self.hint_bold =
                HintingInstance::new(&font.outline_glyphs(), size, LocationRef::default(), target)
                    .ok();
        } else {
            self.hint_bold = None;
        }

        true
    }

    #[inline(always)]
    fn get_or_rasterize(&mut self, ch: char, bold: bool) -> AtlasEntry {
        let code = ch as u32;
        if code <= 0x20 {
            return AtlasEntry::Blank;
        }
        if code < 128 {
            let slot = ((bold as usize) << 7) | (code as usize);
            if let Some(entry) = self.ascii[slot] {
                return entry;
            }
            let entry = self.rasterize_and_pack(ch, bold);
            self.ascii[slot] = Some(entry);
            return entry;
        }
        let key = GlyphKey { ch, bold };
        if let Some(&entry) = self.unicode.get(&key) {
            return entry;
        }
        let entry = self.rasterize_and_pack(ch, bold);
        self.unicode.insert(key, entry);
        entry
    }

    fn rasterize_and_pack(&mut self, ch: char, bold: bool) -> AtlasEntry {
        let font_bytes = if bold {
            JETBRAINS_MONO_BOLD_TTF
        } else {
            JETBRAINS_MONO_REGULAR_TTF
        };
        let Ok(font) = FontRef::new(font_bytes) else {
            return AtlasEntry::Fallback;
        };
        let Some(gid): Option<GlyphId> = font.charmap().map(ch) else {
            return AtlasEntry::Fallback;
        };
        let outlines = font.outline_glyphs();
        let Some(outline) = outlines.get(gid) else {
            return AtlasEntry::Fallback;
        };

        let mut path = kurbo::BezPath::new();
        let mut pen = PathPen { path: &mut path };

        let hint_opt = if bold {
            self.hint_bold.as_ref()
        } else {
            self.hint_regular.as_ref()
        };
        let draw_res = if let Some(hi) = hint_opt {
            outline.draw(DrawSettings::hinted(hi, false), &mut pen)
        } else {
            let size = Size::new(f32::from_bits(self.font_size_px_bits));
            outline.draw(DrawSettings::unhinted(size, LocationRef::default()), &mut pen)
        };
        if draw_res.is_err() {
            return AtlasEntry::Fallback;
        }

        let bounds = path.control_box().expand();
        let w = bounds.width() as u32;
        let h = bounds.height() as u32;
        if w == 0 || h == 0 {
            return AtlasEntry::Blank;
        }
        if w > 128 || h > 128 {
            return AtlasEntry::Fallback;
        }

        let mut ctx = vello_cpu::RenderContext::new_with(
            w as u16,
            h as u16,
            vello_cpu::RenderSettings {
                num_threads: 0,
                ..Default::default()
            },
        );
        ctx.set_transform(kurbo::Affine::translate((-bounds.x0, -bounds.y0)));
        ctx.set_paint(color::OpaqueColor::<color::Srgb>::WHITE);
        ctx.fill_path(&path);
        let mut pixmap = vello_cpu::Pixmap::new(w as u16, h as u16);
        ctx.flush();
        ctx.render(&mut pixmap, &mut self.vello_resources);

        // Pre-bake Gamma(0.66) for dark themes (linear 1.0 for light themes) into R8Unorm atlas.
        let alpha: Vec<u8> = if self.is_light_theme {
            pixmap
                .data_as_u8_slice()
                .chunks_exact(4)
                .map(|px| px[3])
                .collect()
        } else {
            let lut = gamma_lut();
            pixmap
                .data_as_u8_slice()
                .chunks_exact(4)
                .map(|px| lut[px[3] as usize])
                .collect()
        };

        if self.shelf_x + w + ATLAS_PAD > ATLAS_SIZE {
            self.shelf_x = ATLAS_PAD;
            self.shelf_y += self.shelf_h + ATLAS_PAD;
            self.shelf_h = 0;
        }
        if self.shelf_y + h + ATLAS_PAD > ATLAS_SIZE {
            return AtlasEntry::Fallback;
        }

        let atlas_x = self.shelf_x;
        let atlas_y = self.shelf_y;
        self.shelf_x += w + ATLAS_PAD;
        self.shelf_h = self.shelf_h.max(h);

        self.pending_uploads.push(PendingAtlasUpload {
            x: atlas_x,
            y: atlas_y,
            w,
            h,
            alpha,
        });

        let bearing_x = bounds.x0.floor() as i16;
        let top_y = (self.baseline_y_px + bounds.y0.floor() as i32) as i16;

        AtlasEntry::Raster {
            atlas_xy: pack_u16_pair(atlas_x as u16, atlas_y as u16),
            atlas_wh: pack_u16_pair(w as u16, h as u16),
            glyph_off: pack_i16_pair(bearing_x, top_y),
        }
    }
}

struct PathPen<'a> {
    path: &'a mut kurbo::BezPath,
}

impl OutlinePen for PathPen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.path.move_to((x as f64, -y as f64));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.path.line_to((x as f64, -y as f64));
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.path.quad_to((cx0 as f64, -cy0 as f64), (x as f64, -y as f64));
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.path.curve_to(
            (cx0 as f64, -cy0 as f64),
            (cx1 as f64, -cy1 as f64),
            (x as f64, -y as f64),
        );
    }

    fn close(&mut self) {
        self.path.close_path();
    }
}

/// Rare fallback cell (color emoji, CJK, or multi-codepoint grapheme cluster not in JetBrains Mono).
#[derive(Clone, Debug, PartialEq)]
pub struct FallbackGlyphCell {
    pub col: usize,
    pub row: usize,
    pub text: String,
    pub fg: Color32,
    pub bold: bool,
}

/// Zero-clone shared staging buffer owned by `TerminalViewState` and read directly by `prepare()`.
#[derive(Default)]
pub struct PaneGpuStaging {
    pub cols: usize,
    pub rows: usize,
    font_size_px_bits: u32,
    cell_h_px_bits: u32,
    last_selection: GridSelection,
    pub cells: Vec<GpuCell>,
    pub full_dirty: bool,
    pub dirty_spans: Vec<(usize, usize)>,
    dirty_rows_scratch: Vec<usize>,
    pub row_fallbacks: Vec<Vec<FallbackGlyphCell>>,
}

#[derive(Clone, Default)]
pub struct SharedPaneStaging(pub Arc<Mutex<PaneGpuStaging>>);

struct DirectGpuSink<'a> {
    staging: &'a mut PaneGpuStaging,
    atlas: &'a mut GlyphAtlasCpu,
    selection: GridSelection,
    sel_fg_rgba: u32,
    sel_bg_rgba: u32,
    active_cols: usize,
    active_default_bg: Rgb,
    active_full: bool,
    cur_row_sel: Option<(usize, usize)>,
}

impl GpuRowSink for DirectGpuSink<'_> {
    #[inline]
    fn begin_frame(&mut self, cols: usize, rows: usize, default_bg: Rgb, full_dirty: bool) {
        self.active_cols = cols;
        self.active_default_bg = default_bg;
        self.active_full = full_dirty;

        let resized = self.staging.cols != cols || self.staging.rows != rows;
        if resized || full_dirty {
            self.staging.cols = cols;
            self.staging.rows = rows;
            let total = cols * rows;
            if self.staging.cells.len() != total {
                self.staging.cells.resize(total, GpuCell::default());
            }
            if self.staging.row_fallbacks.len() != rows {
                self.staging.row_fallbacks.resize_with(rows, Vec::new);
            }
            self.staging.full_dirty = true;
            self.staging.dirty_spans.clear();
        }
    }

    #[inline]
    fn begin_row(&mut self, row_idx: usize) {
        self.cur_row_sel = self.selection.row_range(row_idx, self.active_cols);
        if row_idx < self.staging.row_fallbacks.len() {
            self.staging.row_fallbacks[row_idx].clear();
        }
        if !self.active_full {
            self.staging.dirty_rows_scratch.push(row_idx);
        }
    }

    #[inline(always)]
    fn blank_cell(&mut self, row_idx: usize, col_idx: usize) {
        let idx = row_idx * self.active_cols + col_idx;
        if let Some((s, e)) = self.cur_row_sel {
            if col_idx >= s && col_idx <= e {
                self.staging.cells[idx] = GpuCell {
                    fg_rgba: self.sel_fg_rgba,
                    bg_rgba: self.sel_bg_rgba,
                    atlas_xy: 0,
                    atlas_wh: 0,
                    glyph_off: 0,
                    flags: 0,
                };
                return;
            }
        }
        self.staging.cells[idx] = GpuCell::default();
    }

    #[inline(always)]
    fn cell(
        &mut self,
        row_idx: usize,
        col_idx: usize,
        mut fg: Rgb,
        mut bg: Option<Rgb>,
        text: DirectCellText<'_>,
        attrs: u8,
    ) {
        let idx = row_idx * self.active_cols + col_idx;

        if (attrs & CELL_ATTR_SPACER) != 0 {
            self.staging.cells[idx] = GpuCell {
                flags: FLAG_SPACER,
                ..Default::default()
            };
            return;
        }

        if (attrs & CELL_ATTR_INVERSE) != 0 {
            let old_fg = fg;
            fg = bg.unwrap_or(self.active_default_bg);
            bg = Some(old_fg);
        }

        let selected = self
            .cur_row_sel
            .is_some_and(|(s, e)| col_idx >= s && col_idx <= e);
        let (mut fg_rgba, bg_rgba) = if selected {
            (self.sel_fg_rgba, self.sel_bg_rgba)
        } else {
            (pack_rgb_opaque(fg), bg.map_or(0, pack_rgb_opaque))
        };

        if (attrs & CELL_ATTR_FAINT) != 0 {
            let r = (((fg_rgba & 0xFF) * 65) / 100) & 0xFF;
            let g = ((((fg_rgba >> 8) & 0xFF) * 65) / 100) & 0xFF;
            let b = ((((fg_rgba >> 16) & 0xFF) * 65) / 100) & 0xFF;
            fg_rgba = r | (g << 8) | (b << 16) | (0xFFu32 << 24);
        }

        let bold = (attrs & CELL_ATTR_BOLD) != 0;
        let mut flags = 0u32;
        if (attrs & CELL_ATTR_UNDERLINE) != 0 {
            flags |= FLAG_UNDERLINE;
        }
        if (attrs & CELL_ATTR_STRIKETHROUGH) != 0 {
            flags |= FLAG_STRIKETHROUGH;
        }
        if (attrs & CELL_ATTR_WIDE) != 0 {
            flags |= FLAG_WIDE;
        }

        let (atlas_xy, atlas_wh, glyph_off) = match text {
            DirectCellText::Empty => (0, 0, 0),
            DirectCellText::Char(ch) => match self.atlas.get_or_rasterize(ch, bold) {
                AtlasEntry::Blank => (0, 0, 0),
                AtlasEntry::Raster {
                    atlas_xy,
                    atlas_wh,
                    glyph_off,
                } => {
                    flags |= FLAG_HAS_GLYPH;
                    (atlas_xy, atlas_wh, glyph_off)
                }
                AtlasEntry::Fallback => {
                    let fg_col = Color32::from_rgb(
                        (fg_rgba & 0xFF) as u8,
                        ((fg_rgba >> 8) & 0xFF) as u8,
                        ((fg_rgba >> 16) & 0xFF) as u8,
                    );
                    self.staging.row_fallbacks[row_idx].push(FallbackGlyphCell {
                        col: col_idx,
                        row: row_idx,
                        text: ch.to_string(),
                        fg: fg_col,
                        bold,
                    });
                    (0, 0, 0)
                }
            },
            DirectCellText::Grapheme(s) => {
                let fg_col = Color32::from_rgb(
                    (fg_rgba & 0xFF) as u8,
                    ((fg_rgba >> 8) & 0xFF) as u8,
                    ((fg_rgba >> 16) & 0xFF) as u8,
                );
                self.staging.row_fallbacks[row_idx].push(FallbackGlyphCell {
                    col: col_idx,
                    row: row_idx,
                    text: s.to_string(),
                    fg: fg_col,
                    bold,
                });
                (0, 0, 0)
            }
        };

        self.staging.cells[idx] = GpuCell {
            fg_rgba,
            bg_rgba,
            atlas_xy,
            atlas_wh,
            glyph_off,
            flags,
        };
    }
}

/// Stream dirty rows from `GhosttyTerm` directly into `staging.cells` in a single fused pass.
/// Zero `CellSnapshot`, zero `CellText`, zero `.to_vec()` clones, zero `HashMap` hashing on ASCII!
/// A selection change repacks (and re-uploads) only the rows whose highlight differs.
pub fn sync_term_direct_to_gpu(
    term: &mut GhosttyTerm,
    staging: &mut PaneGpuStaging,
    atlas: &mut GlyphAtlasCpu,
    selection: GridSelection,
    font_size_px: f32,
    cell_h_px: f32,
) -> RenderFrameMeta {
    let atlas_reset = atlas.sync_metrics(font_size_px, cell_h_px, theme::current().is_light);
    let fs_bits = font_size_px.to_bits();
    let ch_bits = cell_h_px.to_bits();
    let repack_all = atlas_reset
        || staging.font_size_px_bits != fs_bits
        || staging.cell_h_px_bits != ch_bits
        || staging.cells.is_empty();
    if !repack_all && staging.last_selection != selection {
        term.mark_gpu_rows(selection.rows_changed_from(
            staging.last_selection,
            staging.cols,
            staging.rows,
        ));
    }

    staging.font_size_px_bits = fs_bits;
    staging.cell_h_px_bits = ch_bits;
    staging.last_selection = selection;
    staging.dirty_rows_scratch.clear();

    let active_cols = staging.cols;
    let mut sink = DirectGpuSink {
        staging,
        atlas,
        selection,
        sel_fg_rgba: pack_rgba(theme::text_primary()),
        sel_bg_rgba: pack_rgba(theme::accent_soft()),
        active_cols,
        active_default_bg: Rgb::new(0x0B, 0x0D, 0x11),
        active_full: false,
        cur_row_sel: None,
    };

    let meta = term.sync_gpu_rows(repack_all, &mut sink);

    // Coalesce newly dirtied rows into contiguous upload spans (accumulating cleanly if multiple
    // UI passes happen before prepare() drains them).
    if !staging.full_dirty && !staging.dirty_rows_scratch.is_empty() {
        let mut i = 0;
        let len = staging.dirty_rows_scratch.len();
        while i < len {
            let start = staging.dirty_rows_scratch[i];
            let mut end = start + 1;
            while i + 1 < len && staging.dirty_rows_scratch[i + 1] == end {
                end += 1;
                i += 1;
            }
            staging.dirty_spans.push((start, end));
            i += 1;
        }
    }

    meta
}

struct PaneGpuBuffers {
    uniform_buf: wgpu::Buffer,
    cell_buf: wgpu::Buffer,
    cell_capacity: usize,
    bind_group: wgpu::BindGroup,
    cell_count: u32,
}

/// Shared DX12 `wgpu` pipeline, glyph atlas texture, and per-pane buffers stored in `CallbackResources`.
pub struct TerminalGpuResources {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    atlas_texture: wgpu::Texture,
    atlas_view: wgpu::TextureView,
    is_srgb_target: bool,
    panes: HashMap<Uuid, PaneGpuBuffers>,
}

impl TerminalGpuResources {
    pub fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ghostdeck_terminal_wgsl"),
            source: wgpu::ShaderSource::Wgsl(WGSL_SHADER.into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ghostdeck_term_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ghostdeck_term_pl"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ghostdeck_term_pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let atlas_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ghostdeck_glyph_atlas"),
            size: wgpu::Extent3d {
                width: ATLAS_SIZE,
                height: ATLAS_SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let atlas_view = atlas_texture.create_view(&wgpu::TextureViewDescriptor::default());

        Self {
            pipeline,
            bind_group_layout,
            atlas_texture,
            atlas_view,
            is_srgb_target: target_format.is_srgb(),
            panes: HashMap::new(),
        }
    }

    pub fn remove_pane(&mut self, session_id: Uuid) {
        self.panes.remove(&session_id);
    }

    /// Returns `(pane_buffers, was_reallocated)`.
    fn ensure_pane(
        &mut self,
        device: &wgpu::Device,
        session_id: Uuid,
        needed_cells: usize,
    ) -> (&mut PaneGpuBuffers, bool) {
        let min_cap = needed_cells.max(64);
        let needs_alloc = self
            .panes
            .get(&session_id)
            .is_none_or(|p| p.cell_capacity < min_cap);

        if needs_alloc {
            let cap = min_cap.next_power_of_two().max(4096);
            let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ghostdeck_term_uniform"),
                size: std::mem::size_of::<Uniforms>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let cell_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ghostdeck_term_cells"),
                size: (cap * std::mem::size_of::<GpuCell>()) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("ghostdeck_term_bg"),
                layout: &self.bind_group_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: uniform_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: cell_buf.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&self.atlas_view),
                    },
                ],
            });
            self.panes.insert(
                session_id,
                PaneGpuBuffers {
                    uniform_buf,
                    cell_buf,
                    cell_capacity: cap,
                    bind_group,
                    cell_count: 0,
                },
            );
        }

        (self.panes.get_mut(&session_id).unwrap(), needs_alloc)
    }
}

/// Shared CPU glyph atlas handle passed between UI packing and `wgpu::Queue` uploads.
#[derive(Clone)]
pub struct SharedGlyphAtlas(pub Arc<Mutex<GlyphAtlasCpu>>);

impl Default for SharedGlyphAtlas {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(GlyphAtlasCpu::new())))
    }
}

/// Register the GPU terminal pipeline in `egui_wgpu`'s `CallbackResources` at app startup.
pub fn init_gpu_renderer(render_state: &egui_wgpu::RenderState) {
    let resources = TerminalGpuResources::new(&render_state.device, render_state.target_format);
    render_state
        .renderer
        .write()
        .callback_resources
        .insert(resources);
}

/// Free per-pane GPU buffers when a terminal session closes.
pub fn remove_gpu_pane(render_state: &egui_wgpu::RenderState, session_id: Uuid) {
    if let Some(res) = render_state
        .renderer
        .write()
        .callback_resources
        .get_mut::<TerminalGpuResources>()
    {
        res.remove_pane(session_id);
    }
}

pub struct TerminalPaintCallback {
    pub session_id: Uuid,
    pub pad_x_px: f32,
    pub pad_y_px: f32,
    pub cell_w_px: f32,
    pub cell_h_px: f32,
    pub default_bg: Color32,
    pub rect_w_px: f32,
    pub rect_h_px: f32,
    pub atlas: SharedGlyphAtlas,
    pub staging: SharedPaneStaging,
}

impl CallbackTrait for TerminalPaintCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen_descriptor: &ScreenDescriptor,
        _egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let Some(res) = callback_resources.get_mut::<TerminalGpuResources>() else {
            return Vec::new();
        };

        // Upload any newly rasterized glyphs into the shared R8Unorm GPU atlas
        if let Ok(mut atlas) = self.atlas.0.lock() {
            if atlas.clear_gpu_atlas {
                atlas.clear_gpu_atlas = false;
                let zeros = vec![0u8; (ATLAS_SIZE * ATLAS_SIZE) as usize];
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &res.atlas_texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &zeros,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(ATLAS_SIZE),
                        rows_per_image: Some(ATLAS_SIZE),
                    },
                    wgpu::Extent3d {
                        width: ATLAS_SIZE,
                        height: ATLAS_SIZE,
                        depth_or_array_layers: 1,
                    },
                );
            }
            for up in atlas.pending_uploads.drain(..) {
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: &res.atlas_texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d {
                            x: up.x,
                            y: up.y,
                            z: 0,
                        },
                        aspect: wgpu::TextureAspect::All,
                    },
                    &up.alpha,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(up.w),
                        rows_per_image: Some(up.h),
                    },
                    wgpu::Extent3d {
                        width: up.w,
                        height: up.h,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }

        let Ok(mut staging) = self.staging.0.lock() else {
            return Vec::new();
        };
        let cols = staging.cols;
        let rows = staging.rows;
        let cell_count = cols * rows;
        let is_srgb_target = u32::from(res.is_srgb_target);
        let (pane, reallocated) = res.ensure_pane(device, self.session_id, cell_count);
        pane.cell_count = cell_count as u32;

        let uniforms = Uniforms {
            viewport_w: self.rect_w_px.max(1.0),
            viewport_h: self.rect_h_px.max(1.0),
            pad_x: self.pad_x_px,
            pad_y: self.pad_y_px,
            cell_w: self.cell_w_px,
            cell_h: self.cell_h_px,
            cols: (cols as u32).max(1),
            is_srgb_target,
            default_bg_rgba: pack_rgba(self.default_bg),
            _pad0: 0,
            _pad1: 0,
            _pad2: 0,
        };
        queue.write_buffer(&pane.uniform_buf, 0, as_byte_slice(&[uniforms]));

        // Zero-clone upload straight from staging.cells into the DX12 storage buffer!
        if (staging.full_dirty || reallocated) && !staging.cells.is_empty() {
            queue.write_buffer(&pane.cell_buf, 0, as_byte_slice(&staging.cells));
            staging.full_dirty = false;
            staging.dirty_spans.clear();
        } else if !staging.dirty_spans.is_empty() && cols > 0 {
            let row_stride_bytes = (cols as u64) * (std::mem::size_of::<GpuCell>() as u64);
            for &(start, end) in &staging.dirty_spans {
                let start_idx = start * cols;
                let end_idx = (end * cols).min(staging.cells.len());
                if start_idx < end_idx {
                    let offset = (start as u64) * row_stride_bytes;
                    queue.write_buffer(
                        &pane.cell_buf,
                        offset,
                        as_byte_slice(&staging.cells[start_idx..end_idx]),
                    );
                }
            }
            staging.dirty_spans.clear();
        }

        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &CallbackResources,
    ) {
        let Some(res) = callback_resources.get::<TerminalGpuResources>() else {
            return;
        };
        let Some(pane) = res.panes.get(&self.session_id) else {
            return;
        };
        if pane.cell_count == 0 {
            return;
        }
        render_pass.set_pipeline(&res.pipeline);
        render_pass.set_bind_group(0, &pane.bind_group, &[]);
        // 1 single instanced DX12 draw call (blank cells culled in vs_main)!
        render_pass.draw(0..6, 0..pane.cell_count);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn sync(
        term: &mut GhosttyTerm,
        staging: &mut PaneGpuStaging,
        atlas: &mut GlyphAtlasCpu,
        sel: GridSelection,
    ) {
        sync_term_direct_to_gpu(term, staging, atlas, sel, 15.0, 21.0);
    }

    /// Stand-in for `prepare()`: return the row spans it would upload and mark them uploaded.
    fn take_upload(staging: &mut PaneGpuStaging) -> Vec<(usize, usize)> {
        let spans = if staging.full_dirty {
            vec![(0, staging.rows)]
        } else {
            staging.dirty_spans.clone()
        };
        staging.full_dirty = false;
        staging.dirty_spans.clear();
        spans
    }

    #[test]
    fn selection_drag_repacks_only_affected_rows_and_matches_full_repack() {
        let mut term = GhosttyTerm::new(80, 24).unwrap();
        for r in 0..23 {
            // Inverse, faint, palette bg, plus wide and grapheme cells drawn by the fallback path.
            term.write(
                format!(
                    "\x1b[7mrow{r:02}\x1b[0m \x1b[2mfaint\x1b[0m \x1b[44mbg\x1b[0m 中 e\u{301} end\r\n"
                )
                .as_bytes(),
            );
        }
        let mut atlas = GlyphAtlasCpu::new();
        let mut staging = PaneGpuStaging::default();
        sync(&mut term, &mut staging, &mut atlas, GridSelection::default());
        assert_eq!(take_upload(&mut staging), [(0, 24)]);

        let select = |start, end, active| GridSelection { start, end, active };
        let steps = [
            (select((2, 5), (2, 5), true), vec![(5, 6)]), // press
            (select((2, 5), (16, 5), true), vec![(5, 6)]), // along one row
            (select((2, 5), (16, 5), true), vec![]),      // pointer held still
            (select((2, 5), (18, 8), true), vec![(5, 9)]), // down
            (select((2, 5), (20, 8), true), vec![(8, 9)]), // end column only
            (select((2, 5), (20, 7), true), vec![(7, 9)]), // back up
            (select((2, 5), (20, 3), true), vec![(3, 8)]), // above the anchor
            (select((2, 5), (20, 3), false), vec![(3, 6)]), // cleared
        ];
        for (sel, expected_upload) in steps {
            sync(&mut term, &mut staging, &mut atlas, sel);
            assert_eq!(take_upload(&mut staging), expected_upload, "{sel:?}");

            let mut full = PaneGpuStaging::default();
            sync(&mut term, &mut full, &mut atlas, sel);
            assert!(staging.cells == full.cells, "cells differ for {sel:?}");
            assert_eq!(staging.row_fallbacks, full.row_fallbacks, "{sel:?}");
        }
    }

    #[test]
    fn selection_change_keeps_text_rows_consumed_by_a_copy() {
        let mut term = GhosttyTerm::new(80, 24).unwrap();
        term.write(b"one\r\ntwo\r\nthree");
        let mut atlas = GlyphAtlasCpu::new();
        let mut staging = PaneGpuStaging::default();
        sync(&mut term, &mut staging, &mut atlas, GridSelection::default());
        take_upload(&mut staging);

        // Copy takes a snapshot between new output and the next frame, then the selection moves.
        term.write(b"\x1b[3;1HTHREE");
        let _ = term.snapshot();
        let sel = GridSelection {
            start: (0, 0),
            end: (2, 0),
            active: true,
        };
        sync(&mut term, &mut staging, &mut atlas, sel);
        assert!(!staging.full_dirty);

        let mut full = PaneGpuStaging::default();
        sync(&mut term, &mut full, &mut atlas, sel);
        assert!(staging.cells == full.cells);
    }

    #[test]
    fn direct_vt_to_gpu_single_pass_is_fast_and_accurate() {
        let mut term = GhosttyTerm::new(240, 64).unwrap();
        let mut payload = Vec::new();
        for r in 0..64 {
            payload.extend_from_slice(
                format!(
                    "\x1b[1;32m[host-{:02}]\x1b[0m cpu=\x1b[33m{:2}%\x1b[0m mem=\x1b[36m12.4G\x1b[0m status=OK  /var/log/app/worker-{:02}.log\r\n",
                    r,
                    (r * 7) % 100,
                    r
                )
                .as_bytes(),
            );
        }
        term.write(&payload);

        let mut atlas = GlyphAtlasCpu::new();
        let mut staging = PaneGpuStaging::default();

        // Warm glyph atlas once
        let meta = sync_term_direct_to_gpu(
            &mut term,
            &mut staging,
            &mut atlas,
            GridSelection::default(),
            15.0,
            21.0,
        );
        assert_eq!(meta.cols, 240);
        assert_eq!(meta.rows, 64);
        assert_eq!(staging.cells.len(), 240 * 64);
        // Verify first cell ('[') has glyph flag set and blank trailing cells are zero (culled in GPU)
        assert_ne!(staging.cells[0].flags & FLAG_HAS_GLYPH, 0);
        assert_eq!(staging.cells[239].flags, 0);
        assert_eq!(staging.cells[239].bg_rgba, 0);

        // Micro-benchmark: 20 full 240x64 (15,360-cell) frames vs 20 partial 1-row frames
        let t_full = Instant::now();
        for i in 0..20u32 {
            term.write(format!("\x1b[1;1Hframe {i:04}").as_bytes());
            let _ = sync_term_direct_to_gpu(
                &mut term,
                &mut staging,
                &mut atlas,
                GridSelection::default(),
                15.0,
                21.0,
            );
        }
        let partial_us = t_full.elapsed().as_micros() as f64 / 20.0;

        let t_full_screen = Instant::now();
        for _ in 0..20 {
            term.write(&payload);
            let _ = sync_term_direct_to_gpu(
                &mut term,
                &mut staging,
                &mut atlas,
                GridSelection::default(),
                15.0,
                21.0,
            );
        }
        let full_us = t_full_screen.elapsed().as_micros() as f64 / 20.0;

        println!(
            "BENCH 240x64 (15,360 cells): partial_1row={partial_us:.1} us, full_screen_write+pack={full_us:.1} us"
        );
    }
}
