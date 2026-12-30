//! Safe, ergonomic Rust wrapper around `libghostty-vt`.

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::mem::size_of;
use std::ptr;
use std::sync::{Arc, OnceLock};

use super::ffi::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }
}

impl From<GhosttyColorRgb> for Rgb {
    fn from(c: GhosttyColorRgb) -> Self {
        Self {
            r: c.r,
            g: c.g,
            b: c.b,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Bar,
    Block,
    Underline,
    BlockHollow,
}

#[derive(Clone, Debug)]
pub struct CursorSnapshot {
    pub visible: bool,
    pub in_viewport: bool,
    pub x: u16,
    pub y: u16,
    pub shape: CursorShape,
    pub color: Rgb,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ScrollbarSnapshot {
    pub total: u64,
    pub offset: u64,
    pub len: u64,
}

/// Compact inline UTF-8 cell text: zero heap allocations for empty cells, ASCII,
/// and UTF-8 grapheme clusters up to 7 bytes (16 bytes total with Box<str> niche).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CellText {
    Inline { buf: [u8; 7], len: u8 },
    Heap(Box<str>),
}

impl CellText {
    pub const EMPTY: Self = Self::Inline {
        buf: [0; 7],
        len: 0,
    };

    pub fn from_utf8_bytes(bytes: &[u8]) -> Self {
        if bytes.is_empty() {
            return Self::EMPTY;
        }
        if let Ok(s) = std::str::from_utf8(bytes) {
            return Self::from_str_slice(s);
        }
        let lossy = String::from_utf8_lossy(bytes);
        Self::from_str_slice(&lossy)
    }

    fn from_str_slice(s: &str) -> Self {
        let bytes = s.as_bytes();
        if bytes.len() <= 7 {
            let mut buf = [0u8; 7];
            buf[..bytes.len()].copy_from_slice(bytes);
            Self::Inline {
                buf,
                len: bytes.len() as u8,
            }
        } else {
            Self::Heap(s.into())
        }
    }

    #[inline]
    pub fn from_char(ch: char) -> Self {
        let mut buf = [0u8; 7];
        let len = ch.encode_utf8(&mut buf).len() as u8;
        Self::Inline { buf, len }
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Inline { buf, len } => {
                // SAFETY: `buf[..len]` is always populated from valid UTF-8 `&str`.
                unsafe { std::str::from_utf8_unchecked(&buf[..*len as usize]) }
            }
            Self::Heap(s) => s,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Inline { len, .. } => *len == 0,
            Self::Heap(s) => s.is_empty(),
        }
    }
}

impl std::ops::Deref for CellText {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct CellSnapshot {
    pub text: CellText,
    pub fg: Rgb,
    pub bg: Option<Rgb>,
    pub bold: bool,
    pub italic: bool,
    pub faint: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub inverse: bool,
    pub wide: bool,
    pub spacer: bool,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct RowSnapshot {
    /// Monotonic generation bumped whenever this row's cells are rebuilt.
    pub generation: u64,
    pub cells: Vec<CellSnapshot>,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct TerminalSnapshot {
    pub cols: u16,
    pub rows: u16,
    pub default_fg: Rgb,
    pub default_bg: Rgb,
    pub cursor: CursorSnapshot,
    pub scrollbar: ScrollbarSnapshot,
    pub title: String,
    pub grid: Vec<Arc<RowSnapshot>>,
}

/// Lightweight viewport metadata returned by the direct zero-alloc GPU render pass.
#[derive(Clone, Debug)]
pub struct RenderFrameMeta {
    pub cols: u16,
    pub rows: u16,
    pub default_fg: Rgb,
    pub default_bg: Rgb,
    pub cursor: CursorSnapshot,
    pub scrollbar: ScrollbarSnapshot,
}

/// Compact cell content yielded directly by `GhosttyTerm::sync_gpu_rows` with zero heap allocs.
#[derive(Clone, Copy)]
pub enum DirectCellText<'a> {
    Empty,
    Char(char),
    Grapheme(&'a str),
}

/// Zero-overhead monomorphized sink for streaming packed `GhosttyCell` rows directly into GPU buffers.
pub trait GpuRowSink {
    fn begin_frame(&mut self, cols: usize, rows: usize, default_bg: Rgb, full_dirty: bool);
    fn begin_row(&mut self, row_idx: usize);
    fn blank_cell(&mut self, row_idx: usize, col_idx: usize);
    fn cell(
        &mut self,
        row_idx: usize,
        col_idx: usize,
        fg: Rgb,
        bg: Option<Rgb>,
        text: DirectCellText<'_>,
        attrs: u8,
    );
}
/// Bitflags for `DirectCell` visual attributes (matches GPU packing without booleans).
pub const CELL_ATTR_BOLD: u8 = 1 << 0;
pub const CELL_ATTR_FAINT: u8 = 1 << 1;
pub const CELL_ATTR_UNDERLINE: u8 = 1 << 2;
pub const CELL_ATTR_STRIKETHROUGH: u8 = 1 << 3;
pub const CELL_ATTR_INVERSE: u8 = 1 << 4;
pub const CELL_ATTR_WIDE: u8 = 1 << 5;
pub const CELL_ATTR_SPACER: u8 = 1 << 6;

#[derive(Clone, Copy, Debug, Default)]
pub struct TerminalMods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub super_key: bool,
}

impl TerminalMods {
    fn to_ghostty(self) -> GhosttyMods {
        let mut m = 0u16;
        if self.shift {
            m |= GHOSTTY_MODS_SHIFT;
        }
        if self.ctrl {
            m |= GHOSTTY_MODS_CTRL;
        }
        if self.alt {
            m |= GHOSTTY_MODS_ALT;
        }
        if self.super_key {
            m |= GHOSTTY_MODS_SUPER;
        }
        m
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalKey {
    Char(char),
    Enter,
    Backspace,
    Tab,
    Escape,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    F(u8), // 1..=12
    Space,
}

impl TerminalKey {
    fn to_ghostty_code(self) -> c_int {
        match self {
            TerminalKey::Enter => GHOSTTY_KEY_ENTER,
            TerminalKey::Backspace => GHOSTTY_KEY_BACKSPACE,
            TerminalKey::Tab => GHOSTTY_KEY_TAB,
            TerminalKey::Escape => GHOSTTY_KEY_ESCAPE,
            TerminalKey::Delete => GHOSTTY_KEY_DELETE,
            TerminalKey::Insert => GHOSTTY_KEY_INSERT,
            TerminalKey::Home => GHOSTTY_KEY_HOME,
            TerminalKey::End => GHOSTTY_KEY_END,
            TerminalKey::PageUp => GHOSTTY_KEY_PAGE_UP,
            TerminalKey::PageDown => GHOSTTY_KEY_PAGE_DOWN,
            TerminalKey::ArrowUp => GHOSTTY_KEY_ARROW_UP,
            TerminalKey::ArrowDown => GHOSTTY_KEY_ARROW_DOWN,
            TerminalKey::ArrowLeft => GHOSTTY_KEY_ARROW_LEFT,
            TerminalKey::ArrowRight => GHOSTTY_KEY_ARROW_RIGHT,
            TerminalKey::Space => GHOSTTY_KEY_SPACE,
            TerminalKey::F(n) if (1..=12).contains(&n) => GHOSTTY_KEY_F1 + (n as c_int - 1),
            TerminalKey::Char(c) => match c.to_ascii_lowercase() {
                'a'..='z' => GHOSTTY_KEY_A + (c.to_ascii_lowercase() as c_int - 'a' as c_int),
                '0'..='9' => GHOSTTY_KEY_DIGIT_0 + (c as c_int - '0' as c_int),
                '`' | '~' => GHOSTTY_KEY_BACKQUOTE,
                '\\' | '|' => GHOSTTY_KEY_BACKSLASH,
                '[' | '{' => GHOSTTY_KEY_BRACKET_LEFT,
                ']' | '}' => GHOSTTY_KEY_BRACKET_RIGHT,
                ',' | '<' => GHOSTTY_KEY_COMMA,
                '=' | '+' => GHOSTTY_KEY_EQUAL,
                '-' | '_' => GHOSTTY_KEY_MINUS,
                '.' | '>' => GHOSTTY_KEY_PERIOD,
                '\'' | '"' => GHOSTTY_KEY_QUOTE,
                ';' | ':' => GHOSTTY_KEY_SEMICOLON,
                '/' | '?' => GHOSTTY_KEY_SLASH,
                ' ' => GHOSTTY_KEY_SPACE,
                _ => GHOSTTY_KEY_UNIDENTIFIED,
            },
            _ => GHOSTTY_KEY_UNIDENTIFIED,
        }
    }
}

struct CallbackState {
    pty_replies: Vec<u8>,
    title: String,
    bell_count: u64,
}

extern "C" fn on_write_pty(
    _terminal: GhosttyTerminal,
    userdata: *mut c_void,
    data: *const u8,
    len: usize,
) {
    if userdata.is_null() || data.is_null() || len == 0 {
        return;
    }
    unsafe {
        let state = &mut *(userdata as *mut CallbackState);
        let slice = std::slice::from_raw_parts(data, len);
        state.pty_replies.extend_from_slice(slice);
    }
}

extern "C" fn on_bell(_terminal: GhosttyTerminal, userdata: *mut c_void) {
    if userdata.is_null() {
        return;
    }
    unsafe {
        let state = &mut *(userdata as *mut CallbackState);
        state.bell_count = state.bell_count.wrapping_add(1);
    }
}

extern "C" fn on_title_changed(terminal: GhosttyTerminal, userdata: *mut c_void) {
    if userdata.is_null() || terminal.is_null() {
        return;
    }
    unsafe {
        let state = &mut *(userdata as *mut CallbackState);
        let mut s = GhosttyString::default();
        if ghostty_terminal_get(
            terminal,
            GHOSTTY_TERMINAL_DATA_TITLE,
            &mut s as *mut _ as *mut c_void,
        ) == GHOSTTY_SUCCESS
            && !s.ptr.is_null()
        {
            let slice = std::slice::from_raw_parts(s.ptr, s.len);
            state.title = String::from_utf8_lossy(slice).into_owned();
        }
    }
}

/// Bitfield descriptor for `GhosttyCell` parsed once from `ghostty_type_json()`.
#[derive(Clone, Copy, Debug)]
struct BitField {
    lsb: u32,
    mask: u64,
}

impl BitField {
    #[inline]
    const fn new(lsb: u32, width: u32) -> Self {
        Self {
            lsb,
            mask: if width >= 64 { u64::MAX } else { (1u64 << width) - 1 },
        }
    }

    #[inline]
    const fn extract(self, raw: u64) -> u64 {
        (raw >> self.lsb) & self.mask
    }
}

#[derive(Clone, Copy, Debug)]
struct CellBitLayout {
    content_tag: BitField,
    content_lsb: u32,
    codepoint: BitField,
    palette_idx: BitField,
    rgb_r: BitField,
    rgb_g: BitField,
    rgb_b: BitField,
    style_id: BitField,
    wide: BitField,
}

fn find_json_field_lsb_width(scope: &str, key: &str) -> Option<(u32, u32)> {
    let needle = format!("\"{key}\":{{");
    let start = scope.find(&needle)? + needle.len();
    let tail = &scope[start..];
    let lsb_pos = tail.find("\"lsb\":")? + 6;
    let lsb_str: String = tail[lsb_pos..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let width_pos = tail.find("\"width\":")? + 8;
    let width_str: String = tail[width_pos..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    Some((lsb_str.parse().ok()?, width_str.parse().ok()?))
}

fn cell_bit_layout() -> &'static CellBitLayout {
    static LAYOUT: OnceLock<CellBitLayout> = OnceLock::new();
    LAYOUT.get_or_init(|| {
        let json = unsafe {
            let ptr = ghostty_type_json();
            if ptr.is_null() {
                ""
            } else {
                CStr::from_ptr(ptr).to_str().unwrap_or("")
            }
        };

        let parsed = (|| -> Option<CellBitLayout> {
            let cell_start = json.find("\"GhosttyCell\":{")?;
            let cell_slice = &json[cell_start..(cell_start + 1600).min(json.len())];
            let (ct_lsb, ct_w) = find_json_field_lsb_width(cell_slice, "content_tag")?;
            let (c_lsb, _) = find_json_field_lsb_width(cell_slice, "content")?;
            let (cp_lsb, cp_w) = find_json_field_lsb_width(cell_slice, "codepoint")?;
            let (pal_lsb, pal_w) = find_json_field_lsb_width(cell_slice, "index")?;
            let rgb_slice = &cell_slice[cell_slice.find("\"BG_COLOR_RGB\":{")?..];
            let (r_lsb, r_w) = find_json_field_lsb_width(rgb_slice, "r")?;
            let (g_lsb, g_w) = find_json_field_lsb_width(rgb_slice, "g")?;
            let (b_lsb, b_w) = find_json_field_lsb_width(rgb_slice, "b")?;
            let (sid_lsb, sid_w) = find_json_field_lsb_width(cell_slice, "style_id")?;
            let (wide_lsb, wide_w) = find_json_field_lsb_width(cell_slice, "wide")?;
            Some(CellBitLayout {
                content_tag: BitField::new(ct_lsb, ct_w),
                content_lsb: c_lsb,
                codepoint: BitField::new(cp_lsb, cp_w),
                palette_idx: BitField::new(pal_lsb, pal_w),
                rgb_r: BitField::new(r_lsb, r_w),
                rgb_g: BitField::new(g_lsb, g_w),
                rgb_b: BitField::new(b_lsb, b_w),
                style_id: BitField::new(sid_lsb, sid_w),
                wide: BitField::new(wide_lsb, wide_w),
            })
        })();

        parsed.expect("failed parsing GhosttyCell packed layout from ghostty_type_json()")
    })
}

#[derive(Clone, Copy)]
struct ResolvedStyle {
    fg: Rgb,
    bg: Option<Rgb>,
    bold: bool,
    italic: bool,
    faint: bool,
    underline: bool,
    strikethrough: bool,
    inverse: bool,
}

impl ResolvedStyle {
    #[inline]
    fn from_ghostty(style: GhosttyStyle, default_fg: Rgb, palette: &[GhosttyColorRgb; 256]) -> Self {
        let fg = match style.fg_color.tag {
            GHOSTTY_STYLE_COLOR_PALETTE => Rgb::from(palette[style.fg_color.value[0] as usize]),
            GHOSTTY_STYLE_COLOR_RGB => Rgb::new(
                style.fg_color.value[0],
                style.fg_color.value[1],
                style.fg_color.value[2],
            ),
            _ => default_fg,
        };
        let bg = match style.bg_color.tag {
            GHOSTTY_STYLE_COLOR_PALETTE => Some(Rgb::from(palette[style.bg_color.value[0] as usize])),
            GHOSTTY_STYLE_COLOR_RGB => Some(Rgb::new(
                style.bg_color.value[0],
                style.bg_color.value[1],
                style.bg_color.value[2],
            )),
            _ => None,
        };
        let flags = style.flags;
        Self {
            fg,
            bg,
            bold: (flags & GHOSTTY_STYLE_FLAG_BOLD) != 0,
            italic: (flags & GHOSTTY_STYLE_FLAG_ITALIC) != 0,
            faint: (flags & GHOSTTY_STYLE_FLAG_FAINT) != 0,
            underline: ((flags & GHOSTTY_STYLE_UNDERLINE_MASK) >> GHOSTTY_STYLE_UNDERLINE_SHIFT)
                != 0,
            strikethrough: (flags & GHOSTTY_STYLE_FLAG_STRIKETHROUGH) != 0,
            inverse: (flags & GHOSTTY_STYLE_FLAG_INVERSE) != 0,
        }
    }
}

struct StyleCache {
    fast: [Option<ResolvedStyle>; 256],
    overflow: HashMap<u16, ResolvedStyle>,
}

impl StyleCache {
    fn new() -> Self {
        Self {
            fast: [None; 256],
            overflow: HashMap::new(),
        }
    }

    #[inline]
    fn get(&self, id: u16) -> Option<ResolvedStyle> {
        if (id as usize) < 256 {
            self.fast[id as usize]
        } else {
            self.overflow.get(&id).copied()
        }
    }

    #[inline]
    fn insert(&mut self, id: u16, style: ResolvedStyle) {
        if (id as usize) < 256 {
            self.fast[id as usize] = Some(style);
        } else {
            self.overflow.insert(id, style);
        }
    }
}

/// Viewport rows one render-state consumer still has to rebuild.
///
/// `libghostty-vt` keeps a single set of dirty flags, so whichever consumer (GPU sync or snapshot)
/// cleans them first would hide those rows from the other. `refresh_render_state` therefore copies
/// the flags into one `PendingRows` per consumer, and each consumer clears only its own.
#[derive(Default)]
struct PendingRows {
    full: bool,
    rows: Vec<bool>,
}

impl PendingRows {
    fn mark(&mut self, row: usize) {
        if row >= self.rows.len() {
            self.rows.resize(row + 1, false);
        }
        self.rows[row] = true;
    }

    fn any(&self) -> bool {
        self.full || self.rows.contains(&true)
    }

    #[inline]
    fn contains(&self, row: usize) -> bool {
        self.full || self.rows.get(row).copied().unwrap_or(false)
    }

    fn clear(&mut self) {
        self.full = false;
        self.rows.fill(false);
    }
}

/// Safe wrapper over a `libghostty-vt` terminal, its render state, and key encoder.
pub struct GhosttyTerm {
    terminal: GhosttyTerminal,
    render_state: GhosttyRenderState,
    row_iter: GhosttyRenderStateRowIterator,
    row_cells: GhosttyRenderStateRowCells,
    key_encoder: GhosttyKeyEncoder,
    key_event: GhosttyKeyEvent,
    callbacks: Box<CallbackState>,
    cols: u16,
    rows: u16,
    default_fg: Rgb,
    default_bg: Rgb,
    default_cursor: Rgb,
    dirty: bool,
    gpu_dirty: bool,
    snap_pending: PendingRows,
    gpu_pending: PendingRows,
    next_row_gen: u64,
    cached_snapshot: Option<Arc<TerminalSnapshot>>,
    cached_meta: Option<RenderFrameMeta>,
}

// libghostty-vt handles are single-threaded per instance, and GhosttyTerm is always guarded by Mutex.
unsafe impl Send for GhosttyTerm {}

impl GhosttyTerm {
    pub fn new(cols: u16, rows: u16) -> anyhow::Result<Self> {
        let cols = cols.max(10);
        let rows = rows.max(4);

        let mut terminal: GhosttyTerminal = ptr::null_mut();
        let mut render_state: GhosttyRenderState = ptr::null_mut();
        let mut row_iter: GhosttyRenderStateRowIterator = ptr::null_mut();
        let mut row_cells: GhosttyRenderStateRowCells = ptr::null_mut();
        let mut key_encoder: GhosttyKeyEncoder = ptr::null_mut();
        let mut key_event: GhosttyKeyEvent = ptr::null_mut();

        unsafe {
            if ghostty_terminal_new(ptr::null(), &mut terminal, cols, rows) != GHOSTTY_SUCCESS {
                anyhow::bail!("ghostty_terminal_new failed");
            }
            if ghostty_render_state_new(ptr::null(), &mut render_state) != GHOSTTY_SUCCESS {
                ghostty_terminal_free(terminal);
                anyhow::bail!("ghostty_render_state_new failed");
            }
            if ghostty_render_state_row_iterator_new(ptr::null(), &mut row_iter) != GHOSTTY_SUCCESS
            {
                ghostty_render_state_free(render_state);
                ghostty_terminal_free(terminal);
                anyhow::bail!("ghostty_render_state_row_iterator_new failed");
            }
            if ghostty_render_state_row_cells_new(ptr::null(), &mut row_cells) != GHOSTTY_SUCCESS {
                ghostty_render_state_row_iterator_free(row_iter);
                ghostty_render_state_free(render_state);
                ghostty_terminal_free(terminal);
                anyhow::bail!("ghostty_render_state_row_cells_new failed");
            }
            if ghostty_key_encoder_new(ptr::null(), &mut key_encoder) != GHOSTTY_SUCCESS {
                ghostty_render_state_row_cells_free(row_cells);
                ghostty_render_state_row_iterator_free(row_iter);
                ghostty_render_state_free(render_state);
                ghostty_terminal_free(terminal);
                anyhow::bail!("ghostty_key_encoder_new failed");
            }
            if ghostty_key_event_new(ptr::null(), &mut key_event) != GHOSTTY_SUCCESS {
                ghostty_key_encoder_free(key_encoder);
                ghostty_render_state_row_cells_free(row_cells);
                ghostty_render_state_row_iterator_free(row_iter);
                ghostty_render_state_free(render_state);
                ghostty_terminal_free(terminal);
                anyhow::bail!("ghostty_key_event_new failed");
            }
        }

        let mut callbacks = Box::new(CallbackState {
            pty_replies: Vec::new(),
            title: String::new(),
            bell_count: 0,
        });

        // Apply active GhostDeck / Omarchy theme colors
        let active_pal = crate::ui::theme::current();
        let default_bg = Rgb::new(active_pal.term_bg.0, active_pal.term_bg.1, active_pal.term_bg.2);
        let default_fg = Rgb::new(active_pal.term_fg.0, active_pal.term_fg.1, active_pal.term_fg.2);
        let default_cursor = Rgb::new(
            active_pal.term_cursor.0,
            active_pal.term_cursor.1,
            active_pal.term_cursor.2,
        );

        unsafe {
            let ud = callbacks.as_mut() as *mut CallbackState as *mut c_void;
            ghostty_terminal_set(terminal, GHOSTTY_TERMINAL_OPT_USERDATA, ud);
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_WRITE_PTY,
                on_write_pty as *const c_void,
            );
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_BELL,
                on_bell as *const c_void,
            );
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_TITLE_CHANGED,
                on_title_changed as *const c_void,
            );

            // 4 MiB scrollback per terminal (~20k-40k lines while keeping multi-tab RAM lean)
            let max_scrollback: usize = 4 * 1024 * 1024;
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_SCROLLBACK_MAX_BYTES,
                &max_scrollback as *const usize as *const c_void,
            );

            // Report xterm-256color for XTGETTCAP TN queries
            let terminfo = b"xterm-256color";
            let terminfo_str = GhosttyString {
                ptr: terminfo.as_ptr(),
                len: terminfo.len(),
            };
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_TERMINFO_NAME,
                &terminfo_str as *const GhosttyString as *const c_void,
            );

