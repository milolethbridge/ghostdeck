//! GPU-accelerated terminal canvas rendering directly from `libghostty-vt` snapshots.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use egui::{
    Align2, Color32, Event, FontId, Key, Modifiers, Pos2, Rect, Sense, Stroke, StrokeKind, Ui,
    Vec2,
};

use crate::ssh::SessionHandle;
use crate::ui::cleartype_gl::{ClearTypeFrame, ClearTypeTerminalRenderer, GlyphDrawCmd};
use crate::ui::theme;
use crate::vt::{CursorShape, Rgb, TerminalKey, TerminalMods, TerminalSnapshot};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GridSelection {
    pub start: (usize, usize), // (col, row)
    pub end: (usize, usize),
    pub active: bool,
}

impl GridSelection {
    pub fn normalized(&self) -> ((usize, usize), (usize, usize)) {
        let (sc, sr) = self.start;
        let (ec, er) = self.end;
        if sr < er || (sr == er && sc <= ec) {
            ((sc, sr), (ec, er))
        } else {
            ((ec, er), (sc, sr))
        }
    }

    pub fn contains(&self, col: usize, row: usize) -> bool {
        if !self.active {
            return false;
        }
        let ((sc, sr), (ec, er)) = self.normalized();
        if row < sr || row > er {
            return false;
        }
        if sr == er {
            col >= sc && col <= ec
        } else if row == sr {
            col >= sc
        } else if row == er {
            col <= ec
        } else {
            true
        }
    }
}

#[derive(Default)]
pub struct TerminalViewState {
    pub selection: GridSelection,
    pub dragging: bool,
    pub remote_sent_size: (u16, u16),
    /// Debounced remote SSH PTY resize: (cols, rows, last_changed_time)
    pub pending_remote_resize: Option<(u16, u16, f64)>,
}

fn to_color32(rgb: Rgb) -> Color32 {
    Color32::from_rgb(rgb.r, rgb.g, rgb.b)
}

fn dim_color(c: Color32) -> Color32 {
    Color32::from_rgb(
        ((c.r() as u16 * 65) / 100) as u8,
        ((c.g() as u16 * 65) / 100) as u8,
        ((c.b() as u16 * 65) / 100) as u8,
    )
}

