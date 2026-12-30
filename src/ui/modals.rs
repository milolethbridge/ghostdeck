//! Minimalist modal dialogs: Command Palette (Ctrl+K), Host/Group Editors with
//! RDCMan-style inheritance indicators, Host Key verification, and Password prompts.

use std::sync::Arc;

use egui::{Align2, Color32, Key, RichText, ScrollArea, Stroke, Vec2};
use uuid::Uuid;

use crate::model::{
    AuthMethod, GroupNode, GroupSettings, HostNode, PortForwardDirection, PortForwardRule,
    Workspace,
};
use crate::security::cred_store;
use crate::ssh::SessionHandle;
use crate::ui::theme;

#[derive(Default)]
pub struct CommandPaletteState {
    pub open: bool,
    pub query: String,
    pub selected_idx: usize,
    pub just_opened: bool,
}

pub enum PaletteAction {
    ConnectLocal,
    ConnectLocalAdmin,
    ConnectHost(Uuid),
    SelectTheme(theme::ThemeId),
    QuickConnect(String),
}

pub fn show_command_palette(
    ctx: &egui::Context,
    palette: &mut CommandPaletteState,
    workspace: &Workspace,
    local_pc_name: &str,
) -> Option<PaletteAction> {
    if !palette.open {
        return None;
    }

    let mut action = None;
    let q = palette.query.trim().to_lowercase();

    let show_local = q.is_empty()
        || local_pc_name.to_lowercase().contains(&q)
        || "powershell".contains(&q)
        || "terminal".contains(&q)
        || "shell".contains(&q);
    let show_local_admin = show_local
        || "admin".contains(&q)
        || "administrator".contains(&q)
        || "elevated".contains(&q)
        || "uac".contains(&q)
        || "sudo".contains(&q)
        || "root".contains(&q);

    let all_hosts = workspace.all_hosts();
    let matches: Vec<_> = all_hosts
        .into_iter()
        .filter(|(_, name, host, path)| {
            q.is_empty()
                || name.to_lowercase().contains(&q)
                || host.to_lowercase().contains(&q)
                || path.as_deref().unwrap_or("").to_lowercase().contains(&q)
        })
        .take(12)
        .collect();

    let theme_matches: Vec<theme::ThemeId> = if q.is_empty() {
        Vec::new()
    } else {
        theme::ThemeId::ALL
            .iter()
            .copied()
            .filter(|t| {
                "theme".contains(&q)
                    || q.starts_with("theme ")
                        && t.label()
                            .to_lowercase()
                            .contains(q.trim_start_matches("theme ").trim())
                    || t.label().to_lowercase().contains(&q)
            })
            .take(8)
            .collect()
    };

    let local_offset = usize::from(show_local) + usize::from(show_local_admin);
    let theme_offset = local_offset + matches.len();
    let has_adhoc = !q.is_empty();
    let total_items = theme_offset + theme_matches.len() + usize::from(has_adhoc);
    if total_items > 0 && palette.selected_idx >= total_items {
        palette.selected_idx = total_items - 1;
    }

    if ctx.input(|i| i.key_pressed(Key::Escape)) {
        palette.open = false;
        return None;
    }
    if ctx.input(|i| i.key_pressed(Key::ArrowDown)) && total_items > 0 {
        palette.selected_idx = (palette.selected_idx + 1) % total_items;
    }
    if ctx.input(|i| i.key_pressed(Key::ArrowUp)) && total_items > 0 {
        palette.selected_idx = if palette.selected_idx == 0 {
            total_items - 1
        } else {
            palette.selected_idx - 1
        };
    }

    let mut enter_pressed = ctx.input(|i| i.key_pressed(Key::Enter));

    paint_modal_scrim(ctx, "palette_scrim");
    egui::Window::new("Quick Connect")
        .order(egui::Order::Foreground)
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 96.0))
        .fixed_size(Vec2::new(540.0, 340.0))
        .frame(
            egui::Frame::window(&ctx.style_of(theme::egui_theme()))
                .fill(theme::bg_elevated())
                .stroke(Stroke::new(1.0, theme::border_strong()))
                .corner_radius(10)
                .inner_margin(12.0),
        )
        .show(ctx, |ui| {
            let input_resp = ui.add(
                egui::TextEdit::singleline(&mut palette.query)
                    .hint_text("Jump to saved host or type user@host:port...")
                    .desired_width(f32::INFINITY)
                    .font(egui::FontId::proportional(15.0)),
            );
            if palette.just_opened {
                input_resp.request_focus();
                palette.just_opened = false;
            }
            if input_resp.changed() {
                palette.selected_idx = 0;
            }

            ui.add_space(6.0);
            ui.separator();
            ui.add_space(4.0);

            ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                if show_local {
                    let is_sel = palette.selected_idx == 0;
                    let fill = if is_sel {
                        theme::bg_selected()
                    } else {
                        Color32::TRANSPARENT
                    };
                    let resp = egui::Frame::new()
                        .fill(fill)
                        .corner_radius(5)
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(local_pc_name)
                                        .strong()
                                        .color(theme::text_primary()),
                                );
                                ui.label(
                                    RichText::new("PowerShell")
                                        .monospace()
                                        .size(12.0)
                                        .color(theme::status_green()),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new("This PC")
                                                .small()
                                                .color(theme::text_secondary()),
                                        );
                                    },
                                );
                            });
                        })
                        .response
                        .interact(egui::Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand);

                    if resp.hovered() {
                        palette.selected_idx = 0;
                    }
                    if resp.clicked() || (enter_pressed && is_sel) {
                        action = Some(PaletteAction::ConnectLocal);
                        palette.open = false;
                        enter_pressed = false;
                    }
                }

                if show_local_admin {
                    let admin_idx = usize::from(show_local);
                    let is_sel = palette.selected_idx == admin_idx;
                    let fill = if is_sel {
                        theme::bg_selected()
                    } else {
                        Color32::TRANSPARENT
                    };
                    let resp = egui::Frame::new()
                        .fill(fill)
                        .corner_radius(5)
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("{local_pc_name} (Admin)"))
                                        .strong()
                                        .color(theme::text_primary()),
                                );
                                ui.label(
                                    RichText::new("Administrator PowerShell")
                                        .monospace()
                                        .size(12.0)
                                        .color(theme::status_amber()),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new("This PC · UAC")
                                                .small()
                                                .color(theme::text_secondary()),
                                        );
                                    },
                                );
                            });
                        })
                        .response
                        .interact(egui::Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand);

                    if resp.hovered() {
                        palette.selected_idx = admin_idx;
                    }
                    if resp.clicked() || (enter_pressed && is_sel) {
                        action = Some(PaletteAction::ConnectLocalAdmin);
                        palette.open = false;
                        enter_pressed = false;
                    }
                }

                for (i, (id, name, hostname, group_path)) in matches.iter().enumerate() {
                    let idx = i + local_offset;
                    let is_sel = idx == palette.selected_idx;
                    let fill = if is_sel {
                        theme::bg_selected()
                    } else {
                        Color32::TRANSPARENT
                    };
                    let resp = egui::Frame::new()
                        .fill(fill)
                        .corner_radius(5)
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(name).strong().color(theme::text_primary()));
                                ui.label(
                                    RichText::new(hostname)
                                        .monospace()
                                        .size(12.0)
                                        .color(theme::text_muted()),
                                );
                                if let Some(gp) = group_path {
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new(gp)
                                                    .small()
                                                    .color(theme::text_secondary()),
                                            );
                                        },
                                    );
                                }
                            });
                        })
                        .response
                        .interact(egui::Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand);

                    if resp.hovered() {
                        palette.selected_idx = idx;
                    }
                    if resp.clicked() || (enter_pressed && is_sel) {
                        action = Some(PaletteAction::ConnectHost(*id));
                        palette.open = false;
                        enter_pressed = false;
                    }
                }

                for (i, &tid) in theme_matches.iter().enumerate() {
                    let idx = theme_offset + i;
                    let is_sel = idx == palette.selected_idx;
                    let fill = if is_sel {
                        theme::bg_selected()
                    } else {
                        Color32::TRANSPARENT
                    };
                    let pal = tid.palette();
                    let resp = egui::Frame::new()
                        .fill(fill)
                        .corner_radius(5)
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                let (sw_rect, _) =
                                    ui.allocate_exact_size(Vec2::new(14.0, 14.0), egui::Sense::hover());
                                ui.painter().rect(
                                    sw_rect,
                                    3.0,
                                    pal.bg_canvas,
                                    Stroke::new(1.5, pal.accent),
                                    egui::StrokeKind::Inside,
                                );
                                ui.label(
                                    RichText::new(format!("Theme: {}", tid.label()))
                                        .strong()
                                        .color(theme::text_primary()),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(tid.subtitle())
                                                .small()
                                                .color(theme::text_muted()),
                                        );
                                    },
                                );
                            });
                        })
                        .response
                        .interact(egui::Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand);

                    if resp.hovered() {
                        palette.selected_idx = idx;
                    }
                    if resp.clicked() || (enter_pressed && is_sel) {
                        action = Some(PaletteAction::SelectTheme(tid));
                        palette.open = false;
                        enter_pressed = false;
                    }
                }

                if has_adhoc {
                    let adhoc_idx = theme_offset + theme_matches.len();
                    let is_sel = adhoc_idx == palette.selected_idx;
                    let fill = if is_sel {
                        theme::bg_selected()
                    } else {
                        Color32::TRANSPARENT
                    };
                    let resp = egui::Frame::new()
                        .fill(fill)
                        .corner_radius(5)
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Quick connect:")
                                        .color(theme::status_cyan())
                                        .strong(),
                                );
                                ui.label(
                                    RichText::new(palette.query.trim())
                                        .monospace()
                                        .color(theme::text_primary()),
                                );
                            });
                        })
                        .response
                        .interact(egui::Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand);

                    if resp.hovered() {
                        palette.selected_idx = adhoc_idx;
                    }
                    if resp.clicked() || (enter_pressed && is_sel) {
                        action = Some(PaletteAction::QuickConnect(palette.query.trim().to_string()));
                        palette.open = false;
                    }
                }
            });
        });

    action
}

