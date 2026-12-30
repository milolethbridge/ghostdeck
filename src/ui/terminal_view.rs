//! GPU-accelerated terminal canvas rendering directly from `libghostty-vt` snapshots.

use std::sync::Arc;
use std::time::Duration;

use egui::{
    Align2, Color32, Event, FontId, Key, Modifiers, Pos2, Rect, Sense, Stroke, StrokeKind, Ui,
    Vec2,
};

use crate::ssh::SessionHandle;
use crate::ui::terminal_gpu::{
    SharedGlyphAtlas, SharedPaneStaging, TerminalPaintCallback, sync_term_direct_to_gpu,
};
use crate::ui::theme;
use crate::vt::{CursorShape, RenderFrameMeta, Rgb, TerminalKey, TerminalMods, TerminalSnapshot};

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

    pub fn row_range(&self, row: usize, cols: usize) -> Option<(usize, usize)> {
        if !self.active || cols == 0 {
            return None;
        }
        let ((sc, sr), (ec, er)) = self.normalized();
        if row < sr || row > er {
            return None;
        }
        if sr == er {
            Some((sc, ec))
        } else if row == sr {
            Some((sc, cols - 1))
        } else if row == er {
            Some((0, ec))
        } else {
            Some((0, cols - 1))
        }
    }

    /// Rows whose highlighted columns differ between `prev` and `self`.
    pub fn rows_changed_from(
        self,
        prev: Self,
        cols: usize,
        rows: usize,
    ) -> impl Iterator<Item = usize> {
        (0..rows).filter(move |&row| self.row_range(row, cols) != prev.row_range(row, cols))
    }
}

#[derive(Default)]
pub struct TerminalViewState {
    pub selection: GridSelection,
    pub dragging: bool,
    pub remote_sent_size: (u16, u16),
    /// Debounced remote SSH PTY resize: (cols, rows, last_changed_time)
    pub pending_remote_resize: Option<(u16, u16, f64)>,
    /// Zero-clone shared GPU cell staging buffer for single-draw-call DX12 rendering.
    pub staging: SharedPaneStaging,
}

fn to_color32(rgb: Rgb) -> Color32 {
    Color32::from_rgb(rgb.r, rgb.g, rgb.b)
}

