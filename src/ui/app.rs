//! Main GhostDeck application shell: top tab strip, collapsible RDCMan-style tree sidebar,
//! recursive split panes, GPU `libghostty-vt` terminal views, SFTP & tunnels drawers, and Ctrl+K palette.

use std::collections::HashMap;
use std::sync::Arc;

use egui::{Color32, Key, Margin, RichText, ScrollArea, Sense, Stroke, Vec2};
use uuid::Uuid;

use crate::model::config::DeletedGroup;
use crate::model::ssh_config::{import_into_workspace, read_default_ssh_config};
use crate::model::{
    EffectiveHostSettings, GroupNode, HostNode, MoveTarget, TreeNode, Workspace,
};
use crate::ssh::{LOCAL_HOST_ID, SessionHandle, SessionStatus, SshManager, local_computer_name};
use crate::ui::drawers::{DrawerUiState, show_sftp_drawer, show_tunnels_drawer};
use crate::ui::modals::{
    AuthPromptUiState, CommandPaletteState, NodeEditorOutcome, NodeEditorState, PaletteAction,
    show_command_palette, show_delete_group_modal, show_exit_confirm_modal, show_node_editor,
    show_session_prompts, show_theme_picker,
};
use crate::ui::panes::{PaneNode, SplitAxis, WorkspaceTab};
use crate::ui::terminal_gpu::{self, SharedGlyphAtlas};
use crate::ui::terminal_view::{TerminalViewState, show_terminal_pane};
use crate::ui::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RightDrawer {
    None,
    Sftp,
    Tunnels,
}

enum SidebarAction {
    ConnectLocal { admin: bool },
    SplitConnectLocal { admin: bool, axis: SplitAxis },
    ConnectHost(Uuid),
    SplitConnectHost(Uuid, SplitAxis),
    ConnectGroup(Uuid),
    FocusSession(Uuid),
    CloseSession(Uuid),
    SplitSession(Uuid, SplitAxis),
    ReconnectSession(Uuid),
    EditHost(Uuid),
    EditGroup(Uuid),
    NewHostIn(Option<Uuid>),
    NewGroupIn(Option<Uuid>),
    DeleteHost(Uuid),
    /// Ask first; the group is only deleted once the modal is confirmed.
    ConfirmDeleteGroup(Uuid),
    UndoDeleteGroup,
    DismissUndo,
    ResetAlphabetical,
}

struct TreeDragState {
    dragging_id: Option<Uuid>,
    started_drag: Option<Uuid>,
    drop_target: Option<MoveTarget>,
    allow_drag: bool,
}

struct SidebarSessionInfo {
    session_id: Uuid,
    host_id: Uuid,
    is_admin: bool,
    display_name: String,
    target_summary: String,
    remote_title: String,
    status: SessionStatus,
    is_active_tab: bool,
    is_focused: bool,
    in_split: bool,
}

pub struct GhostDeckApp {
    workspace: Workspace,
    local_pc_name: String,
    ssh: SshManager,
    gpu_render_state: Option<eframe::egui_wgpu::RenderState>,
    glyph_atlas: SharedGlyphAtlas,
    sessions: HashMap<Uuid, Arc<SessionHandle>>,
    term_views: HashMap<Uuid, TerminalViewState>,
    tabs: Vec<WorkspaceTab>,
    active_tab: Option<Uuid>,
    sidebar_open: bool,
    sidebar_filter: String,
    dragging_node: Option<Uuid>,
    right_drawer: RightDrawer,
    drawer_state: DrawerUiState,
    palette: CommandPaletteState,
    theme_picker_open: bool,
    editor: Option<NodeEditorState>,
    auth_ui: AuthPromptUiState,
    confirm_exit_open: bool,
    confirmed_exit: bool,
    toast: Option<(String, f64)>,
    /// Config load/save problem, shown in a banner until a save succeeds or it is dismissed.
    config_error: Option<String>,
    /// The user already saw that the exit save failed, so the next close goes through.
    exit_save_warned: bool,
    confirm_delete_group: Option<Uuid>,
    /// Groups deleted this session, most recent last.
    deleted_groups: Vec<DeletedGroup>,
}

