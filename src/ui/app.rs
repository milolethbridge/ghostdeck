//! Main GhostDeck application shell: top tab strip, collapsible RDCMan-style tree sidebar,
//! recursive split panes, GPU `libghostty-vt` terminal views, SFTP & tunnels drawers, and Ctrl+K palette.

use std::collections::HashMap;
use std::sync::Arc;

use egui::{Color32, Key, Margin, RichText, ScrollArea, Sense, Stroke, Vec2};
use uuid::Uuid;

use crate::model::ssh_config::{import_into_workspace, read_default_ssh_config};
use crate::model::{EffectiveHostSettings, GroupNode, HostNode, TreeNode, Workspace};
use crate::ssh::{SessionHandle, SessionStatus, SshManager};
use crate::ui::drawers::{DrawerUiState, show_sftp_drawer, show_tunnels_drawer};
use crate::ui::modals::{
    AuthPromptUiState, CommandPaletteState, NodeEditorState, PaletteAction, show_command_palette,
    show_exit_confirm_modal, show_node_editor, show_session_prompts,
};
use crate::ui::panes::{PaneNode, SplitAxis, WorkspaceTab};
use crate::ui::terminal_view::{TerminalViewState, show_terminal_pane};
use crate::ui::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RightDrawer {
    None,
    Sftp,
    Tunnels,
}

enum SidebarAction {
    ConnectHost(Uuid),
    SplitConnectHost(Uuid, SplitAxis),
    ConnectGroup(Uuid),
    EditHost(Uuid),
    EditGroup(Uuid),
    NewHostIn(Option<Uuid>),
    NewGroupIn(Option<Uuid>),
    DeleteNode(Uuid),
}

pub struct GhostDeckApp {
    workspace: Workspace,
    ssh: SshManager,
    sessions: HashMap<Uuid, Arc<SessionHandle>>,
    term_views: HashMap<Uuid, TerminalViewState>,
    tabs: Vec<WorkspaceTab>,
    active_tab: Option<Uuid>,
    sidebar_open: bool,
    sidebar_filter: String,
    right_drawer: RightDrawer,
    drawer_state: DrawerUiState,
    palette: CommandPaletteState,
    editor: Option<NodeEditorState>,
    auth_ui: AuthPromptUiState,
    confirm_exit_open: bool,
    confirmed_exit: bool,
    toast: Option<(String, f64)>,
}

impl GhostDeckApp {
    pub fn new(cc: &eframe::CreationContext<'_>, workspace: Workspace) -> Self {
        configure_win32_window(cc);
        theme::apply_theme(&cc.egui_ctx);
        let ssh = SshManager::new().expect("failed to initialize Tokio SSH runtime");

        Self {
            workspace,
            ssh,
            sessions: HashMap::new(),
            term_views: HashMap::new(),
            tabs: Vec::new(),
            active_tab: None,
            sidebar_open: true,
            sidebar_filter: String::new(),
            right_drawer: RightDrawer::None,
            drawer_state: DrawerUiState::default(),
            palette: CommandPaletteState::default(),
            editor: None,
            auth_ui: AuthPromptUiState::default(),
            confirm_exit_open: false,
            confirmed_exit: false,
            toast: None,
        }
    }

    fn active_session_names(&self) -> Vec<String> {
        self.sessions
            .values()
            .filter_map(|s| {
                let st = s.state.lock().ok()?;
                match st.status {
                    SessionStatus::Connected
                    | SessionStatus::Connecting(_)
                    | SessionStatus::AwaitingHostKey
                    | SessionStatus::AwaitingAuth => Some(s.display_name.clone()),
                    SessionStatus::Disconnected(_) | SessionStatus::Error(_) => None,
                }
            })
            .collect()
    }

    fn capture_window_state(&mut self, ctx: &egui::Context) {
        ctx.input(|i| {
            let vp = i.viewport();
            let minimized = vp.minimized.unwrap_or(false);
            if minimized {
                return;
            }
            let maximized = vp.maximized.unwrap_or(false);
            self.workspace.window.maximized = maximized;
            if !maximized {
                if let Some(outer) = vp.outer_rect {
                    self.workspace.window.x = Some(outer.min.x);
                    self.workspace.window.y = Some(outer.min.y);
                }
                if let Some(inner) = vp.inner_rect {
                    if inner.width() >= 400.0 && inner.height() >= 300.0 {
                        self.workspace.window.width = Some(inner.width());
                        self.workspace.window.height = Some(inner.height());
                    }
                }
            }
        });
    }

    fn set_toast(&mut self, ctx: &egui::Context, msg: impl Into<String>) {
        let now = ctx.input(|i| i.time);
        self.toast = Some((msg.into(), now + 4.0));
    }

    fn connect_host(
        &mut self,
        ctx: &egui::Context,
        host_id: Uuid,
        split: Option<SplitAxis>,
    ) {
        let Some(settings) = self.workspace.resolve_host(host_id) else {
            self.set_toast(ctx, "Host not found in workspace");
            return;
        };
        self.spawn_session(ctx, settings, split);
    }