/// Interactive Omarchy-inspired Theme Picker modal with 4-color swatches and live preview.
pub fn show_theme_picker(
    ctx: &egui::Context,
    open: &mut bool,
    current: theme::ThemeId,
) -> Option<theme::ThemeId> {
    if !*open {
        return None;
    }

    if ctx.input(|i| i.key_pressed(Key::Escape)) {
        *open = false;
        return None;
    }

    let mut chosen = None;

    // Keep scrim very subtle on the theme picker so live colors stay accurate behind it.
    let screen = ctx.viewport_rect();
    egui::Area::new(egui::Id::unique("theme_picker_scrim"))
        .order(egui::Order::Middle)
        .fixed_pos(screen.min)
        .interactable(true)
        .show(ctx, |ui| {
            let (_rect, resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
            ui.painter()
                .rect_filled(screen, 0.0, Color32::from_black_alpha(45));
            if resp.clicked() {
                *open = false;
            }
        });
    egui::Window::new("Appearance · Theme")
        .order(egui::Order::Foreground)
        .title_bar(false)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(Vec2::new(430.0, 520.0))
        .frame(
            egui::Frame::window(&ctx.style_of(theme::egui_theme()))
                .fill(theme::bg_elevated())
                .stroke(Stroke::new(1.0, theme::border_strong()))
                .corner_radius(10)
                .inner_margin(14.0),
        )
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new("Theme")
                            .strong()
                            .size(16.0)
                            .color(theme::text_primary()),
                    );
                    ui.label(
                        RichText::new("GhostDeck default + Omarchy palettes · live preview")
                            .size(12.0)
                            .color(theme::text_muted()),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .button("Done")
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        *open = false;
                    }
                });
            });

            ui.add_space(8.0);
            ui.separator();
            ui.add_space(6.0);

            ScrollArea::vertical()
                .id_salt("theme_picker_scroll")
                .max_height(435.0)
                .show(ui, |ui| {
                    for &tid in theme::ThemeId::ALL {
                        let is_active = tid == current;
                        let pal = tid.palette();

                        let row_h = 38.0;
                        let (rect, resp) = ui.allocate_exact_size(
                            Vec2::new(ui.available_width(), row_h),
                            egui::Sense::click(),
                        );
                        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                        let hovered = resp.hovered();

                        let fill = if is_active {
                            theme::bg_selected()
                        } else if hovered {
                            theme::bg_hover()
                        } else {
                            Color32::TRANSPARENT
                        };
                        let stroke = if is_active {
                            Stroke::new(1.0, theme::accent())
                        } else {
                            Stroke::NONE
                        };
                        let painter = ui.painter();
                        if fill != Color32::TRANSPARENT || is_active {
                            painter.rect(
                                rect,
                                egui::CornerRadius::same(6),
                                fill,
                                stroke,
                                egui::StrokeKind::Inside,
                            );
                        }

                        // 4-color mini swatch preview (bg, accent, magenta, green)
                        let (mr, mg, mb) = pal.term_ansi16[5];
                        let swatches = [
                            pal.bg_canvas,
                            pal.accent,
                            Color32::from_rgb(mr, mg, mb),
                            pal.status_green,
                        ];
                        for (i, &col) in swatches.iter().enumerate() {
                            let sx = rect.left() + 10.0 + i as f32 * 13.0;
                            let sw_rect = egui::Rect::from_center_size(
                                egui::Pos2::new(sx + 5.0, rect.center().y),
                                Vec2::splat(10.0),
                            );
                            painter.rect(
                                sw_rect,
                                3.0,
                                col,
                                Stroke::new(1.0, pal.border_strong),
                                egui::StrokeKind::Inside,
                            );
                        }

                        // Theme name + subtitle
                        let text_x = rect.left() + 68.0;
                        painter.text(
                            egui::Pos2::new(text_x, rect.center().y - 6.0),
                            Align2::LEFT_CENTER,
                            tid.label(),
                            egui::FontId::proportional(13.5),
                            theme::text_primary(),
                        );
                        painter.text(
                            egui::Pos2::new(text_x, rect.center().y + 8.5),
                            Align2::LEFT_CENTER,
                            tid.subtitle(),
                            egui::FontId::proportional(11.0),
                            theme::text_muted(),
                        );

                        if is_active {
                            painter.text(
                                egui::Pos2::new(rect.right() - 12.0, rect.center().y),
                                Align2::RIGHT_CENTER,
                                "Active",
                                egui::FontId::monospace(11.0),
                                theme::accent(),
                            );
                        }

                        if resp.clicked() {
                            chosen = Some(tid);
                        }
                        ui.add_space(2.0);
                    }
                });
        });

    chosen
}