impl GhostDeckApp {
    pub fn new(cc: &eframe::CreationContext<'_>, workspace: Workspace) -> Self {
        configure_win32_window(cc);
        theme::apply_theme(&cc.egui_ctx, workspace.theme);
        let gpu_render_state = cc.wgpu_render_state.clone();
        if let Some(ref rs) = gpu_render_state {
            terminal_gpu::init_gpu_renderer(rs);
        }
        let ssh = SshManager::new().expect("failed to initialize Tokio SSH runtime");
        let config_error = workspace.load_error().map(load_error_message);

        Self {
            workspace,
            local_pc_name: local_computer_name(),
            ssh,
            gpu_render_state,
            glyph_atlas: SharedGlyphAtlas::default(),
            sessions: HashMap::new(),
            term_views: HashMap::new(),
            tabs: Vec::new(),
            active_tab: None,
            sidebar_open: true,
            sidebar_filter: String::new(),
            dragging_node: None,
            right_drawer: RightDrawer::None,
            drawer_state: DrawerUiState::default(),
            palette: CommandPaletteState::default(),
            theme_picker_open: false,
            editor: None,
            auth_ui: AuthPromptUiState::default(),
            confirm_exit_open: false,
            confirmed_exit: false,
            toast: None,
            config_error,
            exit_save_warned: false,
            confirm_delete_group: None,
            deleted_groups: Vec::new(),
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

    /// Save the workspace, showing any failure in the banner. Returns whether it was saved.
    fn persist(&mut self) -> bool {
        match self.workspace.save() {
            Ok(()) => {
                self.config_error = None;
                self.exit_save_warned = false;
                true
            }
            Err(e) => {
                tracing::error!("could not save connections: {e:#}");
                self.config_error = Some(match self.workspace.load_error() {
                    Some(err) => load_error_message(err),
                    None => format!("Your latest changes are not saved: {e:#}"),
                });
                false
            }
        }
    }

    /// Save before exiting. Returns `false` if the app should stay open to show a new failure.
    fn save_for_exit(&mut self) -> bool {
        // After a failed load the banner has said from the start that nothing will be saved.
        if self.persist() || self.workspace.load_error().is_some() || self.exit_save_warned {
            return true;
        }
        self.exit_save_warned = true;
        if let Some(ref mut msg) = self.config_error {
            msg.push_str("\nClose GhostDeck again to quit without saving.");
        }
        false
    }

    fn render_config_error(&mut self, ui: &mut egui::Ui) {
        let Some(msg) = self.config_error.clone() else {
            return;
        };
        egui::Panel::top("config_error_banner")
            .frame(
                egui::Frame::new()
                    .fill(theme::bg_elevated())
                    .stroke(Stroke::new(1.0, theme::status_red()))
                    .inner_margin(Margin::symmetric(12, 8)),
            )
            .show(ui, |ui| {
                ui.label(RichText::new(msg).size(13.0).color(theme::text_primary()));
                ui.add_space(4.0);
                if ui.button("Dismiss").clicked() {
                    self.config_error = None;
                    self.exit_save_warned = false;
                }
            });
    }

    fn set_theme(&mut self, ctx: &egui::Context, id: theme::ThemeId) {
        self.workspace.theme = id;
        theme::apply_theme(ctx, id);
        let pal = id.palette();
        for sess in self.sessions.values() {
            if let Ok(mut term) = sess.terminal.lock() {
                term.apply_palette(pal);
            }
        }
        self.persist();
        ctx.request_repaint();
    }

    fn set_toast(&mut self, ctx: &egui::Context, msg: impl Into<String>) {
        let now = ctx.input(|i| i.time);
        self.toast = Some((msg.into(), now + 4.0));
    }

    fn attach_session(&mut self, session: Arc<SessionHandle>, split: Option<SplitAxis>) {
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

    fn connect_local(&mut self, ctx: &egui::Context, admin: bool, split: Option<SplitAxis>) {
        match self.ssh.connect_local(120, 36, admin, Some(ctx.clone())) {
            Ok(session) => self.attach_session(session, split),
            Err(e) => self.set_toast(ctx, format!("Failed starting local terminal: {e:#}")),
        }
    }

    fn connect_host(
        &mut self,
        ctx: &egui::Context,
        host_id: Uuid,
        split: Option<SplitAxis>,
    ) {
        if host_id == LOCAL_HOST_ID {
            self.connect_local(ctx, false, split);
            return;
        }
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
            Ok(session) => self.attach_session(session, split),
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
        if let Some(ref rs) = self.gpu_render_state {
            terminal_gpu::remove_gpu_pane(rs, session_id);
        }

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

    fn select_session(&mut self, session_id: Uuid) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.root.contains(session_id)) {
            tab.focused_session = session_id;
            self.active_tab = Some(tab.id);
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
                if !self.workspace.custom_order {
                    self.workspace.sort_alphabetical();
                }
                self.persist();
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
                if sess.is_local {
                    self.connect_local(ctx, sess.is_admin, Some(SplitAxis::Horizontal));
                } else {
                    self.connect_host(ctx, sess.host_id, Some(SplitAxis::Horizontal));
                }
            }
        }
        if ctrl && shift && ctx.input(|i| i.key_pressed(Key::E)) {
            if let Some(sess) = self.focused_session() {
                if sess.is_local {
                    self.connect_local(ctx, sess.is_admin, Some(SplitAxis::Vertical));
                } else {
                    self.connect_host(ctx, sess.host_id, Some(SplitAxis::Vertical));
                }
            }
        }
        if ctrl && ctx.input(|i| i.key_pressed(Key::Plus) || i.key_pressed(Key::Equals)) {
            self.workspace.terminal_font_size = (self.workspace.terminal_font_size + 1.0).min(24.0);
            self.persist();
        }
        if ctrl && ctx.input(|i| i.key_pressed(Key::Minus)) {
            self.workspace.terminal_font_size = (self.workspace.terminal_font_size - 1.0).max(11.0);
            self.persist();
        }
        if ctrl && ctx.input(|i| i.key_pressed(Key::Num0)) {
            self.workspace.terminal_font_size = 15.0;
            self.persist();
        }
    }

    fn render_top_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let is_maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let bar_h = 36.0;

        let active_summary = self.focused_session().map(|s| {
            let st = s.state.lock().unwrap();
            (
                s.display_name.clone(),
                st.remote_title.clone(),
                status_color(&st.status),
                s.is_local,
                s.is_admin,
            )
        });
        let has_ssh_session = active_summary
            .as_ref()
            .is_some_and(|(_, _, _, is_local, _)| !*is_local);

        egui::Panel::top("top_title_bar")
            .exact_size(bar_h)
            .frame(
                egui::Frame::new()
                    .fill(theme::bg_sidebar())
                    .stroke(Stroke::new(1.0, theme::border_subtle()))
                    .inner_margin(Margin {
                        left: 10,
                        right: 0,
                        top: 0,
                        bottom: 0,
                    }),
            )
            .show(ui, |ui| {
                // Reserve right-side utility pills + native window controls (3 * 46px = 138px)
                let win_ctrl_w = 138.0;
                let utils_w = if has_ssh_session { 276.0 } else { 146.0 };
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
                            .color(theme::accent()),
                    );
                    ui.add_space(-3.0);
                    ui.label(
                        RichText::new("_")
                            .monospace()
                            .strong()
                            .size(13.0)
                            .color(theme::status_cyan()),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("GhostDeck")
                            .size(13.5)
                            .color(theme::text_secondary()),
                    );

                    // Subtle active session breadcrumb (helpful when sidebar is collapsed)
                    if let Some((name, remote_title, dot_col, _is_local, is_admin)) = active_summary {
                        ui.add_space(4.0);
                        ui.label(RichText::new("/").size(13.0).color(theme::border_strong()));
                        ui.add_space(4.0);
                        ui.label(RichText::new("●").size(8.5).color(dot_col));
                        ui.label(
                            RichText::new(truncate_str(&name, 28))
                                .size(13.0)
                                .color(theme::text_primary()),
                        );
                        if is_admin {
                            ui.label(
                                RichText::new("ADMIN")
                                    .monospace()
                                    .strong()
                                    .size(10.5)
                                    .color(theme::status_amber()),
                            );
                        }
                        if !remote_title.is_empty() {
                            ui.label(
                                RichText::new(format!("— {}", truncate_str(&remote_title, 44)))
                                    .size(12.5)
                                    .color(theme::text_muted()),
                            );
                        }
                    }

                    // Draggable empty titlebar spacer (fills everything up to the right controls)
                    let drag_w = (ui.available_width() - right_reserved).max(24.0);
                    let (_drag_rect, drag_resp) = ui.allocate_exact_size(
                        Vec2::new(drag_w, bar_h),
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

                        ui.add_space(4.0);
                        if subtle_pill_button(
                            ui,
                            "Theme",
                            self.theme_picker_open,
                            &format!("Switch Theme ({})", self.workspace.theme.label()),
                        ) {
                            self.theme_picker_open = !self.theme_picker_open;
                            ctx.request_repaint();
                        }

                        if has_ssh_session {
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

        // Collect open sessions in deterministic tab/split order so rows never jump around
        let mut ordered_sessions: Vec<SidebarSessionInfo> = Vec::new();
        for tab in &self.tabs {
            let mut ids = Vec::new();
            tab.root.collect_sessions(&mut ids);
            let in_split = ids.len() > 1;
            let is_active_tab = self.active_tab == Some(tab.id);
            for sid in ids {
                if let Some(s) = self.sessions.get(&sid) {
                    let st = s.state.lock().unwrap();
                    ordered_sessions.push(SidebarSessionInfo {
                        session_id: sid,
                        host_id: s.host_id,
                        is_admin: s.is_admin,
                        display_name: s.display_name.clone(),
                        target_summary: s.target_summary.clone(),
                        remote_title: st.remote_title.clone(),
                        status: st.status.clone(),
                        is_active_tab,
                        is_focused: is_active_tab && tab.focused_session == sid,
                        in_split,
                    });
                }
            }
        }

        let local_sessions: Vec<&SidebarSessionInfo> = ordered_sessions
            .iter()
            .filter(|s| s.host_id == LOCAL_HOST_ID)
            .collect();
        let adhoc_sessions: Vec<&SidebarSessionInfo> = ordered_sessions
            .iter()
            .filter(|s| s.host_id != LOCAL_HOST_ID && !self.workspace.contains_host(s.host_id))
            .collect();

        let filter = if self.sidebar_filter.is_empty() {
            String::new()
        } else {
            self.sidebar_filter.trim().to_lowercase()
        };
        let mut drag = TreeDragState {
            dragging_id: self.dragging_node,
            started_drag: None,
            drop_target: None,
            allow_drag: filter.is_empty(),
        };
        let is_custom_order = self.workspace.custom_order;

        egui::Panel::left("connection_tree_sidebar")
            .resizable(true)
            .default_size(250.0)
            .size_range(190.0..=380.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::bg_sidebar())
                    .stroke(Stroke::new(1.0, theme::border_subtle()))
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

                if let Some(deleted) = self.deleted_groups.last() {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(format!(
                            "Deleted \"{}\" (hosts: {})",
                            truncate_str(&deleted.group.name, 28),
                            deleted.group.host_count()
                        ))
                        .size(12.0)
                        .color(theme::text_secondary()),
                    );
                    ui.horizontal(|ui| {
                        if ui
                            .button("Undo")
                            .on_hover_text("Restore this group; other changes are kept")
                            .clicked()
                        {
                            action = Some(SidebarAction::UndoDeleteGroup);
                        }
                        if ui.button("Dismiss").clicked() {
                            action = Some(SidebarAction::DismissUndo);
                        }
                    });
                }

                ui.add_space(6.0);
                ui.separator();
                ui.add_space(4.0);

                // Local machine (separated above remote hosts) + Remote connection tree
                ScrollArea::vertical().id_salt("tree_scroll").show(ui, |ui| {
                    // 1. This PC section (separate from remote hosts, labeled by computer name)
                    let show_local_section = filter.is_empty()
                        || self.local_pc_name.to_lowercase().contains(&filter)
                        || local_sessions
                            .iter()
                            .any(|s| s.remote_title.to_lowercase().contains(&filter));

                    if show_local_section {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("THIS PC")
                                    .size(10.5)
                                    .color(theme::text_muted()),
                            );
                        });
                        ui.add_space(2.0);
                        render_local_pc_row(ui, &self.local_pc_name, &local_sessions, &mut action);
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(4.0);
                    }

                    // 2. Ad-hoc Quick Connect sessions (if any)
                    let matching_adhoc: Vec<&SidebarSessionInfo> = adhoc_sessions
                        .iter()
                        .copied()
                        .filter(|s| {
                            filter.is_empty()
                                || s.display_name.to_lowercase().contains(&filter)
                                || s.target_summary.to_lowercase().contains(&filter)
                                || s.remote_title.to_lowercase().contains(&filter)
                        })
                        .collect();
                    if !matching_adhoc.is_empty() {
                        ui.label(
                            RichText::new("QUICK SESSIONS")
                                .size(10.5)
                                .color(theme::text_muted()),
                        );
                        ui.add_space(2.0);
                        for sess in matching_adhoc {
                            let label = if !sess.remote_title.is_empty() {
                                format!("{} · {}", sess.display_name, sess.remote_title)
                            } else {
                                sess.display_name.clone()
                            };
                            render_session_child_row(ui, sess, &label, 0.0, false, &mut action);
                        }
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(4.0);
                    }

                    // 3. Remote hosts header (alphabetical by default; drag rows to customize)
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("REMOTE HOSTS")
                                .size(10.5)
                                .color(theme::text_muted()),
                        );
                        if is_custom_order {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let reset_resp = ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new("A-Z")
                                                    .monospace()
                                                    .size(10.5)
                                                    .color(theme::text_muted()),
                                            )
                                            .frame(false),
                                        )
                                        .on_hover_text("Reset remote hosts to alphabetical order")
                                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                                    if reset_resp.clicked() {
                                        action = Some(SidebarAction::ResetAlphabetical);
                                    }
                                },
                            );
                        }
                    });
                    ui.add_space(2.0);

                    if self.workspace.nodes.is_empty() {
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("No saved remote hosts yet.")
                                .size(12.0)
                                .color(theme::text_muted()),
                        );
                        ui.label(
                            RichText::new("Add a host, create a group with shared creds, or import ~/.ssh/config.")
                                .size(12.0)
                                .color(theme::text_muted()),
                        );
                    } else {
                        for node in &mut self.workspace.nodes {
                            render_tree_node(
                                ui,
                                node,
                                &filter,
                                &ordered_sessions,
                                0,
                                &mut drag,
                                &mut action,
                            );
                        }
                    }
                });
            });

        // Handle drag-and-drop lifecycle for custom remote-host reordering
        if let Some(started) = drag.started_drag {
            self.dragging_node = Some(started);
        }
        if let Some(drag_id) = self.dragging_node {
            if ctx.input(|i| i.pointer.primary_down()) {
                if let Some(pos) = ctx.input(|i| i.pointer.hover_pos()) {
                    if let Some(name) = self.workspace.node_name(drag_id) {
                        let painter = ctx.layer_painter(egui::LayerId::new(
                            egui::Order::Tooltip,
                            egui::Id::unique("sidebar_drag_ghost"),
                        ));
                        let galley = painter.layout_no_wrap(
                            name,
                            egui::FontId::proportional(12.5),
                            theme::text_primary(),
                        );
                        let pill_rect = egui::Rect::from_min_size(
                            pos + Vec2::new(14.0, -12.0),
                            galley.size() + Vec2::new(16.0, 8.0),
                        );
                        painter.rect(
                            pill_rect,
                            egui::CornerRadius::same(5),
                            theme::bg_elevated(),
                            Stroke::new(1.0, theme::accent()),
                            egui::StrokeKind::Inside,
                        );
                        painter.galley(pill_rect.min + Vec2::new(8.0, 4.0), galley, theme::text_primary());
                    }
                }
            } else {
                if let Some(target) = drag.drop_target {
                    if self.workspace.move_node(drag_id, target) {
                        self.persist();
                    }
                }
                self.dragging_node = None;
            }
        }

        if let Some(act) = action {
            match act {
                SidebarAction::ConnectLocal { admin } => self.connect_local(&ctx, admin, None),
                SidebarAction::SplitConnectLocal { admin, axis } => {
                    self.connect_local(&ctx, admin, Some(axis));
                }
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
                SidebarAction::FocusSession(sid) => self.select_session(sid),
                SidebarAction::CloseSession(sid) => {
                    self.close_session(sid);
                    if self.focused_session().is_none() {
                        self.right_drawer = RightDrawer::None;
                    }
                }
                SidebarAction::SplitSession(sid, axis) => {
                    self.select_session(sid);
                    if let Some(sess) = self.sessions.get(&sid) {
                        if sess.is_local {
                            self.connect_local(&ctx, sess.is_admin, Some(axis));
                        } else {
                            let host_id = sess.host_id;
                            self.connect_host(&ctx, host_id, Some(axis));
                        }
                    }
                }
                SidebarAction::ReconnectSession(sid) => {
                    if let Some(sess) = self.sessions.get(&sid) {
                        let is_local = sess.is_local;
                        let is_admin = sess.is_admin;
                        let host_id = sess.host_id;
                        self.close_session(sid);
                        if is_local {
                            self.connect_local(&ctx, is_admin, None);
                        } else {
                            self.connect_host(&ctx, host_id, None);
                        }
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
                SidebarAction::DeleteHost(id) => {
                    self.workspace.remove_node(id);
                    self.persist();
                }
                SidebarAction::ConfirmDeleteGroup(id) => {
                    self.confirm_delete_group = Some(id);
                    ctx.request_repaint();
                }
                SidebarAction::UndoDeleteGroup => {
                    if let Some(deleted) = self.deleted_groups.pop() {
                        self.workspace.restore_group(deleted);
                        self.persist();
                    }
                }
                SidebarAction::DismissUndo => {
                    self.deleted_groups.pop();
                }
                SidebarAction::ResetAlphabetical => {
                    self.workspace.custom_order = false;
                    self.workspace.sort_alphabetical();
                    self.persist();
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
        if session.is_local {
            return;
        }

        egui::Panel::right("session_right_drawer")
            .resizable(true)
            .default_size(310.0)
            .size_range(240.0..=520.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::bg_sidebar())
                    .stroke(Stroke::new(1.0, theme::border_subtle()))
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
            .frame(egui::Frame::new().fill(theme::bg_canvas()).inner_margin(0.0))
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
                            &self.glyph_atlas,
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
                            .color(theme::text_primary()),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Native SSH Connection Manager · Powered by libghostty-vt")
                            .size(14.0)
                            .color(theme::text_muted()),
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
                            .fill(theme::bg_sidebar())
                            .stroke(Stroke::new(1.0, theme::border_subtle()))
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
                                                .fill(theme::bg_input())
                                                .stroke(Stroke::new(1.0, theme::border_subtle()))
                                                .corner_radius(4)
                                                .inner_margin(Margin::symmetric(8, 3))
                                                .show(ui, |ui| {
                                                    ui.label(
                                                        RichText::new(k)
                                                            .monospace()
                                                            .size(13.0)
                                                            .color(theme::status_cyan()),
                                                    );
                                                });
                                            ui.label(
                                                RichText::new(v)
                                                    .size(14.0)
                                                    .color(theme::text_secondary()),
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
                if sess.is_local {
                    self.connect_local(&ctx, sess.is_admin, Some(axis));
                } else {
                    let host_id = sess.host_id;
                    self.connect_host(&ctx, host_id, Some(axis));
                }
            }
        }
        if let Some(sid) = pending_reconnect {
            if let Some(sess) = self.sessions.get(&sid) {
                let is_local = sess.is_local;
                let is_admin = sess.is_admin;
                let host_id = sess.host_id;
                self.close_session(sid);
                if is_local {
                    self.connect_local(&ctx, is_admin, None);
                } else {
                    self.connect_host(&ctx, host_id, None);
                }
            }
        }
    }
}

impl eframe::App for GhostDeckApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        theme::bg_canvas().to_normalized_gamma_f32()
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
            } else if !self.save_for_exit() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.request_repaint();
            }
        }

        self.handle_global_shortcuts(&ctx);

        let all_sessions: Vec<Arc<SessionHandle>> = self.sessions.values().cloned().collect();
        let has_session_prompt = all_sessions.iter().any(|s| {
            let st = s.state.lock().unwrap();
            st.host_key_prompt.is_some() || st.password_prompt.is_some()
        });
        let modal_open = has_session_prompt
            || self.palette.open
            || self.theme_picker_open
            || self.editor.is_some()
            || self.confirm_delete_group.is_some()
            || self.confirm_exit_open;

        // Render base workspace panels first so modals triggered by panel clicks appear on the same frame
        self.render_top_bar(ui);
        self.render_config_error(ui);
        self.render_sidebar(ui);
        self.render_right_drawer(ui);
        self.render_center(ui, modal_open);

        // Frameless 8-way window edge resize handles + subtle 1px border when not maximised
        handle_window_resize_edges(&ctx);

        // Render active modals in Foreground order above all panels
        let _prompt_open = show_session_prompts(&ctx, &all_sessions, &mut self.auth_ui);

        let palette_action =
            show_command_palette(&ctx, &mut self.palette, &self.workspace, &self.local_pc_name);
        if let Some(act) = palette_action {
            match act {
                PaletteAction::ConnectLocal => self.connect_local(&ctx, false, None),
                PaletteAction::ConnectLocalAdmin => self.connect_local(&ctx, true, None),
                PaletteAction::ConnectHost(id) => self.connect_host(&ctx, id, None),
                PaletteAction::SelectTheme(id) => self.set_theme(&ctx, id),
                PaletteAction::QuickConnect(target) => {
                    let settings = crate::model::config::parse_adhoc_target(&target);
                    self.spawn_session(&ctx, settings, None);
                }
            }
        }

        if let Some(picked_theme) =
            show_theme_picker(&ctx, &mut self.theme_picker_open, self.workspace.theme)
        {
            self.set_theme(&ctx, picked_theme);
        }

        if let Some(mut editor) = self.editor.take() {
            match show_node_editor(&ctx, &mut editor, &mut self.workspace) {
                NodeEditorOutcome::Open => self.editor = Some(editor),
                NodeEditorOutcome::Cancelled => ctx.request_repaint(),
                NodeEditorOutcome::Applied => {
                    self.persist();
                    ctx.request_repaint();
                }
            }
        }

        if let Some(id) = self.confirm_delete_group {
            let group = self
                .workspace
                .find_group_mut(id)
                .map(|g| (g.name.clone(), g.host_count()));
            let decision = match group {
                Some((name, hosts)) => show_delete_group_modal(&ctx, &name, hosts),
                None => Some(false),
            };
            if let Some(confirmed) = decision {
                self.confirm_delete_group = None;
                if confirmed {
                    if let Some(deleted) = self.workspace.delete_group(id) {
                        self.deleted_groups.push(deleted);
                        self.persist();
                    }
                }
                ctx.request_repaint();
            }
        }

        if self.confirm_exit_open {
            let active = self.active_session_names();
            if active.is_empty() {
                self.confirm_exit_open = false;
            } else if let Some(confirm) = show_exit_confirm_modal(&ctx, &active) {
                self.confirm_exit_open = false;
                if confirm && self.save_for_exit() {
                    for sess in self.sessions.values() {
                        sess.disconnect();
                    }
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
                            .fill(theme::bg_elevated())
                            .stroke(Stroke::new(1.0, theme::accent()))
                            .corner_radius(6)
                            .inner_margin(Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.label(RichText::new(msg).size(12.0).color(theme::text_primary()));
                            });
                    });
            } else {
                self.toast = None;
            }
        }
    }

    fn on_exit(&mut self) {
        self.persist();
    }
}

