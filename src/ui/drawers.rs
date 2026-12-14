//! Right-hand collapsible drawers for SFTP File Browser and Live Port Forwards.

use std::sync::Arc;

use egui::{Color32, RichText, ScrollArea, Ui};
use uuid::Uuid;

use crate::model::{PortForwardDirection, PortForwardRule};
use crate::ssh::sftp::format_file_size;
use crate::ssh::{SessionCmd, SessionHandle};
use crate::ui::theme;

#[derive(Default)]
pub struct DrawerUiState {
    pub sftp_path_input: String,
    pub sftp_new_folder_name: String,
    pub show_new_folder: bool,
    pub fwd_direction: Option<PortForwardDirection>,
    pub fwd_label: String,
    pub fwd_bind_host: String,
    pub fwd_bind_port: String,
    pub fwd_target_host: String,
    pub fwd_target_port: String,
}

impl DrawerUiState {
    pub fn ensure_defaults(&mut self) {
        if self.fwd_direction.is_none() {
            self.fwd_direction = Some(PortForwardDirection::Local);
            self.fwd_bind_host = "127.0.0.1".to_string();
            self.fwd_target_host = "127.0.0.1".to_string();
        }
    }
}

pub fn show_sftp_drawer(ui: &mut Ui, session: &Arc<SessionHandle>, state: &mut DrawerUiState) {
    let (connected, loading, current_dir, entries, status_msg, error_msg) = {
        let st = session.state.lock().unwrap();
        (
            st.sftp.connected,
            st.sftp.loading,
            st.sftp.current_dir.clone(),
            Arc::clone(&st.sftp.entries),
            st.sftp.status_message.clone(),
            st.sftp.error_message.clone(),
        )
    };

    if state.sftp_path_input.is_empty() && !current_dir.is_empty() {
        state.sftp_path_input = current_dir.clone();
    }

    ui.horizontal(|ui| {
        ui.label(
            RichText::new("SFTP")
                .strong()
                .size(13.0)
                .color(theme::text_primary()),
        );
        if loading {
            ui.spinner();
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Refresh").clicked() {
                let target = if current_dir.is_empty() {
                    ".".to_string()
                } else {
                    current_dir.clone()
                };
                let _ = session.cmd_tx.send(SessionCmd::SftpList(target));
            }
            if ui.small_button("Upload").clicked() {
                if let Some(path) = rfd::FileDialog::new().pick_file() {
                    let _ = session.cmd_tx.send(SessionCmd::SftpUpload {
                        local_path: path,
                        remote_dir: current_dir.clone(),
                    });
                }
            }
            if ui.small_button("+ Dir").clicked() {
                state.show_new_folder = !state.show_new_folder;
            }
        });
    });

    ui.add_space(4.0);

    // Path bar
    ui.horizontal(|ui| {
        if ui.small_button("..").on_hover_text("Parent directory").clicked() {
            let parent = parent_unix_path(&current_dir);
            state.sftp_path_input = parent.clone();
            let _ = session.cmd_tx.send(SessionCmd::SftpList(parent));
        }
        let resp = ui.add(
            egui::TextEdit::singleline(&mut state.sftp_path_input)
                .desired_width(ui.available_width() - 36.0)
                .font(egui::FontId::monospace(12.0)),
        );
        if (resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
            || ui.small_button("Go").clicked()
        {
            let target = state.sftp_path_input.trim().to_string();
            if !target.is_empty() {
                let _ = session.cmd_tx.send(SessionCmd::SftpList(target));
            }
        }
    });

    if state.show_new_folder {
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut state.sftp_new_folder_name)
                    .hint_text("new-folder")
                    .desired_width(ui.available_width() - 60.0),
            );
            if ui.small_button("Create").clicked() {
                let name = state.sftp_new_folder_name.trim();
                if !name.is_empty() {
                    let full = if current_dir == "/" {
                        format!("/{name}")
                    } else {
                        format!("{}/{name}", current_dir.trim_end_matches('/'))
                    };
                    let _ = session.cmd_tx.send(SessionCmd::SftpMkdir(full));
                    state.sftp_new_folder_name.clear();
                    state.show_new_folder = false;
                }
            }
        });
    }

    if let Some(err) = error_msg {
        ui.label(RichText::new(err).small().color(theme::status_red()));
    } else if let Some(msg) = status_msg {
        ui.label(RichText::new(msg).small().color(theme::text_muted()));
    }

    ui.separator();

    if !connected && !loading && entries.is_empty() {
        ui.vertical_centered(|ui| {
            ui.add_space(24.0);
            if ui.button("Open SFTP Subsystem").clicked() {
                session.open_sftp();
            }
        });
        return;
    }

    ScrollArea::vertical().id_salt("sftp_file_list").show(ui, |ui| {
        for entry in entries.iter() {
            let row_resp = egui::Frame::new()
                .corner_radius(4)
                .inner_margin(egui::Margin::symmetric(4, 2))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let tag = if entry.is_dir {
                            RichText::new("DIR").monospace().size(10.0).color(theme::status_cyan())
                        } else if entry.is_symlink {
                            RichText::new("LNK").monospace().size(10.0).color(theme::status_amber())
                        } else {
                            RichText::new("   ").monospace().size(10.0).color(theme::text_muted())
                        };
                        ui.label(tag);

                        let name_color = if entry.is_dir {
                            theme::text_primary()
                        } else {
                            theme::text_secondary()
                        };
                        let clicked = ui
                            .selectable_label(false, RichText::new(&entry.name).color(name_color).size(13.0))
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(format!("{}  {}", entry.permissions, entry.path))
                            .clicked();

                        if clicked && entry.is_dir {
                            state.sftp_path_input = entry.path.clone();
                            let _ = session.cmd_tx.send(SessionCmd::SftpList(entry.path.clone()));
                        }

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .small_button(RichText::new("x").color(theme::status_red()))
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text("Delete")
                                .clicked()
                            {
                                let _ = session.cmd_tx.send(SessionCmd::SftpDelete {
                                    path: entry.path.clone(),
                                    is_dir: entry.is_dir,
                                });
                            }
                            if !entry.is_dir {
                                if ui
                                    .small_button("Get")
                                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                                    .on_hover_text("Download file")
                                    .clicked()
                                {
                                    if let Some(save_path) =
                                        rfd::FileDialog::new().set_file_name(&entry.name).save_file()
                                    {
                                        let _ = session.cmd_tx.send(SessionCmd::SftpDownload {
                                            remote_path: entry.path.clone(),
                                            local_path: save_path,
                                        });
                                    }
                                }
                                ui.label(
                                    RichText::new(format_file_size(entry.size))
                                        .monospace()
                                        .size(11.0)
                                        .color(theme::text_muted()),
                                );
                            }
                        });
                    });
                })
                .response;
            if row_resp.hovered() {
                ui.painter().rect_stroke(
                    row_resp.rect,
                    4.0,
                    egui::Stroke::new(1.0, theme::border_subtle()),
                    egui::StrokeKind::Inside,
                );
            }
        }
    });
}

