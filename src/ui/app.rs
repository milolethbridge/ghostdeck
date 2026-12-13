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
    show_node_editor, show_session_prompts,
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
    toast: Option<(String, f64)>,
}

impl GhostDeckApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply_theme(&cc.egui_ctx);
        let workspace = Workspace::load_or_default();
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
            toast: None,
        }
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
        }
        if ctrl && ctx.input(|i| i.key_pressed(Key::Minus)) {
            self.workspace.terminal_font_size = (self.workspace.terminal_font_size - 1.0).max(10.0);
        }
    }

    fn render_top_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("top_tab_bar")
            .exact_size(38.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SIDEBAR)
                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                    .inner_margin(Margin::symmetric(8, 5)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    // Sidebar toggle
                    let sb_btn = egui::Button::new(
                        RichText::new(if self.sidebar_open { "◧" } else { "☰" })
                            .size(14.0)
                            .color(theme::TEXT_SECONDARY),
                    )
                    .fill(Color32::TRANSPARENT)
                    .stroke(Stroke::NONE);
                    if ui
                        .add(sb_btn)
                        .on_hover_text("Toggle Sidebar (Ctrl+B)")
                        .clicked()
                    {
                        self.sidebar_open = !self.sidebar_open;
                    }

                    ui.label(
                        RichText::new("GHOSTDECK")
                            .strong()
                            .size(11.5)
                            .color(theme::TEXT_MUTED),
                    );
                    ui.separator();

                    // Active session tabs
                    let mut tab_to_select = None;
                    let mut tab_to_close = None;

                    ScrollArea::horizontal()
                        .id_salt("tabs_scroll")
                        .max_width((ui.available_width() - 250.0).max(120.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                for tab in &self.tabs {
                                    let is_active = self.active_tab == Some(tab.id);
                                    let (label, dot_color) =
                                        if let Some(s) = self.sessions.get(&tab.focused_session) {
                                            let st = s.state.lock().unwrap();
                                            let title = if !st.remote_title.is_empty() {
                                                format!("{} - {}", s.display_name, st.remote_title)
                                            } else {
                                                s.display_name.clone()
                                            };
                                            let dot = status_color(&st.status);
                                            (title, dot)
                                        } else {
                                            ("Session".to_string(), theme::TEXT_MUTED)
                                        };

                                    let fill = if is_active {
                                        theme::BG_SELECTED
                                    } else {
                                        theme::BG_ELEVATED
                                    };
                                    let stroke = if is_active {
                                        Stroke::new(1.0, theme::ACCENT)
                                    } else {
                                        Stroke::new(1.0, theme::BORDER_SUBTLE)
                                    };

                                    egui::Frame::new()
                                        .fill(fill)
                                        .stroke(stroke)
                                        .corner_radius(5)
                                        .inner_margin(Margin::symmetric(8, 3))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(RichText::new("●").size(9.0).color(dot_color));
                                                let lbl = ui
                                                    .add(
                                                        egui::Label::new(
                                                            RichText::new(truncate_str(&label, 28))
                                                                .size(12.0)
                                                                .color(if is_active {
                                                                    theme::TEXT_PRIMARY
                                                                } else {
                                                                    theme::TEXT_SECONDARY
                                                                }),
                                                        )
                                                        .sense(Sense::click()),
                                                    );
                                                if lbl.clicked() {
                                                    tab_to_select = Some(tab.id);
                                                }
                                                let close_btn = ui.add(
                                                    egui::Button::new(
                                                        RichText::new("×")
                                                            .size(13.0)
                                                            .color(theme::TEXT_MUTED),
                                                    )
                                                    .fill(Color32::TRANSPARENT)
                                                    .stroke(Stroke::NONE)
                                                    .min_size(Vec2::new(14.0, 14.0)),
                                                );
                                                if close_btn.clicked() {
                                                    tab_to_close = Some(tab.id);
                                                }
                                            });
                                        });
                                }
                            });
                        });

                    if let Some(tid) = tab_to_select {
                        self.active_tab = Some(tid);
                    }
                    if let Some(tid) = tab_to_close {
                        self.close_tab(tid);
                    }

                    // Right-side minimal utility actions
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button(RichText::new("Ctrl+K").size(11.5).color(theme::TEXT_SECONDARY))
                            .on_hover_text("Quick Connect / Command Palette")
                            .clicked()
                        {
                            self.palette.open = true;
                            self.palette.query.clear();
                            self.palette.just_opened = true;
                        }

                        let has_session = self.focused_session().is_some();
                        if has_session {
                            let tunnels_active = self.right_drawer == RightDrawer::Tunnels;
                            if ui
                                .selectable_label(tunnels_active, RichText::new("Tunnels").size(11.5))
                                .clicked()
                            {
                                self.right_drawer = if tunnels_active {
                                    RightDrawer::None
                                } else {
                                    RightDrawer::Tunnels
                                };
                            }

                            let sftp_active = self.right_drawer == RightDrawer::Sftp;
                            if ui
                                .selectable_label(sftp_active, RichText::new("SFTP").size(11.5))
                                .clicked()
                            {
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

                // Action row
                ui.horizontal(|ui| {
                    if ui.small_button("+ Host").clicked() {
                        action = Some(SidebarAction::NewHostIn(None));
                    }
                    if ui.small_button("+ Group").clicked() {
                        action = Some(SidebarAction::NewGroupIn(None));
                    }
                    if ui
                        .small_button("Import")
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
                                .size(11.5)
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
                            .size(28.0)
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Native SSH Connection Manager · Powered by libghostty-vt")
                            .size(13.0)
                            .color(theme::TEXT_MUTED),
                    );
                    ui.add_space(20.0);

                    ui.horizontal(|ui| {
                        let total_btn_w = 390.0;
                        let pad = ((ui.available_width() - total_btn_w) * 0.5).max(0.0);
                        ui.add_space(pad);
                        if ui.button("Quick Connect (Ctrl+K)").clicked() {
                            self.palette.open = true;
                            self.palette.query.clear();
                            self.palette.just_opened = true;
                            ctx.request_repaint();
                        }
                        if ui.button("+ New Host").clicked() {
                            self.editor = Some(NodeEditorState::new_host(None));
                            ctx.request_repaint();
                        }
                        if ui.button("Import ~/.ssh/config").clicked() {
                            self.import_ssh_config(&ctx);
                        }
                    });

                    ui.add_space(26.0);
                    ui.horizontal(|ui| {
                        let card_w = 410.0;
                        let pad = ((ui.available_width() - card_w) * 0.5).max(0.0);
                        ui.add_space(pad);
                        egui::Frame::new()
                            .fill(theme::BG_SIDEBAR)
                            .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                            .corner_radius(8)
                            .inner_margin(Margin::symmetric(18, 12))
                            .show(ui, |ui| {
                                ui.set_min_width(card_w - 36.0);
                                egui::Grid::new("shortcuts_hint")
                                    .num_columns(2)
                                    .spacing([20.0, 5.0])
                                    .show(ui, |ui| {
                                        for (k, v) in [
                                            ("Ctrl+K", "Quick connect / command palette"),
                                            ("Ctrl+B", "Toggle connection tree"),
                                            ("Ctrl+Shift+D / E", "Split active session right / down"),
                                            ("Ctrl+Shift+C / V", "Copy selection / bracketed paste"),
                                            ("Ctrl + / -", "Zoom terminal font"),
                                        ] {
                                            ui.label(
                                                RichText::new(k)
                                                    .monospace()
                                                    .size(11.5)
                                                    .color(theme::STATUS_CYAN),
                                            );
                                            ui.label(
                                                RichText::new(v)
                                                    .size(11.5)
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
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.handle_global_shortcuts(&ctx);

        let all_sessions: Vec<Arc<SessionHandle>> = self.sessions.values().cloned().collect();
        let has_session_prompt = all_sessions.iter().any(|s| {
            let st = s.state.lock().unwrap();
            st.host_key_prompt.is_some() || st.password_prompt.is_some()
        });
        let modal_open = has_session_prompt || self.palette.open || self.editor.is_some();

        // Render base workspace panels first so modals triggered by panel clicks appear on the same frame
        self.render_top_bar(ui);
        self.render_sidebar(ui);
        self.render_right_drawer(ui);
        self.render_center(ui, modal_open);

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
                                            .size(9.0)
                                            .color(status_color(&status)),
                                    );
                                    ui.label(
                                        RichText::new(&session.display_name)
                                            .strong()
                                            .size(11.5)
                                            .color(if is_focused {
                                                theme::TEXT_PRIMARY
                                            } else {
                                                theme::TEXT_SECONDARY
                                            }),
                                    );
                                    ui.label(
                                        RichText::new(&session.target_summary)
                                            .monospace()
                                            .size(11.0)
                                            .color(theme::TEXT_MUTED),
                                    );
                                    if fwd_count > 0 {
                                        ui.label(
                                            RichText::new(format!("[{fwd_count} fwd]"))
                                                .monospace()
                                                .size(10.5)
                                                .color(theme::STATUS_CYAN),
                                        );
                                    }

                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .small_button("×")
                                                .on_hover_text("Close pane")
                                                .clicked()
                                            {
                                                *pending_close = Some(sid);
                                            }
                                            if !status.is_connected()
                                                && ui
                                                    .small_button("Reconnect")
                                                    .clicked()
                                            {
                                                *pending_reconnect = Some(sid);
                                            }
                                            if ui
                                                .small_button("⬓")
                                                .on_hover_text("Split Down (Ctrl+Shift+E)")
                                                .clicked()
                                            {
                                                *pending_split = Some((sid, SplitAxis::Vertical));
                                            }
                                            if ui
                                                .small_button("◫")
                                                .on_hover_text("Split Right (Ctrl+Shift+D)")
                                                .clicked()
                                            {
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

    let row = ui.horizontal(|ui| {
        ui.add_space(indent);
        let arrow = if group.expanded || !filter.is_empty() {
            "▾"
        } else {
            "▸"
        };
        let resp = ui.add(
            egui::Button::new(
                RichText::new(format!("{arrow}  {}", group.name))
                    .size(12.5)
                    .strong()
                    .color(theme::TEXT_PRIMARY),
            )
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE),
        );
        if resp.clicked() {
            group.expanded = !group.expanded;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                RichText::new(format!("{count}"))
                    .monospace()
                    .size(10.5)
                    .color(theme::TEXT_MUTED),
            );
            ui.label(RichText::new("●").size(8.0).color(tag_color));
        });
        resp
    });

    row.inner.context_menu(|ui| {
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
            .unwrap_or(Color32::from_rgb(0x3B, 0x42, 0x56))
    };

    let row = ui.horizontal(|ui| {
        ui.add_space(indent + 10.0);
        ui.label(RichText::new("●").size(8.5).color(dot_col));
        let resp = ui.add(
            egui::Button::new(
                RichText::new(&host.name)
                    .size(12.5)
                    .color(if is_live {
                        theme::TEXT_PRIMARY
                    } else {
                        theme::TEXT_SECONDARY
                    }),
            )
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE),
        );
        if resp.double_clicked() || resp.clicked() {
            // Single click selects / double click connects; keep single-click snappy via right-click or double-click
            if resp.double_clicked() {
                *action = Some(SidebarAction::ConnectHost(host.id));
            }
        }
        resp
    });

    row.inner
        .on_hover_text(format!("{} (double-click to connect)", host.hostname))
        .context_menu(|ui| {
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