fn load_error_message(err: &str) -> String {
    format!(
        "Your saved connections could not be loaded, so nothing will be saved this session. \
         The file has not been changed. Repair it and restart GhostDeck.\n{err}"
    )
}

#[allow(clippy::too_many_arguments)]
fn render_pane_node(
    ui: &mut egui::Ui,
    node: &mut PaneNode,
    focused: &mut Uuid,
    sessions: &HashMap<Uuid, Arc<SessionHandle>>,
    term_views: &mut HashMap<Uuid, TerminalViewState>,
    glyph_atlas: &SharedGlyphAtlas,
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
                Stroke::new(1.0, theme::border_strong())
            } else {
                Stroke::new(1.0, theme::border_subtle())
            };

            egui::Frame::new()
                .fill(theme::bg_canvas())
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
                            .fill(theme::bg_sidebar())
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
                                                theme::text_primary()
                                            } else {
                                                theme::text_secondary()
                                            }),
                                    );
                                    ui.label(
                                        RichText::new(&session.target_summary)
                                            .monospace()
                                            .size(12.0)
                                            .color(theme::text_muted()),
                                    );
                                    if session.is_admin {
                                        let badge_bg = if theme::current().is_light {
                                            Color32::from_rgb(0xFE, 0xF3, 0xC7)
                                        } else {
                                            Color32::from_rgb(0x2B, 0x22, 0x10)
                                        };
                                        egui::Frame::new()
                                            .fill(badge_bg)
                                            .stroke(Stroke::new(1.0, theme::status_amber()))
                                            .corner_radius(4)
                                            .inner_margin(Margin::symmetric(5, 1))
                                            .show(ui, |ui| {
                                                ui.label(
                                                    RichText::new("ADMIN")
                                                        .monospace()
                                                        .strong()
                                                        .size(10.0)
                                                        .color(theme::status_amber()),
                                                );
                                            });
                                    }
                                    if fwd_count > 0 {
                                        ui.label(
                                            RichText::new(format!("[{fwd_count} fwd]"))
                                                .monospace()
                                                .size(12.0)
                                                .color(theme::status_cyan()),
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
                            glyph_atlas,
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
                        glyph_atlas,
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
                            theme::accent()
                        } else {
                            theme::border_subtle()
                        },
                    );

                    let mut ui2 = ui.new_child(egui::UiBuilder::new().max_rect(second_rect));
                    render_pane_node(
                        &mut ui2,
                        second,
                        focused,
                        sessions,
                        term_views,
                        glyph_atlas,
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
                        glyph_atlas,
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
                            theme::accent()
                        } else {
                            theme::border_subtle()
                        },
                    );

                    let mut ui2 = ui.new_child(egui::UiBuilder::new().max_rect(second_rect));
                    render_pane_node(
                        &mut ui2,
                        second,
                        focused,
                        sessions,
                        term_views,
                        glyph_atlas,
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

fn node_matches_filter(
    node: &TreeNode,
    filter: &str,
    sessions: &[SidebarSessionInfo],
) -> bool {
    if filter.is_empty() {
        return true;
    }
    match node {
        TreeNode::Host(h) => {
            h.name.to_lowercase().contains(filter)
                || h.hostname.to_lowercase().contains(filter)
                || sessions
                    .iter()
                    .any(|s| s.host_id == h.id && s.remote_title.to_lowercase().contains(filter))
        }
        TreeNode::Group(g) => {
            g.name.to_lowercase().contains(filter)
                || g.children
                    .iter()
                    .any(|c| node_matches_filter(c, filter, sessions))
        }
    }
}

fn render_local_pc_row(
    ui: &mut egui::Ui,
    pc_name: &str,
    sessions: &[&SidebarSessionInfo],
    action: &mut Option<SidebarAction>,
) {
    let is_live = sessions.iter().any(|s| s.status.is_connected());
    let has_sessions = !sessions.is_empty();
    let dot_col = if is_live {
        theme::status_green()
    } else {
        theme::status_cyan()
    };

    let row_h = 28.0;
    let (rect, resp) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), row_h),
        Sense::click(),
    );

    let add_rect = egui::Rect::from_center_size(
        egui::Pos2::new(rect.right() - 12.0, rect.center().y),
        Vec2::splat(18.0),
    );
    let add_resp = ui
        .interact(
            add_rect,
            ui.make_persistent_id("sidebar_local_pc_new"),
            Sense::click(),
        )
        .on_hover_text(format!("New terminal on {pc_name}"))
        .on_hover_cursor(egui::CursorIcon::PointingHand);

    let admin_rect = egui::Rect::from_center_size(
        egui::Pos2::new(rect.right() - 32.0, rect.center().y),
        Vec2::splat(18.0),
    );
    let admin_resp = ui
        .interact(
            admin_rect,
            ui.make_persistent_id("sidebar_local_pc_admin"),
            Sense::click(),
        )
        .on_hover_text(format!("New Administrator terminal on {pc_name} (UAC)"))
        .on_hover_cursor(egui::CursorIcon::PointingHand);

    let row_hovered = resp.hovered() || add_resp.hovered() || admin_resp.hovered();
    let resp = resp
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(format!("Open PowerShell on {pc_name} (double-click)"));

    if row_hovered {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(5), theme::bg_hover());
    }

    let painter = ui.painter();
    painter.circle_filled(
        egui::Pos2::new(rect.left() + 14.0, rect.center().y),
        3.5,
        dot_col,
    );

    let name_clip = egui::Rect::from_min_max(
        egui::Pos2::new(rect.left() + 24.0, rect.top()),
        egui::Pos2::new(rect.right() - 46.0, rect.bottom()),
    );
    painter.with_clip_rect(name_clip).text(
        egui::Pos2::new(rect.left() + 25.0, rect.center().y.round()),
        egui::Align2::LEFT_CENTER,
        pc_name,
        egui::FontId::proportional(14.0),
        if has_sessions || row_hovered {
            theme::text_primary()
        } else {
            theme::text_secondary()
        },
    );

    // Subtle Admin shield + `+` buttons on the right (always visible on hover or when idle)
    if row_hovered || !has_sessions {
        if admin_resp.hovered() {
            painter.rect_filled(admin_rect, 4.0, theme::border_strong());
        }
        draw_mini_shield(
            painter,
            admin_rect.center(),
            if admin_resp.hovered() {
                theme::status_amber()
            } else {
                theme::text_muted()
            },
        );

        if add_resp.hovered() {
            painter.rect_filled(add_rect, 4.0, theme::border_strong());
        }
        painter.text(
            add_rect.center(),
            egui::Align2::CENTER_CENTER,
            "+",
            egui::FontId::proportional(14.0),
            if add_resp.hovered() {
                theme::text_primary()
            } else {
                theme::text_muted()
            },
        );
    } else {
        painter.text(
            egui::Pos2::new(rect.right() - 8.0, rect.center().y.round()),
            egui::Align2::RIGHT_CENTER,
            format!("{}", sessions.len()),
            egui::FontId::monospace(11.5),
            theme::text_muted(),
        );
    }

    if admin_resp.clicked() {
        *action = Some(SidebarAction::ConnectLocal { admin: true });
    } else if add_resp.clicked() || resp.double_clicked() {
        *action = Some(SidebarAction::ConnectLocal { admin: false });
    }

    resp.context_menu(|ui| {
        if ui.button(format!("New Terminal ({pc_name})")).clicked() {
            *action = Some(SidebarAction::ConnectLocal { admin: false });
            ui.close();
        }
        if ui
            .button(RichText::new("New Administrator Terminal (UAC)").color(theme::status_amber()))
            .clicked()
        {
            *action = Some(SidebarAction::ConnectLocal { admin: true });
            ui.close();
        }
        ui.separator();
        if ui.button("Open in Split Right").clicked() {
            *action = Some(SidebarAction::SplitConnectLocal {
                admin: false,
                axis: SplitAxis::Horizontal,
            });
            ui.close();
        }
        if ui.button("Open in Split Down").clicked() {
            *action = Some(SidebarAction::SplitConnectLocal {
                admin: false,
                axis: SplitAxis::Vertical,
            });
            ui.close();
        }
        if ui.button("Open Admin in Split Right").clicked() {
            *action = Some(SidebarAction::SplitConnectLocal {
                admin: true,
                axis: SplitAxis::Horizontal,
            });
            ui.close();
        }
        if ui.button("Open Admin in Split Down").clicked() {
            *action = Some(SidebarAction::SplitConnectLocal {
                admin: true,
                axis: SplitAxis::Vertical,
            });
            ui.close();
        }
    });

    let multi = sessions.len() > 1;
    for (idx, sess) in sessions.iter().enumerate() {
        let base_label = if !sess.remote_title.is_empty() {
            if multi {
                format!("#{} · {}", idx + 1, sess.remote_title)
            } else {
                sess.remote_title.clone()
            }
        } else {
            format!("Session {}", idx + 1)
        };
        let label = if sess.is_admin {
            format!("Admin · {base_label}")
        } else {
            base_label
        };
        render_session_child_row(ui, sess, &label, 14.0, true, action);
    }
}

