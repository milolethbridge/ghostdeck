//! Safe, ergonomic Rust wrapper around `libghostty-vt`.

use std::ffi::{c_char, c_int, c_void};
use std::mem::size_of;
use std::ptr;
use std::sync::Arc;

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

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct CellSnapshot {
    pub text: String,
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

#[derive(Clone, Debug)]
pub struct RowSnapshot {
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
    pub grid: Vec<RowSnapshot>,
}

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
    cached_snapshot: Option<Arc<TerminalSnapshot>>,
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

        // GhostDeck Obsidian Dark theme colors
        let default_bg = Rgb::new(0x0B, 0x0D, 0x11);
        let default_fg = Rgb::new(0xE2, 0xE6, 0xF0);
        let default_cursor = Rgb::new(0x7C, 0x9C, 0xFF);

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

            // 16 MiB scrollback per terminal
            let max_scrollback: usize = 16 * 1024 * 1024;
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

            // Start from Ghostty's default 256-color palette and refine ANSI 0..15 for high contrast
            let mut palette = [GhosttyColorRgb::default(); 256];
            ghostty_color_palette_default(palette.as_mut_ptr());
            let base16: [(u8, u8, u8); 16] = [
                (0x18, 0x1B, 0x24), // 0 black
                (0xF8, 0x71, 0x71), // 1 red
                (0x4A, 0xDE, 0x80), // 2 green
                (0xFB, 0xBF, 0x24), // 3 yellow
                (0x60, 0xA5, 0xFA), // 4 blue
                (0xC0, 0x84, 0xFC), // 5 magenta
                (0x22, 0xD3, 0xEE), // 6 cyan
                (0xCB, 0xD5, 0xE1), // 7 white
                (0x52, 0x5B, 0x70), // 8 bright black
                (0xFC, 0xA5, 0xA5), // 9 bright red
                (0x86, 0xEF, 0xAC), // 10 bright green
                (0xFD, 0xE0, 0x47), // 11 bright yellow
                (0x93, 0xC5, 0xFD), // 12 bright blue
                (0xD8, 0xB4, 0xFE), // 13 bright magenta
                (0x67, 0xE8, 0xF9), // 14 bright cyan
                (0xF8, 0xFA, 0xFC), // 15 bright white
            ];
            for (i, (r, g, b)) in base16.into_iter().enumerate() {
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
            cached_snapshot: None,
        })
    }

    pub fn cols(&self) -> u16 {
        self.cols
    }

    pub fn rows(&self) -> u16 {
        self.rows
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

    /// Return a fresh or cached snapshot of the rendered terminal viewport (O(1) Arc clone when clean).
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

    fn build_snapshot(&mut self) -> TerminalSnapshot {
        unsafe {
            let _ = ghostty_render_state_update(self.render_state, self.terminal);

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

            let mut grid = Vec::with_capacity(rows as usize);
            if ghostty_render_state_get(
                self.render_state,
                GHOSTTY_RENDER_STATE_DATA_ROW_ITERATOR,
                &mut self.row_iter as *mut _ as *mut c_void,
            ) == GHOSTTY_SUCCESS
            {
                let mut utf8_buf = [0u8; 64];
                while ghostty_render_state_row_iterator_next(self.row_iter) {
                    let mut row_cells_vec = Vec::with_capacity(cols as usize);
                    if ghostty_render_state_row_get(
                        self.row_iter,
                        GHOSTTY_RENDER_STATE_ROW_DATA_CELLS,
                        &mut self.row_cells as *mut _ as *mut c_void,
                    ) == GHOSTTY_SUCCESS
                    {
                        while ghostty_render_state_row_cells_next(self.row_cells) {
                            let mut raw_cell: GhosttyCell = 0;
                            let _ = ghostty_render_state_row_cells_get(
                                self.row_cells,
                                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_RAW,
                                &mut raw_cell as *mut _ as *mut c_void,
                            );

                            let mut wide_kind: c_int = GHOSTTY_CELL_WIDE_NARROW;
                            let _ = ghostty_cell_get(
                                raw_cell,
                                GHOSTTY_CELL_DATA_WIDE,
                                &mut wide_kind as *mut _ as *mut c_void,
                            );
                            let spacer = wide_kind == GHOSTTY_CELL_WIDE_SPACER_TAIL
                                || wide_kind == GHOSTTY_CELL_WIDE_SPACER_HEAD;
                            let wide = wide_kind == GHOSTTY_CELL_WIDE_WIDE;

                            let mut style = GhosttyStyle::default();
                            let _ = ghostty_render_state_row_cells_get(
                                self.row_cells,
                                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_STYLE,
                                &mut style as *mut _ as *mut c_void,
                            );

                            let mut fg_raw = GhosttyColorRgb::default();
                            let fg = if ghostty_render_state_row_cells_get(
                                self.row_cells,
                                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_FG_COLOR,
                                &mut fg_raw as *mut _ as *mut c_void,
                            ) == GHOSTTY_SUCCESS
                            {
                                Rgb::from(fg_raw)
                            } else {
                                default_fg
                            };

                            let mut bg_raw = GhosttyColorRgb::default();
                            let bg = if ghostty_render_state_row_cells_get(
                                self.row_cells,
                                GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_BG_COLOR,
                                &mut bg_raw as *mut _ as *mut c_void,
                            ) == GHOSTTY_SUCCESS
                            {
                                Some(Rgb::from(bg_raw))
                            } else {
                                None
                            };

                            let mut buf = GhosttyBuffer {
                                ptr: utf8_buf.as_mut_ptr(),
                                cap: utf8_buf.len(),
                                len: 0,
                            };
                            let text = if !spacer {
                                let res = ghostty_render_state_row_cells_get(
                                    self.row_cells,
                                    GHOSTTY_RENDER_STATE_ROW_CELLS_DATA_GRAPHEMES_UTF8,
                                    &mut buf as *mut _ as *mut c_void,
                                );
                                if res == GHOSTTY_SUCCESS && buf.len > 0 {
                                    String::from_utf8_lossy(&utf8_buf[..buf.len]).into_owned()
                                } else {
                                    String::new()
                                }
                            } else {
                                String::new()
                            };

                            let flags = style.flags;
                            let underline = ((flags & GHOSTTY_STYLE_UNDERLINE_MASK)
                                >> GHOSTTY_STYLE_UNDERLINE_SHIFT)
                                != 0;

                            row_cells_vec.push(CellSnapshot {
                                text,
                                fg,
                                bg,
                                bold: (flags & GHOSTTY_STYLE_FLAG_BOLD) != 0,
                                italic: (flags & GHOSTTY_STYLE_FLAG_ITALIC) != 0,
                                faint: (flags & GHOSTTY_STYLE_FLAG_FAINT) != 0,
                                underline,
                                strikethrough: (flags & GHOSTTY_STYLE_FLAG_STRIKETHROUGH) != 0,
                                inverse: (flags & GHOSTTY_STYLE_FLAG_INVERSE) != 0,
                                wide,
                                spacer,
                            });
                        }
                    }
                    grid.push(RowSnapshot {
                        cells: row_cells_vec,
                    });
                }
            }

            let _ = ghostty_render_state_clean(self.render_state);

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
}