    fn spawn_session(
        &mut self,
        ctx: &egui::Context,
        settings: EffectiveHostSettings,
        split: Option<SplitAxis>,
    ) {
        match self
            .ssh
            .connect(settings, self.workspace.clone(), 120, 36, Some(ctx.clone()))
        {
            Ok(session) => {
                let sid = session.id;
                self.sessions.insert(sid, session);
                self.term_views.insert(sid, TerminalViewState::default());

                if let (Some(axis), Some(tab_id)) = (split, self.active_tab) {
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                        let target = tab.focused_session;
                        if tab.root.split_leaf(target, axis, sid) {
                            tab.focused_session = sid;
                            return;
                        }
                    }
                }

                let tab = WorkspaceTab::new(sid);
                let tid = tab.id;
                self.tabs.push(tab);
                self.active_tab = Some(tid);
            }
            Err(e) => {
                self.set_toast(ctx, format!("Failed starting session: {e:#}"));
            }
        }
    }

    fn close_session(&mut self, session_id: Uuid) {
        if let Some(sess) = self.sessions.remove(&session_id) {
            sess.disconnect();
        }
        self.term_views.remove(&session_id);

        let mut empty_tabs = Vec::new();
        for tab in &mut self.tabs {
            if tab.root.contains(session_id) {
                let old_root = std::mem::replace(&mut tab.root, PaneNode::Leaf(Uuid::nil()));
                match old_root.remove_leaf(session_id) {
                    Some(new_root) => {
                        if tab.focused_session == session_id {
                            tab.focused_session = new_root.first_session();
                        }
                        tab.root = new_root;
                    }
                    None => empty_tabs.push(tab.id),
                }
            }
        }

        if !empty_tabs.is_empty() {
            self.tabs.retain(|t| !empty_tabs.contains(&t.id));
            if self
                .active_tab
                .is_some_and(|id| !self.tabs.iter().any(|t| t.id == id))
            {
                self.active_tab = self.tabs.last().map(|t| t.id);
            }
        }
    }

    fn close_tab(&mut self, tab_id: Uuid) {
        if let Some(pos) = self.tabs.iter().position(|t| t.id == tab_id) {
            let tab = self.tabs.remove(pos);
            let mut ids = Vec::new();
            tab.root.collect_sessions(&mut ids);
            for sid in ids {
                if let Some(sess) = self.sessions.remove(&sid) {
                    sess.disconnect();
                }
                self.term_views.remove(&sid);
            }
            if self.active_tab == Some(tab_id) {
                self.active_tab = self.tabs.last().map(|t| t.id);
            }
        }
    }

    fn focused_session(&self) -> Option<Arc<SessionHandle>> {
        let tid = self.active_tab?;
        let tab = self.tabs.iter().find(|t| t.id == tid)?;
        self.sessions.get(&tab.focused_session).cloned()
    }

    fn import_ssh_config(&mut self, ctx: &egui::Context) {
        match read_default_ssh_config() {
            Ok(entries) => {
                let total = entries.len();
                let added = import_into_workspace(&mut self.workspace, entries);
                let _ = self.workspace.save();
                self.set_toast(
                    ctx,
                    format!("Imported {added} new host(s) from ~/.ssh/config ({total} found)"),
                );
            }
            Err(e) => {
                self.set_toast(ctx, format!("Import failed: {e:#}"));
            }
        }
    }

    fn handle_global_shortcuts(&mut self, ctx: &egui::Context) {
        let ctrl = ctx.input(|i| i.modifiers.ctrl && !i.modifiers.alt);
        let shift = ctx.input(|i| i.modifiers.shift);

        if ctrl && !shift && ctx.input(|i| i.key_pressed(Key::K)) {
            self.palette.open = !self.palette.open;
            if self.palette.open {
                self.palette.query.clear();
                self.palette.selected_idx = 0;
                self.palette.just_opened = true;
            }
        }
        if ctrl && !shift && ctx.input(|i| i.key_pressed(Key::B)) {
            self.sidebar_open = !self.sidebar_open;
        }
        if ctrl && shift && ctx.input(|i| i.key_pressed(Key::D)) {
            if let Some(sess) = self.focused_session() {
                self.connect_host(ctx, sess.host_id, Some(SplitAxis::Horizontal));
            }
        }
        if ctrl && shift && ctx.input(|i| i.key_pressed(Key::E)) {
            if let Some(sess) = self.focused_session() {
                self.connect_host(ctx, sess.host_id, Some(SplitAxis::Vertical));
            }
        }
        if ctrl && ctx.input(|i| i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals)) {
            self.workspace.terminal_font_size = (self.workspace.terminal_font_size + 1.0).min(24.0);
            let _ = self.workspace.save();
        }
        if ctrl && ctx.input(|i| i.key_pressed(Key::Minus)) {
            self.workspace.terminal_font_size = (self.workspace.terminal_font_size - 1.0).max(11.0);
            let _ = self.workspace.save();
        }
        if ctrl && ctx.input(|i| i.key_pressed(Key::Num0)) {
            self.workspace.terminal_font_size = 15.0;
            let _ = self.workspace.save();
        }
    }

    fn render_top_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let is_maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));

        egui::Panel::top("top_tab_bar")
            .exact_size(40.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SIDEBAR)
                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                    .inner_margin(Margin {
                        left: 10,
                        right: 0,
                        top: 0,
                        bottom: 0,
                    }),
            )
            .show(ui, |ui| {
                let bar_rect = ui.max_rect();

                // Reserve right-side native window controls (Min / Max / Close = 3 * 46px = 138px)
                let win_ctrl_w = 138.0;
                let has_session = self.focused_session().is_some();
                let utils_w = if has_session { 210.0 } else { 80.0 };
                let right_reserved = win_ctrl_w + utils_w + 12.0;

                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;

                    // Sidebar toggle with subtle hover highlight
                    if icon_pill_button(
                        ui,
                        if self.sidebar_open { "◧" } else { "☰" },
                        14.0,
                        "Toggle Sidebar (Ctrl+B)",
                    ) {
                        self.sidebar_open = !self.sidebar_open;
                    }

                    // Minimalist brand prompt glyph `>_`
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(">")
                            .monospace()
                            .strong()
                            .size(13.0)
                            .color(theme::ACCENT),
                    );
                    ui.add_space(-3.0);
                    ui.label(
                        RichText::new("_")
                            .monospace()
                            .strong()
                            .size(13.0)
                            .color(theme::STATUS_CYAN),
                    );
                    ui.add_space(4.0);

                    // Chrome-style integrated tabs right inside the titlebar
                    let mut tab_to_select = None;
                    let mut tab_to_close = None;
                    let tabs_max_w = (bar_rect.width() - right_reserved - 90.0).max(80.0);

                    if !self.tabs.is_empty() {
                        ScrollArea::horizontal()
                            .id_salt("tabs_scroll")
                            .max_width(tabs_max_w)
                            .show(ui, |ui| {
                                ui.horizontal_centered(|ui| {
                                    ui.spacing_mut().item_spacing.x = 3.0;
                                    for tab in &self.tabs {
                                        let is_active = self.active_tab == Some(tab.id);
                                        let (label, dot_color) = if let Some(s) =
                                            self.sessions.get(&tab.focused_session)
                                        {
                                            let st = s.state.lock().unwrap();
                                            let title = if !st.remote_title.is_empty() {
                                                format!("{} - {}", s.display_name, st.remote_title)
                                            } else {
                                                s.display_name.clone()
                                            };
                                            (title, status_color(&st.status))
                                        } else {
                                            ("Session".to_string(), theme::TEXT_MUTED)
                                        };

                                        let tab_h = 30.0;
                                        let short_label = truncate_str(&label, 28);
                                        let tab_w = (short_label.chars().count() as f32 * 7.5 + 56.0)
                                            .clamp(124.0, 260.0);
                                        let (tab_rect, tab_resp) = ui.allocate_exact_size(
                                            Vec2::new(tab_w, tab_h),
                                            Sense::click(),
                                        );
                                        let tab_hovered = tab_resp.hovered();

                                        let close_size = 18.0;
                                        let close_rect = egui::Rect::from_center_size(
                                            egui::Pos2::new(
                                                tab_rect.right() - 14.0,
                                                tab_rect.center().y,
                                            ),
                                            Vec2::splat(close_size),
                                        );
                                        let close_resp = ui
                                            .interact(
                                                close_rect,
                                                ui.make_persistent_id(("tab_close", tab.id)),
                                                Sense::click(),
                                            )
                                            .on_hover_cursor(egui::CursorIcon::PointingHand);

                                        let fill = if is_active {
                                            theme::BG_CANVAS
                                        } else if tab_hovered || close_resp.hovered() {
                                            theme::BG_HOVER
                                        } else {
                                            Color32::TRANSPARENT
                                        };
                                        let stroke = if is_active {
                                            Stroke::new(1.0, theme::BORDER_STRONG)
                                        } else if tab_hovered || close_resp.hovered() {
                                            Stroke::new(1.0, theme::BORDER_SUBTLE)
                                        } else {
                                            Stroke::NONE
                                        };

                                        let painter = ui.painter();
                                        painter.rect(
                                            tab_rect,
                                            egui::CornerRadius::same(6),
                                            fill,
                                            stroke,
                                            egui::StrokeKind::Inside,
                                        );
                                        if is_active {
                                            painter.rect_filled(
                                                egui::Rect::from_min_size(
                                                    egui::Pos2::new(
                                                        tab_rect.left() + 8.0,
                                                        tab_rect.top(),
                                                    ),
                                                    Vec2::new(tab_rect.width() - 16.0, 2.0),
                                                ),
                                                1.0,
                                                theme::ACCENT,
                                            );
                                        }

                                        // Status dot
                                        painter.circle_filled(
                                            egui::Pos2::new(
                                                tab_rect.left() + 12.0,
                                                tab_rect.center().y,
                                            ),
                                            3.5,
                                            dot_color,
                                        );

                                        // Tab title (clipped so long labels never crowd the close button)
                                        let title_color = if is_active || tab_hovered {
                                            theme::TEXT_PRIMARY
                                        } else {
                                            theme::TEXT_SECONDARY
                                        };
                                        let title_clip = egui::Rect::from_min_max(
                                            egui::Pos2::new(tab_rect.left() + 20.0, tab_rect.top()),
                                            egui::Pos2::new(close_rect.left() - 4.0, tab_rect.bottom()),
                                        );
                                        painter.with_clip_rect(title_clip).text(
                                            egui::Pos2::new(
                                                tab_rect.left() + 22.0,
                                                tab_rect.center().y,
                                            ),
                                            egui::Align2::LEFT_CENTER,
                                            &short_label,
                                            egui::FontId::proportional(13.0),
                                            title_color,
                                        );

                                        // Close `×` button with subtle hover pill
                                        if close_resp.hovered() {
                                            painter.rect_filled(
                                                close_rect,
                                                4.0,
                                                theme::BORDER_STRONG,
                                            );
                                        }
                                        painter.text(
                                            close_rect.center(),
                                            egui::Align2::CENTER_CENTER,
                                            "×",
                                            egui::FontId::proportional(13.0),
                                            if close_resp.hovered() {
                                                theme::TEXT_PRIMARY
                                            } else {
                                                theme::TEXT_MUTED
                                            },
                                        );

                                        if close_resp.clicked() {
                                            tab_to_close = Some(tab.id);
                                        } else if tab_resp.clicked() {
                                            tab_to_select = Some(tab.id);
                                        }
                                        if tab_hovered && !close_resp.hovered() {
                                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                        }
                                    }
                                });
                            });
                    } else {
                        ui.label(
                            RichText::new("GhostDeck")
                                .size(14.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                    }

                    if let Some(tid) = tab_to_select {
                        self.active_tab = Some(tid);
                    }
                    if let Some(tid) = tab_to_close {
                        self.close_tab(tid);
                    }

                    // Draggable empty titlebar spacer (fills everything up to the right controls)
                    let drag_w = (ui.available_width() - right_reserved).max(24.0);
                    let (_drag_rect, drag_resp) = ui.allocate_exact_size(
                        Vec2::new(drag_w, 40.0),
                        Sense::click_and_drag(),
                    );
                    if drag_resp.double_clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!is_maximized));
                    } else if drag_resp.is_pointer_button_down_on() && drag_resp.dragged() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }

                    // Right-side utility pills + native Windows min / max / close controls
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;

                        // Close button (Windows 11 crimson hover, vector glyph)
                        if window_caption_button(ui, WindowBtnKind::Close, "Close") {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                        // Maximise / Restore button (vector glyph)
                        if window_caption_button(
                            ui,
                            if is_maximized {
                                WindowBtnKind::Restore
                            } else {
                                WindowBtnKind::Maximize
                            },
                            if is_maximized { "Restore" } else { "Maximise" },
                        ) {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!is_maximized));
                        }
                        // Minimise button (vector glyph)
                        if window_caption_button(ui, WindowBtnKind::Minimize, "Minimise") {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                        }

                        ui.add_space(8.0);

                        if subtle_pill_button(
                            ui,
                            "Ctrl+K",
                            false,
                            "Quick Connect / Command Palette",
                        ) {
                            self.palette.open = true;
                            self.palette.query.clear();
                            self.palette.just_opened = true;
                            ctx.request_repaint();
                        }

                        if has_session {
                            ui.add_space(4.0);
                            let tunnels_active = self.right_drawer == RightDrawer::Tunnels;
                            if subtle_pill_button(
                                ui,
                                "Tunnels",
                                tunnels_active,
                                "Toggle Port Forwards Drawer",
                            ) {
                                self.right_drawer = if tunnels_active {
                                    RightDrawer::None
                                } else {
                                    RightDrawer::Tunnels
                                };
                            }

                            ui.add_space(4.0);
                            let sftp_active = self.right_drawer == RightDrawer::Sftp;
                            if subtle_pill_button(
                                ui,
                                "SFTP",
                                sftp_active,
                                "Toggle SFTP File Browser",
                            ) {
                                if sftp_active {
                                    self.right_drawer = RightDrawer::None;
                                } else {
                                    self.right_drawer = RightDrawer::Sftp;
                                    if let Some(sess) = self.focused_session() {
                                        let connected = sess.state.lock().unwrap().sftp.connected;
                                        if !connected {
                                            sess.open_sftp();
                                        }
                                    }
                                }
                            }
                        }
                    });
                });
            });
    }

    fn render_sidebar(&mut self, ui: &mut egui::Ui) {
        if !self.sidebar_open {
            return;
        }
        let ctx = ui.ctx().clone();

        let mut action: Option<SidebarAction> = None;
        let connected_hosts: Vec<Uuid> = self
            .sessions
            .values()
            .filter(|s| s.state.lock().unwrap().status.is_connected())
            .map(|s| s.host_id)
            .collect();

        egui::Panel::left("connection_tree_sidebar")
            .resizable(true)
            .default_size(250.0)
            .size_range(190.0..=380.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SIDEBAR)
                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                    .inner_margin(Margin::same(8)),
            )
            .show(ui, |ui| {
                // Filter input
                ui.add(
                    egui::TextEdit::singleline(&mut self.sidebar_filter)
                        .hint_text("Filter connections...")
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(6.0);

                // Action row - 3 equal-width buttons spanning the full sidebar width
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    let btn_w = ((ui.available_width() - 12.0) / 3.0).max(56.0);
                    let btn_h = 28.0;
                    if ui
                        .add_sized([btn_w, btn_h], egui::Button::new(RichText::new("+ Host").size(13.0)))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        action = Some(SidebarAction::NewHostIn(None));
                    }
                    if ui
                        .add_sized([btn_w, btn_h], egui::Button::new(RichText::new("+ Group").size(13.0)))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        action = Some(SidebarAction::NewGroupIn(None));
                    }
                    if ui
                        .add_sized([btn_w, btn_h], egui::Button::new(RichText::new("Import").size(13.0)))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("Import hosts from ~/.ssh/config")
                        .clicked()
                    {
                        self.import_ssh_config(&ctx);
                    }
                });

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);

                // Connection tree
                let filter = self.sidebar_filter.trim().to_lowercase();
                ScrollArea::vertical().id_salt("tree_scroll").show(ui, |ui| {
                    if self.workspace.nodes.is_empty() {
                        ui.add_space(16.0);
                        ui.label(
                            RichText::new("No saved connections yet.")
                                .size(12.0)
                                .color(theme::TEXT_MUTED),
                        );
                        ui.label(
                            RichText::new("Add a host, create a group with shared creds, or import ~/.ssh/config.")
                                .size(12.0)
                                .color(theme::TEXT_MUTED),
                        );
                    } else {
                        for node in &mut self.workspace.nodes {
                            render_tree_node(ui, node, &filter, &connected_hosts, 0, &mut action);
                        }
                    }
                });
            });

        if let Some(act) = action {
            match act {
                SidebarAction::ConnectHost(id) => self.connect_host(&ctx, id, None),
                SidebarAction::SplitConnectHost(id, axis) => self.connect_host(&ctx, id, Some(axis)),
                SidebarAction::ConnectGroup(gid) => {
                    let mut ids = Vec::new();
                    if let Some(g) = self.workspace.find_group_mut(gid) {
                        g.collect_host_ids(&mut ids);
                    }
                    for hid in ids {
                        self.connect_host(&ctx, hid, None);
                    }
                }
                SidebarAction::EditHost(id) => {
                    self.editor = NodeEditorState::edit_host(&self.workspace, id);
                    ctx.request_repaint();
                }
                SidebarAction::EditGroup(id) => {
                    self.editor = NodeEditorState::edit_group(&self.workspace, id);
                    ctx.request_repaint();
                }
                SidebarAction::NewHostIn(parent) => {
                    self.editor = Some(NodeEditorState::new_host(parent));
                    ctx.request_repaint();
                }
                SidebarAction::NewGroupIn(parent) => {
                    self.editor = Some(NodeEditorState::new_group(parent));
                    ctx.request_repaint();
                }
                SidebarAction::DeleteNode(id) => {
                    self.workspace.remove_node(id);
                    let _ = self.workspace.save();
                }
            }
        }
    }

    fn render_right_drawer(&mut self, ui: &mut egui::Ui) {
        if self.right_drawer == RightDrawer::None {
            return;
        }
        let Some(session) = self.focused_session() else {
            return;
        };

        egui::Panel::right("session_right_drawer")
            .resizable(true)
            .default_size(310.0)
            .size_range(240.0..=520.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SIDEBAR)
                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                    .inner_margin(Margin::same(10)),
            )
            .show(ui, |ui| match self.right_drawer {
                RightDrawer::Sftp => show_sftp_drawer(ui, &session, &mut self.drawer_state),
                RightDrawer::Tunnels => show_tunnels_drawer(ui, &session, &mut self.drawer_state),
                RightDrawer::None => {}
            });
    }

    fn render_center(&mut self, ui: &mut egui::Ui, modal_open: bool) {
        let ctx = ui.ctx().clone();
        let mut pending_close: Option<Uuid> = None;
        let mut pending_split: Option<(Uuid, SplitAxis)> = None;
        let mut pending_reconnect: Option<Uuid> = None;

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BG_CANVAS).inner_margin(0.0))
            .show(ui, |ui| {
                if let Some(tab_id) = self.active_tab {
                    if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) {
                        let font_size = self.workspace.terminal_font_size;
                        render_pane_node(
                            ui,
                            &mut tab.root,
                            &mut tab.focused_session,
                            &self.sessions,
                            &mut self.term_views,
                            font_size,
                            modal_open,
                            &mut pending_close,
                            &mut pending_split,
                            &mut pending_reconnect,
                        );
                        return;
                    }
                }

                // Minimalist empty workspace screen
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.26);
                    ui.label(
                        RichText::new("GhostDeck")
                            .family(egui::FontFamily::Name("ui_semibold".into()))
                            .size(30.0)
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Native SSH Connection Manager · Powered by libghostty-vt")
                            .size(14.0)
                            .color(theme::TEXT_MUTED),
                    );
                    ui.add_space(22.0);

                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let total_btn_w = 178.0 + 118.0 + 168.0 + 16.0;
                        let pad = ((ui.available_width() - total_btn_w) * 0.5).floor().max(0.0);
                        ui.add_space(pad);
                        if ui
                            .add_sized(
                                [178.0, 32.0],
                                egui::Button::new(RichText::new("Quick Connect (Ctrl+K)").size(14.0)),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            self.palette.open = true;
                            self.palette.query.clear();
                            self.palette.just_opened = true;
                            ctx.request_repaint();
                        }
                        if ui
                            .add_sized(
                                [118.0, 32.0],
                                egui::Button::new(RichText::new("+ New Host").size(14.0)),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            self.editor = Some(NodeEditorState::new_host(None));
                            ctx.request_repaint();
                        }
                        if ui
                            .add_sized(
                                [168.0, 32.0],
                                egui::Button::new(RichText::new("Import ~/.ssh/config").size(14.0)),
                            )
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            self.import_ssh_config(&ctx);
                        }
                    });

                    ui.add_space(24.0);
                    ui.horizontal(|ui| {
                        let card_w = 464.0;
                        let pad = ((ui.available_width() - card_w) * 0.5).floor().max(0.0);
                        ui.add_space(pad);
                        egui::Frame::new()
                            .fill(theme::BG_SIDEBAR)
                            .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                            .corner_radius(8)
                            .inner_margin(Margin::symmetric(18, 14))
                            .show(ui, |ui| {
                                ui.set_min_width(card_w - 36.0);
                                egui::Grid::new("shortcuts_hint")
                                    .num_columns(2)
                                    .spacing([18.0, 9.0])
                                    .min_row_height(24.0)
                                    .show(ui, |ui| {
                                        for (k, v) in [
                                            ("Ctrl+K", "Quick connect / command palette"),
                                            ("Ctrl+B", "Toggle connection tree"),
                                            ("Ctrl+Shift+D / E", "Split active session right / down"),
                                            ("Ctrl+Shift+C / V", "Copy selection / bracketed paste"),
                                            ("Ctrl + / - / 0", "Zoom / reset terminal font"),
                                        ] {
                                            egui::Frame::new()
                                                .fill(theme::BG_INPUT)
                                                .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                                                .corner_radius(4)
                                                .inner_margin(Margin::symmetric(8, 3))
                                                .show(ui, |ui| {
                                                    ui.label(
                                                        RichText::new(k)
                                                            .monospace()
                                                            .size(13.0)
                                                            .color(theme::STATUS_CYAN),
                                                    );
                                                });
                                            ui.label(
                                                RichText::new(v)
                                                    .size(14.0)
                                                    .color(theme::TEXT_SECONDARY),
                                            );
                                            ui.end_row();
                                        }
                                    });
                            });
                    });
                });
            });

        if let Some(sid) = pending_close {
            self.close_session(sid);
        }
        if let Some((sid, axis)) = pending_split {
            if let Some(sess) = self.sessions.get(&sid) {
                let host_id = sess.host_id;
                self.connect_host(&ctx, host_id, Some(axis));
            }
        }
        if let Some(sid) = pending_reconnect {
            if let Some(sess) = self.sessions.get(&sid) {
                let host_id = sess.host_id;
                self.close_session(sid);
                self.connect_host(&ctx, host_id, None);
            }
        }
    }
}