pub enum EditorTarget {
    NewHost { parent_group: Option<Uuid> },
    EditHost(Uuid),
    NewGroup { parent_group: Option<Uuid> },
    EditGroup(Uuid),
}

pub struct NodeEditorState {
    pub target: EditorTarget,
    pub name: String,
    pub hostname: String,
    pub notes: String,
    // Inheritable settings fields (empty = inherit from parent group)
    pub username: String,
    pub port: String,
    pub auth_override: Option<AuthMethod>,
    pub identity_file: String,
    pub jump_host: String,
    pub keepalive_secs: String,
    pub forward_agent: Option<bool>,
    pub startup_command: String,
    pub color_tag: Option<String>,
    pub port_forwards: Vec<PortForwardRule>,
    // Windows Credential Manager password input (never serialized to TOML)
    pub credential_key: String,
    pub password_input: String,
    pub clear_saved_password: bool,
    pub has_saved_password: bool,
    // Add-forward mini form
    pub new_fwd_dir: PortForwardDirection,
    pub new_fwd_bind_port: String,
    pub new_fwd_target_host: String,
    pub new_fwd_target_port: String,
    // Inherited display hints (for Host editor)
    pub inherited_username: Option<(String, String)>,
    pub inherited_port: Option<(u16, String)>,
    pub inherited_jump: Option<(String, String)>,
    pub inherited_cred: Option<String>,
}

impl NodeEditorState {
    pub fn new_host(parent_group: Option<Uuid>) -> Self {
        let id = Uuid::new_v4();
        Self {
            target: EditorTarget::NewHost { parent_group },
            name: String::new(),
            hostname: String::new(),
            notes: String::new(),
            username: String::new(),
            port: String::new(),
            auth_override: None,
            identity_file: String::new(),
            jump_host: String::new(),
            keepalive_secs: String::new(),
            forward_agent: None,
            startup_command: String::new(),
            color_tag: None,
            port_forwards: Vec::new(),
            credential_key: format!("ghostdeck:host:{id}"),
            password_input: String::new(),
            clear_saved_password: false,
            has_saved_password: false,
            new_fwd_dir: PortForwardDirection::Local,
            new_fwd_bind_port: String::new(),
            new_fwd_target_host: "127.0.0.1".to_string(),
            new_fwd_target_port: String::new(),
            inherited_username: None,
            inherited_port: None,
            inherited_jump: None,
            inherited_cred: None,
        }
    }