fn draw_mini_shield(painter: &egui::Painter, center: egui::Pos2, color: Color32) {
    let cx = center.x.round();
    let cy = center.y.round();
    let pts = vec![
        egui::Pos2::new(cx, cy - 5.0),
        egui::Pos2::new(cx + 4.0, cy - 3.5),
        egui::Pos2::new(cx + 3.5, cy + 1.0),
        egui::Pos2::new(cx, cy + 5.0),
        egui::Pos2::new(cx - 3.5, cy + 1.0),
        egui::Pos2::new(cx - 4.0, cy - 3.5),
    ];
    painter.add(egui::Shape::closed_line(pts, Stroke::new(1.15, color)));
}

fn render_tree_node(
    ui: &mut egui::Ui,
    node: &mut TreeNode,
    filter: &str,
    sessions: &[SidebarSessionInfo],
    depth: usize,
    drag: &mut TreeDragState,
    action: &mut Option<SidebarAction>,
) {
    if !node_matches_filter(node, filter, sessions) {
        return;
    }
    let indent = depth as f32 * 14.0;

    match node {
        TreeNode::Group(g) => render_group_row(ui, g, filter, sessions, depth, indent, drag, action),
        TreeNode::Host(h) => render_host_row(ui, h, sessions, indent, drag, action),
    }
}