pub fn show_tunnels_drawer(ui: &mut Ui, session: &Arc<SessionHandle>, state: &mut DrawerUiState) {
    state.ensure_defaults();
    let forwards = session.state.lock().unwrap().forwards.clone();

    ui.label(
        RichText::new("Port Forwards")
            .strong()
            .size(13.0)
            .color(theme::text_primary()),
    );
    ui.add_space(6.0);

    // Quick add form
    egui::Frame::new()
        .fill(theme::bg_input())
        .stroke(egui::Stroke::new(1.0, theme::border_subtle()))
        .corner_radius(6)
        .inner_margin(8.0)
        .show(ui, |ui| {
            let mut dir = state.fwd_direction.unwrap_or(PortForwardDirection::Local);
            ui.horizontal(|ui| {
                ui.selectable_value(&mut dir, PortForwardDirection::Local, "Local (-L)");
                ui.selectable_value(&mut dir, PortForwardDirection::Remote, "Remote (-R)");
            });
            state.fwd_direction = Some(dir);

            ui.horizontal(|ui| {
                ui.label(RichText::new("Bind:").small().color(theme::text_muted()));
                ui.add(
                    egui::TextEdit::singleline(&mut state.fwd_bind_host)
                        .desired_width(92.0)
                        .hint_text("127.0.0.1"),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut state.fwd_bind_port)
                        .desired_width(54.0)
                        .hint_text("8080"),
                );
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new("Dest:").small().color(theme::text_muted()));
                ui.add(
                    egui::TextEdit::singleline(&mut state.fwd_target_host)
                        .desired_width(92.0)
                        .hint_text("127.0.0.1"),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut state.fwd_target_port)
                        .desired_width(54.0)
                        .hint_text("80"),
                );
            });

            if ui.button("Start Tunnel").clicked() {
                if let (Ok(bp), Ok(tp)) = (
                    state.fwd_bind_port.trim().parse::<u16>(),
                    state.fwd_target_port.trim().parse::<u16>(),
                ) {
                    let rule = PortForwardRule {
                        id: Uuid::new_v4(),
                        label: if state.fwd_label.trim().is_empty() {
                            format!("{bp} -> {}:{tp}", state.fwd_target_host.trim())
                        } else {
                            state.fwd_label.trim().to_string()
                        },
                        direction: dir,
                        bind_host: state.fwd_bind_host.trim().to_string(),
                        bind_port: bp,
                        target_host: state.fwd_target_host.trim().to_string(),
                        target_port: tp,
                        auto_start: true,
                    };
                    let _ = session.cmd_tx.send(SessionCmd::StartForward(rule));
                    state.fwd_bind_port.clear();
                    state.fwd_target_port.clear();
                }
            }
        });

    ui.add_space(8.0);
    ui.separator();

    ScrollArea::vertical().id_salt("tunnels_list").show(ui, |ui| {
        if forwards.is_empty() {
            ui.label(
                RichText::new("No tunnels active on this session.")
                    .small()
                    .color(theme::text_muted()),
            );
        }
        for fwd in &forwards {
            egui::Frame::new()
                .fill(theme::bg_elevated())
                .stroke(egui::Stroke::new(1.0, theme::border_subtle()))
                .corner_radius(6)
                .inner_margin(8.0)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let dot = if fwd.active {
                            theme::status_green()
                        } else if fwd.error.is_some() {
                            theme::status_red()
                        } else {
                            Color32::from_gray(90)
                        };
                        ui.label(RichText::new("●").color(dot).size(10.0));
                        ui.label(
                            RichText::new(fwd.rule.summary())
                                .monospace()
                                .size(12.0)
                                .color(theme::text_primary()),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if fwd.active {
                                if ui.small_button("Stop").clicked() {
                                    let _ = session.cmd_tx.send(SessionCmd::StopForward(fwd.rule.id));
                                }
                            } else if ui.small_button("Start").clicked() {
                                let _ = session
                                    .cmd_tx
                                    .send(SessionCmd::StartForward(fwd.rule.clone()));
                            }
                        });
                    });
                    if let Some(ref err) = fwd.error {
                        ui.label(RichText::new(err).small().color(theme::status_red()));
                    }
                });
            ui.add_space(4.0);
        }
    });
}

fn parent_unix_path(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "/" {
        return "/".to_string();
    }
    match trimmed.rsplit_once('/') {
        Some(("", _)) => "/".to_string(),
        Some((parent, _)) => parent.to_string(),
        None => ".".to_string(),
    }
}