    pub fn edit_host(ws: &Workspace, host_id: Uuid) -> Option<Self> {
        let eff = ws.resolve_host(host_id)?;
        let mut ws_clone = ws.clone();
        let host = ws_clone.find_host_mut(host_id)?.clone();
        let ov = &host.overrides;
        let cred_key = ov
            .credential_key
            .clone()
            .unwrap_or_else(|| format!("ghostdeck:host:{host_id}"));
        let has_saved = cred_store::has_password(&cred_key);

        Some(Self {
            target: EditorTarget::EditHost(host_id),
            name: host.name,
            hostname: host.hostname,
            notes: host.notes,
            username: ov.username.clone().unwrap_or_default(),
            port: ov.port.map(|p| p.to_string()).unwrap_or_default(),
            auth_override: ov.auth.clone(),
            identity_file: ov.identity_file.clone().unwrap_or_default(),
            jump_host: ov.jump_host.clone().unwrap_or_default(),
            keepalive_secs: ov.keepalive_secs.map(|s| s.to_string()).unwrap_or_default(),
            forward_agent: ov.forward_agent,
            startup_command: ov.startup_command.clone().unwrap_or_default(),
            color_tag: ov.color_tag.clone(),
            port_forwards: ov.port_forwards.clone(),
            credential_key: cred_key,
            password_input: String::new(),
            clear_saved_password: false,
            has_saved_password: has_saved,
            new_fwd_dir: PortForwardDirection::Local,
            new_fwd_bind_port: String::new(),
            new_fwd_target_host: "127.0.0.1".to_string(),
            new_fwd_target_port: String::new(),
            inherited_username: eff
                .sources
                .username
                .map(|src| (eff.username.clone(), src)),
            inherited_port: eff.sources.port.map(|src| (eff.port, src)),
            inherited_jump: eff
                .sources
                .jump_host
                .and_then(|src| eff.jump_host.clone().map(|j| (j, src))),
            inherited_cred: eff.sources.credential_key,
        })
    }

    pub fn new_group(parent_group: Option<Uuid>) -> Self {
        let id = Uuid::new_v4();
        let mut s = Self::new_host(parent_group);
        s.target = EditorTarget::NewGroup { parent_group };
        s.credential_key = format!("ghostdeck:group:{id}");
        s
    }

    pub fn edit_group(ws: &Workspace, group_id: Uuid) -> Option<Self> {
        let mut ws_clone = ws.clone();
        let group = ws_clone.find_group_mut(group_id)?.clone();
        let gs = &group.settings;
        let cred_key = gs
            .credential_key
            .clone()
            .unwrap_or_else(|| format!("ghostdeck:group:{group_id}"));
        let has_saved = cred_store::has_password(&cred_key);

        Some(Self {
            target: EditorTarget::EditGroup(group_id),
            name: group.name,
            hostname: String::new(),
            notes: group.notes,
            username: gs.username.clone().unwrap_or_default(),
            port: gs.port.map(|p| p.to_string()).unwrap_or_default(),
            auth_override: gs.auth.clone(),
            identity_file: gs.identity_file.clone().unwrap_or_default(),
            jump_host: gs.jump_host.clone().unwrap_or_default(),
            keepalive_secs: gs.keepalive_secs.map(|s| s.to_string()).unwrap_or_default(),
            forward_agent: gs.forward_agent,
            startup_command: gs.startup_command.clone().unwrap_or_default(),
            color_tag: gs.color_tag.clone(),
            port_forwards: gs.port_forwards.clone(),
            credential_key: cred_key,
            password_input: String::new(),
            clear_saved_password: false,
            has_saved_password: has_saved,
            new_fwd_dir: PortForwardDirection::Local,
            new_fwd_bind_port: String::new(),
            new_fwd_target_host: "127.0.0.1".to_string(),
            new_fwd_target_port: String::new(),
            inherited_username: None,
            inherited_port: None,
            inherited_jump: None,
            inherited_cred: None,
        })
    }

    fn is_group(&self) -> bool {
        matches!(
            self.target,
            EditorTarget::NewGroup { .. } | EditorTarget::EditGroup(_)
        )
    }

    fn build_settings(&self, final_cred_key: Option<String>) -> GroupSettings {
        GroupSettings {
            username: non_empty(&self.username),
            port: self.port.trim().parse::<u16>().ok(),
            auth: self.auth_override.clone(),
            identity_file: non_empty(&self.identity_file),
            credential_key: final_cred_key,
            jump_host: non_empty(&self.jump_host),
            keepalive_secs: self.keepalive_secs.trim().parse::<u64>().ok(),
            forward_agent: self.forward_agent,
            startup_command: non_empty(&self.startup_command),
            color_tag: self.color_tag.clone(),
            port_forwards: self.port_forwards.clone(),
        }
    }
}

fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeEditorOutcome {
    Open,
    Cancelled,
    /// The workspace was changed and still has to be saved by the caller.
    Applied,
}