impl eframe::App for GhostDeckApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        theme::BG_CANVAS.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.capture_window_state(&ctx);

        // Auto-close panes/tabs whose SSH session exited cleanly (logout / exit / remote EOF),
        // while keeping errored sessions open so connection/auth errors remain visible.
        let closed_sessions: Vec<Uuid> = self
            .sessions
            .iter()
            .filter_map(|(id, s)| {
                let st = s.state.lock().ok()?;
                matches!(st.status, SessionStatus::Disconnected(_)).then_some(*id)
            })
            .collect();
        if !closed_sessions.is_empty() {
            for sid in closed_sessions {
                self.close_session(sid);
            }
            if self.focused_session().is_none() {
                self.right_drawer = RightDrawer::None;
            }
            ctx.request_repaint();
        }

        // Intercept window close (titlebar X, Alt+F4, taskbar close) if active SSH sessions are open
        if ctx.input(|i| i.viewport().close_requested()) && !self.confirmed_exit {
            let active = self.active_session_names();
            if !active.is_empty() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.confirm_exit_open = true;
                ctx.request_repaint();
            } else {
                let _ = self.workspace.save();
            }
        }

        self.handle_global_shortcuts(&ctx);

        let all_sessions: Vec<Arc<SessionHandle>> = self.sessions.values().cloned().collect();
        let has_session_prompt = all_sessions.iter().any(|s| {
            let st = s.state.lock().unwrap();
            st.host_key_prompt.is_some() || st.password_prompt.is_some()
        });
        let modal_open =
            has_session_prompt || self.palette.open || self.editor.is_some() || self.confirm_exit_open;

        // Render base workspace panels first so modals triggered by panel clicks appear on the same frame
        self.render_top_bar(ui);
        self.render_sidebar(ui);
        self.render_right_drawer(ui);
        self.render_center(ui, modal_open);

        // Frameless 8-way window edge resize handles + subtle 1px border when not maximised
        handle_window_resize_edges(&ctx);

        // Render active modals in Foreground order above all panels
        let _prompt_open = show_session_prompts(&ctx, &all_sessions, &mut self.auth_ui);

        let palette_action = show_command_palette(&ctx, &mut self.palette, &self.workspace);
        if let Some(act) = palette_action {
            match act {
                PaletteAction::ConnectHost(id) => self.connect_host(&ctx, id, None),
                PaletteAction::QuickConnect(target) => {
                    let settings = crate::model::config::parse_adhoc_target(&target);
                    self.spawn_session(&ctx, settings, None);
                }
            }
        }

        if let Some(mut editor) = self.editor.take() {
            let should_close = show_node_editor(&ctx, &mut editor, &mut self.workspace);
            if !should_close {
                self.editor = Some(editor);
            } else {
                ctx.request_repaint();
            }
        }

        if self.confirm_exit_open {
            let active = self.active_session_names();
            if active.is_empty() {
                self.confirm_exit_open = false;
            } else if let Some(confirm) = show_exit_confirm_modal(&ctx, &active) {
                self.confirm_exit_open = false;
                if confirm {
                    for sess in self.sessions.values() {
                        sess.disconnect();
                    }
                    let _ = self.workspace.save();
                    self.confirmed_exit = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }

        // Transient status toast
        if let Some((ref msg, until)) = self.toast {
            if ctx.input(|i| i.time) < until {
                egui::Area::new(egui::Id::unique("ghostdeck_toast"))
                    .anchor(egui::Align2::RIGHT_BOTTOM, Vec2::new(-16.0, -16.0))
                    .show(&ctx, |ui| {
                        egui::Frame::new()
                            .fill(theme::BG_ELEVATED)
                            .stroke(Stroke::new(1.0, theme::ACCENT))
                            .corner_radius(6)
                            .inner_margin(Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.label(RichText::new(msg).size(12.0).color(theme::TEXT_PRIMARY));
                            });
                    });
            } else {
                self.toast = None;
            }
        }
    }

    fn on_exit(&mut self) {
        let _ = self.workspace.save();
    }
}