fn render_group_row(
    ui: &mut egui::Ui,
    group: &mut GroupNode,
    filter: &str,
    sessions: &[SidebarSessionInfo],
    depth: usize,
    indent: f32,
    drag: &mut TreeDragState,
    action: &mut Option<SidebarAction>,
) {
    let count = group.host_count();
    let tag_color = group
        .settings
        .color_tag
        .as_deref()
        .and_then(theme::parse_hex_color)
        .unwrap_or(theme::text_muted());

    let row_h = 28.0;
    let sense = if drag.allow_drag {
        Sense::click_and_drag()
    } else {
        Sense::click()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), sense);
    let resp = resp.on_hover_cursor(if drag.dragging_id.is_some() {
        egui::CursorIcon::Grabbing
    } else {
        egui::CursorIcon::PointingHand
    });
    let hovered = resp.hovered();
    let is_being_dragged = drag.dragging_id == Some(group.id);

    if drag.allow_drag && resp.drag_started() {
        drag.started_drag = Some(group.id);
    }

    // Check drop zone when another node is dragged over this group
    let mut drop_inside = false;
    let mut drop_line_y: Option<f32> = None;
    if let Some(drag_id) = drag.dragging_id {
        if drag_id != group.id {
            if let Some(pos) = ui.ctx().input(|i| i.pointer.hover_pos()) {
                if rect.contains(pos) {
                    let rel_y = (pos.y - rect.top()) / rect.height().max(1.0);
                    if rel_y < 0.25 {
                        drag.drop_target = Some(MoveTarget::Before(group.id));
                        drop_line_y = Some(rect.top());
                    } else if rel_y > 0.75 {
                        drag.drop_target = Some(MoveTarget::After(group.id));
                        drop_line_y = Some(rect.bottom());
                    } else {
                        drag.drop_target = Some(MoveTarget::InsideGroup(group.id));
                        drop_inside = true;
                    }
                }
            }
        }
    }

    if drop_inside {
        ui.painter().rect(
            rect,
            egui::CornerRadius::same(5),
            theme::accent_soft(),
            Stroke::new(1.0, theme::accent()),
            egui::StrokeKind::Inside,
        );
    } else if hovered && drag.dragging_id.is_none() {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(5), theme::bg_hover());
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
        if is_being_dragged {
            theme::text_muted()
        } else {
            theme::text_primary()
        },
    );

    // Right-aligned tag dot + host count
    painter.text(
        egui::Pos2::new(rect.right() - 8.0, rect.center().y.round()),
        egui::Align2::RIGHT_CENTER,
        format!("{count}"),
        egui::FontId::monospace(12.0),
        if hovered {
            theme::text_secondary()
        } else {
            theme::text_muted()
        },
    );
    painter.circle_filled(
        egui::Pos2::new(rect.right() - 26.0, rect.center().y),
        3.2,
        tag_color,
    );

    if let Some(y) = drop_line_y {
        painter.line_segment(
            [
                egui::Pos2::new(rect.left() + indent, y),
                egui::Pos2::new(rect.right(), y),
            ],
            Stroke::new(2.0, theme::accent()),
        );
    }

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
            .button(RichText::new("Delete Group...").color(theme::status_red()))
            .clicked()
        {
            *action = Some(SidebarAction::ConfirmDeleteGroup(group.id));
            ui.close();
        }
    });

    if group.expanded || !filter.is_empty() {
        for child in &mut group.children {
            render_tree_node(ui, child, filter, sessions, depth + 1, drag, action);
        }
    }
}