/// Render the Host/Group Editor modal.
pub fn show_node_editor(
    ctx: &egui::Context,
    editor: &mut NodeEditorState,
    workspace: &mut Workspace,
) -> NodeEditorOutcome {
    let mut outcome = NodeEditorOutcome::Open;
    let is_group = editor.is_group();
    let title = match editor.target {
        EditorTarget::NewHost { .. } => "New SSH Host",
        EditorTarget::EditHost(_) => "Host Settings",
        EditorTarget::NewGroup { .. } => "New Group",
        EditorTarget::EditGroup(_) => "Group Settings (Inherited by Children)",
    };

    let host_names: Vec<(Uuid, String)> = workspace
        .all_hosts()
        .into_iter()
        .map(|(id, name, _, _)| (id, name))
        .collect();

    if ctx.input(|i| i.key_pressed(Key::Escape)) {
        return NodeEditorOutcome::Cancelled;
    }

    paint_modal_scrim(ctx, "editor_scrim");
    egui::Window::new(title)
        .order(egui::Order::Foreground)
        .collapsible(false)
        .resizable(true)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .default_size(Vec2::new(520.0, 560.0))
        .frame(
            egui::Frame::window(&ctx.style_of(theme::egui_theme()))
                .fill(theme::bg_elevated())
                .stroke(Stroke::new(1.0, theme::border_strong()))
                .corner_radius(10)
                .inner_margin(16.0),
        )
        .show(ctx, |ui| {
            ScrollArea::vertical().max_height(460.0).show(ui, |ui| {
                const FIELD_W: f32 = 340.0;
                egui::Grid::new("node_editor_grid")
                    .num_columns(2)
                    .spacing([14.0, 9.0])
                    .min_row_height(26.0)
                    .show(ui, |ui| {
                        ui.label(RichText::new("Name").color(theme::text_secondary()));
                        ui.add(
                            egui::TextEdit::singleline(&mut editor.name)
                                .desired_width(FIELD_W)
                                .hint_text(if is_group { "e.g. Production" } else { "e.g. web-01" }),
                        );
                        ui.end_row();

                        if !is_group {
                            ui.label(RichText::new("Host / IP").color(theme::text_secondary()));
                            ui.add(
                                egui::TextEdit::singleline(&mut editor.hostname)
                                    .desired_width(FIELD_W)
                                    .font(egui::FontId::monospace(13.0))
                                    .hint_text("10.0.0.10 or server.example.com"),
                            );
                            ui.end_row();
                        }

                        ui.label(RichText::new("Username").color(theme::text_secondary()));
                        let user_hint = editor
                            .inherited_username
                            .as_ref()
                            .map(|(v, src)| format!("{v} (inherited from {src})"))
                            .unwrap_or_else(|| "Leave blank to inherit".into());
                        ui.add(
                            egui::TextEdit::singleline(&mut editor.username)
                                .desired_width(FIELD_W)
                                .hint_text(user_hint),
                        );
                        ui.end_row();

                        ui.label(RichText::new("Port").color(theme::text_secondary()));
                        let port_hint = editor
                            .inherited_port
                            .as_ref()
                            .map(|(p, src)| format!("{p} (inherited from {src})"))
                            .unwrap_or_else(|| "22 (or blank to inherit)".into());
                        ui.add(
                            egui::TextEdit::singleline(&mut editor.port)
                                .desired_width(160.0)
                                .hint_text(port_hint),
                        );
                        ui.end_row();

                        ui.label(RichText::new("Auth Method").color(theme::text_secondary()));
                        let current_label = editor
                            .auth_override
                            .as_ref()
                            .map(|a| a.label())
                            .unwrap_or("Inherit from parent");
                        egui::ComboBox::from_id_salt("auth_method_combo")
                            .width(FIELD_W)
                            .selected_text(current_label)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut editor.auth_override, None, "Inherit from parent");
                                ui.selectable_value(
                                    &mut editor.auth_override,
                                    Some(AuthMethod::Auto),
                                    AuthMethod::Auto.label(),
                                );
                                ui.selectable_value(
                                    &mut editor.auth_override,
                                    Some(AuthMethod::Password),
                                    AuthMethod::Password.label(),
                                );
                                ui.selectable_value(
                                    &mut editor.auth_override,
                                    Some(AuthMethod::KeyFile),
                                    AuthMethod::KeyFile.label(),
                                );
                                ui.selectable_value(
                                    &mut editor.auth_override,
                                    Some(AuthMethod::Agent),
                                    AuthMethod::Agent.label(),
                                );
                            });
                        ui.end_row();

                        ui.label(RichText::new("Password").color(theme::text_secondary()));
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                let pw_hint = if editor.has_saved_password && !editor.clear_saved_password {
                                    "Saved in Windows Credential Manager (type to replace)"
                                } else if let Some(ref src) = editor.inherited_cred {
                                    if src.is_empty() {
                                        "Optional - stored via Windows DPAPI"
                                    } else {
                                        "Inherited password from parent group"
                                    }
                                } else {
                                    "Optional - stored via Windows Credential Manager"
                                };
                                let pw_width = if editor.has_saved_password && !editor.clear_saved_password {
                                    FIELD_W - 60.0
                                } else {
                                    FIELD_W
                                };
                                ui.add(
                                    egui::TextEdit::singleline(&mut editor.password_input)
                                        .password(true)
                                        .desired_width(pw_width)
                                        .hint_text(pw_hint),
                                );
                                if editor.has_saved_password && !editor.clear_saved_password {
                                    if ui
                                        .add_sized([54.0, 24.0], egui::Button::new("Clear"))
                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                        .clicked()
                                    {
                                        editor.clear_saved_password = true;
                                        editor.password_input.clear();
                                    }
                                }
                            });
                            if let Some(ref src) = editor.inherited_cred {
                                ui.label(
                                    RichText::new(format!("Inherits vault credential from group '{src}'"))
                                        .small()
                                        .color(theme::text_muted()),
                                );
                            }
                        });
                        ui.end_row();

                        ui.label(RichText::new("Identity Key").color(theme::text_secondary()));
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut editor.identity_file)
                                    .desired_width(FIELD_W - 72.0)
                                    .hint_text(r"Optional e.g. C:\Users\...\.ssh\id_ed25519"),
                            );
                            if ui
                                .add_sized([66.0, 24.0], egui::Button::new("Browse"))
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                if let Some(p) = rfd::FileDialog::new().pick_file() {
                                    editor.identity_file = p.to_string_lossy().into_owned();
                                }
                            }
                        });
                        ui.end_row();

                        ui.label(RichText::new("Jump Host").color(theme::text_secondary()));
                        ui.horizontal(|ui| {
                            let jump_hint = editor
                                .inherited_jump
                                .as_ref()
                                .map(|(j, src)| format!("{j} (inherited from {src})"))
                                .unwrap_or_else(|| "Bastion name or user@bastion:22".into());
                            ui.add(
                                egui::TextEdit::singleline(&mut editor.jump_host)
                                    .desired_width(FIELD_W - 86.0)
                                    .hint_text(jump_hint),
                            );
                            egui::ComboBox::from_id_salt("jump_host_picker")
                                .width(80.0)
                                .selected_text("Pick")
                                .show_ui(ui, |ui| {
                                    if ui.selectable_label(false, "(None)").clicked() {
                                        editor.jump_host.clear();
                                    }
                                    for (hid, hname) in &host_names {
                                        if ui.selectable_label(false, hname).clicked() {
                                            editor.jump_host = hid.to_string();
                                        }
                                    }
                                });
                        });
                        ui.end_row();

                        ui.label(RichText::new("Startup Cmd").color(theme::text_secondary()));
                        ui.add(
                            egui::TextEdit::singleline(&mut editor.startup_command)
                                .desired_width(FIELD_W)
                                .font(egui::FontId::monospace(13.0))
                                .hint_text("Optional command run on connect (e.g. tmux attach)"),
                        );
                        ui.end_row();

                        ui.label(RichText::new("Colour Tag").color(theme::text_secondary()));
                        ui.horizontal(|ui| {
                            if ui
                                .selectable_label(editor.color_tag.is_none(), "Inherit")
                                .clicked()
                            {
                                editor.color_tag = None;
                            }
                            for (label, hex) in theme::TAG_SWATCHES {
                                let col = theme::parse_hex_color(hex).unwrap_or(theme::accent());
                                let selected = editor.color_tag.as_deref() == Some(*hex);
                                let btn = egui::Button::new(RichText::new("●").color(col))
                                    .fill(if selected {
                                        theme::bg_selected()
                                    } else {
                                        theme::bg_input()
                                    });
                                if ui.add(btn).on_hover_text(*label).clicked() {
                                    editor.color_tag = Some((*hex).to_string());
                                }
                            }
                        });
                        ui.end_row();
                    });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Port Forwards (auto-started on connect)")
                        .strong()
                        .size(13.0)
                        .color(theme::text_primary()),
                );
                ui.add_space(4.0);

                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("editor_fwd_dir")
                        .width(64.0)
                        .selected_text(match editor.new_fwd_dir {
                            PortForwardDirection::Local => "-L",
                            PortForwardDirection::Remote => "-R",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut editor.new_fwd_dir, PortForwardDirection::Local, "-L (Local)");
                            ui.selectable_value(&mut editor.new_fwd_dir, PortForwardDirection::Remote, "-R (Remote)");
                        });
                    ui.add(
                        egui::TextEdit::singleline(&mut editor.new_fwd_bind_port)
                            .desired_width(82.0)
                            .hint_text("Local port"),
                    );
                    ui.label("->");
                    ui.add(
                        egui::TextEdit::singleline(&mut editor.new_fwd_target_host)
                            .desired_width(115.0)
                            .hint_text("127.0.0.1"),
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut editor.new_fwd_target_port)
                            .desired_width(86.0)
                            .hint_text("Remote port"),
                    );
                    if ui.small_button("+ Add").clicked() {
                        if let (Ok(bp), Ok(tp)) = (
                            editor.new_fwd_bind_port.trim().parse::<u16>(),
                            editor.new_fwd_target_port.trim().parse::<u16>(),
                        ) {
                            editor.port_forwards.push(PortForwardRule {
                                id: Uuid::new_v4(),
                                label: format!("{bp}->{}:{tp}", editor.new_fwd_target_host.trim()),
                                direction: editor.new_fwd_dir,
                                bind_host: "127.0.0.1".to_string(),
                                bind_port: bp,
                                target_host: editor.new_fwd_target_host.trim().to_string(),
                                target_port: tp,
                                auto_start: true,
                            });
                            editor.new_fwd_bind_port.clear();
                            editor.new_fwd_target_port.clear();
                        }
                    }
                });

                let mut remove_idx = None;
                for (idx, rule) in editor.port_forwards.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(rule.summary())
                                .monospace()
                                .size(12.0)
                                .color(theme::text_secondary()),
                        );
                        if ui.small_button("Remove").clicked() {
                            remove_idx = Some(idx);
                        }
                    });
                }
                if let Some(i) = remove_idx {
                    editor.port_forwards.remove(i);
                }
            });

            ui.add_space(10.0);
            ui.separator();
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let can_save = if is_group {
                        !editor.name.trim().is_empty()
                    } else {
                        !editor.hostname.trim().is_empty()
                    };
                    if ui
                        .add_enabled(can_save, egui::Button::new("Save"))
                        .clicked()
                    {
                        let effective_name = if editor.name.trim().is_empty() {
                            editor.hostname.trim().to_string()
                        } else {
                            editor.name.trim().to_string()
                        };
                        // Persist or clear password in Windows Credential Manager (never in TOML)
                        let mut final_cred_key = if editor.has_saved_password && !editor.clear_saved_password {
                            Some(editor.credential_key.clone())
                        } else {
                            None
                        };
                        if editor.clear_saved_password {
                            let _ = cred_store::delete_password(&editor.credential_key);
                            final_cred_key = None;
                        }
                        if !editor.password_input.is_empty() {
                            let user_label = if editor.username.trim().is_empty() {
                                "ghostdeck"
                            } else {
                                editor.username.trim()
                            };
                            let _ = cred_store::save_password(
                                &editor.credential_key,
                                user_label,
                                &editor.password_input,
                            );
                            final_cred_key = Some(editor.credential_key.clone());
                        }

                        let settings = editor.build_settings(final_cred_key);
                        match editor.target {
                            EditorTarget::NewHost { parent_group } => {
                                let mut h = HostNode::new(effective_name, editor.hostname.trim());
                                h.notes = editor.notes.clone();
                                h.overrides = settings;
                                workspace.add_node(parent_group, crate::model::TreeNode::Host(h));
                            }
                            EditorTarget::EditHost(id) => {
                                if let Some(h) = workspace.find_host_mut(id) {
                                    h.name = effective_name;
                                    h.hostname = editor.hostname.trim().to_string();
                                    h.notes = editor.notes.clone();
                                    h.overrides = settings;
                                }
                            }
                            EditorTarget::NewGroup { parent_group } => {
                                let mut g = GroupNode::new(effective_name);
                                g.notes = editor.notes.clone();
                                g.settings = settings;
                                workspace.add_node(parent_group, crate::model::TreeNode::Group(g));
                            }
                            EditorTarget::EditGroup(id) => {
                                if let Some(g) = workspace.find_group_mut(id) {
                                    g.name = effective_name;
                                    g.notes = editor.notes.clone();
                                    g.settings = settings;
                                }
                            }
                        }
                        if !workspace.custom_order {
                            workspace.sort_alphabetical();
                        }
                        outcome = NodeEditorOutcome::Applied;
                    }
                    if ui.button("Cancel").clicked() {
                        outcome = NodeEditorOutcome::Cancelled;
                    }
                    if !can_save {
                        ui.label(
                            RichText::new(if is_group {
                                "Enter a group name"
                            } else {
                                "Enter a Host / IP to save"
                            })
                            .small()
                            .color(theme::text_muted()),
                        );
                    }
                });
            });
        });

    outcome
}