#[allow(clippy::too_many_arguments)]
fn render_pane_node(
    ui: &mut egui::Ui,
    node: &mut PaneNode,
    focused: &mut Uuid,
    sessions: &HashMap<Uuid, Arc<SessionHandle>>,
    term_views: &mut HashMap<Uuid, TerminalViewState>,
    font_size: f32,
    modal_open: bool,
    pending_close: &mut Option<Uuid>,
    pending_split: &mut Option<(Uuid, SplitAxis)>,
    pending_reconnect: &mut Option<Uuid>,
) {
    match node {
        PaneNode::Leaf(session_id) => {
            let sid = *session_id;
            let is_focused = *focused == sid;
            let Some(session) = sessions.get(&sid) else {
                return;
            };
            let view_state = term_views.entry(sid).or_default();

            let border = if is_focused {
                Stroke::new(1.0, theme::BORDER_STRONG)
            } else {
                Stroke::new(1.0, theme::BORDER_SUBTLE)
            };

            egui::Frame::new()
                .fill(theme::BG_CANVAS)
                .stroke(border)
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        // Ultra-thin pane status header
                        let (status, fwd_count) = {
                            let st = session.state.lock().unwrap();
                            let active_fwds = st.forwards.iter().filter(|f| f.active).count();
                            (st.status.clone(), active_fwds)
                        };
                        egui::Frame::new()
                            .fill(theme::BG_SIDEBAR)
                            .inner_margin(Margin::symmetric(8, 3))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("●")
                                            .size(10.0)
                                            .color(status_color(&status)),
                                    );
                                    ui.label(
                                        RichText::new(&session.display_name)
                                            .strong()
                                            .size(13.0)
                                            .color(if is_focused {
                                                theme::TEXT_PRIMARY
                                            } else {
                                                theme::TEXT_SECONDARY
                                            }),
                                    );
                                    ui.label(
                                        RichText::new(&session.target_summary)
                                            .monospace()
                                            .size(12.0)
                                            .color(theme::TEXT_MUTED),
                                    );
                                    if fwd_count > 0 {
                                        ui.label(
                                            RichText::new(format!("[{fwd_count} fwd]"))
                                                .monospace()
                                                .size(12.0)
                                                .color(theme::STATUS_CYAN),
                                        );
                                    }

                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.spacing_mut().item_spacing.x = 2.0;
                                            if icon_pill_button(ui, "×", 14.0, "Close pane") {
                                                *pending_close = Some(sid);
                                            }
                                            if !status.is_connected()
                                                && subtle_pill_button(
                                                    ui,
                                                    "Reconnect",
                                                    false,
                                                    "Reconnect SSH session",
                                                )
                                            {
                                                *pending_reconnect = Some(sid);
                                            }
                                            if icon_pill_button(
                                                ui,
                                                "⬓",
                                                13.0,
                                                "Split Down (Ctrl+Shift+E)",
                                            ) {
                                                *pending_split = Some((sid, SplitAxis::Vertical));
                                            }
                                            if icon_pill_button(
                                                ui,
                                                "◫",
                                                13.0,
                                                "Split Right (Ctrl+Shift+D)",
                                            ) {
                                                *pending_split = Some((sid, SplitAxis::Horizontal));
                                            }
                                        },
                                    );
                                });
                            });

                        let clicked = show_terminal_pane(
                            ui,
                            session,
                            view_state,
                            font_size,
                            is_focused,
                            modal_open,
                        );
                        if clicked {
                            *focused = sid;
                        }
                    });
                });
        }
        PaneNode::Split {
            id,
            axis,
            ratio,
            first,
            second,
        } => {
            let total_rect = ui.available_rect_before_wrap();
            let splitter_thickness = 4.0;

            match axis {
                SplitAxis::Horizontal => {
                    let first_w = ((total_rect.width() - splitter_thickness) * *ratio).max(120.0);
                    let first_rect = egui::Rect::from_min_size(
                        total_rect.min,
                        Vec2::new(first_w, total_rect.height()),
                    );
                    let split_rect = egui::Rect::from_min_size(
                        egui::Pos2::new(first_rect.right(), total_rect.top()),
                        Vec2::new(splitter_thickness, total_rect.height()),
                    );
                    let second_rect = egui::Rect::from_min_max(
                        egui::Pos2::new(split_rect.right(), total_rect.top()),
                        total_rect.max,
                    );

                    let mut ui1 = ui.new_child(egui::UiBuilder::new().max_rect(first_rect));
                    render_pane_node(
                        &mut ui1,
                        first,
                        focused,
                        sessions,
                        term_views,
                        font_size,
                        modal_open,
                        pending_close,
                        pending_split,
                        pending_reconnect,
                    );

                    let sep = ui.interact(split_rect, ui.make_persistent_id(id), Sense::drag());
                    if sep.dragged() {
                        *ratio = (*ratio + sep.drag_delta().x / total_rect.width().max(1.0))
                            .clamp(0.15, 0.85);
                    }
                    ui.painter().rect_filled(
                        split_rect,
                        0.0,
                        if sep.hovered() || sep.dragged() {
                            theme::ACCENT
                        } else {
                            theme::BORDER_SUBTLE
                        },
                    );

                    let mut ui2 = ui.new_child(egui::UiBuilder::new().max_rect(second_rect));
                    render_pane_node(
                        &mut ui2,
                        second,
                        focused,
                        sessions,
                        term_views,
                        font_size,
                        modal_open,
                        pending_close,
                        pending_split,
                        pending_reconnect,
                    );
                }
                SplitAxis::Vertical => {
                    let first_h = ((total_rect.height() - splitter_thickness) * *ratio).max(80.0);
                    let first_rect = egui::Rect::from_min_size(
                        total_rect.min,
                        Vec2::new(total_rect.width(), first_h),
                    );
                    let split_rect = egui::Rect::from_min_size(
                        egui::Pos2::new(total_rect.left(), first_rect.bottom()),
                        Vec2::new(total_rect.width(), splitter_thickness),
                    );
                    let second_rect = egui::Rect::from_min_max(
                        egui::Pos2::new(total_rect.left(), split_rect.bottom()),
                        total_rect.max,
                    );

                    let mut ui1 = ui.new_child(egui::UiBuilder::new().max_rect(first_rect));
                    render_pane_node(
                        &mut ui1,
                        first,
                        focused,
                        sessions,
                        term_views,
                        font_size,
                        modal_open,
                        pending_close,
                        pending_split,
                        pending_reconnect,
                    );

                    let sep = ui.interact(split_rect, ui.make_persistent_id(id), Sense::drag());
                    if sep.dragged() {
                        *ratio = (*ratio + sep.drag_delta().y / total_rect.height().max(1.0))
                            .clamp(0.15, 0.85);
                    }
                    ui.painter().rect_filled(
                        split_rect,
                        0.0,
                        if sep.hovered() || sep.dragged() {
                            theme::ACCENT
                        } else {
                            theme::BORDER_SUBTLE
                        },
                    );

                    let mut ui2 = ui.new_child(egui::UiBuilder::new().max_rect(second_rect));
                    render_pane_node(
                        &mut ui2,
                        second,
                        focused,
                        sessions,
                        term_views,
                        font_size,
                        modal_open,
                        pending_close,
                        pending_split,
                        pending_reconnect,
                    );
                }
            }
        }
    }
}