/// Draw a single terminal pane and handle keyboard, scroll, selection, and resize events.
/// Returns `true` if this pane was clicked/focused.
pub fn show_terminal_pane(
    ui: &mut Ui,
    session: &Arc<SessionHandle>,
    view_state: &mut TerminalViewState,
    font_size: f32,
    is_focused: bool,
    modal_open: bool,
    cleartype: Option<&Arc<Mutex<ClearTypeTerminalRenderer>>>,
) -> bool {
    let available = ui.available_size();
    let (rect, response) = ui.allocate_exact_size(available, Sense::click_and_drag());

    let clicked = response.clicked() || response.drag_started();
    let font_size = font_size.round().max(11.0);
    let font_id = FontId::monospace(font_size);
    let bold_font_id = FontId::new(font_size, egui::FontFamily::Name("mono_bold".into()));
    let ppp = ui.ctx().pixels_per_point().max(1.0);
    let snap_px = |v: f32| (v * ppp).round() / ppp;
    let font_size_px = (font_size * ppp).round() as u32;

    // Prefer native Windows GDI ClearType exact integer cell metrics (zero fractional advance jitter)
    let (cell_w, cell_h) = if let Some(ct) = cleartype {
        let m = ct.lock().unwrap().ensure_font_size(font_size_px);
        (m.cell_w as f32 / ppp, m.cell_h as f32 / ppp)
    } else {
        ui.fonts_mut(|f| {
            let w = f.glyph_width(&font_id, 'W').max(6.0);
            let h = snap_px((f.row_height(&font_id).max(13.0) * 1.15).ceil());
            (w, h)
        })
    };

    let pad_x_px = (10.0 * ppp).round() as i32;
    let pad_y_px = (8.0 * ppp).round() as i32;
    let pad_x = pad_x_px as f32 / ppp;
    let pad_y = pad_y_px as f32 / ppp;
    let inner_w = (rect.width() - pad_x * 2.0 - 8.0).max(cell_w * 10.0);
    let inner_h = (rect.height() - pad_y * 2.0).max(cell_h * 4.0);
    let target_cols = (inner_w / cell_w).floor().clamp(10.0, 500.0) as u16;
    let target_rows = (inner_h / cell_h).floor().clamp(4.0, 200.0) as u16;
    let now = ui.ctx().input(|i| i.time);

    // Resize libghostty-vt locally right away (<0.1ms) so the grid continuously fills the pane
    // with zero trailing blank bands, while debouncing remote SSH PTY `window_change` (80ms)
    // so dragging the window edge never floods the remote shell with SIGWINCH redraws.
    let snapshot: Arc<TerminalSnapshot> = {
        let mut term = session.terminal.lock().unwrap();
        term.resize(target_cols, target_rows, cell_w.round() as u32, cell_h.round() as u32);
        term.snapshot()
    };

    if view_state.remote_sent_size == (0, 0) {
        view_state.remote_sent_size = (target_cols, target_rows);
        session.resize(target_cols, target_rows);
    } else if (target_cols, target_rows) != view_state.remote_sent_size {
        match view_state.pending_remote_resize {
            Some((pc, pr, since)) if pc == target_cols && pr == target_rows => {
                if now - since >= 0.08 {
                    view_state.remote_sent_size = (target_cols, target_rows);
                    view_state.pending_remote_resize = None;
                    session.resize(target_cols, target_rows);
                } else {
                    ui.ctx().request_repaint_after(Duration::from_millis(30));
                }
            }
            _ => {
                view_state.pending_remote_resize = Some((target_cols, target_rows, now));
                ui.ctx().request_repaint_after(Duration::from_millis(85));
            }
        }
    } else {
        view_state.pending_remote_resize = None;
    }

    let origin = Pos2::new(snap_px(rect.left()) + pad_x, snap_px(rect.top()) + pad_y);

    // Mouse selection handling
    let pos_to_cell = |pos: Pos2| -> (usize, usize) {
        let col = ((pos.x - origin.x) / cell_w).floor().max(0.0) as usize;
        let row = ((pos.y - origin.y) / cell_h).floor().max(0.0) as usize;
        (
            col.min(snapshot.cols.saturating_sub(1) as usize),
            row.min(snapshot.rows.saturating_sub(1) as usize),
        )
    };

    if response.drag_started_by(egui::PointerButton::Primary) {
        if let Some(pos) = response.interact_pointer_pos() {
            let cell = pos_to_cell(pos);
            view_state.selection = GridSelection {
                start: cell,
                end: cell,
                active: true,
            };
            view_state.dragging = true;
        }
    } else if response.dragged_by(egui::PointerButton::Primary) && view_state.dragging {
        if let Some(pos) = response.interact_pointer_pos() {
            view_state.selection.end = pos_to_cell(pos);
        }
    } else if response.drag_stopped() {
        view_state.dragging = false;
    } else if response.clicked_by(egui::PointerButton::Primary) {
        view_state.selection.active = false;
    }

    // Right-click paste (classic terminal UX) or copy if text is selected
    if response.secondary_clicked() {
        if view_state.selection.active {
            let copied = extract_selection_text(&snapshot, view_state.selection);
            if !copied.is_empty() {
                set_clipboard_text(&copied);
                view_state.selection.active = false;
            }
        } else if let Some(clip) = get_clipboard_text() {
            let encoded = {
                let mut term = session.terminal.lock().unwrap();
                term.scroll_to_bottom();
                term.encode_paste(&clip)
            };
            session.send_input(encoded);
        }
    }

    // Mouse wheel scrollback
    if response.hovered() {
        let scroll_y = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll_y.abs() > 1.0 {
            let delta_lines = -(scroll_y / 18.0).round() as isize;
            if delta_lines != 0 {
                if let Ok(mut term) = session.terminal.lock() {
                    term.scroll_delta(delta_lines);
                }
            }
        }
    }

    // Keyboard input when focused and no modal is intercepting
    if is_focused && !modal_open {
        let events = ui.input(|i| i.events.clone());
        let mut to_send: Vec<u8> = Vec::new();
        let mut handled_copy = false;
        let mut handled_paste = false;

        for ev in &events {
            match ev {
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    // App-level shortcuts handled by GhostDeckApp
                    if modifiers.ctrl && !modifiers.alt {
                        if *key == Key::K && !modifiers.shift {
                            continue;
                        }
                        if *key == Key::B && !modifiers.shift {
                            continue;
                        }
                        if matches!(*key, Key::Num0 | Key::Plus | Key::Equals | Key::Minus) {
                            continue;
                        }
                        if modifiers.shift && *key == Key::C {
                            handled_copy = true;
                            continue;
                        }
                        if modifiers.shift && *key == Key::V {
                            handled_paste = true;
                            continue;
                        }
                        if modifiers.shift && (*key == Key::D || *key == Key::E) {
                            continue;
                        }
                    }

                    // Shift+PageUp / Shift+PageDown for scrollback
                    if modifiers.shift && *key == Key::PageUp {
                        if let Ok(mut term) = session.terminal.lock() {
                            term.scroll_delta(-(snapshot.rows as isize / 2));
                        }
                        continue;
                    }
                    if modifiers.shift && *key == Key::PageDown {
                        if let Ok(mut term) = session.terminal.lock() {
                            term.scroll_delta(snapshot.rows as isize / 2);
                        }
                        continue;
                    }

                    // Let Event::Text handle normal unmodified/shift printable characters
                    let is_special = matches!(
                        key,
                        Key::Enter
                            | Key::Backspace
                            | Key::Tab
                            | Key::Escape
                            | Key::Delete
                            | Key::Insert
                            | Key::Home
                            | Key::End
                            | Key::PageUp
                            | Key::PageDown
                            | Key::ArrowUp
                            | Key::ArrowDown
                            | Key::ArrowLeft
                            | Key::ArrowRight
                            | Key::F1
                            | Key::F2
                            | Key::F3
                            | Key::F4
                            | Key::F5
                            | Key::F6
                            | Key::F7
                            | Key::F8
                            | Key::F9
                            | Key::F10
                            | Key::F11
                            | Key::F12
                    );

                    if is_special || modifiers.ctrl || modifiers.alt {
                        if let Some(tkey) = map_egui_key(*key) {
                            let tmods = map_egui_mods(*modifiers);
                            let encoded = {
                                let mut term = session.terminal.lock().unwrap();
                                term.scroll_to_bottom();
                                term.encode_key(tkey, tmods, None)
                            };
                            to_send.extend_from_slice(&encoded);
                        }
                    }
                }
                Event::Text(text) => {
                    if !text.is_empty() {
                        if let Ok(mut term) = session.terminal.lock() {
                            term.scroll_to_bottom();
                        }
                        to_send.extend_from_slice(text.as_bytes());
                    }
                }
                Event::Paste(text) => {
                    let encoded = {
                        let mut term = session.terminal.lock().unwrap();
                        term.scroll_to_bottom();
                        term.encode_paste(text)
                    };
                    to_send.extend_from_slice(&encoded);
                }
                _ => {}
            }
        }

        if handled_copy && view_state.selection.active {
            let copied = extract_selection_text(&snapshot, view_state.selection);
            if !copied.is_empty() {
                set_clipboard_text(&copied);
            }
        }
        if handled_paste {
            if let Some(clip) = get_clipboard_text() {
                let encoded = {
                    let mut term = session.terminal.lock().unwrap();
                    term.scroll_to_bottom();
                    term.encode_paste(&clip)
                };
                to_send.extend_from_slice(&encoded);
            }
        }

        if !to_send.is_empty() {
            view_state.selection.active = false;
            session.send_input(to_send);
        }
    }

    // Paint terminal grid on GPU
    let painter = ui.painter_at(rect);
    let default_bg = to_color32(snapshot.default_bg);
    painter.rect_filled(rect, 0.0, default_bg);

    let block_cursor_cell = if is_focused
        && snapshot.cursor.visible
        && snapshot.cursor.in_viewport
        && matches!(snapshot.cursor.shape, CursorShape::Block)
    {
        Some((snapshot.cursor.x as usize, snapshot.cursor.y as usize))
    } else {
        None
    };

    // Draw solid block cursor behind ClearType text so the character under the cursor stays sharp
    if let Some((cx_col, cy_row)) = block_cursor_cell {
        let cx = origin.x + cx_col as f32 * cell_w;
        let cy = origin.y + cy_row as f32 * cell_h;
        let cur_col = to_color32(snapshot.cursor.color);
        painter.rect_filled(
            Rect::from_min_size(Pos2::new(cx, cy), Vec2::new(cell_w, cell_h)),
            0.0,
            cur_col,
        );
    }

    let mut ct_glyphs: Vec<GlyphDrawCmd> = if cleartype.is_some() {
        Vec::with_capacity(2048)
    } else {
        Vec::new()
    };

    for (row_idx, row) in snapshot.grid.iter().enumerate() {
        let y = origin.y + row_idx as f32 * cell_h;
        let mut col_idx = 0usize;
        while col_idx < row.cells.len() {
            let cell = &row.cells[col_idx];
            if cell.spacer {
                col_idx += 1;
                continue;
            }

            let selected = view_state.selection.contains(col_idx, row_idx);
            let mut fg = to_color32(cell.fg);
            let mut bg = cell.bg.map(to_color32);

            if cell.inverse {
                let old_fg = fg;
                fg = bg.unwrap_or(default_bg);
                bg = Some(old_fg);
            }
            if selected {
                bg = Some(theme::ACCENT_SOFT);
                fg = theme::TEXT_PRIMARY;
            }
            if cell.faint {
                fg = dim_color(fg);
            }

            if cleartype.is_some() {
                let span_cols: u8 = if cell.wide { 2 } else { 1 };
                let x = origin.x + col_idx as f32 * cell_w;
                let w = span_cols as f32 * cell_w;

                if let Some(bg_col) = bg {
                    if block_cursor_cell != Some((col_idx, row_idx)) {
                        painter.rect_filled(
                            Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, cell_h)),
                            0.0,
                            bg_col,
                        );
                    }
                }

                if !cell.text.is_empty() && cell.text != " " {
                    let glyph_fg = if block_cursor_cell == Some((col_idx, row_idx)) {
                        default_bg
                    } else {
                        fg
                    };
                    ct_glyphs.push(GlyphDrawCmd {
                        col: col_idx as u16,
                        row: row_idx as u16,
                        span_cols,
                        text: cell.text.clone(),
                        bold: cell.bold,
                        fg: [
                            glyph_fg.r() as f32 / 255.0,
                            glyph_fg.g() as f32 / 255.0,
                            glyph_fg.b() as f32 / 255.0,
                        ],
                    });
                }

                if cell.underline {
                    let uy = y + cell_h - 2.0;
                    painter.line_segment(
                        [Pos2::new(x, uy), Pos2::new(x + w, uy)],
                        Stroke::new(1.0, fg),
                    );
                }
                if cell.strikethrough {
                    let sy = y + cell_h * 0.52;
                    painter.line_segment(
                        [Pos2::new(x, sy), Pos2::new(x + w, sy)],
                        Stroke::new(1.0, fg),
                    );
                }
                col_idx += 1;
                continue;
            }

            // Fallback egui::Painter batched text path (non-Windows / software GL)
            let start_col = col_idx;
            let mut run_text = String::new();
            let mut span_cols = 0usize;

            if cell.wide {
                run_text.push_str(&cell.text);
                span_cols = 2;
                col_idx += 1;
            } else {
                while col_idx < row.cells.len() {
                    let c = &row.cells[col_idx];
                    if c.spacer || c.wide {
                        break;
                    }
                    let c_sel = view_state.selection.contains(col_idx, row_idx);
                    let mut c_fg = to_color32(c.fg);
                    let mut c_bg = c.bg.map(to_color32);
                    if c.inverse {
                        let tmp = c_fg;
                        c_fg = c_bg.unwrap_or(default_bg);
                        c_bg = Some(tmp);
                    }
                    if c_sel {
                        c_bg = Some(theme::ACCENT_SOFT);
                        c_fg = theme::TEXT_PRIMARY;
                    }
                    if c.faint {
                        c_fg = dim_color(c_fg);
                    }
                    if c_fg != fg
                        || c_bg != bg
                        || c.underline != cell.underline
                        || c.strikethrough != cell.strikethrough
                        || c.bold != cell.bold
                    {
                        break;
                    }
                    if c.text.is_empty() {
                        run_text.push(' ');
                    } else {
                        run_text.push_str(&c.text);
                    }
                    span_cols += 1;
                    col_idx += 1;
                }
            }

            let x = origin.x + start_col as f32 * cell_w;
            let run_w = span_cols as f32 * cell_w;

            if let Some(bg_col) = bg {
                painter.rect_filled(
                    Rect::from_min_size(Pos2::new(x, y), Vec2::new(run_w, cell_h)),
                    0.0,
                    bg_col,
                );
            }

            if run_text.bytes().any(|b| b != b' ') {
                let draw_font = if cell.bold {
                    bold_font_id.clone()
                } else {
                    font_id.clone()
                };
                painter.text(
                    Pos2::new(snap_px(x), snap_px(y + 1.0)),
                    Align2::LEFT_TOP,
                    &run_text,
                    draw_font,
                    fg,
                );
            }

            if cell.underline {
                let uy = y + cell_h - 2.0;
                painter.line_segment(
                    [Pos2::new(x, uy), Pos2::new(x + run_w, uy)],
                    Stroke::new(1.0, fg),
                );
            }
            if cell.strikethrough {
                let sy = y + cell_h * 0.52;
                painter.line_segment(
                    [Pos2::new(x, sy), Pos2::new(x + run_w, sy)],
                    Stroke::new(1.0, fg),
                );
            }
        }
    }

    // Native Windows ClearType RGB subpixel OpenGL dual-source blend text pass
    if let Some(ct) = cleartype {
        if !ct_glyphs.is_empty() {
            let ct_arc = Arc::clone(ct);
            let frame = ClearTypeFrame {
                font_size_px,
                pad_x_px,
                pad_y_px,
                glyphs: ct_glyphs,
            };
            let cb = egui::PaintCallback {
                rect,
                callback: Arc::new(eframe::egui_glow::CallbackFn::new(move |info, gl_painter| {
                    let vp = info.viewport_in_pixels();
                    if let Ok(mut renderer) = ct_arc.lock() {
                        renderer.paint(gl_painter.gl(), vp.width_px, vp.height_px, &frame);
                    }
                })),
            };
            painter.add(cb);
        }
    }

    // Draw non-block cursors (Bar / Underline / Hollow / unfocused) on top of text
    if snapshot.cursor.visible && snapshot.cursor.in_viewport {
        let cx = origin.x + snapshot.cursor.x as f32 * cell_w;
        let cy = origin.y + snapshot.cursor.y as f32 * cell_h;
        let cur_col = to_color32(snapshot.cursor.color);
        let cur_rect = Rect::from_min_size(Pos2::new(cx, cy), Vec2::new(cell_w, cell_h));

        if !is_focused {
            painter.rect_stroke(
                cur_rect,
                1.0,
                Stroke::new(1.0, cur_col.gamma_multiply(0.55)),
                StrokeKind::Inside,
            );
        } else {
            match snapshot.cursor.shape {
                CursorShape::Bar => {
                    painter.rect_filled(
                        Rect::from_min_size(Pos2::new(cx, cy + 1.0), Vec2::new(2.0, cell_h - 2.0)),
                        1.0,
                        cur_col,
                    );
                }
                CursorShape::Underline => {
                    painter.rect_filled(
                        Rect::from_min_size(
                            Pos2::new(cx, cy + cell_h - 2.5),
                            Vec2::new(cell_w, 2.0),
                        ),
                        0.0,
                        cur_col,
                    );
                }
                CursorShape::BlockHollow => {
                    painter.rect_stroke(cur_rect, 1.0, Stroke::new(1.2, cur_col), StrokeKind::Inside);
                }
                CursorShape::Block => {
                    // Already painted behind text above (or fallback overlay if ClearType inactive)
                    if cleartype.is_none() {
                        painter.rect_filled(cur_rect, 1.0, cur_col.gamma_multiply(0.35));
                    }
                }
            }
        }
    }

    // Subtle scrollback indicator bar on the right edge
    if snapshot.scrollbar.total > snapshot.scrollbar.len && snapshot.scrollbar.len > 0 {
        let track_h = rect.height() - 12.0;
        let frac_h = (snapshot.scrollbar.len as f32 / snapshot.scrollbar.total as f32).clamp(0.05, 1.0);
        let thumb_h = (track_h * frac_h).max(18.0);
        let max_offset = snapshot.scrollbar.total.saturating_sub(snapshot.scrollbar.len).max(1);
        let frac_y = snapshot.scrollbar.offset as f32 / max_offset as f32;
        let thumb_y = rect.top() + 6.0 + frac_y * (track_h - thumb_h);
        painter.rect_filled(
            Rect::from_min_size(Pos2::new(rect.right() - 6.0, thumb_y), Vec2::new(3.5, thumb_h)),
            2.0,
            theme::BORDER_STRONG,
        );
    }

    clicked
}