#[derive(Default)]
pub struct AuthPromptUiState {
    pub input: String,
    pub save_to_vault: bool,
    pub initialized: bool,
}

/// Render interactive Host Key Trust or Password Prompt modals for any session waiting on user input.
/// Returns `true` if a modal is currently active (so terminal input is paused).
pub fn show_session_prompts(
    ctx: &egui::Context,
    sessions: &[Arc<SessionHandle>],
    auth_ui: &mut AuthPromptUiState,
) -> bool {
    // 1. Host key verification prompt
    for session in sessions {
        let mut st = session.state.lock().unwrap();
        if let Some(ref mut prompt) = st.host_key_prompt {
            let mut decision: Option<bool> = None;
            let header = if prompt.key_changed {
                "HOST KEY CHANGED - POSSIBLE MITM"
            } else {
                "Verify SSH Host Key"
            };
            let accent = if prompt.key_changed {
                theme::status_red()
            } else {
                theme::status_amber()
            };

            paint_modal_scrim(ctx, "hostkey_scrim");
            egui::Window::new(header)
                .order(egui::Order::Foreground)
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .fixed_size(Vec2::new(470.0, 210.0))
                .frame(
                    egui::Frame::window(&ctx.style_of(theme::egui_theme()))
                        .fill(theme::bg_elevated())
                        .stroke(Stroke::new(1.2, accent))
                        .corner_radius(10)
                        .inner_margin(16.0),
                )
                .show(ctx, |ui| {
                    ui.label(
                        RichText::new(format!("{}:{}", prompt.host, prompt.port))
                            .strong()
                            .size(14.0)
                            .color(theme::text_primary()),
                    );
                    ui.add_space(6.0);
                    if prompt.key_changed {
                        ui.label(
                            RichText::new(
                                "This server's host key does NOT match ~/.ssh/known_hosts. Only continue if you rebuilt or reprovisioned this host.",
                            )
                            .color(theme::status_red()),
                        );
                    } else {
                        ui.label(
                            RichText::new(
                                "The authenticity of this host can't be established yet. Trust and save to ~/.ssh/known_hosts?",
                            )
                            .color(theme::text_secondary()),
                        );
                    }
                    ui.add_space(8.0);
                    egui::Frame::new()
                        .fill(theme::bg_input())
                        .corner_radius(6)
                        .inner_margin(8.0)
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(format!("{}  {}", prompt.algorithm, prompt.fingerprint))
                                    .monospace()
                                    .size(12.0)
                                    .color(theme::status_cyan()),
                            );
                        });
                    ui.add_space(12.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Trust & Connect").clicked() {
                                decision = Some(true);
                            }
                            if ui.button("Reject").clicked() {
                                decision = Some(false);
                            }
                        });
                    });
                });

            if let Some(accepted) = decision {
                if let Some(tx) = prompt.responder.take() {
                    let _ = tx.send(accepted);
                }
                st.host_key_prompt = None;
            }
            return true;
        }
    }

    // 2. Interactive password / key passphrase prompt
    for session in sessions {
        let mut st = session.state.lock().unwrap();
        if let Some(ref mut prompt) = st.password_prompt {
            if !auth_ui.initialized {
                auth_ui.input.clear();
                auth_ui.save_to_vault = true;
                auth_ui.initialized = true;
            }
            let mut result: Option<Option<(String, bool)>> = None;

            paint_modal_scrim(ctx, "pw_scrim");
            egui::Window::new(&prompt.title)
                .order(egui::Order::Foreground)
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .fixed_size(Vec2::new(430.0, 170.0))
                .frame(
                    egui::Frame::window(&ctx.style_of(theme::egui_theme()))
                        .fill(theme::bg_elevated())
                        .stroke(Stroke::new(1.0, theme::border_strong()))
                        .corner_radius(10)
                        .inner_margin(16.0),
                )
                .show(ctx, |ui| {
                    ui.label(RichText::new(&prompt.prompt).color(theme::text_secondary()));
                    ui.add_space(8.0);
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut auth_ui.input)
                            .password(true)
                            .desired_width(f32::INFINITY),
                    );
                    edit.request_focus();
                    if ui.input(|i| i.key_pressed(Key::Enter)) {
                        result = Some(Some((auth_ui.input.clone(), auth_ui.save_to_vault)));
                    }
                    if ui.input(|i| i.key_pressed(Key::Escape)) {
                        result = Some(None);
                    }
                    ui.add_space(6.0);
                    if prompt.allow_save {
                        ui.checkbox(
                            &mut auth_ui.save_to_vault,
                            "Remember in Windows Credential Manager",
                        );
                    }
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Connect").clicked() {
                                result = Some(Some((auth_ui.input.clone(), auth_ui.save_to_vault)));
                            }
                            if ui.button("Cancel").clicked() {
                                result = Some(None);
                            }
                        });
                    });
                });

            if let Some(res) = result {
                if let Some(tx) = prompt.responder.take() {
                    let _ = tx.send(res);
                }
                st.password_prompt = None;
                auth_ui.input.clear();
                auth_ui.initialized = false;
            }
            return true;
        }
    }

    false
}