fn node_matches_filter(node: &TreeNode, filter: &str) -> bool {
    if filter.is_empty() {
        return true;
    }
    match node {
        TreeNode::Host(h) => {
            h.name.to_lowercase().contains(filter) || h.hostname.to_lowercase().contains(filter)
        }
        TreeNode::Group(g) => {
            g.name.to_lowercase().contains(filter)
                || g.children.iter().any(|c| node_matches_filter(c, filter))
        }
    }
}

fn render_tree_node(
    ui: &mut egui::Ui,
    node: &mut TreeNode,
    filter: &str,
    connected_hosts: &[Uuid],
    depth: usize,
    action: &mut Option<SidebarAction>,
) {
    if !node_matches_filter(node, filter) {
        return;
    }
    let indent = depth as f32 * 14.0;

    match node {
        TreeNode::Group(g) => render_group_row(ui, g, filter, connected_hosts, depth, indent, action),
        TreeNode::Host(h) => render_host_row(ui, h, connected_hosts, indent, action),
    }
}

fn render_group_row(
    ui: &mut egui::Ui,
    group: &mut GroupNode,
    filter: &str,
    connected_hosts: &[Uuid],
    depth: usize,
    indent: f32,
    action: &mut Option<SidebarAction>,
) {
    let count = group.host_count();
    let tag_color = group
        .settings
        .color_tag
        .as_deref()
        .and_then(theme::parse_hex_color)
        .unwrap_or(theme::TEXT_MUTED);

    let row_h = 28.0;
    let (rect, resp) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), row_h),
        Sense::click(),
    );
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hovered = resp.hovered();

    if hovered {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(5), theme::BG_HOVER);
    }

    let arrow = if group.expanded || !filter.is_empty() {
        "▾"
    } else {
        "▸"
    };
    let painter = ui.painter();
    painter.text(
        egui::Pos2::new(rect.left() + 6.0 + indent, rect.center().y.round()),
        egui::Align2::LEFT_CENTER,
        format!("{arrow}  {}", group.name),
        egui::FontId::proportional(14.0),
        if hovered {
            Color32::WHITE
        } else {
            theme::TEXT_PRIMARY
        },
    );

    // Right-aligned tag dot + host count
    painter.text(
        egui::Pos2::new(rect.right() - 8.0, rect.center().y.round()),
        egui::Align2::RIGHT_CENTER,
        format!("{count}"),
        egui::FontId::monospace(12.0),
        if hovered {
            theme::TEXT_SECONDARY
        } else {
            theme::TEXT_MUTED
        },
    );
    painter.circle_filled(
        egui::Pos2::new(rect.right() - 26.0, rect.center().y),
        3.2,
        tag_color,
    );

    if resp.clicked() {
        group.expanded = !group.expanded;
    }

    resp.context_menu(|ui| {
        if ui.button("Connect All in Group").clicked() {
            *action = Some(SidebarAction::ConnectGroup(group.id));
            ui.close();
        }
        ui.separator();
        if ui.button("New Host in Group").clicked() {
            *action = Some(SidebarAction::NewHostIn(Some(group.id)));
            ui.close();
        }
        if ui.button("New Subgroup").clicked() {
            *action = Some(SidebarAction::NewGroupIn(Some(group.id)));
            ui.close();
        }
        if ui.button("Group Settings (Inherited)").clicked() {
            *action = Some(SidebarAction::EditGroup(group.id));
            ui.close();
        }
        ui.separator();
        if ui
            .button(RichText::new("Delete Group").color(theme::STATUS_RED))
            .clicked()
        {
            *action = Some(SidebarAction::DeleteNode(group.id));
            ui.close();
        }
    });

    if group.expanded || !filter.is_empty() {
        for child in &mut group.children {
            render_tree_node(ui, child, filter, connected_hosts, depth + 1, action);
        }
    }
}