fn extract_selection_text(snapshot: &TerminalSnapshot, sel: GridSelection) -> String {
    let ((sc, sr), (ec, er)) = sel.normalized();
    let mut lines = Vec::new();
    for r in sr..=er.min(snapshot.grid.len().saturating_sub(1)) {
        let row = &snapshot.grid[r];
        let c_start = if r == sr { sc } else { 0 };
        let c_end = if r == er {
            ec.min(row.cells.len().saturating_sub(1))
        } else {
            row.cells.len().saturating_sub(1)
        };
        let mut line = String::new();
        for c in c_start..=c_end {
            let cell = &row.cells[c];
            if cell.spacer {
                continue;
            }
            if cell.text.is_empty() {
                line.push(' ');
            } else {
                line.push_str(&cell.text);
            }
        }
        lines.push(line.trim_end().to_string());
    }
    lines.join("\n")
}

fn set_clipboard_text(text: &str) {
    if let Ok(mut cb) = arboard::Clipboard::new() {
        let _ = cb.set_text(text.to_string());
    }
}

fn get_clipboard_text() -> Option<String> {
    arboard::Clipboard::new().ok().and_then(|mut cb| cb.get_text().ok())
}

fn map_egui_mods(m: Modifiers) -> TerminalMods {
    TerminalMods {
        shift: m.shift,
        ctrl: m.ctrl,
        alt: m.alt,
        super_key: m.mac_cmd || m.command && !m.ctrl,
    }
}