/// Modal warning before closing the app while SSH sessions are still connected.
/// Returns `Some(true)` to disconnect and quit, `Some(false)` to stay open, or `None` while waiting.
pub fn show_exit_confirm_modal(
    ctx: &egui::Context,
    active_sessions: &[String],
) -> Option<bool> {
    if ctx.input(|i| i.key_pressed(Key::Escape)) {
        return Some(false);
    }

    let mut decision = None;
    paint_modal_scrim(ctx, "exit_confirm_scrim");
    egui::Window::new("Disconnect Active Sessions?")
        .order(egui::Order::Foreground)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(Vec2::new(430.0, 180.0))
        .frame(
            egui::Frame::window(&ctx.style_of(theme::egui_theme()))
                .fill(theme::bg_elevated())
                .stroke(Stroke::new(1.0, theme::status_amber()))
                .corner_radius(10)
                .inner_margin(18.0),
        )
        .show(ctx, |ui| {
            let count = active_sessions.len();
            let noun = if count == 1 { "session" } else { "sessions" };
            ui.label(
                RichText::new(format!(
                    "You have {count} active SSH {noun}. Closing GhostDeck will disconnect all open connections."
                ))
                .color(theme::text_primary())
                .size(13.0),
            );
            ui.add_space(8.0);
            let preview: Vec<&str> = active_sessions.iter().take(4).map(|s| s.as_str()).collect();
            let suffix = if count > 4 {
                format!(" (+{} more)", count - 4)
            } else {
                String::new()
            };
            egui::Frame::new()
                .fill(theme::bg_input())
                .stroke(Stroke::new(1.0, theme::border_subtle()))
                .corner_radius(6)
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(format!("{}{suffix}", preview.join(", ")))
                            .monospace()
                            .size(12.0)
                            .color(theme::text_secondary()),
                    );
                });

            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let quit_btn = egui::Button::new(
                        RichText::new("Disconnect & Quit").color(Color32::WHITE),
                    )
                    .fill(theme::CLOSE_HOVER_BG)
                    .stroke(Stroke::NONE);
                    if ui
                        .add_sized([140.0, 28.0], quit_btn)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                        || ui.input(|i| i.key_pressed(Key::Enter))
                    {
                        decision = Some(true);
                    }
                    if ui
                        .add_sized([92.0, 28.0], egui::Button::new("Stay Open"))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        decision = Some(false);
                    }
                });
            });
        });

    decision
}