fn render_host_row(
    ui: &mut egui::Ui,
    host: &HostNode,
    connected_hosts: &[Uuid],
    indent: f32,
    action: &mut Option<SidebarAction>,
) {
    let is_live = connected_hosts.contains(&host.id);
    let dot_col = if is_live {
        theme::STATUS_GREEN
    } else {
        host.overrides
            .color_tag
            .as_deref()
            .and_then(theme::parse_hex_color)
            .unwrap_or(Color32::from_rgb(0x47, 0x51, 0x69))
    };

    let row_h = 28.0;
    let (rect, resp) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), row_h),
        Sense::click(),
    );
    let resp = resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(format!("{} (double-click to connect)", host.hostname));
    let hovered = resp.hovered();

    if hovered {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(5), theme::BG_HOVER);
    }

    let painter = ui.painter();
    painter.circle_filled(
        egui::Pos2::new(rect.left() + 14.0 + indent, rect.center().y),
        3.5,
        dot_col,
    );
    painter.text(
        egui::Pos2::new(rect.left() + 25.0 + indent, rect.center().y.round()),
        egui::Align2::LEFT_CENTER,
        &host.name,
        egui::FontId::proportional(14.0),
        if is_live || hovered {
            theme::TEXT_PRIMARY
        } else {
            theme::TEXT_SECONDARY
        },
    );

    if resp.double_clicked() {
        *action = Some(SidebarAction::ConnectHost(host.id));
    }

    resp.context_menu(|ui| {
        if ui.button("Connect").clicked() {
            *action = Some(SidebarAction::ConnectHost(host.id));
            ui.close();
        }
        if ui.button("Open in Split Right").clicked() {
            *action = Some(SidebarAction::SplitConnectHost(host.id, SplitAxis::Horizontal));
            ui.close();
        }
        if ui.button("Open in Split Down").clicked() {
            *action = Some(SidebarAction::SplitConnectHost(host.id, SplitAxis::Vertical));
            ui.close();
        }
        ui.separator();
        if ui.button("Properties").clicked() {
            *action = Some(SidebarAction::EditHost(host.id));
            ui.close();
        }
        if ui
            .button(RichText::new("Delete Host").color(theme::STATUS_RED))
            .clicked()
        {
            *action = Some(SidebarAction::DeleteNode(host.id));
            ui.close();
        }
    });
}