fn map_egui_key(key: Key) -> Option<TerminalKey> {
    Some(match key {
        Key::Enter => TerminalKey::Enter,
        Key::Backspace => TerminalKey::Backspace,
        Key::Tab => TerminalKey::Tab,
        Key::Escape => TerminalKey::Escape,
        Key::Delete => TerminalKey::Delete,
        Key::Insert => TerminalKey::Insert,
        Key::Home => TerminalKey::Home,
        Key::End => TerminalKey::End,
        Key::PageUp => TerminalKey::PageUp,
        Key::PageDown => TerminalKey::PageDown,
        Key::ArrowUp => TerminalKey::ArrowUp,
        Key::ArrowDown => TerminalKey::ArrowDown,
        Key::ArrowLeft => TerminalKey::ArrowLeft,
        Key::ArrowRight => TerminalKey::ArrowRight,
        Key::Space => TerminalKey::Space,
        Key::F1 => TerminalKey::F(1),
        Key::F2 => TerminalKey::F(2),
        Key::F3 => TerminalKey::F(3),
        Key::F4 => TerminalKey::F(4),
        Key::F5 => TerminalKey::F(5),
        Key::F6 => TerminalKey::F(6),
        Key::F7 => TerminalKey::F(7),
        Key::F8 => TerminalKey::F(8),
        Key::F9 => TerminalKey::F(9),
        Key::F10 => TerminalKey::F(10),
        Key::F11 => TerminalKey::F(11),
        Key::F12 => TerminalKey::F(12),
        Key::A => TerminalKey::Char('a'),
        Key::B => TerminalKey::Char('b'),
        Key::C => TerminalKey::Char('c'),
        Key::D => TerminalKey::Char('d'),
        Key::E => TerminalKey::Char('e'),
        Key::F => TerminalKey::Char('f'),
        Key::G => TerminalKey::Char('g'),
        Key::H => TerminalKey::Char('h'),
        Key::I => TerminalKey::Char('i'),
        Key::J => TerminalKey::Char('j'),
        Key::K => TerminalKey::Char('k'),
        Key::L => TerminalKey::Char('l'),
        Key::M => TerminalKey::Char('m'),
        Key::N => TerminalKey::Char('n'),
        Key::O => TerminalKey::Char('o'),
        Key::P => TerminalKey::Char('p'),
        Key::Q => TerminalKey::Char('q'),
        Key::R => TerminalKey::Char('r'),
        Key::S => TerminalKey::Char('s'),
        Key::T => TerminalKey::Char('t'),
        Key::U => TerminalKey::Char('u'),
        Key::V => TerminalKey::Char('v'),
        Key::W => TerminalKey::Char('w'),
        Key::X => TerminalKey::Char('x'),
        Key::Y => TerminalKey::Char('y'),
        Key::Z => TerminalKey::Char('z'),
        Key::Num0 => TerminalKey::Char('0'),
        Key::Num1 => TerminalKey::Char('1'),
        Key::Num2 => TerminalKey::Char('2'),
        Key::Num3 => TerminalKey::Char('3'),
        Key::Num4 => TerminalKey::Char('4'),
        Key::Num5 => TerminalKey::Char('5'),
        Key::Num6 => TerminalKey::Char('6'),
        Key::Num7 => TerminalKey::Char('7'),
        Key::Num8 => TerminalKey::Char('8'),
        Key::Num9 => TerminalKey::Char('9'),
        Key::OpenBracket => TerminalKey::Char('['),
        Key::CloseBracket => TerminalKey::Char(']'),
        Key::Backslash => TerminalKey::Char('\\'),
        Key::Minus => TerminalKey::Char('-'),
        Key::Equals => TerminalKey::Char('='),
        Key::Slash => TerminalKey::Char('/'),
        _ => return None,
    })
}