/// Modal warning before deleting a group and everything inside it.
/// Returns `Some(true)` to delete, `Some(false)` to cancel, or `None` while waiting.
/// Enter is deliberately not a shortcut for deleting.
pub fn show_delete_group_modal(
    ctx: &egui::Context,
    group_name: &str,
    host_count: usize,
) -> Option<bool> {
    if ctx.input(|i| i.key_pressed(Key::Escape)) {
        return Some(false);
    }

    let mut decision = None;
    paint_modal_scrim(ctx, "delete_group_scrim");
    egui::Window::new("Delete Group?")
        .order(egui::Order::Foreground)
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .fixed_size(Vec2::new(430.0, 150.0))
        .frame(
            egui::Frame::window(&ctx.style_of(theme::egui_theme()))
                .fill(theme::bg_elevated())
                .stroke(Stroke::new(1.0, theme::status_red()))
                .corner_radius(10)
                .inner_margin(18.0),
        )
        .show(ctx, |ui| {
            ui.label(
                RichText::new(group_name)
                    .strong()
                    .size(14.0)
                    .color(theme::text_primary()),
            );
            ui.add_space(6.0);
            ui.label(
                RichText::new(delete_group_message(host_count)).color(theme::text_secondary()),
            );
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let delete_btn =
                        egui::Button::new(RichText::new("Delete Group").color(Color32::WHITE))
                            .fill(theme::CLOSE_HOVER_BG)
                            .stroke(Stroke::NONE);
                    if ui
                        .add_sized([120.0, 28.0], delete_btn)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        decision = Some(true);
                    }
                    if ui
                        .add_sized([92.0, 28.0], egui::Button::new("Cancel"))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        decision = Some(false);
                    }
                });
            });
        });

    decision
}

fn delete_group_message(host_count: usize) -> String {
    let contents = match host_count {
        0 => "It contains no saved hosts. Any subgroups will be deleted too.".to_string(),
        1 => "This also deletes the 1 saved host in it, including any subgroups.".to_string(),
        n => format!("This also deletes the {n} saved hosts in it, including any subgroups."),
    };
    format!("{contents} You can undo this until you close GhostDeck.")
}

fn paint_modal_scrim(ctx: &egui::Context, id: &'static str) {
    let screen = ctx.viewport_rect();
    egui::Area::new(egui::Id::unique(id))
        .order(egui::Order::Middle)
        .fixed_pos(screen.min)
        .interactable(true)
        .show(ctx, |ui| {
            let (_rect, _resp) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
            ui.painter()
                .rect_filled(screen, 0.0, Color32::from_black_alpha(135));
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delete_modal_decision(key: Option<Key>) -> Option<bool> {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            events: key
                .map(|key| egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                })
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let mut decision = None;
        let mut output = ctx.run_ui(input, |ui| {
            decision = show_delete_group_modal(ui.ctx(), "Prod", 3);
        });
        // This headless UI test has no renderer to consume texture uploads.
        output.textures_delta.clear();
        decision
    }

    #[test]
    fn delete_group_modal_needs_an_explicit_click() {
        assert_eq!(delete_modal_decision(None), None);
        assert_eq!(delete_modal_decision(Some(Key::Enter)), None);
        assert_eq!(delete_modal_decision(Some(Key::Escape)), Some(false));
    }

    #[test]
    fn delete_group_message_states_host_count() {
        assert!(delete_group_message(0).contains("no saved hosts"));
        assert!(delete_group_message(1).contains("1 saved host in"));
        assert!(delete_group_message(12).contains("12 saved hosts in"));
    }
}