fn render_host_row(
    ui: &mut egui::Ui,
    host: &HostNode,
    sessions: &[SidebarSessionInfo],
    indent: f32,
    drag: &mut TreeDragState,
    action: &mut Option<SidebarAction>,
) {
    let host_sessions: Vec<&SidebarSessionInfo> =
        sessions.iter().filter(|s| s.host_id == host.id).collect();
    let is_live = host_sessions.iter().any(|s| s.status.is_connected());
    let has_sessions = !host_sessions.is_empty();

    let dot_col = if is_live {
        theme::status_green()
    } else if has_sessions {
        status_color(&host_sessions[0].status)
    } else {
        host.overrides
            .color_tag
            .as_deref()
            .and_then(theme::parse_hex_color)
            .unwrap_or(Color32::from_rgb(0x47, 0x51, 0x69))
    };

    let row_h = 28.0;
    let sense = if drag.allow_drag {
        Sense::click_and_drag()
    } else {
        Sense::click()
    };
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), sense);
    let resp = resp
        .on_hover_cursor(if drag.dragging_id.is_some() {
            egui::CursorIcon::Grabbing
        } else {
            egui::CursorIcon::PointingHand
        })
        .on_hover_text(format!(
            "{} (double-click to connect, drag to reorder)",
            host.hostname
        ));
    let hovered = resp.hovered();
    let is_being_dragged = drag.dragging_id == Some(host.id);

    if drag.allow_drag && resp.drag_started() {
        drag.started_drag = Some(host.id);
    }

    let mut drop_line_y: Option<f32> = None;
    if let Some(drag_id) = drag.dragging_id {
        if drag_id != host.id {
            if let Some(pos) = ui.ctx().input(|i| i.pointer.hover_pos()) {
                if rect.contains(pos) {
                    if pos.y < rect.center().y {
                        drag.drop_target = Some(MoveTarget::Before(host.id));
                        drop_line_y = Some(rect.top());
                    } else {
                        drag.drop_target = Some(MoveTarget::After(host.id));
                        drop_line_y = Some(rect.bottom());
                    }
                }
            }
        }
    }

    if hovered && drag.dragging_id.is_none() {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(5), theme::bg_hover());
    }

    let painter = ui.painter();
    painter.circle_filled(
        egui::Pos2::new(rect.left() + 14.0 + indent, rect.center().y),
        3.5,
        dot_col,
    );

    let name_right = if has_sessions {
        rect.right() - 28.0
    } else {
        rect.right() - 8.0
    };
    let name_clip = egui::Rect::from_min_max(
        egui::Pos2::new(rect.left() + 24.0 + indent, rect.top()),
        egui::Pos2::new(name_right, rect.bottom()),
    );
    painter.with_clip_rect(name_clip).text(
        egui::Pos2::new(rect.left() + 25.0 + indent, rect.center().y.round()),
        egui::Align2::LEFT_CENTER,
        &host.name,
        egui::FontId::proportional(14.0),
        if is_being_dragged {
            theme::text_muted()
        } else if has_sessions || hovered {
            theme::text_primary()
        } else {
            theme::text_secondary()
        },
    );

    if has_sessions {
        painter.text(
            egui::Pos2::new(rect.right() - 8.0, rect.center().y.round()),
            egui::Align2::RIGHT_CENTER,
            format!("{}", host_sessions.len()),
            egui::FontId::monospace(11.5),
            theme::text_muted(),
        );
    }

    if let Some(y) = drop_line_y {
        painter.line_segment(
            [
                egui::Pos2::new(rect.left() + indent, y),
                egui::Pos2::new(rect.right(), y),
            ],
            Stroke::new(2.0, theme::accent()),
        );
    }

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
            .button(RichText::new("Delete Host").color(theme::status_red()))
            .clicked()
        {
            *action = Some(SidebarAction::DeleteHost(host.id));
            ui.close();
        }
    });

    // Nested open sessions directly under this host
    let multi = host_sessions.len() > 1;
    for (idx, sess) in host_sessions.iter().enumerate() {
        let label = if !sess.remote_title.is_empty() {
            if multi {
                format!("#{} · {}", idx + 1, sess.remote_title)
            } else {
                sess.remote_title.clone()
            }
        } else {
            format!("Session {}", idx + 1)
        };
        render_session_child_row(ui, sess, &label, indent + 14.0, true, action);
    }
}