fn icon_pill_button(ui: &mut egui::Ui, glyph: &str, size: f32, tooltip: &str) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(28.0, 26.0), Sense::click());
    let resp = resp
        .on_hover_text(tooltip)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(5), theme::BG_HOVER);
    }
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        glyph,
        egui::FontId::proportional(size),
        if resp.hovered() {
            theme::TEXT_PRIMARY
        } else {
            theme::TEXT_SECONDARY
        },
    );
    resp.clicked()
}

fn subtle_pill_button(ui: &mut egui::Ui, label: &str, active: bool, tooltip: &str) -> bool {
    let w = (label.len() as f32 * 7.6 + 20.0).max(52.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 26.0), Sense::click());
    let resp = resp
        .on_hover_text(tooltip)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let fill = if active {
        theme::ACCENT_SOFT
    } else if resp.hovered() {
        theme::BG_HOVER
    } else {
        theme::BG_ELEVATED
    };
    let stroke = if active {
        Stroke::new(1.0, theme::ACCENT)
    } else if resp.hovered() {
        Stroke::new(1.0, theme::BORDER_STRONG)
    } else {
        Stroke::new(1.0, theme::BORDER_SUBTLE)
    };
    ui.painter().rect(
        rect,
        egui::CornerRadius::same(5),
        fill,
        stroke,
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        egui::Pos2::new(rect.center().x.round(), rect.center().y.round()),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(13.0),
        if active || resp.hovered() {
            theme::TEXT_PRIMARY
        } else {
            theme::TEXT_SECONDARY
        },
    );
    resp.clicked()
}

#[derive(Clone, Copy)]
enum WindowBtnKind {
    Minimize,
    Maximize,
    Restore,
    Close,
}

fn window_caption_button(ui: &mut egui::Ui, kind: WindowBtnKind, tooltip: &str) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(46.0, 40.0), Sense::click());
    let resp = resp
        .on_hover_text(tooltip)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let is_close = matches!(kind, WindowBtnKind::Close);
    if resp.hovered() {
        let bg = if is_close {
            theme::CLOSE_HOVER_BG
        } else {
            theme::BG_HOVER
        };
        ui.painter().rect_filled(rect, 0.0, bg);
    }

    // Pixel-aligned crisp vector window icons (zero Unicode font baseline drift)
    let stroke_color = if resp.hovered() {
        Color32::WHITE
    } else {
        theme::TEXT_SECONDARY
    };
    let stroke = Stroke::new(1.15, stroke_color);
    let c = rect.center();
    let cx = c.x.round();
    let cy = c.y.round();
    let painter = ui.painter();

    match kind {
        WindowBtnKind::Minimize => {
            painter.line_segment(
                [egui::Pos2::new(cx - 5.0, cy), egui::Pos2::new(cx + 5.0, cy)],
                stroke,
            );
        }
        WindowBtnKind::Maximize => {
            let box_rect = egui::Rect::from_center_size(egui::Pos2::new(cx, cy), Vec2::splat(10.0));
            painter.rect_stroke(box_rect, 0.5, stroke, egui::StrokeKind::Inside);
        }
        WindowBtnKind::Restore => {
            let front = egui::Rect::from_min_size(
                egui::Pos2::new(cx - 5.0, cy - 3.0),
                Vec2::splat(8.0),
            );
            painter.rect_stroke(front, 0.5, stroke, egui::StrokeKind::Inside);
            // Back offset top-right corner
            painter.line_segment(
                [
                    egui::Pos2::new(cx - 2.0, cy - 5.0),
                    egui::Pos2::new(cx + 5.0, cy - 5.0),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::Pos2::new(cx + 5.0, cy - 5.0),
                    egui::Pos2::new(cx + 5.0, cy + 2.0),
                ],
                stroke,
            );
        }
        WindowBtnKind::Close => {
            painter.line_segment(
                [
                    egui::Pos2::new(cx - 4.5, cy - 4.5),
                    egui::Pos2::new(cx + 4.5, cy + 4.5),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    egui::Pos2::new(cx + 4.5, cy - 4.5),
                    egui::Pos2::new(cx - 4.5, cy + 4.5),
                ],
                stroke,
            );
        }
    }

    resp.clicked()
}

fn handle_window_resize_edges(ctx: &egui::Context) {
    let is_maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    if is_maximized {
        return;
    }

    let rect = ctx.viewport_rect();
    // Draw a subtle 1px border around the frameless window so it separates cleanly from dark wallpapers
    ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::unique("frameless_window_border"),
    ))
    .rect_stroke(
        rect,
        0.0,
        Stroke::new(1.0, theme::BORDER_STRONG),
        egui::StrokeKind::Inside,
    );

    let pointer_pos = ctx.input(|i| i.pointer.hover_pos());
    let primary_pressed = ctx.input(|i| i.pointer.primary_pressed());
    let Some(pos) = pointer_pos else {
        return;
    };

    let edge = 5.0;
    let corner = 12.0;
    let left = pos.x <= rect.left() + edge;
    let right = pos.x >= rect.right() - edge;
    let top = pos.y <= rect.top() + edge;
    let bottom = pos.y >= rect.bottom() - edge;

    let left_c = pos.x <= rect.left() + corner;
    let right_c = pos.x >= rect.right() - corner;
    let top_c = pos.y <= rect.top() + corner;
    let bottom_c = pos.y >= rect.bottom() - corner;

    use egui::{CursorIcon, ResizeDirection, ViewportCommand};
    let hit = if (top_c && left_c) && (top || left) {
        Some((ResizeDirection::NorthWest, CursorIcon::ResizeNwSe))
    } else if (top_c && right_c) && (top || right) {
        Some((ResizeDirection::NorthEast, CursorIcon::ResizeNeSw))
    } else if (bottom_c && left_c) && (bottom || left) {
        Some((ResizeDirection::SouthWest, CursorIcon::ResizeNeSw))
    } else if (bottom_c && right_c) && (bottom || right) {
        Some((ResizeDirection::SouthEast, CursorIcon::ResizeNwSe))
    } else if top {
        Some((ResizeDirection::North, CursorIcon::ResizeVertical))
    } else if bottom {
        Some((ResizeDirection::South, CursorIcon::ResizeVertical))
    } else if left {
        Some((ResizeDirection::West, CursorIcon::ResizeHorizontal))
    } else if right {
        Some((ResizeDirection::East, CursorIcon::ResizeHorizontal))
    } else {
        None
    };

    if let Some((dir, cursor)) = hit {
        ctx.set_cursor_icon(cursor);
        if primary_pressed {
            ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
        }
    }
}

fn status_color(status: &SessionStatus) -> Color32 {
    match status {
        SessionStatus::Connected => theme::STATUS_GREEN,
        SessionStatus::Connecting(_)
        | SessionStatus::AwaitingHostKey
        | SessionStatus::AwaitingAuth => theme::STATUS_AMBER,
        SessionStatus::Disconnected(_) => theme::TEXT_MUTED,
        SessionStatus::Error(_) => theme::STATUS_RED,
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let truncated: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{truncated}…")
    }
}