            // Configure clean minimalist dark color palette
            let bg = GhosttyColorRgb {
                r: default_bg.r,
                g: default_bg.g,
                b: default_bg.b,
            };
            let fg = GhosttyColorRgb {
                r: default_fg.r,
                g: default_fg.g,
                b: default_fg.b,
            };
            let cur = GhosttyColorRgb {
                r: default_cursor.r,
                g: default_cursor.g,
                b: default_cursor.b,
            };
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND,
                &bg as *const _ as *const c_void,
            );
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND,
                &fg as *const _ as *const c_void,
            );
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_COLOR_CURSOR,
                &cur as *const _ as *const c_void,
            );

            // Start from Ghostty's default 256-color palette and apply active theme ANSI 0..15
            let mut palette = [GhosttyColorRgb::default(); 256];
            ghostty_color_palette_default(palette.as_mut_ptr());
            for (i, (r, g, b)) in active_pal.term_ansi16.into_iter().enumerate() {
                palette[i] = GhosttyColorRgb { r, g, b };
            }
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_COLOR_PALETTE,
                palette.as_ptr() as *const c_void,
            );

            let bar_cursor = GHOSTTY_CURSOR_STYLE_BAR;
            ghostty_terminal_set(
                terminal,
                GHOSTTY_TERMINAL_OPT_DEFAULT_CURSOR_STYLE,
                &bar_cursor as *const _ as *const c_void,
            );
        }

        Ok(Self {
            terminal,
            render_state,
            row_iter,
            row_cells,
            key_encoder,
            key_event,
            callbacks,
            cols,
            rows,
            default_fg,
            default_bg,
            default_cursor,
            dirty: true,
            gpu_dirty: true,
            snap_pending: PendingRows::default(),
            gpu_pending: PendingRows::default(),
            next_row_gen: 1,
            cached_snapshot: None,
            cached_meta: None,
        })
    }

    pub fn cols(&self) -> u16 {
        self.cols
    }

    pub fn rows(&self) -> u16 {
        self.rows
    }

    /// Live-update this terminal's background, foreground, cursor, and ANSI 0..15 palette.
    pub fn apply_palette(&mut self, pal: &crate::ui::theme::ThemePalette) {
        self.default_bg = Rgb::new(pal.term_bg.0, pal.term_bg.1, pal.term_bg.2);
        self.default_fg = Rgb::new(pal.term_fg.0, pal.term_fg.1, pal.term_fg.2);
        self.default_cursor = Rgb::new(pal.term_cursor.0, pal.term_cursor.1, pal.term_cursor.2);

        unsafe {
            let bg = GhosttyColorRgb {
                r: self.default_bg.r,
                g: self.default_bg.g,
                b: self.default_bg.b,
            };
            let fg = GhosttyColorRgb {
                r: self.default_fg.r,
                g: self.default_fg.g,
                b: self.default_fg.b,
            };
            let cur = GhosttyColorRgb {
                r: self.default_cursor.r,
                g: self.default_cursor.g,
                b: self.default_cursor.b,
            };
            ghostty_terminal_set(
                self.terminal,
                GHOSTTY_TERMINAL_OPT_COLOR_BACKGROUND,
                &bg as *const _ as *const c_void,
            );
            ghostty_terminal_set(
                self.terminal,
                GHOSTTY_TERMINAL_OPT_COLOR_FOREGROUND,
                &fg as *const _ as *const c_void,
            );
            ghostty_terminal_set(
                self.terminal,
                GHOSTTY_TERMINAL_OPT_COLOR_CURSOR,
                &cur as *const _ as *const c_void,
            );

            let mut palette = [GhosttyColorRgb::default(); 256];
            ghostty_color_palette_default(palette.as_mut_ptr());
            for (i, (r, g, b)) in pal.term_ansi16.into_iter().enumerate() {
                palette[i] = GhosttyColorRgb { r, g, b };
            }
            ghostty_terminal_set(
                self.terminal,
                GHOSTTY_TERMINAL_OPT_COLOR_PALETTE,
                palette.as_ptr() as *const c_void,
            );
        }

        self.dirty = true;
        self.gpu_dirty = true;
        self.cached_snapshot = None;
        self.cached_meta = None;
    }

    /// Feed raw VT bytes from SSH into `libghostty-vt`, returning any PTY reply bytes generated.
    pub fn write(&mut self, bytes: &[u8]) -> Vec<u8> {
        if bytes.is_empty() {
            return Vec::new();
        }
        unsafe {
            ghostty_terminal_vt_write(self.terminal, bytes.as_ptr(), bytes.len());
        }
        self.dirty = true;
        self.gpu_dirty = true;
        std::mem::take(&mut self.callbacks.pty_replies)
    }

    /// Resize the terminal grid with Ghostty reflow.
    pub fn resize(&mut self, cols: u16, rows: u16, cell_w_px: u32, cell_h_px: u32) -> bool {
        let cols = cols.max(10);
        let rows = rows.max(4);
        if cols == self.cols && rows == self.rows {
            return false;
        }
        unsafe {
            let _ = ghostty_terminal_resize(
                self.terminal,
                cols,
                rows,
                cell_w_px.max(1),
                cell_h_px.max(1),
            );
        }
        self.cols = cols;
        self.rows = rows;
        self.dirty = true;
        self.gpu_dirty = true;
        true
    }

    pub fn scroll_delta(&mut self, delta_rows: isize) {
        let behavior = GhosttyTerminalScrollViewport {
            tag: GHOSTTY_TERMINAL_SCROLL_VIEWPORT_DELTA,
            value: GhosttyTerminalScrollViewportValue { delta: delta_rows },
        };
        unsafe {
            let _ = ghostty_terminal_scroll_viewport(self.terminal, behavior);
        }
        self.dirty = true;
        self.gpu_dirty = true;
    }

    pub fn scroll_to_bottom(&mut self) {
        let behavior = GhosttyTerminalScrollViewport {
            tag: GHOSTTY_TERMINAL_SCROLL_VIEWPORT_BOTTOM,
            value: GhosttyTerminalScrollViewportValue { delta: 0 },
        };
        unsafe {
            let _ = ghostty_terminal_scroll_viewport(self.terminal, behavior);
        }
        self.dirty = true;
        self.gpu_dirty = true;
    }

    pub fn is_bracketed_paste_enabled(&self) -> bool {
        let mut cfg = GhosttyTerminalModeConfig {
            mode: GHOSTTY_MODE_BRACKETED_PASTE,
            value: false,
        };
        unsafe {
            let res = ghostty_terminal_get(
                self.terminal,
                GHOSTTY_TERMINAL_DATA_MODE,
                &mut cfg as *mut _ as *mut c_void,
            );
            res == GHOSTTY_SUCCESS && cfg.value
        }
    }

    /// Encode clipboard paste text respecting the terminal's bracketed paste mode.
    pub fn encode_paste(&self, text: &str) -> Vec<u8> {
        if text.is_empty() {
            return Vec::new();
        }
        let bracketed = self.is_bracketed_paste_enabled();
        let mut input = text.as_bytes().to_vec();
        let mut needed: usize = 0;
        unsafe {
            let res = ghostty_paste_encode(
                input.as_mut_ptr() as *mut c_char,
                input.len(),
                bracketed,
                ptr::null_mut(),
                0,
                &mut needed,
            );
            if res != GHOSTTY_OUT_OF_SPACE && res != GHOSTTY_SUCCESS {
                return text.as_bytes().to_vec();
            }
            if needed == 0 {
                return Vec::new();
            }
            let mut out = vec![0u8; needed];
            let mut written: usize = 0;
            let res2 = ghostty_paste_encode(
                input.as_mut_ptr() as *mut c_char,
                input.len(),
                bracketed,
                out.as_mut_ptr(),
                out.len(),
                &mut written,
            );
            if res2 == GHOSTTY_SUCCESS {
                out.truncate(written);
                return out;
            }
        }
        text.as_bytes().to_vec()
    }

    /// Encode a key press using `libghostty-vt`'s native key encoder synced with terminal modes.
    pub fn encode_key(&mut self, key: TerminalKey, mods: TerminalMods, utf8_text: Option<&str>) -> Vec<u8> {
        unsafe {
            let _ = ghostty_key_encoder_set_from_terminal(self.key_encoder, self.terminal);
            let _ = ghostty_key_event_set_action(self.key_event, GHOSTTY_KEY_ACTION_PRESS);
            let _ = ghostty_key_event_set_key(self.key_event, key.to_ghostty_code());
            let _ = ghostty_key_event_set_mods(self.key_event, mods.to_ghostty());

            let unshifted = match key {
                TerminalKey::Char(c) => c.to_ascii_lowercase() as u32,
                TerminalKey::Space => ' ' as u32,
                _ => 0,
            };
            let _ = ghostty_key_event_set_unshifted_codepoint(self.key_event, unshifted);

            // Only pass printable non-control UTF-8 text (per key/event.h contract)
            let filtered_text = utf8_text.filter(|t| {
                !t.is_empty()
                    && t.chars()
                        .all(|ch| (ch as u32) >= 0x20 && (ch as u32) != 0x7F)
            });

            if let Some(t) = filtered_text {
                let s = GhosttyString {
                    ptr: t.as_ptr(),
                    len: t.len(),
                };
                let _ = ghostty_key_event_set_utf8(self.key_event, s);
            } else {
                let _ = ghostty_key_event_set_utf8(self.key_event, GhosttyString::default());
            }

            let mut buf = [0u8; 128];
            let mut written: usize = 0;
            let res = ghostty_key_encoder_encode(
                self.key_encoder,
                self.key_event,
                buf.as_mut_ptr(),
                buf.len(),
                &mut written,
            );

            // Clear borrowed pointer before returning
            let _ = ghostty_key_event_set_utf8(self.key_event, GhosttyString::default());

            if res == GHOSTTY_SUCCESS && written > 0 {
                return buf[..written].to_vec();
            }
        }
        Vec::new()
    }

    pub fn title(&self) -> &str {
        &self.callbacks.title
    }

    /// Pull terminal changes into the render state and hand its dirty rows to BOTH consumers.
    /// This is the only place that may update or clean the shared render state.
    fn refresh_render_state(&mut self) {
        unsafe {
            let _ = ghostty_render_state_update(self.render_state, self.terminal);

            let mut dirty_state: c_int = GHOSTTY_RENDER_STATE_DIRTY_FULL;
            let _ = ghostty_render_state_get(
                self.render_state,
                GHOSTTY_RENDER_STATE_DATA_DIRTY,
                &mut dirty_state as *mut _ as *mut c_void,
            );
            if dirty_state == GHOSTTY_RENDER_STATE_DIRTY_FALSE {
                return;
            }

            if dirty_state == GHOSTTY_RENDER_STATE_DIRTY_PARTIAL
                && ghostty_render_state_get(
                    self.render_state,
                    GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR,
                    &mut self.row_iter as *mut _ as *mut c_void,
                ) == GHOSTTY_SUCCESS
            {
                let mut y: u16 = 0;
                while ghostty_render_state_row_iterator_next_dirty(self.row_iter, &mut y) {
                    self.snap_pending.mark(y as usize);
                    self.gpu_pending.mark(y as usize);
                }
            } else {
                self.snap_pending.full = true;
                self.gpu_pending.full = true;
            }

            // Only clears flags; the row contents stay readable until the next update.
            let _ = ghostty_render_state_clean(self.render_state);
        }
    }

    /// Ask the next `sync_gpu_rows` to re-stream `rows` although their text did not change
    /// (e.g. the selection highlight moved). Does not affect `snapshot`.
    pub fn mark_gpu_rows(&mut self, rows: impl IntoIterator<Item = usize>) {
        for row in rows {
            self.gpu_pending.mark(row);
            self.gpu_dirty = true;
        }
    }

    /// Single-pass direct VT → GPU cell synchronization with ZERO intermediate `CellSnapshot`
    /// allocations, ZERO `CellText` round-trips, and 0 FFI calls on idle frames.
    pub fn sync_gpu_rows<S: GpuRowSink>(&mut self, force_full: bool, sink: &mut S) -> RenderFrameMeta {
        if !self.gpu_dirty && !force_full {
            if let Some(ref meta) = self.cached_meta {
                return meta.clone();
            }
        }

        let layout = cell_bit_layout();
        self.refresh_render_state();
        unsafe {
            let mut cols: u16 = self.cols;
            let mut rows: u16 = self.rows;
            let _ = ghostty_render_state_get(
                self.render_state,
                GHOSTTY_RENDER_STATE_DATA_COLS,
                &mut cols as *mut _ as *mut c_void,
            );
            let _ = ghostty_render_state_get(
                self.render_state,
                GHOSTTY_RENDER_STATE_DATA_ROWS,
                &mut rows as *mut _ as *mut c_void,
            );

            let mut colors = GhosttyRenderStateColors {
                size: size_of::<GhosttyRenderStateColors>(),
                background: GhosttyColorRgb::default(),
                foreground: GhosttyColorRgb::default(),
                cursor: GhosttyColorRgb::default(),
                cursor_has_value: false,
                palette: [GhosttyColorRgb::default(); 256],
            };
            let colors_ok = ghostty_render_state_get(
                self.render_state,
                GHOSTTY_RENDER_STATE_DATA_COLORS,
                &mut colors as *mut _ as *mut c_void,
            ) == GHOSTTY_SUCCESS;
            if !colors_ok {
                ghostty_color_palette_default(colors.palette.as_mut_ptr());
            }

            let default_bg = if colors_ok {
                Rgb::from(colors.background)
            } else {
                self.default_bg
            };
            let default_fg = if colors_ok {
                Rgb::from(colors.foreground)
            } else {
                self.default_fg
            };
            let cursor_color = if colors_ok && colors.cursor_has_value {
                Rgb::from(colors.cursor)
            } else {
                self.default_cursor
            };

            let mut cursor_raw = GhosttyRenderStateCursor {
                size: size_of::<GhosttyRenderStateCursor>(),
                viewport_has_value: false,
                viewport_x: 0,
                viewport_y: 0,
                wide_tail: false,
                visible: true,
                blinking: false,
                password_input: false,
                visual_style: GHOSTTY_CURSOR_STYLE_BAR,
            };
            let _ = ghostty_render_state_get(
                self.render_state,
                GHOSTTY_RENDER_STATE_DATA_CURSOR,
                &mut cursor_raw as *mut _ as *mut c_void,
            );
            let shape = match cursor_raw.visual_style {
                GHOSTTY_CURSOR_STYLE_BLOCK => CursorShape::Block,
                GHOSTTY_CURSOR_STYLE_UNDERLINE => CursorShape::Underline,
                GHOSTTY_CURSOR_STYLE_BLOCK_HOLLOW => CursorShape::BlockHollow,
                _ => CursorShape::Bar,
            };

            let mut scrollbar_raw = GhosttyTerminalScrollbar::default();
            let _ = ghostty_terminal_get(
                self.terminal,
                GHOSTTY_TERMINAL_DATA_SCROLLBAR,
                &mut scrollbar_raw as *mut _ as *mut c_void,
            );

            let prev_matches = self.cached_meta.as_ref().is_some_and(|m| {
                m.cols == cols
                    && m.rows == rows
                    && m.default_fg == default_fg
                    && m.default_bg == default_bg
            });
            let full_dirty = force_full || !prev_matches || self.gpu_pending.full;

            sink.begin_frame(cols as usize, rows as usize, default_bg, full_dirty);

            if (full_dirty || self.gpu_pending.any())
                && ghostty_render_state_get(
                    self.render_state,
                    GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR,
                    &mut self.row_iter as *mut _ as *mut c_void,
                ) == GHOSTTY_SUCCESS
            {
                let mut style_cache = StyleCache::new();
                let mut utf8_buf = [0u8; 64];

                let mut stream_row = |row_iter: GhosttyRenderStateRowIterator,
                                      row_cells: &mut GhosttyRenderStateRowCells,
                                      row_idx: usize| {
                    sink.begin_row(row_idx);

                    let mut cells_view = GhosttyCellsView::default();
                    let has_raw = ghostty_render_state_row_get(
                        row_iter,
                        GHOSTTY_RENDER_STATE_ROW_DATA_CELLS_RAW,
                        &mut cells_view as *mut _ as *mut c_void,
                    ) == GHOSTTY_SUCCESS
                        && !cells_view.ptr.is_null();

                    let raw_slice: &[GhosttyCell] = if has_raw {
                        std::slice::from_raw_parts(cells_view.ptr, cells_view.len)
                    } else {
                        &[]
                    };

                    let mut row_cells_loaded = false;
                    let limit = raw_slice.len().min(cols as usize);

                    for (col_idx, &raw) in raw_slice[..limit].iter().enumerate() {
                        if raw == 0 {
                            sink.blank_cell(row_idx, col_idx);
                            continue;
                        }

                        let wide_kind = layout.wide.extract(raw) as c_int;
                        let spacer = wide_kind == GHOSTTY_CELL_WIDE_SPACER_TAIL
                            || wide_kind == GHOSTTY_CELL_WIDE_SPACER_HEAD;
                        if spacer {
                            sink.cell(
                                row_idx,
                                col_idx,
                                default_fg,
                                None,
                                DirectCellText::Empty,
                                CELL_ATTR_SPACER,
                            );
                            continue;
                        }

                        let mut attrs = if wide_kind == GHOSTTY_CELL_WIDE_WIDE {
                            CELL_ATTR_WIDE
                        } else {
                            0u8
                        };

                        let style_id = layout.style_id.extract(raw) as u16;
                        let (fg, mut bg) = if style_id == 0 {
                            (default_fg, None)
                        } else {
                            let rs = if let Some(cached) = style_cache.get(style_id) {
                                Some(cached)
                            } else {
                                if !row_cells_loaded {
                                    row_cells_loaded = ghostty_render_state_row_get(
                                        row_iter,
                                        GHOSTTY_RENDER_STATE_ROW_DATA_CELLS,
                                        row_cells as *mut _ as *mut c_void,
                                    ) == GHOSTTY_SUCCESS;
                                }
                                if row_cells_loaded
                                    && ghostty_render_state_row_cells_select(
                                        *row_cells,
                                        col_idx as u16,
                                    ) == GHOSTTY_SUCCESS
                                {
                                    let mut st = GhosttyStyle::default();
                                    let _ = ghostty_render_state_row_cells_get(
                                        *row_cells,
                                        GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE,
                                        &mut st as *mut _ as *mut c_void,
                                    );
                                    let resolved =
                                        ResolvedStyle::from_ghostty(st, default_fg, &colors.palette);
                                    style_cache.insert(style_id, resolved);
                                    Some(resolved)
                                } else {
                                    None
                                }
                            };
                            if let Some(s) = rs {
                                if s.bold {
                                    attrs |= CELL_ATTR_BOLD;
                                }
                                if s.faint {
                                    attrs |= CELL_ATTR_FAINT;
                                }
                                if s.underline {
                                    attrs |= CELL_ATTR_UNDERLINE;
                                }
                                if s.strikethrough {
                                    attrs |= CELL_ATTR_STRIKETHROUGH;
                                }
                                if s.inverse {
                                    attrs |= CELL_ATTR_INVERSE;
                                }
                                (s.fg, s.bg)
                            } else {
                                (default_fg, None)
                            }
                        };

                        let content_tag = layout.content_tag.extract(raw) as u32;
                        let content_bits = raw >> layout.content_lsb;

                        match content_tag {
                            GHOSTTY_CELL_CONTENT_CODEPOINT => {
                                let cp = layout.codepoint.extract(content_bits) as u32;
                                let text = if cp == 0 || cp == b' ' as u32 {
                                    DirectCellText::Empty
                                } else if let Some(ch) = char::from_u32(cp) {
                                    DirectCellText::Char(ch)
                                } else {
                                    DirectCellText::Empty
                                };
                                sink.cell(row_idx, col_idx, fg, bg, text, attrs);
                            }
                            GHOSTTY_CELL_CONTENT_BG_COLOR_PALETTE => {
                                let idx = layout.palette_idx.extract(content_bits) as usize;
                                bg = Some(Rgb::from(colors.palette[idx]));
                                sink.cell(row_idx, col_idx, fg, bg, DirectCellText::Empty, attrs);
                            }
                            GHOSTTY_CELL_CONTENT_BG_COLOR_RGB => {
                                let r = layout.rgb_r.extract(content_bits) as u8;
                                let g = layout.rgb_g.extract(content_bits) as u8;
                                let b = layout.rgb_b.extract(content_bits) as u8;
                                bg = Some(Rgb::new(r, g, b));
                                sink.cell(row_idx, col_idx, fg, bg, DirectCellText::Empty, attrs);
                            }
                            GHOSTTY_CELL_CONTENT_CODEPOINT_GRAPHEME => {
                                if !row_cells_loaded {
                                    row_cells_loaded = ghostty_render_state_row_get(
                                        row_iter,
                                        GHOSTTY_RENDER_STATE_ROW_DATA_CELLS,
                                        row_cells as *mut _ as *mut c_void,
                                    ) == GHOSTTY_SUCCESS;
                                }
                                let mut emitted = false;
                                if row_cells_loaded
                                    && ghostty_render_state_row_cells_select(
                                        *row_cells,
                                        col_idx as u16,
                                    ) == GHOSTTY_SUCCESS
                                {
                                    let mut buf = GhosttyBuffer {
                                        ptr: utf8_buf.as_mut_ptr(),
                                        cap: utf8_buf.len(),
                                        len: 0,
                                    };
                                    let res = ghostty_render_state_row_cells_get(
                                        *row_cells,
                                        GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
                                        &mut buf as *mut _ as *mut c_void,
                                    );
                                    if res == GHOSTTY_SUCCESS && buf.len > 0 {
                                        if let Ok(s) = std::str::from_utf8(&utf8_buf[..buf.len]) {
                                            sink.cell(
                                                row_idx,
                                                col_idx,
                                                fg,
                                                bg,
                                                DirectCellText::Grapheme(s),
                                                attrs,
                                            );
                                            emitted = true;
                                        }
                                    }
                                }
                                if !emitted {
                                    let cp = layout.codepoint.extract(content_bits) as u32;
                                    let text = char::from_u32(cp)
                                        .map(DirectCellText::Char)
                                        .unwrap_or(DirectCellText::Empty);
                                    sink.cell(row_idx, col_idx, fg, bg, text, attrs);
                                }
                            }
                            _ => {
                                sink.cell(row_idx, col_idx, fg, bg, DirectCellText::Empty, attrs);
                            }
                        }
                    }

                    for col_idx in limit..(cols as usize) {
                        sink.blank_cell(row_idx, col_idx);
                    }
                };

                let mut row_idx = 0usize;
                while row_idx < rows as usize
                    && ghostty_render_state_row_iterator_next(self.row_iter)
                {
                    if full_dirty || self.gpu_pending.contains(row_idx) {
                        stream_row(self.row_iter, &mut self.row_cells, row_idx);
                    }
                    row_idx += 1;
                }
                self.gpu_pending.clear();
            }

            let meta = RenderFrameMeta {
                cols,
                rows,
                default_fg,
                default_bg,
                cursor: CursorSnapshot {
                    visible: cursor_raw.visible,
                    in_viewport: cursor_raw.viewport_has_value,
                    x: cursor_raw.viewport_x,
                    y: cursor_raw.viewport_y,
                    shape,
                    color: cursor_color,
                },
                scrollbar: ScrollbarSnapshot {
                    total: scrollbar_raw.total,
                    offset: scrollbar_raw.offset,
                    len: scrollbar_raw.len,
                },
            };
            self.gpu_dirty = false;
            self.cached_meta = Some(meta.clone());
            meta
        }
    }

    /// Return a fresh or cached snapshot of the rendered terminal viewport (used for copy & tests).
    pub fn snapshot(&mut self) -> Arc<TerminalSnapshot> {
        if !self.dirty {
            if let Some(ref cached) = self.cached_snapshot {
                return Arc::clone(cached);
            }
        }

        let snap = Arc::new(self.build_snapshot());
        self.dirty = false;
        self.cached_snapshot = Some(Arc::clone(&snap));
        snap
    }

    #[inline]
    fn alloc_row_gen(&mut self) -> u64 {
        let g = self.next_row_gen;
        self.next_row_gen = self.next_row_gen.wrapping_add(1).max(1);
        g
    }

    /// Decode the current row of `self.row_iter` directly from packed `GhosttyCell` (`u64`) words.
    /// Zero FFI calls for blank cells, normal single-codepoint cells, and cached style IDs.
    unsafe fn decode_current_row(
        &mut self,
        layout: &CellBitLayout,
        cols: usize,
        default_fg: Rgb,
        palette: &[GhosttyColorRgb; 256],
        style_cache: &mut StyleCache,
        utf8_buf: &mut [u8; 64],
    ) -> RowSnapshot {
        let mut cells_view = GhosttyCellsView::default();
        let has_raw = unsafe {
            ghostty_render_state_row_get(
                self.row_iter,
                GHOSTTY_RENDER_STATE_ROW_DATA_CELLS_RAW,
                &mut cells_view as *mut _ as *mut c_void,
            ) == GHOSTTY_SUCCESS
                && !cells_view.ptr.is_null()
        };

        let raw_slice: &[GhosttyCell] = if has_raw {
            unsafe { std::slice::from_raw_parts(cells_view.ptr, cells_view.len) }
        } else {
            &[]
        };

        let mut row_cells_loaded = false;
        let mut row_cells_vec = Vec::with_capacity(raw_slice.len().max(cols));

        for (col_idx, &raw) in raw_slice.iter().enumerate() {
            // Ultra-fast blank cell path (60-80% of typical terminal cells): 1 branch, 0 FFI.
            if raw == 0 {
                row_cells_vec.push(CellSnapshot {
                    text: CellText::EMPTY,
                    fg: default_fg,
                    bg: None,
                    bold: false,
                    italic: false,
                    faint: false,
                    underline: false,
                    strikethrough: false,
                    inverse: false,
                    wide: false,
                    spacer: false,
                });
                continue;
            }

            let wide_kind = layout.wide.extract(raw) as c_int;
            let spacer = wide_kind == GHOSTTY_CELL_WIDE_SPACER_TAIL
                || wide_kind == GHOSTTY_CELL_WIDE_SPACER_HEAD;
            let wide = wide_kind == GHOSTTY_CELL_WIDE_WIDE;

            let style_id = layout.style_id.extract(raw) as u16;
            let resolved_style = if style_id == 0 {
                None
            } else if let Some(cached) = style_cache.get(style_id) {
                Some(cached)
            } else {
                // Slow path: only hit once per unique style_id per snapshot (~5-20 times total).
                if !row_cells_loaded {
                    row_cells_loaded = unsafe {
                        ghostty_render_state_row_get(
                            self.row_iter,
                            GHOSTTY_RENDER_STATE_ROW_DATA_CELLS,
                            &mut self.row_cells as *mut _ as *mut c_void,
                        ) == GHOSTTY_SUCCESS
                    };
                }
                if row_cells_loaded
                    && unsafe {
                        ghostty_render_state_row_cells_select(self.row_cells, col_idx as u16)
                            == GHOSTTY_SUCCESS
                    }
                {
                    let mut st = GhosttyStyle::default();
                    let _ = unsafe {
                        ghostty_render_state_row_cells_get(
                            self.row_cells,
                            GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE,
                            &mut st as *mut _ as *mut c_void,
                        )
                    };
                    let rs = ResolvedStyle::from_ghostty(st, default_fg, palette);
                    style_cache.insert(style_id, rs);
                    Some(rs)
                } else {
                    None
                }
            };

            let (fg, mut bg, bold, italic, faint, underline, strikethrough, inverse) =
                if let Some(s) = resolved_style {
                    (
                        s.fg,
                        s.bg,
                        s.bold,
                        s.italic,
                        s.faint,
                        s.underline,
                        s.strikethrough,
                        s.inverse,
                    )
                } else {
                    (default_fg, None, false, false, false, false, false, false)
                };

            let content_tag = layout.content_tag.extract(raw) as u32;
            let content_bits = raw >> layout.content_lsb;

            let text = match content_tag {
                GHOSTTY_CELL_CONTENT_CODEPOINT => {
                    if spacer {
                        CellText::EMPTY
                    } else {
                        let cp = layout.codepoint.extract(content_bits) as u32;
                        if cp == 0 {
                            CellText::EMPTY
                        } else if let Some(ch) = char::from_u32(cp) {
                            CellText::from_char(ch)
                        } else {
                            CellText::EMPTY
                        }
                    }
                }
                GHOSTTY_CELL_CONTENT_CODEPOINT_GRAPHEME => {
                    if spacer {
                        CellText::EMPTY
                    } else {
                        if !row_cells_loaded {
                            row_cells_loaded = unsafe {
                                ghostty_render_state_row_get(
                                    self.row_iter,
                                    GHOSTTY_RENDER_STATE_ROW_DATA_CELLS,
                                    &mut self.row_cells as *mut _ as *mut c_void,
                                ) == GHOSTTY_SUCCESS
                            };
                        }
                        if row_cells_loaded
                            && unsafe {
                                ghostty_render_state_row_cells_select(
                                    self.row_cells,
                                    col_idx as u16,
                                ) == GHOSTTY_SUCCESS
                            }
                        {
                            let mut buf = GhosttyBuffer {
                                ptr: utf8_buf.as_mut_ptr(),
                                cap: utf8_buf.len(),
                                len: 0,
                            };
                            let res = unsafe {
                                ghostty_render_state_row_cells_get(
                                    self.row_cells,
                                    GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
                                    &mut buf as *mut _ as *mut c_void,
                                )
                            };
                            if res == GHOSTTY_SUCCESS && buf.len > 0 {
                                CellText::from_utf8_bytes(&utf8_buf[..buf.len])
                            } else {
                                CellText::EMPTY
                            }
                        } else {
                            let cp = layout.codepoint.extract(content_bits) as u32;
                            char::from_u32(cp)
                                .map(CellText::from_char)
                                .unwrap_or(CellText::EMPTY)
                        }
                    }
                }
                GHOSTTY_CELL_CONTENT_BG_COLOR_PALETTE => {
                    let idx = layout.palette_idx.extract(content_bits) as usize;
                    bg = Some(Rgb::from(palette[idx]));
                    CellText::EMPTY
                }
                GHOSTTY_CELL_CONTENT_BG_COLOR_RGB => {
                    let r = layout.rgb_r.extract(content_bits) as u8;
                    let g = layout.rgb_g.extract(content_bits) as u8;
                    let b = layout.rgb_b.extract(content_bits) as u8;
                    bg = Some(Rgb::new(r, g, b));
                    CellText::EMPTY
                }
                _ => CellText::EMPTY,
            };

            row_cells_vec.push(CellSnapshot {
                text,
                fg,
                bg,
                bold,
                italic,
                faint,
                underline,
                strikethrough,
                inverse,
                wide,
                spacer,
            });
        }

        RowSnapshot {
            generation: self.alloc_row_gen(),
            cells: row_cells_vec,
        }
    }

    fn build_snapshot(&mut self) -> TerminalSnapshot {
        let layout = cell_bit_layout();
        self.refresh_render_state();
        unsafe {
            let mut cols: u16 = self.cols;
            let mut rows: u16 = self.rows;
            let _ = ghostty_render_state_get(
                self.render_state,
                GHOSTTY_RENDER_STATE_DATA_COLS,
                &mut cols as *mut _ as *mut c_void,
            );
            let _ = ghostty_render_state_get(
                self.render_state,
                GHOSTTY_RENDER_STATE_DATA_ROWS,
                &mut rows as *mut _ as *mut c_void,
            );

            let mut colors = GhosttyRenderStateColors {
                size: size_of::<GhosttyRenderStateColors>(),
                background: GhosttyColorRgb::default(),
                foreground: GhosttyColorRgb::default(),
                cursor: GhosttyColorRgb::default(),
                cursor_has_value: false,
                palette: [GhosttyColorRgb::default(); 256],
            };
            let colors_ok = ghostty_render_state_get(
                self.render_state,
                GHOSTTY_RENDER_STATE_DATA_COLORS,
                &mut colors as *mut _ as *mut c_void,
            ) == GHOSTTY_SUCCESS;

            if !colors_ok {
                ghostty_color_palette_default(colors.palette.as_mut_ptr());
            }

            let default_bg = if colors_ok {
                Rgb::from(colors.background)
            } else {
                self.default_bg
            };
            let default_fg = if colors_ok {
                Rgb::from(colors.foreground)
            } else {
                self.default_fg
            };
            let cursor_color = if colors_ok && colors.cursor_has_value {
                Rgb::from(colors.cursor)
            } else {
                self.default_cursor
            };

            let mut cursor_raw = GhosttyRenderStateCursor {
                size: size_of::<GhosttyRenderStateCursor>(),
                viewport_has_value: false,
                viewport_x: 0,
                viewport_y: 0,
                wide_tail: false,
                visible: true,
                blinking: false,
                password_input: false,
                visual_style: GHOSTTY_CURSOR_STYLE_BAR,
            };
            let _ = ghostty_render_state_get(
                self.render_state,
                GHOSTTY_RENDER_STATE_DATA_CURSOR,
                &mut cursor_raw as *mut _ as *mut c_void,
            );
            let shape = match cursor_raw.visual_style {
                GHOSTTY_CURSOR_STYLE_BLOCK => CursorShape::Block,
                GHOSTTY_CURSOR_STYLE_UNDERLINE => CursorShape::Underline,
                GHOSTTY_CURSOR_STYLE_BLOCK_HOLLOW => CursorShape::BlockHollow,
                _ => CursorShape::Bar,
            };

            let mut scrollbar_raw = GhosttyTerminalScrollbar::default();
            let _ = ghostty_terminal_get(
                self.terminal,
                GHOSTTY_TERMINAL_DATA_SCROLLBAR,
                &mut scrollbar_raw as *mut _ as *mut c_void,
            );

            // Reuse every clean row from the previous snapshot; `None` forces a full rebuild.
            let snap_full = self.snap_pending.full;
            let prev_grid = self
                .cached_snapshot
                .as_ref()
                .filter(|prev| {
                    !snap_full
                        && prev.cols == cols
                        && prev.rows == rows
                        && prev.default_fg == default_fg
                        && prev.default_bg == default_bg
                        && prev.grid.len() == rows as usize
                })
                .map(|prev| prev.grid.clone());
            let rebuild_all = prev_grid.is_none();
            let mut grid = prev_grid.unwrap_or_else(|| Vec::with_capacity(rows as usize));

            if (rebuild_all || self.snap_pending.any())
                && ghostty_render_state_get(
                    self.render_state,
                    GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR,
                    &mut self.row_iter as *mut _ as *mut c_void,
                ) == GHOSTTY_SUCCESS
            {
                let mut style_cache = StyleCache::new();
                let mut utf8_buf = [0u8; 64];
                let mut row_idx = 0usize;
                while ghostty_render_state_row_iterator_next(self.row_iter) {
                    if rebuild_all || self.snap_pending.contains(row_idx) {
                        let row_snap = Arc::new(self.decode_current_row(
                            layout,
                            cols as usize,
                            default_fg,
                            &colors.palette,
                            &mut style_cache,
                            &mut utf8_buf,
                        ));
                        if rebuild_all {
                            grid.push(row_snap);
                        } else if let Some(slot) = grid.get_mut(row_idx) {
                            *slot = row_snap;
                        }
                    }
                    row_idx += 1;
                }
                self.snap_pending.clear();
            }

            TerminalSnapshot {
                cols,
                rows,
                default_fg,
                default_bg,
                cursor: CursorSnapshot {
                    visible: cursor_raw.visible,
                    in_viewport: cursor_raw.viewport_has_value,
                    x: cursor_raw.viewport_x,
                    y: cursor_raw.viewport_y,
                    shape,
                    color: cursor_color,
                },
                scrollbar: ScrollbarSnapshot {
                    total: scrollbar_raw.total,
                    offset: scrollbar_raw.offset,
                    len: scrollbar_raw.len,
                },
                title: self.callbacks.title.clone(),
                grid,
            }
        }
    }
}