/// Draw a single terminal pane and handle keyboard, scroll, selection, and resize events.
/// Returns `true` if this pane was clicked/focused.
#[allow(clippy::too_many_arguments)]
pub fn show_terminal_pane(
    ui: &mut Ui,
    session: &Arc<SessionHandle>,
    view_state: &mut TerminalViewState,
    glyph_atlas: &SharedGlyphAtlas,
    font_size: f32,
    is_focused: bool,
    modal_open: bool,
) -> bool {
    let available = ui.available_size();
    let (rect, response) = ui.allocate_exact_size(available, Sense::click_and_drag());

    let clicked = response.clicked() || response.drag_started();
    let font_size = font_size.round().max(11.0);
    let font_id = FontId::monospace(font_size);
    let bold_font_id = FontId::new(font_size, egui::FontFamily::Name("mono_bold".into()));
    let ppp = ui.ctx().pixels_per_point().max(1.0);
    let snap_px = |v: f32| (v * ppp).round() / ppp;

    let (cell_w, cell_h) = ui.fonts_mut(|f| {
        let w = snap_px(f.glyph_width(&font_id, 'W').max(6.0));
        let h = snap_px((f.row_height(&font_id).max(13.0) * 1.15).ceil());
        (w, h)
    });

    let pad_x_px = (10.0 * ppp).round() as i32;
    let pad_y_px = (8.0 * ppp).round() as i32;
    let pad_x = pad_x_px as f32 / ppp;
    let pad_y = pad_y_px as f32 / ppp;
    let inner_w = (rect.width() - pad_x * 2.0 - 8.0).max(cell_w * 10.0);
    let inner_h = (rect.height() - pad_y * 2.0).max(cell_h * 4.0);
    let target_cols = (inner_w / cell_w).floor().clamp(10.0, 500.0) as u16;
    let target_rows = (inner_h / cell_h).floor().clamp(4.0, 200.0) as u16;
    let now = ui.ctx().input(|i| i.time);

    let font_size_px = font_size * ppp;
    let cell_w_px = (cell_w * ppp).round().max(1.0);
    let cell_h_px = (cell_h * ppp).round().max(1.0);

    // Resize libghostty-vt locally right away (<0.1ms) and stream dirty rows directly into
    // the GPU staging buffer in ONE pass (zero CellSnapshot, zero CellText, zero .to_vec() clones!).
    // Note: if mouse selection changes below on this frame, we sync selection cleanly right before painting.
    let origin = Pos2::new(snap_px(rect.left()) + pad_x, snap_px(rect.top()) + pad_y);

    // Mouse selection handling (uses target_cols/target_rows which match post-resize grid)
    let pos_to_cell = |pos: Pos2| -> (usize, usize) {
        let col = ((pos.x - origin.x) / cell_w).floor().max(0.0) as usize;
        let row = ((pos.y - origin.y) / cell_h).floor().max(0.0) as usize;
        (
            col.min(target_cols.saturating_sub(1) as usize),
            row.min(target_rows.saturating_sub(1) as usize),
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
            let snap = session.terminal.lock().unwrap().snapshot();
            let copied = extract_selection_text(&snap, view_state.selection);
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

    // Keyboard input when focused and no modal or text input widget is intercepting
    if is_focused && !modal_open && !ui.ctx().egui_wants_keyboard_input() {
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
                            term.scroll_delta(-(target_rows as isize / 2));
                        }
                        continue;
                    }
                    if modifiers.shift && *key == Key::PageDown {
                        if let Ok(mut term) = session.terminal.lock() {
                            term.scroll_delta(target_rows as isize / 2);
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
                Event::Copy => {
                    // egui-winit translates Ctrl+C into Event::Copy without emitting Event::Key.
                    // Forward as terminal Ctrl+C (SIGINT / \x03); Ctrl+Shift+C handles clipboard copy.
                    let encoded = {
                        let mut term = session.terminal.lock().unwrap();
                        term.scroll_to_bottom();
                        term.encode_key(
                            TerminalKey::Char('c'),
                            TerminalMods {
                                ctrl: true,
                                ..Default::default()
                            },
                            None,
                        )
                    };
                    to_send.extend_from_slice(&encoded);
                }
                Event::Cut => {
                    // egui-winit translates Ctrl+X into Event::Cut without emitting Event::Key.
                    // Forward as terminal Ctrl+X (\x18) for nano, vim, emacs, readline, etc.
                    let encoded = {
                        let mut term = session.terminal.lock().unwrap();
                        term.scroll_to_bottom();
                        term.encode_key(
                            TerminalKey::Char('x'),
                            TerminalMods {
                                ctrl: true,
                                ..Default::default()
                            },
                            None,
                        )
                    };
                    to_send.extend_from_slice(&encoded);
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
            let snap = session.terminal.lock().unwrap().snapshot();
            let copied = extract_selection_text(&snap, view_state.selection);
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

    // Single-pass direct VT → GPU cell sync (after input & selection updates so zero extra passes!)
    let meta: RenderFrameMeta = {
        let mut term = session.terminal.lock().unwrap();
        term.resize(
            target_cols,
            target_rows,
            cell_w.round() as u32,
            cell_h.round() as u32,
        );
        let mut staging = view_state.staging.0.lock().unwrap();
        let mut atlas = glyph_atlas.0.lock().unwrap();
        sync_term_direct_to_gpu(
            &mut term,
            &mut staging,
            &mut atlas,
            view_state.selection,
            font_size_px,
            cell_h_px,
        )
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

    // Paint terminal grid in 1 instanced DX12 GPU draw call (blank cells culled, zero clones!)
    let painter = ui.painter_at(rect);
    let default_bg = to_color32(meta.default_bg);
    painter.rect_filled(rect, 0.0, default_bg);

    let rect_w_px = ((rect.right() * ppp).round() - (rect.left() * ppp).round()).max(1.0);
    let rect_h_px = ((rect.bottom() * ppp).round() - (rect.top() * ppp).round()).max(1.0);

    painter.add(eframe::egui_wgpu::Callback::new_paint_callback(
        rect,
        TerminalPaintCallback {
            session_id: session.id,
            pad_x_px: pad_x_px as f32,
            pad_y_px: pad_y_px as f32,
            cell_w_px,
            cell_h_px,
            default_bg,
            rect_w_px,
            rect_h_px,
            atlas: glyph_atlas.clone(),
            staging: view_state.staging.clone(),
        },
    ));

    // Rare fallback overlay (color emojis, CJK, multi-codepoint graphemes not in JetBrains Mono)
    if let Ok(staging) = view_state.staging.0.lock() {
        for row_fbs in &staging.row_fallbacks {
            for fb in row_fbs {
                let x = origin.x + fb.col as f32 * cell_w;
                let y = origin.y + fb.row as f32 * cell_h;
                let draw_font = if fb.bold {
                    bold_font_id.clone()
                } else {
                    font_id.clone()
                };
                painter.text(
                    Pos2::new(snap_px(x), snap_px(y + 1.0)),
                    Align2::LEFT_TOP,
                    &fb.text,
                    draw_font,
                    fb.fg,
                );
            }
        }
    }

    // Draw terminal cursor on top of text
    if meta.cursor.visible && meta.cursor.in_viewport {
        let cx = origin.x + meta.cursor.x as f32 * cell_w;
        let cy = origin.y + meta.cursor.y as f32 * cell_h;
        let cur_col = to_color32(meta.cursor.color);
        let cur_rect = Rect::from_min_size(Pos2::new(cx, cy), Vec2::new(cell_w, cell_h));

        if !is_focused {
            painter.rect_stroke(
                cur_rect,
                1.0,
                Stroke::new(1.0, cur_col.gamma_multiply(0.55)),
                StrokeKind::Inside,
            );
        } else {
            match meta.cursor.shape {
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
                    painter.rect_filled(cur_rect, 0.0, cur_col.gamma_multiply(0.45));
                }
            }
        }
    }

    // Subtle scrollback indicator bar on the right edge
    if meta.scrollbar.total > meta.scrollbar.len && meta.scrollbar.len > 0 {
        let track_h = rect.height() - 12.0;
        let frac_h = (meta.scrollbar.len as f32 / meta.scrollbar.total as f32).clamp(0.05, 1.0);
        let thumb_h = (track_h * frac_h).max(18.0);
        let max_offset = meta.scrollbar.total.saturating_sub(meta.scrollbar.len).max(1);
        let frac_y = meta.scrollbar.offset as f32 / max_offset as f32;
        let thumb_y = rect.top() + 6.0 + frac_y * (track_h - thumb_h);
        painter.rect_filled(
            Rect::from_min_size(Pos2::new(rect.right() - 6.0, thumb_y), Vec2::new(3.5, thumb_h)),
            2.0,
            theme::border_strong(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::terminal_gpu::{GlyphAtlasCpu, PaneGpuStaging};
    use crate::vt::GhosttyTerm;

    fn select(start: (usize, usize), end: (usize, usize)) -> GridSelection {
        GridSelection {
            start,
            end,
            active: true,
        }
    }

    #[test]
    fn copied_text_matches_what_the_gpu_already_drew() {
        let mut term = GhosttyTerm::new(80, 24).unwrap();
        let mut staging = PaneGpuStaging::default();
        let mut atlas = GlyphAtlasCpu::new();
        let sel = select((0, 0), (4, 1));

        term.write(b"alpha\r\nbravo");
        sync_term_direct_to_gpu(&mut term, &mut staging, &mut atlas, sel, 15.0, 21.0);
        assert_eq!(extract_selection_text(&term.snapshot(), sel), "alpha\nbravo");

        term.write(b"\x1b[2;1Hdelta");
        sync_term_direct_to_gpu(&mut term, &mut staging, &mut atlas, sel, 15.0, 21.0);
        assert_eq!(extract_selection_text(&term.snapshot(), sel), "alpha\ndelta");
    }

    #[test]
    fn rows_changed_from_lists_only_rows_with_a_different_highlight() {
        let changed = |a: GridSelection, b: GridSelection| -> Vec<usize> {
            b.rows_changed_from(a, 80, 24).collect()
        };
        let none = GridSelection::default();

        assert_eq!(changed(none, select((5, 3), (9, 3))), [3]);
        assert_eq!(changed(select((5, 3), (9, 3)), select((5, 3), (10, 3))), [3]);
        // Extending or shrinking touches the old end row through the new end row.
        assert_eq!(changed(select((5, 3), (9, 6)), select((5, 3), (9, 8))), [6, 7, 8]);
        assert_eq!(changed(select((5, 3), (9, 8)), select((5, 3), (9, 6))), [6, 7, 8]);
        // Dragging back above the anchor.
        assert_eq!(changed(select((5, 3), (9, 4)), select((5, 3), (9, 2))), [2, 3, 4]);
        // Clearing repaints the old highlight; an inactive selection never highlights.
        let mut cleared = select((5, 3), (9, 4));
        cleared.active = false;
        assert_eq!(changed(select((5, 3), (9, 4)), cleared), [3, 4]);
        assert!(changed(cleared, none).is_empty());
    }
}