/// Configure native Windows HWND properties to eliminate resize flash/jitter and keep GPU usage low:
/// - Solid `#0B0D11` background brush matching `theme::BG_CANVAS`
/// - Native Windows 11 dark DWM mode & rounded corners
/// - Strip `CS_HREDRAW | CS_VREDRAW`, suppress `WM_ERASEBKGND`, and pin `WM_NCCALCSIZE` top-left
/// - Pace BOTH `WM_SIZE` and `WM_PAINT` during active border drags to ~60 Hz (with trailing flush
///   and immediate flush on release) for smooth live resize without 240Hz DX12 ResizeBuffers spikes
fn configure_win32_window(cc: &eframe::CreationContext<'_>) {
    #[cfg(not(windows))]
    {
        let _ = cc;
    }

    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use std::ffi::c_void;
        use std::sync::OnceLock;
        use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
        use std::time::Instant;
        use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows_sys::Win32::Graphics::Dwm::{
            DWMWCP_ROUND, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
            DwmSetWindowAttribute,
        };
        use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, ValidateRect};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CS_HREDRAW, CS_VREDRAW, CallWindowProcW, GCL_STYLE, GCLP_HBRBACKGROUND, GWLP_WNDPROC,
            GetClassLongPtrW, KillTimer, SIZE_RESTORED, SetClassLongPtrW, SetTimer,
            SetWindowLongPtrW, WM_ENTERSIZEMOVE, WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_NCCALCSIZE,
            WM_PAINT, WM_SIZE, WM_TIMER, WNDPROC, WVR_ALIGNLEFT, WVR_ALIGNTOP,
        };

        const RESIZE_FLUSH_TIMER_ID: usize = 0x4744_5253; // "GDRS"
        const MIN_LIVE_RESIZE_INTERVAL_MS: u64 = 16; // ~60 Hz cap during active border drag

        static ORIG_WNDPROC: AtomicIsize = AtomicIsize::new(0);
        static IN_SIZE_MOVE: AtomicBool = AtomicBool::new(false);
        static LAST_RESIZE_MS: AtomicU64 = AtomicU64::new(0);
        static PENDING_RESIZE_LPARAM: AtomicIsize = AtomicIsize::new(0);
        static EPOCH: OnceLock<Instant> = OnceLock::new();

        fn now_ms() -> u64 {
            EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
        }

        unsafe extern "system" fn ghostdeck_wndproc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            let orig_ptr = ORIG_WNDPROC.load(Ordering::Acquire);
            let orig: WNDPROC = if orig_ptr != 0 {
                Some(unsafe { std::mem::transmute(orig_ptr) })
            } else {
                None
            };

            match msg {
                WM_ERASEBKGND => return 1,
                WM_ENTERSIZEMOVE => {
                    IN_SIZE_MOVE.store(true, Ordering::Release);
                    PENDING_RESIZE_LPARAM.store(0, Ordering::Release);
                    LAST_RESIZE_MS.store(0, Ordering::Release);
                }
                WM_EXITSIZEMOVE => {
                    IN_SIZE_MOVE.store(false, Ordering::Release);
                    unsafe {
                        let _ = KillTimer(hwnd, RESIZE_FLUSH_TIMER_ID);
                    }
                    let res = unsafe { CallWindowProcW(orig, hwnd, msg, wparam, lparam) };
                    let pending = PENDING_RESIZE_LPARAM.swap(0, Ordering::AcqRel);
                    if pending != 0 {
                        unsafe {
                            CallWindowProcW(orig, hwnd, WM_SIZE, SIZE_RESTORED as usize, pending);
                        }
                    }
                    return res;
                }
                WM_TIMER if wparam == RESIZE_FLUSH_TIMER_ID => {
                    unsafe {
                        let _ = KillTimer(hwnd, RESIZE_FLUSH_TIMER_ID);
                    }
                    let pending = PENDING_RESIZE_LPARAM.swap(0, Ordering::AcqRel);
                    if pending != 0 {
                        LAST_RESIZE_MS.store(now_ms(), Ordering::Release);
                        unsafe {
                            CallWindowProcW(orig, hwnd, WM_SIZE, SIZE_RESTORED as usize, pending);
                        }
                    }
                    return 0;
                }
                WM_PAINT if IN_SIZE_MOVE.load(Ordering::Acquire) => {
                    // While a deferred WM_SIZE is pending inside the 16ms budget, validate the
                    // client rect so Windows doesn't trigger extra DX12 Suboptimal/ResizeBuffers passes.
                    let t = now_ms();
                    let last = LAST_RESIZE_MS.load(Ordering::Acquire);
                    if last != 0 && t.saturating_sub(last) < MIN_LIVE_RESIZE_INTERVAL_MS {
                        unsafe {
                            ValidateRect(hwnd, std::ptr::null());
                        }
                        return 0;
                    }
                }
                WM_SIZE if IN_SIZE_MOVE.load(Ordering::Acquire) && wparam == SIZE_RESTORED as usize => {
                    let t = now_ms();
                    let last = LAST_RESIZE_MS.load(Ordering::Acquire);
                    if last != 0 && t.saturating_sub(last) < MIN_LIVE_RESIZE_INTERVAL_MS {
                        PENDING_RESIZE_LPARAM.store(lparam, Ordering::Release);
                        unsafe {
                            SetTimer(hwnd, RESIZE_FLUSH_TIMER_ID, 18, None);
                        }
                        return 0;
                    }
                    LAST_RESIZE_MS.store(t, Ordering::Release);
                    PENDING_RESIZE_LPARAM.store(0, Ordering::Release);
                    unsafe {
                        let _ = KillTimer(hwnd, RESIZE_FLUSH_TIMER_ID);
                    }
                }
                WM_NCCALCSIZE if wparam != 0 => {
                    let res = unsafe { CallWindowProcW(orig, hwnd, msg, wparam, lparam) };
                    if res == 0 {
                        return (WVR_ALIGNTOP | WVR_ALIGNLEFT) as LRESULT;
                    }
                    return res;
                }
                _ => {}
            }

            unsafe { CallWindowProcW(orig, hwnd, msg, wparam, lparam) }
        }

        let Ok(handle) = cc.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else {
            return;
        };
        let hwnd = win32.hwnd.get() as HWND;

        unsafe {
            // Match theme::BG_CANVAS (#0B0D11 -> COLORREF 0x00BBGGRR)
            let brush = CreateSolidBrush(0x0011_0D0B);
            if !brush.is_null() {
                SetClassLongPtrW(hwnd, GCLP_HBRBACKGROUND, brush as isize);
            }

            // Stop Win32 from discarding/invalidating top-left client bits on resize
            let cls_style = GetClassLongPtrW(hwnd, GCL_STYLE);
            let new_style = cls_style & !((CS_HREDRAW | CS_VREDRAW) as usize);
            SetClassLongPtrW(hwnd, GCL_STYLE, new_style as isize);

            // Install lightweight WndProc subclass once
            if ORIG_WNDPROC.load(Ordering::Acquire) == 0 {
                let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, ghostdeck_wndproc as *const () as isize);
                ORIG_WNDPROC.store(prev, Ordering::Release);
            }

            let dark_mode: i32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
                (&dark_mode as *const i32).cast::<c_void>(),
                std::mem::size_of::<i32>() as u32,
            );

            let corner_pref: i32 = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&corner_pref as *const i32).cast::<c_void>(),
                std::mem::size_of::<i32>() as u32,
            );
        }
    }
}