impl Drop for GhosttyTerm {
    fn drop(&mut self) {
        unsafe {
            ghostty_key_event_free(self.key_event);
            ghostty_key_encoder_free(self.key_encoder);
            ghostty_render_state_row_cells_free(self.row_cells);
            ghostty_render_state_row_iterator_free(self.row_iter);
            ghostty_render_state_free(self.render_state);
            ghostty_terminal_free(self.terminal);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ansi_text_and_colors() {
        let mut term = GhosttyTerm::new(80, 24).expect("create libghostty-vt terminal");
        term.write(b"\x1b[1;32mGhostDeck\x1b[0m ready\r\n");
        let snap = term.snapshot();
        assert_eq!(snap.cols, 80);
        assert_eq!(snap.rows, 24);
        let row0: String = snap.grid[0]
            .cells
            .iter()
            .take(15)
            .map(|c| if c.text.is_empty() { " " } else { c.text.as_str() })
            .collect();
        assert_eq!(row0, "GhostDeck ready");
        assert!(snap.grid[0].cells[0].bold);
        assert_eq!(snap.grid[0].cells[0].fg, Rgb::new(0x4A, 0xDE, 0x80));
        assert!(!snap.grid[0].cells[10].bold);
    }

    #[test]
    fn encodes_keys_and_bracketed_paste() {
        let mut term = GhosttyTerm::new(80, 24).unwrap();
        let ctrl_c = term.encode_key(
            TerminalKey::Char('c'),
            TerminalMods {
                ctrl: true,
                ..Default::default()
            },
            None,
        );
        assert_eq!(ctrl_c, vec![0x03]);

        let ctrl_x = term.encode_key(
            TerminalKey::Char('x'),
            TerminalMods {
                ctrl: true,
                ..Default::default()
            },
            None,
        );
        assert_eq!(ctrl_x, vec![0x18]);

        // Enable DEC mode 2004 (bracketed paste)
        term.write(b"\x1b[?2004h");
        assert!(term.is_bracketed_paste_enabled());
        let pasted = term.encode_paste("echo hi\n");
        assert!(pasted.starts_with(b"\x1b[200~"));
        assert!(pasted.ends_with(b"\x1b[201~"));
    }

    #[test]
    fn updates_title_via_osc_2() {
        let mut term = GhosttyTerm::new(80, 24).unwrap();
        term.write(b"\x1b]2;prod-web-01\x07");
        assert_eq!(term.title(), "prod-web-01");
    }

    #[test]
    fn partial_snapshot_reuses_clean_rows_and_inlines_cell_text() {
        assert_eq!(std::mem::size_of::<CellText>(), 16);
        assert!(matches!(
            CellText::from_utf8_bytes(b"A"),
            CellText::Inline { len: 1, .. }
        ));
        assert!(matches!(
            CellText::from_utf8_bytes("🦀".as_bytes()),
            CellText::Inline { len: 4, .. }
        ));

        let mut term = GhosttyTerm::new(80, 24).unwrap();
        term.write(b"line0\r\nline1\r\nline2");
        let snap1 = term.snapshot();

        // Modify only row 2 via cursor addressing (1-based row 3, col 1)
        term.write(b"\x1b[3;1Hupdated");
        let snap2 = term.snapshot();

        // Clean rows (0, 1, 5) are reused via Arc::clone with identical generation
        assert!(Arc::ptr_eq(&snap1.grid[0], &snap2.grid[0]));
        assert!(Arc::ptr_eq(&snap1.grid[1], &snap2.grid[1]));
        assert!(Arc::ptr_eq(&snap1.grid[5], &snap2.grid[5]));
        // Dirty row 2 was rebuilt with a fresh generation and updated text
        assert!(!Arc::ptr_eq(&snap1.grid[2], &snap2.grid[2]));
        assert_ne!(snap1.grid[2].generation, snap2.grid[2].generation);
        let row2: String = snap2.grid[2]
            .cells
            .iter()
            .take(7)
            .map(|c| c.text.as_str())
            .collect();
        assert_eq!(row2, "updated");
    }

    /// Records which rows `sync_gpu_rows` streamed and the text each row ended up with.
    #[derive(Default)]
    struct RecordingSink {
        full: bool,
        streamed: Vec<usize>,
        text: Vec<String>,
    }

    impl RecordingSink {
        fn sync(&mut self, term: &mut GhosttyTerm) {
            self.full = false;
            self.streamed.clear();
            term.sync_gpu_rows(false, self);
        }
    }

    impl GpuRowSink for RecordingSink {
        fn begin_frame(&mut self, _cols: usize, rows: usize, _default_bg: Rgb, full: bool) {
            self.full = full;
            self.text.resize(rows, String::new());
        }

        fn begin_row(&mut self, row: usize) {
            self.streamed.push(row);
            self.text[row].clear();
        }

        fn blank_cell(&mut self, row: usize, _col: usize) {
            self.text[row].push(' ');
        }

        fn cell(
            &mut self,
            row: usize,
            _col: usize,
            _fg: Rgb,
            _bg: Option<Rgb>,
            text: DirectCellText<'_>,
            _attrs: u8,
        ) {
            match text {
                DirectCellText::Empty => self.text[row].push(' '),
                DirectCellText::Char(ch) => self.text[row].push(ch),
                DirectCellText::Grapheme(s) => self.text[row].push_str(s),
            }
        }
    }

    fn snapshot_row(snap: &TerminalSnapshot, row: usize) -> String {
        let text: String = snap.grid[row]
            .cells
            .iter()
            .map(|c| if c.text.is_empty() { " " } else { c.text.as_str() })
            .collect();
        text.trim_end().to_string()
    }

    #[test]
    fn snapshot_sees_rows_already_consumed_by_gpu_sync() {
        let mut term = GhosttyTerm::new(80, 24).unwrap();
        let mut gpu = RecordingSink::default();
        term.write(b"line0\r\nline1\r\nline2");
        let before = term.snapshot();
        gpu.sync(&mut term);

        // Two separate GPU frames each consume a different row before the next copy.
        term.write(b"\x1b[1;1Hfirst");
        gpu.sync(&mut term);
        term.write(b"\x1b[3;1Hthird");
        gpu.sync(&mut term);

        let after = term.snapshot();
        assert_eq!(snapshot_row(&after, 0), "first");
        assert_eq!(snapshot_row(&after, 1), "line1");
        assert_eq!(snapshot_row(&after, 2), "third");
        // Still incremental: an untouched row is shared, not rebuilt.
        assert!(Arc::ptr_eq(&before.grid[5], &after.grid[5]));
    }

    #[test]
    fn gpu_sync_sees_rows_already_consumed_by_snapshot() {
        let mut term = GhosttyTerm::new(80, 24).unwrap();
        let mut gpu = RecordingSink::default();
        term.write(b"line0\r\nline1\r\nline2");
        gpu.sync(&mut term);

        term.write(b"\x1b[1;1Hfirst");
        let _ = term.snapshot();
        term.write(b"\x1b[3;1Hthird");
        let _ = term.snapshot();

        gpu.sync(&mut term);
        assert!(!gpu.full);
        assert!(gpu.streamed.contains(&0) && gpu.streamed.contains(&2));
        assert!(!gpu.streamed.contains(&5));
        assert_eq!(gpu.text[0].trim_end(), "first");
        assert_eq!(gpu.text[2].trim_end(), "third");

        // Consumed once: an idle frame streams nothing.
        gpu.sync(&mut term);
        assert!(gpu.streamed.is_empty());
    }

    #[test]
    fn full_redraw_reaches_both_consumers() {
        let mut term = GhosttyTerm::new(80, 24).unwrap();
        let mut gpu = RecordingSink::default();
        term.write(b"primary");
        gpu.sync(&mut term);
        let _ = term.snapshot();

        // Entering the alternate screen dirties everything; the GPU consumes it first.
        term.write(b"\x1b[?1049h\x1b[Halternate");
        gpu.sync(&mut term);
        assert!(gpu.full);
        assert_eq!(snapshot_row(&term.snapshot(), 0), "alternate");

        // Leaving it dirties everything again; the snapshot consumes it first.
        term.write(b"\x1b[?1049l");
        assert_eq!(snapshot_row(&term.snapshot(), 0), "primary");
        gpu.sync(&mut term);
        assert!(gpu.full);
        assert_eq!(gpu.text[0].trim_end(), "primary");
    }

    #[test]
    fn mark_gpu_rows_streams_only_those_rows_and_keeps_snapshot_cached() {
        let mut term = GhosttyTerm::new(80, 24).unwrap();
        let mut gpu = RecordingSink::default();
        term.write(b"line0\r\nline1\r\nline2");
        gpu.sync(&mut term);
        let before = term.snapshot();

        term.mark_gpu_rows([1, 4]);
        gpu.sync(&mut term);
        assert!(!gpu.full);
        assert_eq!(gpu.streamed, [1, 4]);
        assert_eq!(gpu.text[1].trim_end(), "line1");
        assert!(Arc::ptr_eq(&before, &term.snapshot()));
    }

    #[test]
    fn packed_cell_decoder_handles_styles_bce_wide_and_graphemes() {
        let mut term = GhosttyTerm::new(80, 24).unwrap();
        // Styled bold RGB fg + palette bg, BCE RGB erased cells, wide CJK, and combining grapheme
        term.write(b"\x1b[1;38;2;255;128;64;44mHi\x1b[0m ");
        term.write("中".as_bytes());
        term.write("e\u{0301}".as_bytes());
        term.write(b"\x1b[48;2;12;34;56m\x1b[K");

        let snap = term.snapshot();
        let row = &snap.grid[0].cells;
        assert_eq!(row[0].text.as_str(), "H");
        assert!(row[0].bold);
        assert_eq!(row[0].fg, Rgb::new(255, 128, 64));
        assert_eq!(row[0].bg, Some(Rgb::new(0x60, 0xA5, 0xFA))); // ANSI palette 4 blue
        assert_eq!(row[1].text.as_str(), "i");
        assert!(row[1].bold);
        assert_eq!(row[3].text.as_str(), "中");
        assert!(row[3].wide);
        assert!(row[4].spacer);
        assert_eq!(row[5].text.as_str(), "e\u{0301}");
        // Erased BCE cells carry the RGB background with empty text
        assert!(row[6].text.is_empty());
        assert_eq!(row[6].bg, Some(Rgb::new(12, 34, 56)));
    }
}