fn render_session_child_row(
    ui: &mut egui::Ui,
    sess: &SidebarSessionInfo,
    label: &str,
    indent: f32,
    draw_tree_guide: bool,
    action: &mut Option<SidebarAction>,
) {
    let row_h = 25.0;
    let (rect, resp) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), row_h),
        Sense::click(),
    );

    let close_size = 18.0;
    let close_rect = egui::Rect::from_center_size(
        egui::Pos2::new(rect.right() - 12.0, rect.center().y),
        Vec2::splat(close_size),
    );
    let close_resp = ui
        .interact(
            close_rect,
            ui.make_persistent_id(("sidebar_session_close", sess.session_id)),
            Sense::click(),
        )
        .on_hover_text("Close session")
        .on_hover_cursor(egui::CursorIcon::PointingHand);

    let row_hovered = resp.hovered() || close_resp.hovered();
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);

    let painter = ui.painter();

    // Subtle vertical tree connector line aligning under the parent host dot
    if draw_tree_guide {
        let guide_x = rect.left() + indent;
        painter.line_segment(
            [
                egui::Pos2::new(guide_x, rect.top()),
                egui::Pos2::new(guide_x, rect.bottom()),
            ],
            Stroke::new(1.0, theme::border_subtle()),
        );
    }

    let bg_rect = egui::Rect::from_min_max(
        egui::Pos2::new(
            rect.left() + if draw_tree_guide { indent + 5.0 } else { 0.0 },
            rect.top() + 1.0,
        ),
        egui::Pos2::new(rect.right(), rect.bottom() - 1.0),
    );

    let fill = if sess.is_focused {
        theme::bg_selected()
    } else if row_hovered {
        theme::bg_hover()
    } else if sess.is_active_tab {
        theme::bg_elevated()
    } else {
        Color32::TRANSPARENT
    };
    if fill != Color32::TRANSPARENT {
        painter.rect_filled(bg_rect, egui::CornerRadius::same(5), fill);
    }

    if sess.is_focused {
        painter.rect_filled(
            egui::Rect::from_min_size(
                egui::Pos2::new(bg_rect.left(), bg_rect.top() + 4.0),
                Vec2::new(2.0, bg_rect.height() - 8.0),
            ),
            1.0,
            theme::accent(),
        );
    }

    // Status dot
    let dot_x = bg_rect.left() + 10.0;
    painter.circle_filled(
        egui::Pos2::new(dot_x, rect.center().y),
        3.0,
        status_color(&sess.status),
    );

    // Reserve right space for split badge / close button
    let show_close = row_hovered || sess.is_focused;
    let right_pad = if show_close {
        24.0
    } else if sess.in_split {
        22.0
    } else {
        8.0
    };
    let text_left = dot_x + 9.0;
    let text_clip = egui::Rect::from_min_max(
        egui::Pos2::new(text_left, rect.top()),
        egui::Pos2::new((rect.right() - right_pad).max(text_left), rect.bottom()),
    );
    painter.with_clip_rect(text_clip).text(
        egui::Pos2::new(text_left, rect.center().y.round()),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::proportional(12.5),
        if sess.is_focused || row_hovered {
            theme::text_primary()
        } else {
            theme::text_secondary()
        },
    );

    if show_close {
        if close_resp.hovered() {
            painter.rect_filled(close_rect, 4.0, theme::border_strong());
        }
        painter.text(
            close_rect.center(),
            egui::Align2::CENTER_CENTER,
            "×",
            egui::FontId::proportional(13.0),
            if close_resp.hovered() {
                theme::text_primary()
            } else {
                theme::text_muted()
            },
        );
    } else if sess.in_split {
        painter.text(
            egui::Pos2::new(rect.right() - 10.0, rect.center().y.round()),
            egui::Align2::RIGHT_CENTER,
            "◫",
            egui::FontId::proportional(11.0),
            theme::text_muted(),
        );
    }

    if close_resp.clicked() {
        *action = Some(SidebarAction::CloseSession(sess.session_id));
    } else if resp.clicked() {
        *action = Some(SidebarAction::FocusSession(sess.session_id));
    }

    resp.context_menu(|ui| {
        if ui.button("Focus Session").clicked() {
            *action = Some(SidebarAction::FocusSession(sess.session_id));
            ui.close();
        }
        if ui.button("Split Right (Ctrl+Shift+D)").clicked() {
            *action = Some(SidebarAction::SplitSession(
                sess.session_id,
                SplitAxis::Horizontal,
            ));
            ui.close();
        }
        if ui.button("Split Down (Ctrl+Shift+E)").clicked() {
            *action = Some(SidebarAction::SplitSession(
                sess.session_id,
                SplitAxis::Vertical,
            ));
            ui.close();
        }
        if !sess.status.is_connected() && ui.button("Reconnect").clicked() {
            *action = Some(SidebarAction::ReconnectSession(sess.session_id));
            ui.close();
        }
        ui.separator();
        if ui
            .button(RichText::new("Close Session").color(theme::status_red()))
            .clicked()
        {
            *action = Some(SidebarAction::CloseSession(sess.session_id));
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
            .rect_filled(rect, egui::CornerRadius::same(5), theme::bg_hover());
    }
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        glyph,
        egui::FontId::proportional(size),
        if resp.hovered() {
            theme::text_primary()
        } else {
            theme::text_secondary()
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
        theme::accent_soft()
    } else if resp.hovered() {
        theme::bg_hover()
    } else {
        theme::bg_elevated()
    };
    let stroke = if active {
        Stroke::new(1.0, theme::accent())
    } else if resp.hovered() {
        Stroke::new(1.0, theme::border_strong())
    } else {
        Stroke::new(1.0, theme::border_subtle())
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
            theme::text_primary()
        } else {
            theme::text_secondary()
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
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(46.0, 36.0), Sense::click());
    let resp = resp
        .on_hover_text(tooltip)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let is_close = matches!(kind, WindowBtnKind::Close);
    if resp.hovered() {
        let bg = if is_close {
            theme::CLOSE_HOVER_BG
        } else {
            theme::bg_hover()
        };
        ui.painter().rect_filled(rect, 0.0, bg);
    }

    // Pixel-aligned crisp vector window icons (zero Unicode font baseline drift)
    let stroke_color = if resp.hovered() && is_close {
        Color32::WHITE
    } else if resp.hovered() {
        theme::text_primary()
    } else {
        theme::text_secondary()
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
        Stroke::new(1.0, theme::border_strong()),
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
        SessionStatus::Connected => theme::status_green(),
        SessionStatus::Connecting(_)
        | SessionStatus::AwaitingHostKey
        | SessionStatus::AwaitingAuth => theme::status_amber(),
        SessionStatus::Disconnected(_) => theme::text_muted(),
        SessionStatus::Error(_) => theme::status_red(),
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

/// Configure native Windows HWND properties to eliminate resize flash/jitter and match the active
/// monitor's native refresh rate:
/// - Solid `#0B0D11` background brush matching `theme::bg_canvas()`
/// - Native Windows 11 dark DWM mode & rounded corners
/// - Strip `CS_HREDRAW | CS_VREDRAW`, suppress `WM_ERASEBKGND`, and pin `WM_NCCALCSIZE` top-left
/// - Pace BOTH `WM_SIZE` and `WM_PAINT` during active border drags to the current monitor's native
///   refresh rate (e.g. 239 Hz / 144 Hz / 60 Hz, dynamically re-queried when moving between monitors)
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
        use windows_sys::Win32::Graphics::Gdi::{
            CreateSolidBrush, DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW,
            GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow,
            ValidateRect,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CS_HREDRAW, CS_VREDRAW, CallWindowProcW, GCL_STYLE, GCLP_HBRBACKGROUND, GWLP_WNDPROC,
            GetClassLongPtrW, KillTimer, SIZE_RESTORED, SetClassLongPtrW, SetTimer,
            SetWindowLongPtrW, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ENTERSIZEMOVE, WM_ERASEBKGND,
            WM_EXITSIZEMOVE, WM_NCCALCSIZE, WM_PAINT, WM_SIZE, WM_TIMER, WNDPROC, WVR_ALIGNLEFT,
            WVR_ALIGNTOP,
        };

        const RESIZE_FLUSH_TIMER_ID: usize = 0x4744_5253; // "GDRS"

        static ORIG_WNDPROC: AtomicIsize = AtomicIsize::new(0);
        static IN_SIZE_MOVE: AtomicBool = AtomicBool::new(false);
        static LAST_RESIZE_US: AtomicU64 = AtomicU64::new(0);
        static FRAME_INTERVAL_US: AtomicU64 = AtomicU64::new(16_667);
        static PENDING_RESIZE_LPARAM: AtomicIsize = AtomicIsize::new(0);
        static EPOCH: OnceLock<Instant> = OnceLock::new();

        fn now_us() -> u64 {
            EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
        }

        unsafe fn refresh_monitor_hz(hwnd: HWND) {
            let mut hz: u32 = 60;
            let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            if !hmon.is_null() {
                let mut mi: MONITORINFOEXW = unsafe { std::mem::zeroed() };
                mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
                if unsafe { GetMonitorInfoW(hmon, &mut mi.monitorInfo) } != 0 {
                    let mut dm: DEVMODEW = unsafe { std::mem::zeroed() };
                    dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
                    if unsafe {
                        EnumDisplaySettingsW(mi.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm)
                    } != 0
                        && dm.dmDisplayFrequency >= 30
                    {
                        hz = dm.dmDisplayFrequency.clamp(30, 360);
                    }
                }
            }
            let interval_us = 1_000_000u64 / hz as u64;
            FRAME_INTERVAL_US.store(interval_us, Ordering::Release);
            crate::ssh::session::set_display_refresh_hz(hz);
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
                WM_DISPLAYCHANGE | WM_DPICHANGED => unsafe {
                    refresh_monitor_hz(hwnd);
                },
                WM_ENTERSIZEMOVE => {
                    unsafe {
                        refresh_monitor_hz(hwnd);
                    }
                    IN_SIZE_MOVE.store(true, Ordering::Release);
                    PENDING_RESIZE_LPARAM.store(0, Ordering::Release);
                    LAST_RESIZE_US.store(0, Ordering::Release);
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
                        LAST_RESIZE_US.store(now_us(), Ordering::Release);
                        unsafe {
                            CallWindowProcW(orig, hwnd, WM_SIZE, SIZE_RESTORED as usize, pending);
                        }
                    }
                    return 0;
                }
                WM_PAINT if IN_SIZE_MOVE.load(Ordering::Acquire) => {
                    // While a deferred WM_SIZE is pending inside the native frame budget, validate the
                    // client rect so Windows doesn't trigger extra DX12 Suboptimal/ResizeBuffers passes.
                    let t = now_us();
                    let last = LAST_RESIZE_US.load(Ordering::Acquire);
                    let budget = FRAME_INTERVAL_US.load(Ordering::Acquire);
                    if last != 0 && t.saturating_sub(last) < budget {
                        unsafe {
                            ValidateRect(hwnd, std::ptr::null());
                        }
                        return 0;
                    }
                }
                WM_SIZE if IN_SIZE_MOVE.load(Ordering::Acquire) && wparam == SIZE_RESTORED as usize => {
                    let t = now_us();
                    let last = LAST_RESIZE_US.load(Ordering::Acquire);
                    let budget = FRAME_INTERVAL_US.load(Ordering::Acquire);
                    if last != 0 && t.saturating_sub(last) < budget {
                        PENDING_RESIZE_LPARAM.store(lparam, Ordering::Release);
                        let flush_ms = ((budget / 1000).max(4) as u32) + 2;
                        unsafe {
                            SetTimer(hwnd, RESIZE_FLUSH_TIMER_ID, flush_ms, None);
                        }
                        return 0;
                    }
                    LAST_RESIZE_US.store(t, Ordering::Release);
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
            refresh_monitor_hz(hwnd);

            // Match theme::bg_canvas() (#0B0D11 -> COLORREF 0x00BBGGRR)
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
