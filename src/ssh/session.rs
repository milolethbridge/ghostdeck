//! Async SSH session engine: direct connections, ProxyJump bastion chains,
//! host key verification, Windows SSH agent + DPAPI credentials, port forwarding, and SFTP.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use russh::client::{self, Handle};
use russh::keys::known_hosts::{check_known_hosts, learn_known_hosts};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate, load_secret_key};
use russh::{Channel, ChannelMsg};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinHandle, JoinSet};
use tracing::{error, info, warn};
use uuid::Uuid;

use crate::model::{
    AuthMethod, EffectiveHostSettings, PortForwardDirection, PortForwardRule, Workspace,
};
use crate::security::{cred_store, ssh_agent};
use crate::ssh::sftp::{SftpConnection, SftpPanelState, download_file, list_remote_dir, upload_file};
use crate::vt::GhosttyTerm;

/// Upper bound on flushing the goodbye to a server that has stopped reading.
const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionStatus {
    Connecting(String),
    AwaitingHostKey,
    AwaitingAuth,
    Connected,
    Disconnected(String),
    Error(String),
}

impl SessionStatus {
    pub fn is_connected(&self) -> bool {
        matches!(self, SessionStatus::Connected)
    }
}

pub struct HostKeyPrompt {
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    pub fingerprint: String,
    pub key_changed: bool,
    pub responder: Option<oneshot::Sender<bool>>,
}

pub struct PasswordPrompt {
    pub title: String,
    pub prompt: String,
    pub allow_save: bool,
    /// Responds with `Some((secret, save_to_windows_vault))` or `None` if cancelled.
    pub responder: Option<oneshot::Sender<Option<(String, bool)>>>,
}

#[derive(Clone, Debug)]
pub struct ActiveForwardState {
    pub rule: PortForwardRule,
    pub active: bool,
    pub error: Option<String>,
}

pub struct SessionSharedState {
    pub status: SessionStatus,
    pub host_key_prompt: Option<HostKeyPrompt>,
    pub password_prompt: Option<PasswordPrompt>,
    pub forwards: Vec<ActiveForwardState>,
    pub sftp: SftpPanelState,
    pub remote_title: String,
}

pub enum SessionCmd {
    SendInput(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Disconnect,
    StartForward(PortForwardRule),
    StopForward(Uuid),
    SftpOpen,
    SftpList(String),
    SftpUpload { local_path: PathBuf, remote_dir: String },
    SftpDownload { remote_path: String, local_path: PathBuf },
    SftpMkdir(String),
    SftpDelete { path: String, is_dir: bool },
}

#[allow(dead_code)]
pub struct SessionHandle {
    pub id: Uuid,
    pub host_id: Uuid,
    pub is_local: bool,
    pub is_admin: bool,
    pub display_name: String,
    pub target_summary: String,
    pub color_tag: Option<String>,
    pub terminal: Arc<Mutex<GhosttyTerm>>,
    pub state: Arc<Mutex<SessionSharedState>>,
    pub cmd_tx: mpsc::UnboundedSender<SessionCmd>,
}

impl SessionHandle {
    pub fn send_input(&self, bytes: Vec<u8>) {
        if !bytes.is_empty() {
            let _ = self.cmd_tx.send(SessionCmd::SendInput(bytes));
        }
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        let _ = self.cmd_tx.send(SessionCmd::Resize { cols, rows });
    }

    pub fn disconnect(&self) {
        let _ = self.cmd_tx.send(SessionCmd::Disconnect);
    }

    pub fn open_sftp(&self) {
        let _ = self.cmd_tx.send(SessionCmd::SftpOpen);
    }
}

pub struct SshManager {
    runtime: Arc<tokio::runtime::Runtime>,
}

impl SshManager {
    pub fn new() -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("ghostdeck-ssh")
            .build()
            .context("failed creating Tokio runtime")?;
        Ok(Self {
            runtime: Arc::new(runtime),
        })
    }

    pub fn connect_local(
        &self,
        cols: u16,
        rows: u16,
        admin: bool,
        repaint_ctx: Option<egui::Context>,
    ) -> Result<Arc<SessionHandle>> {
        crate::ssh::local::spawn_local_session(cols, rows, admin, repaint_ctx)
    }

    pub fn connect(
        &self,
        settings: EffectiveHostSettings,
        workspace_snapshot: Workspace,
        cols: u16,
        rows: u16,
        repaint_ctx: Option<egui::Context>,
    ) -> Result<Arc<SessionHandle>> {
        let id = Uuid::new_v4();
        let mut term = GhosttyTerm::new(cols, rows)?;
        let banner = format!(
            "\x1b[2mConnecting to {}@{}:{}...\x1b[0m\r\n",
            settings.username, settings.hostname, settings.port
        );
        let _ = term.write(banner.as_bytes());

        let terminal = Arc::new(Mutex::new(term));
        let initial_forwards = settings
            .port_forwards
            .iter()
            .cloned()
            .map(|rule| ActiveForwardState {
                rule,
                active: false,
                error: None,
            })
            .collect();

        let state = Arc::new(Mutex::new(SessionSharedState {
            status: SessionStatus::Connecting(format!("{}:{}", settings.hostname, settings.port)),
            host_key_prompt: None,
            password_prompt: None,
            forwards: initial_forwards,
            sftp: SftpPanelState::default(),
            remote_title: String::new(),
        }));

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let handle = Arc::new(SessionHandle {
            id,
            host_id: settings.host_id,
            is_local: false,
            is_admin: false,
            display_name: settings.display_name.clone(),
            target_summary: format!("{}@{}:{}", settings.username, settings.hostname, settings.port),
            color_tag: settings.color_tag.clone(),
            terminal: terminal.clone(),
            state: state.clone(),
            cmd_tx,
        });

        let task_handle = handle.clone();
        self.runtime.spawn(async move {
            if let Err(err) = run_session_lifecycle(
                task_handle.clone(),
                settings,
                workspace_snapshot,
                cmd_rx,
                repaint_ctx.clone(),
            )
            .await
            {
                let msg = format!("{err:#}");
                error!("SSH session error: {msg}");
                write_term(&task_handle.terminal, format!("\r\n\x1b[31m[error] {msg}\x1b[0m\r\n").as_bytes());
                if let Ok(mut st) = task_handle.state.lock() {
                    st.status = SessionStatus::Error(msg);
                }
                request_repaint(&repaint_ctx);
            }
        });

        Ok(handle)
    }
}

struct GhostDeckClientHandler {
    host: String,
    port: u16,
    state: Arc<Mutex<SessionSharedState>>,
    repaint_ctx: Option<egui::Context>,
    remote_forward_targets: Arc<Mutex<HashMap<u16, (String, u16)>>>,
}

impl client::Handler for GhostDeckClientHandler {
    type Error = anyhow::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let pubkey = server_public_key.public_key();
        match check_known_hosts(&self.host, self.port, &pubkey) {
            Ok(true) => return Ok(true),
            Ok(false) => {
                // Unknown host -> prompt user interactively
                let fp = pubkey.fingerprint(HashAlg::Sha256).to_string();
                let alg = pubkey.algorithm().to_string();
                let accepted = ask_host_key(
                    &self.state,
                    &self.repaint_ctx,
                    self.host.clone(),
                    self.port,
                    alg,
                    fp,
                    false,
                )
                .await;
                if accepted {
                    let _ = learn_known_hosts(&self.host, self.port, &pubkey);
                }
                return Ok(accepted);
            }
            Err(russh::keys::Error::KeyChanged { .. }) => {
                // Host key mismatch -> show strong warning modal
                let fp = pubkey.fingerprint(HashAlg::Sha256).to_string();
                let alg = pubkey.algorithm().to_string();
                let accepted = ask_host_key(
                    &self.state,
                    &self.repaint_ctx,
                    self.host.clone(),
                    self.port,
                    alg,
                    fp,
                    true,
                )
                .await;
                return Ok(accepted);
            }
            Err(e) => {
                warn!("known_hosts check warning ({e}); prompting user");
                let fp = pubkey.fingerprint(HashAlg::Sha256).to_string();
                let alg = pubkey.algorithm().to_string();
                let accepted = ask_host_key(
                    &self.state,
                    &self.repaint_ctx,
                    self.host.clone(),
                    self.port,
                    alg,
                    fp,
                    false,
                )
                .await;
                if accepted {
                    let _ = learn_known_hosts(&self.host, self.port, &pubkey);
                }
                return Ok(accepted);
            }
        }
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<client::Msg>,
        _connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        _reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let target = {
            let guard = self.remote_forward_targets.lock().ok();
            guard.and_then(|m| m.get(&(connected_port as u16)).cloned())
        };
        if let Some((target_host, target_port)) = target {
            tokio::spawn(async move {
                if let Ok(mut tcp) = tokio::net::TcpStream::connect((target_host.as_str(), target_port)).await {
                    let mut stream = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut tcp).await;
                }
            });
        }
        Ok(())
    }
}

async fn ask_host_key(
    state: &Arc<Mutex<SessionSharedState>>,
    repaint_ctx: &Option<egui::Context>,
    host: String,
    port: u16,
    algorithm: String,
    fingerprint: String,
    key_changed: bool,
) -> bool {
    let (tx, rx) = oneshot::channel();
    if let Ok(mut st) = state.lock() {
        st.status = SessionStatus::AwaitingHostKey;
        st.host_key_prompt = Some(HostKeyPrompt {
            host,
            port,
            algorithm,
            fingerprint,
            key_changed,
            responder: Some(tx),
        });
    }
    request_repaint(repaint_ctx);
    rx.await.unwrap_or(false)
}

async fn ask_password(
    state: &Arc<Mutex<SessionSharedState>>,
    repaint_ctx: &Option<egui::Context>,
    title: String,
    prompt: String,
    allow_save: bool,
) -> Option<(String, bool)> {
    let (tx, rx) = oneshot::channel();
    if let Ok(mut st) = state.lock() {
        st.status = SessionStatus::AwaitingAuth;
        st.password_prompt = Some(PasswordPrompt {
            title,
            prompt,
            allow_save,
            responder: Some(tx),
        });
    }
    request_repaint(repaint_ctx);
    rx.await.ok().flatten()
}

async fn establish_authenticated_handle(
    settings: &EffectiveHostSettings,
    workspace: &Workspace,
    state: &Arc<Mutex<SessionSharedState>>,
    terminal: &Arc<Mutex<GhosttyTerm>>,
    repaint_ctx: &Option<egui::Context>,
    remote_forward_targets: Arc<Mutex<HashMap<u16, (String, u16)>>>,
    depth: u8,
) -> Result<(Handle<GhostDeckClientHandler>, Vec<Handle<GhostDeckClientHandler>>)> {
    if depth > 4 {
        bail!("ProxyJump chain exceeded maximum depth (4 hops)");
    }

    let mut config = client::Config::default();
    if settings.keepalive_secs > 0 {
        config.keepalive_interval = Some(Duration::from_secs(settings.keepalive_secs));
        config.keepalive_max = 3;
    }
    let config = Arc::new(config);

    let mut jump_handles = Vec::new();
    let handler = GhostDeckClientHandler {
        host: settings.hostname.clone(),
        port: settings.port,
        state: state.clone(),
        repaint_ctx: repaint_ctx.clone(),
        remote_forward_targets: remote_forward_targets.clone(),
    };

    let mut handle = if let Some(ref jump_spec) = settings.jump_host {
        let jump_settings = workspace
            .resolve_jump_spec(jump_spec)
            .with_context(|| format!("could not resolve jump host '{jump_spec}'"))?;
        write_term(
            terminal,
            format!(
                "\x1b[2mOpening jump host {}@{}:{}...\x1b[0m\r\n",
                jump_settings.username, jump_settings.hostname, jump_settings.port
            )
            .as_bytes(),
        );
        request_repaint(repaint_ctx);

        let (jump_handle, mut nested) = Box::pin(establish_authenticated_handle(
            &jump_settings,
            workspace,
            state,
            terminal,
            repaint_ctx,
            Arc::new(Mutex::new(HashMap::new())),
            depth + 1,
        ))
        .await
        .with_context(|| format!("jump host {} failed", jump_settings.display_name))?;

        let channel = jump_handle
            .channel_open_direct_tcpip(
                settings.hostname.clone(),
                settings.port as u32,
                "127.0.0.1",
                0,
            )
            .await
            .with_context(|| {
                format!(
                    "jump host failed opening tunnel to {}:{}",
                    settings.hostname, settings.port
                )
            })?;

        jump_handles.append(&mut nested);
        jump_handles.push(jump_handle);

        client::connect_stream(config, channel.into_stream(), handler)
            .await
            .with_context(|| format!("SSH handshake via jump host failed for {}", settings.hostname))?
    } else {
        let addr = (settings.hostname.as_str(), settings.port);
        client::connect(config, addr, handler)
            .await
            .with_context(|| format!("TCP/SSH connect failed to {}:{}", settings.hostname, settings.port))?
    };

    authenticate_handle(&mut handle, settings, state, repaint_ctx).await?;
    Ok((handle, jump_handles))
}

async fn authenticate_handle(
    handle: &mut Handle<GhostDeckClientHandler>,
    settings: &EffectiveHostSettings,
    state: &Arc<Mutex<SessionSharedState>>,
    repaint_ctx: &Option<egui::Context>,
) -> Result<()> {
    let user = &settings.username;

    // 1. System SSH agent (Auto or Agent)
    if matches!(settings.auth, AuthMethod::Auto | AuthMethod::Agent) {
        if ssh_agent::try_authenticate_with_agents(handle, user).await {
            return Ok(());
        }
        if settings.auth == AuthMethod::Agent {
            bail!("SSH agent authentication failed (no matching key accepted by server)");
        }
    }

    // 2. Private key file (explicit or standard ~/.ssh/id_ed25519 / id_rsa)
    if matches!(settings.auth, AuthMethod::Auto | AuthMethod::KeyFile) {
        let mut key_candidates: Vec<PathBuf> = Vec::new();
        if let Some(ref explicit) = settings.identity_file {
            if !explicit.trim().is_empty() {
                key_candidates.push(PathBuf::from(explicit));
            }
        } else if settings.auth == AuthMethod::Auto {
            if let Some(home) = dirs::home_dir() {
                for name in ["id_ed25519", "id_ecdsa", "id_rsa"] {
                    let p = home.join(".ssh").join(name);
                    if p.exists() {
                        key_candidates.push(p);
                    }
                }
            }
        }

        let best_rsa = handle
            .best_supported_rsa_hash()
            .await
            .ok()
            .flatten()
            .flatten()
            .or(Some(HashAlg::Sha512));

        for key_path in key_candidates {
            if !key_path.exists() {
                continue;
            }
            let key_result = match load_secret_key(&key_path, None) {
                Ok(k) => Ok(k),
                Err(_) => {
                    // Check Windows Credential Manager for saved passphrase first
                    let pass_key = format!("{}:passphrase", settings.credential_key);
                    if let Ok(Some(saved_pass)) = cred_store::read_password(&pass_key) {
                        load_secret_key(&key_path, Some(&saved_pass))
                    } else if settings.auth == AuthMethod::KeyFile {
                        if let Some((pass, save)) = ask_password(
                            state,
                            repaint_ctx,
                            format!("Unlock SSH Key ({})", settings.display_name),
                            format!("Passphrase for {}:", key_path.display()),
                            true,
                        )
                        .await
                        {
                            let loaded = load_secret_key(&key_path, Some(&pass));
                            if loaded.is_ok() && save {
                                let _ = cred_store::save_password(&pass_key, user, &pass);
                            }
                            loaded
                        } else {
                            bail!("Key passphrase prompt cancelled");
                        }
                    } else {
                        continue;
                    }
                }
            };

            if let Ok(priv_key) = key_result {
                let hash_alg = if priv_key.algorithm().is_rsa() {
                    best_rsa
                } else {
                    None
                };
                let key_with_alg = PrivateKeyWithHashAlg::new(Arc::new(priv_key), hash_alg);
                if let Ok(res) = handle.authenticate_publickey(user, key_with_alg).await {
                    if res.success() {
                        info!("Authenticated with private key {}", key_path.display());
                        return Ok(());
                    }
                }
            }
        }

        if settings.auth == AuthMethod::KeyFile {
            bail!("Private key authentication failed");
        }
    }

    // 3. Saved password in Windows Credential Manager (DPAPI) - tries both password and keyboard-interactive
    if let Ok(Some(saved_pw)) = cred_store::read_password(&settings.credential_key) {
        if try_password_or_kbd_interactive(handle, user, &saved_pw).await {
            info!("Authenticated using Windows Credential Manager secret");
            return Ok(());
        }
    }

    // 4. Interactive password prompt (with option to save in Windows Credential Manager)
    for attempt in 1..=3 {
        let prompt_msg = if attempt == 1 {
            format!("Password for {}@{}:{}", user, settings.hostname, settings.port)
        } else {
            format!(
                "Authentication failed. Retry password for {}@{} ({attempt}/3):",
                user, settings.hostname
            )
        };
        let Some((password, save_to_vault)) = ask_password(
            state,
            repaint_ctx,
            format!("SSH Login - {}", settings.display_name),
            prompt_msg,
            true,
        )
        .await
        else {
            bail!("Authentication cancelled by user");
        };

        if try_password_or_kbd_interactive(handle, user, &password).await {
            if save_to_vault {
                let _ = cred_store::save_password(&settings.credential_key, user, &password);
            }
            return Ok(());
        }
    }

    bail!("All SSH authentication methods failed for {}@{}", user, settings.hostname)
}

async fn try_password_or_kbd_interactive(
    handle: &mut Handle<GhostDeckClientHandler>,
    user: &str,
    password: &str,
) -> bool {
    if let Ok(res) = handle.authenticate_password(user, password).await {
        if res.success() {
            return true;
        }
    }
    // Fallback to SSH keyboard-interactive (common on PAM-enabled Linux, BSD, and network appliances)
    if let Ok(mut resp) = handle
        .authenticate_keyboard_interactive_start(user, None)
        .await
    {
        for _ in 0..4 {
            match resp {
                client::KeyboardInteractiveAuthResponse::Success => return true,
                client::KeyboardInteractiveAuthResponse::Failure { .. } => return false,
                client::KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                    let answers = prompts.iter().map(|_| password.to_string()).collect();
                    match handle.authenticate_keyboard_interactive_respond(answers).await {
                        Ok(next) => resp = next,
                        Err(_) => return false,
                    }
                }
            }
        }
    }
    false
}

async fn run_session_lifecycle(
    session: Arc<SessionHandle>,
    settings: EffectiveHostSettings,
    workspace: Workspace,
    cmd_rx: mpsc::UnboundedReceiver<SessionCmd>,
    repaint_ctx: Option<egui::Context>,
) -> Result<()> {
    let remote_forward_targets: Arc<Mutex<HashMap<u16, (String, u16)>>> =
        Arc::new(Mutex::new(HashMap::new()));

    let (handle, _jump_handles) = establish_authenticated_handle(
        &settings,
        &workspace,
        &session.state,
        &session.terminal,
        &repaint_ctx,
        remote_forward_targets.clone(),
        0,
    )
    .await?;

    let handle = Arc::new(handle);

    // Open interactive PTY shell channel
    let channel = handle
        .channel_open_session()
        .await
        .context("failed opening SSH session channel")?;

    let (cols, rows) = {
        let t = session.terminal.lock().unwrap();
        (t.cols() as u32, t.rows() as u32)
    };

    channel
        .request_pty(false, "xterm-256color", cols, rows, 0, 0, &[])
        .await
        .context("failed requesting remote PTY")?;

    channel
        .request_shell(false)
        .await
        .context("failed starting remote shell")?;

    if let Ok(mut st) = session.state.lock() {
        st.status = SessionStatus::Connected;
    }
    request_repaint(&repaint_ctx);

    // Run optional startup command
    if let Some(ref startup) = settings.startup_command {
        let trimmed = startup.trim();
        if !trimmed.is_empty() {
            let line = format!("{trimmed}\n");
            let _ = channel.data(line.as_bytes()).await;
        }
    }

    // Start configured auto-start port forwards
    let mut forward_tasks: HashMap<Uuid, JoinHandle<()>> = HashMap::new();
    for rule in settings.port_forwards.iter().filter(|r| r.auto_start) {
        start_port_forward(
            rule.clone(),
            handle.clone(),
            session.state.clone(),
            remote_forward_targets.clone(),
            &mut forward_tasks,
            &repaint_ctx,
        )
        .await;
    }

    run_session_loop(
        session,
        handle,
        channel,
        cmd_rx,
        remote_forward_targets,
        forward_tasks,
        repaint_ctx,
    )
    .await;
    Ok(())
}

/// Pumps the interactive channel and session commands until either side closes.
/// SFTP commands are only queued here; `SftpWorker` runs them.
async fn run_session_loop<H: client::Handler + 'static>(
    session: Arc<SessionHandle>,
    handle: Arc<Handle<H>>,
    mut channel: Channel<client::Msg>,
    mut cmd_rx: mpsc::UnboundedReceiver<SessionCmd>,
    remote_forward_targets: Arc<Mutex<HashMap<u16, (String, u16)>>>,
    mut forward_tasks: HashMap<Uuid, JoinHandle<()>>,
    repaint_ctx: Option<egui::Context>,
) {
    let mut sftp = SftpWorker::spawn(handle.clone(), session.state.clone(), repaint_ctx.clone());
    let mut last_title = String::new();
    let mut last_repaint = std::time::Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(std::time::Instant::now);

    loop {
        tokio::select! {
            msg = channel.wait() => {
                match msg {
                    Some(ChannelMsg::Data { data }) => {
                        let (replies, new_title) = if let Ok(mut t) = session.terminal.lock() {
                            let replies = t.write(&data);
                            let title = t.title();
                            let new_title = if !title.is_empty() && title != last_title {
                                last_title.clear();
                                last_title.push_str(title);
                                Some(last_title.clone())
                            } else {
                                None
                            };
                            (replies, new_title)
                        } else {
                            (Vec::new(), None)
                        };
                        if !replies.is_empty() {
                            let _ = channel.data(&replies[..]).await;
                        }
                        if let Some(title) = new_title {
                            if let Ok(mut st) = session.state.lock() {
                                st.remote_title = title;
                            }
                        }
                        request_repaint_coalesced(&repaint_ctx, &mut last_repaint);
                    }
                    Some(ChannelMsg::ExtendedData { data, .. }) => {
                        let _ = write_term(&session.terminal, &data);
                        request_repaint_coalesced(&repaint_ctx, &mut last_repaint);
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => {
                        let note = format!("\r\n\x1b[2m[process exited with status {exit_status}]\x1b[0m\r\n");
                        let _ = write_term(&session.terminal, note.as_bytes());
                        request_repaint(&repaint_ctx);
                    }
                    Some(ChannelMsg::Eof) | Some(ChannelMsg::Close) | None => {
                        let note = "\r\n\x1b[2m[connection closed]\x1b[0m\r\n";
                        let _ = write_term(&session.terminal, note.as_bytes());
                        if let Ok(mut st) = session.state.lock() {
                            st.status = SessionStatus::Disconnected("Connection closed".into());
                        }
                        request_repaint(&repaint_ctx);
                        break;
                    }
                    _ => {}
                }
            }
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else {
                    break;
                };
                match cmd {
                    SessionCmd::SendInput(bytes) => {
                        let _ = channel.data(&bytes[..]).await;
                    }
                    SessionCmd::Resize { cols, rows } => {
                        let _ = channel.window_change(cols as u32, rows as u32, 0, 0).await;
                    }
                    SessionCmd::Disconnect => {
                        // Stop transfers first so they cannot compete with the goodbye.
                        sftp.shutdown().await;
                        if let Ok(mut st) = session.state.lock() {
                            st.status = SessionStatus::Disconnected("Disconnected".into());
                        }
                        request_repaint(&repaint_ctx);
                        let _ = tokio::time::timeout(DISCONNECT_TIMEOUT, async {
                            let _ = channel.eof().await;
                            let _ = handle.disconnect(russh::Disconnect::ByApplication, "User disconnected", "en").await;
                        })
                        .await;
                        break;
                    }
                    SessionCmd::StartForward(rule) => {
                        if let Ok(mut st) = session.state.lock() {
                            if !st.forwards.iter().any(|f| f.rule.id == rule.id) {
                                st.forwards.push(ActiveForwardState {
                                    rule: rule.clone(),
                                    active: false,
                                    error: None,
                                });
                            }
                        }
                        start_port_forward(
                            rule,
                            handle.clone(),
                            session.state.clone(),
                            remote_forward_targets.clone(),
                            &mut forward_tasks,
                            &repaint_ctx,
                        )
                        .await;
                    }
                    SessionCmd::StopForward(rule_id) => {
                        if let Some(jh) = forward_tasks.remove(&rule_id) {
                            jh.abort();
                        }
                        let remote_cancel = {
                            let mut cancel = None;
                            if let Ok(mut st) = session.state.lock() {
                                if let Some(f) = st.forwards.iter_mut().find(|f| f.rule.id == rule_id) {
                                    if f.rule.direction == PortForwardDirection::Remote {
                                        cancel = Some((f.rule.bind_host.clone(), f.rule.bind_port));
                                    }
                                    f.active = false;
                                    f.error = None;
                                }
                            }
                            cancel
                        };
                        if let Some((bind_host, bind_port)) = remote_cancel {
                            let _ = handle
                                .cancel_tcpip_forward(bind_host, bind_port as u32)
                                .await;
                            if let Ok(mut map) = remote_forward_targets.lock() {
                                map.remove(&bind_port);
                            }
                        }
                        request_repaint(&repaint_ctx);
                    }
                    cmd @ (SessionCmd::SftpOpen
                    | SessionCmd::SftpList(_)
                    | SessionCmd::SftpUpload { .. }
                    | SessionCmd::SftpDownload { .. }
                    | SessionCmd::SftpMkdir(_)
                    | SessionCmd::SftpDelete { .. }) => sftp.submit(cmd),
                }
            }
        }
    }

    sftp.shutdown().await;
    for (_, jh) in forward_tasks {
        jh.abort();
    }
}

async fn start_port_forward<H: client::Handler + 'static>(
    rule: PortForwardRule,
    handle: Arc<Handle<H>>,
    state: Arc<Mutex<SessionSharedState>>,
    remote_forward_targets: Arc<Mutex<HashMap<u16, (String, u16)>>>,
    forward_tasks: &mut HashMap<Uuid, JoinHandle<()>>,
    repaint_ctx: &Option<egui::Context>,
) {
    match rule.direction {
        PortForwardDirection::Local => {
            let bind_addr = format!("{}:{}", rule.bind_host, rule.bind_port);
            match TcpListener::bind(&bind_addr).await {
                Ok(listener) => {
                    update_forward_status(&state, rule.id, true, None, repaint_ctx);
                    let target_host = rule.target_host.clone();
                    let target_port = rule.target_port as u32;
                    let jh = tokio::spawn(async move {
                        while let Ok((mut tcp, peer)) = listener.accept().await {
                            let h = handle.clone();
                            let th = target_host.clone();
                            tokio::spawn(async move {
                                if let Ok(ch) = h
                                    .channel_open_direct_tcpip(
                                        th,
                                        target_port,
                                        peer.ip().to_string(),
                                        peer.port() as u32,
                                    )
                                    .await
                                {
                                    let mut ssh_stream = ch.into_stream();
                                    let _ = tokio::io::copy_bidirectional(&mut tcp, &mut ssh_stream).await;
                                }
                            });
                        }
                    });
                    forward_tasks.insert(rule.id, jh);
                }
                Err(e) => {
                    update_forward_status(&state, rule.id, false, Some(format!("Bind failed: {e}")), repaint_ctx);
                }
            }
        }
        PortForwardDirection::Remote => {
            match handle
                .tcpip_forward(rule.bind_host.clone(), rule.bind_port as u32)
                .await
            {
                Ok(_) => {
                    if let Ok(mut map) = remote_forward_targets.lock() {
                        map.insert(rule.bind_port, (rule.target_host.clone(), rule.target_port));
                    }
                    update_forward_status(&state, rule.id, true, None, repaint_ctx);
                }
                Err(e) => {
                    update_forward_status(
                        &state,
                        rule.id,
                        false,
                        Some(format!("Remote forward failed: {e}")),
                        repaint_ctx,
                    );
                }
            }
        }
    }
}

fn update_forward_status(
    state: &Arc<Mutex<SessionSharedState>>,
    rule_id: Uuid,
    active: bool,
    error: Option<String>,
    repaint_ctx: &Option<egui::Context>,
) {
    if let Ok(mut st) = state.lock() {
        if let Some(f) = st.forwards.iter_mut().find(|f| f.rule.id == rule_id) {
            f.active = active;
            f.error = error;
        }
    }
    request_repaint(repaint_ctx);
}

/// Runs a session's SFTP commands on their own task, one at a time in submission order,
/// so a slow server never holds up the interactive channel. Dropping it aborts the task.
struct SftpWorker {
    cmd_tx: mpsc::UnboundedSender<SessionCmd>,
    tasks: JoinSet<()>,
    state: Arc<Mutex<SessionSharedState>>,
    repaint_ctx: Option<egui::Context>,
}

impl SftpWorker {
    fn spawn<H: client::Handler + 'static>(
        handle: Arc<Handle<H>>,
        state: Arc<Mutex<SessionSharedState>>,
        repaint_ctx: Option<egui::Context>,
    ) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let mut tasks = JoinSet::new();
        tasks.spawn(run_sftp_worker(handle, state.clone(), repaint_ctx.clone(), cmd_rx));
        Self {
            cmd_tx,
            tasks,
            state,
            repaint_ctx,
        }
    }

    fn submit(&self, cmd: SessionCmd) {
        let _ = self.cmd_tx.send(cmd);
    }

    /// Cancels running and queued commands, and waits for the task to be gone so it
    /// can no longer touch the panel state.
    async fn shutdown(&mut self) {
        self.tasks.shutdown().await;
        if let Ok(mut st) = self.state.lock() {
            st.sftp.connected = false;
            if st.sftp.loading {
                st.sftp.loading = false;
                st.sftp.status_message = Some("Cancelled: session closed".into());
            }
        }
        request_repaint(&self.repaint_ctx);
    }
}

async fn run_sftp_worker<H: client::Handler + 'static>(
    handle: Arc<Handle<H>>,
    state: Arc<Mutex<SessionSharedState>>,
    repaint_ctx: Option<egui::Context>,
    mut cmd_rx: mpsc::UnboundedReceiver<SessionCmd>,
) {
    let mut sftp_client: Option<SftpConnection> = None;
    while let Some(cmd) = cmd_rx.recv().await {
        ensure_sftp(&handle, &mut sftp_client, &state, &repaint_ctx).await;
        let Some(ref sftp) = sftp_client else {
            continue;
        };
        match cmd {
            SessionCmd::SftpOpen => refresh_sftp_dir(sftp, ".", &state, &repaint_ctx).await,
            SessionCmd::SftpList(path) => refresh_sftp_dir(sftp, &path, &state, &repaint_ctx).await,
            SessionCmd::SftpUpload { local_path, remote_dir } => {
                set_sftp_loading(&state, true, Some("Uploading..."), &repaint_ctx);
                match upload_file(sftp, &local_path, &remote_dir).await {
                    Ok(dest) => {
                        set_sftp_loading(&state, false, Some(&format!("Uploaded to {dest}")), &repaint_ctx);
                        refresh_sftp_dir(sftp, &remote_dir, &state, &repaint_ctx).await;
                    }
                    Err(e) => set_sftp_error(&state, format!("Upload failed: {e:#}"), &repaint_ctx),
                }
            }
            SessionCmd::SftpDownload { remote_path, local_path } => {
                set_sftp_loading(&state, true, Some("Downloading..."), &repaint_ctx);
                match download_file(sftp, &remote_path, &local_path).await {
                    Ok(()) => set_sftp_loading(
                        &state,
                        false,
                        Some(&format!("Saved to {}", local_path.display())),
                        &repaint_ctx,
                    ),
                    Err(e) => set_sftp_error(&state, format!("Download failed: {e:#}"), &repaint_ctx),
                }
            }
            SessionCmd::SftpMkdir(path) => match sftp.create_dir(&path).await {
                Ok(()) => refresh_current_sftp_dir(sftp, &state, &repaint_ctx).await,
                Err(e) => set_sftp_error(&state, format!("mkdir failed: {e}"), &repaint_ctx),
            },
            SessionCmd::SftpDelete { path, is_dir } => {
                let res = if is_dir {
                    sftp.remove_dir(&path).await
                } else {
                    sftp.remove_file(&path).await
                };
                match res {
                    Ok(()) => refresh_current_sftp_dir(sftp, &state, &repaint_ctx).await,
                    Err(e) => set_sftp_error(&state, format!("Delete failed: {e}"), &repaint_ctx),
                }
            }
            SessionCmd::SendInput(_)
            | SessionCmd::Resize { .. }
            | SessionCmd::Disconnect
            | SessionCmd::StartForward(_)
            | SessionCmd::StopForward(_) => {
                debug_assert!(false, "non-SFTP command sent to the SFTP worker");
            }
        }
    }
}

async fn ensure_sftp<H: client::Handler>(
    handle: &Handle<H>,
    sftp_client: &mut Option<SftpConnection>,
    state: &Arc<Mutex<SessionSharedState>>,
    repaint_ctx: &Option<egui::Context>,
) {
    if sftp_client.is_some() {
        return;
    }
    set_sftp_loading(state, true, Some("Opening SFTP subsystem..."), repaint_ctx);
    match handle.channel_open_session().await {
        Ok(ch) => match ch.request_subsystem(true, "sftp").await {
            Ok(()) => match SftpConnection::new(ch.into_stream()).await {
                Ok(sftp) => {
                    *sftp_client = Some(sftp);
                    if let Ok(mut st) = state.lock() {
                        st.sftp.connected = true;
                        st.sftp.error_message = None;
                    }
                }
                Err(e) => set_sftp_error(state, format!("SFTP init failed: {e}"), repaint_ctx),
            },
            Err(e) => set_sftp_error(state, format!("SFTP subsystem request failed: {e}"), repaint_ctx),
        },
        Err(e) => set_sftp_error(state, format!("Failed opening SFTP channel: {e}"), repaint_ctx),
    }
}

async fn refresh_current_sftp_dir(
    sftp: &SftpConnection,
    state: &Arc<Mutex<SessionSharedState>>,
    repaint_ctx: &Option<egui::Context>,
) {
    let cur = state.lock().map(|s| s.sftp.current_dir.clone()).unwrap_or_else(|_| ".".into());
    refresh_sftp_dir(sftp, &cur, state, repaint_ctx).await;
}

async fn refresh_sftp_dir(
    sftp: &SftpConnection,
    path: &str,
    state: &Arc<Mutex<SessionSharedState>>,
    repaint_ctx: &Option<egui::Context>,
) {
    set_sftp_loading(state, true, None, repaint_ctx);
    match list_remote_dir(sftp, path).await {
        Ok((canonical, entries)) => {
            if let Ok(mut st) = state.lock() {
                st.sftp.current_dir = canonical;
                st.sftp.entries = Arc::new(entries);
                st.sftp.loading = false;
                st.sftp.error_message = None;
            }
            request_repaint(repaint_ctx);
        }
        Err(e) => set_sftp_error(state, format!("{e:#}"), repaint_ctx),
    }
}

fn set_sftp_loading(
    state: &Arc<Mutex<SessionSharedState>>,
    loading: bool,
    msg: Option<&str>,
    repaint_ctx: &Option<egui::Context>,
) {
    if let Ok(mut st) = state.lock() {
        st.sftp.loading = loading;
        if let Some(m) = msg {
            st.sftp.status_message = Some(m.to_string());
        }
    }
    request_repaint(repaint_ctx);
}

fn set_sftp_error(
    state: &Arc<Mutex<SessionSharedState>>,
    err: String,
    repaint_ctx: &Option<egui::Context>,
) {
    if let Ok(mut st) = state.lock() {
        st.sftp.loading = false;
        st.sftp.error_message = Some(err);
    }
    request_repaint(repaint_ctx);
}

fn write_term(terminal: &Arc<Mutex<GhosttyTerm>>, bytes: &[u8]) -> Vec<u8> {
    if let Ok(mut t) = terminal.lock() {
        t.write(bytes)
    } else {
        Vec::new()
    }
}

/// Native display frame interval in microseconds (defaults to 60 Hz until queried from the active monitor).
static DISPLAY_FRAME_INTERVAL_US: AtomicU64 = AtomicU64::new(16_667);

/// Update the coalescing interval to match the active monitor's refresh rate (e.g. 239 Hz -> 4184 us).
pub fn set_display_refresh_hz(hz: u32) {
    let clamped = hz.clamp(30, 360) as u64;
    DISPLAY_FRAME_INTERVAL_US.store(1_000_000 / clamped, Ordering::Release);
}

pub(crate) fn request_repaint(ctx: &Option<egui::Context>) {
    if let Some(c) = ctx {
        c.request_repaint();
    }
}

pub(crate) fn request_repaint_coalesced(
    ctx: &Option<egui::Context>,
    last_repaint: &mut std::time::Instant,
) {
    let Some(c) = ctx else {
        return;
    };
    let min_interval = Duration::from_micros(DISPLAY_FRAME_INTERVAL_US.load(Ordering::Acquire));
    let now = std::time::Instant::now();
    if now.duration_since(*last_repaint) >= min_interval {
        *last_repaint = now;
        c.request_repaint();
    } else {
        c.request_repaint_after(min_interval);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Weak;

    use russh::keys::PrivateKey;
    use russh::keys::ssh_key::private::Ed25519Keypair;
    use russh::{ChannelId, server};
    use russh_sftp::protocol::{FileAttributes, SftpString, Status, StatusCode};
    use tokio::sync::Semaphore;
    use tokio::time::{sleep, timeout};

    use super::*;

    const LIMIT: Duration = Duration::from_secs(5);

    struct TestClient;

    impl client::Handler for TestClient {
        type Error = russh::Error;

        async fn check_server_key(&mut self, _key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
            Ok(true)
        }
    }

    /// Echo shell on the first channel, SFTP on the second.
    struct TestServer {
        /// Leave the SFTP channel open request unanswered.
        hold_sftp_open: bool,
        held_open: Option<server::ChannelOpenHandle>,
        shell: Option<ChannelId>,
        sftp_channel: Option<Channel<server::Msg>>,
        sftp: GatedSftp,
        events: mpsc::UnboundedSender<String>,
    }

    impl server::Handler for TestServer {
        type Error = russh::Error;

        async fn auth_none(&mut self, _user: &str) -> Result<server::Auth, Self::Error> {
            Ok(server::Auth::Accept)
        }

        async fn channel_open_session(
            &mut self,
            channel: Channel<server::Msg>,
            reply: server::ChannelOpenHandle,
            _session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            if self.shell.is_none() {
                self.shell = Some(channel.id());
                reply.accept().await;
                return Ok(());
            }
            let _ = self.events.send("sftp-open".into());
            if self.hold_sftp_open {
                self.held_open = Some(reply);
            } else {
                self.sftp_channel = Some(channel);
                reply.accept().await;
            }
            Ok(())
        }

        async fn data(
            &mut self,
            channel: ChannelId,
            data: &[u8],
            session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            if self.shell == Some(channel) {
                let _ = self.events.send(format!("input:{}", String::from_utf8_lossy(data)));
                session.data(channel, data.to_vec())?;
            }
            Ok(())
        }

        async fn window_change_request(
            &mut self,
            _channel: ChannelId,
            cols: u32,
            rows: u32,
            _pix_width: u32,
            _pix_height: u32,
            _session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            let _ = self.events.send(format!("resize:{cols}x{rows}"));
            Ok(())
        }

        async fn subsystem_request(
            &mut self,
            channel: ChannelId,
            _name: &str,
            session: &mut server::Session,
        ) -> Result<(), Self::Error> {
            let _ = session.channel_success(channel);
            if let Some(ch) = self.sftp_channel.take() {
                russh_sftp::server::run(ch.into_stream(), self.sftp.clone()).await;
            }
            Ok(())
        }
    }

    /// Finishes one mkdir/rmdir per permit added to `gate`.
    #[derive(Clone)]
    struct GatedSftp {
        gate: Arc<Semaphore>,
        events: mpsc::UnboundedSender<String>,
    }

    impl GatedSftp {
        async fn run_gated(&self, path: String) -> Result<Status, StatusCode> {
            let _ = self.events.send(format!("start:{path}"));
            self.gate.acquire().await.unwrap().forget();
            let _ = self.events.send(format!("end:{path}"));
            // The server library sends this as an ordinary success status.
            Err(StatusCode::Ok)
        }
    }

    impl russh_sftp::server::Handler for GatedSftp {
        type Error = StatusCode;

        fn unimplemented(&self) -> Self::Error {
            StatusCode::OpUnsupported
        }

        async fn mkdir(
            &mut self,
            _id: u32,
            path: SftpString,
            _attrs: FileAttributes,
        ) -> Result<Status, Self::Error> {
            self.run_gated(path.to_string()).await
        }

        async fn rmdir(&mut self, _id: u32, path: SftpString) -> Result<Status, Self::Error> {
            self.run_gated(path.to_string()).await
        }
    }

    struct Fixture {
        session: Arc<SessionHandle>,
        client: Weak<Handle<TestClient>>,
        events: mpsc::UnboundedReceiver<String>,
        gate: Arc<Semaphore>,
        session_task: JoinHandle<()>,
        server_task: JoinHandle<()>,
    }

    impl Fixture {
        async fn start(hold_sftp_open: bool) -> Self {
            let (events_tx, events) = mpsc::unbounded_channel();
            let gate = Arc::new(Semaphore::new(0));
            let server = TestServer {
                hold_sftp_open,
                held_open: None,
                shell: None,
                sftp_channel: None,
                sftp: GatedSftp {
                    gate: gate.clone(),
                    events: events_tx.clone(),
                },
                events: events_tx,
            };
            let mut config = server::Config::default();
            config.keys.push(PrivateKey::from(Ed25519Keypair::from_seed(&[7; 32])));

            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server_task = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                if let Ok(running) = server::run_stream(Arc::new(config), socket, server).await {
                    let _ = running.await;
                }
            });

            let mut client = client::connect(Arc::new(client::Config::default()), addr, TestClient)
                .await
                .unwrap();
            assert!(client.authenticate_none("test").await.unwrap().success());
            let client = Arc::new(client);
            let channel = client.channel_open_session().await.unwrap();

            let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
            let session = Arc::new(SessionHandle {
                id: Uuid::new_v4(),
                host_id: Uuid::new_v4(),
                is_local: false,
                is_admin: false,
                display_name: "test".into(),
                target_summary: "test".into(),
                color_tag: None,
                terminal: Arc::new(Mutex::new(GhosttyTerm::new(80, 24).unwrap())),
                state: Arc::new(Mutex::new(SessionSharedState {
                    status: SessionStatus::Connected,
                    host_key_prompt: None,
                    password_prompt: None,
                    forwards: Vec::new(),
                    sftp: SftpPanelState::default(),
                    remote_title: String::new(),
                })),
                cmd_tx,
            });
            let weak_client = Arc::downgrade(&client);
            let session_task = tokio::spawn(run_session_loop(
                session.clone(),
                client,
                channel,
                cmd_rx,
                Arc::new(Mutex::new(HashMap::new())),
                HashMap::new(),
                None,
            ));
            Self {
                session,
                client: weak_client,
                events,
                gate,
                session_task,
                server_task,
            }
        }

        fn send(&self, cmd: SessionCmd) {
            assert!(self.session.cmd_tx.send(cmd).is_ok());
        }

        async fn expect_event(&mut self, expected: &str) {
            let event = timeout(LIMIT, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {expected:?}"));
            assert_eq!(event.as_deref(), Some(expected));
        }

        /// Input must reach the server and its echo must reach the terminal.
        async fn assert_interactive(&mut self) {
            self.session.send_input(b"ping".to_vec());
            self.expect_event("input:ping").await;
            timeout(LIMIT, async {
                while !self.first_row().starts_with("ping") {
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("echo never reached the terminal");
        }

        fn first_row(&self) -> String {
            let snap = self.session.terminal.lock().unwrap().snapshot();
            snap.grid[0].cells.iter().map(|c| c.text.as_str()).collect()
        }

        async fn assert_disconnects_cleanly(self) {
            self.session.disconnect();
            timeout(LIMIT, self.session_task)
                .await
                .expect("disconnect stalled")
                .unwrap();
            timeout(LIMIT, self.server_task)
                .await
                .expect("connection left open")
                .unwrap();
            assert!(self.client.upgrade().is_none(), "SFTP worker leaked the SSH handle");
            let st = self.session.state.lock().unwrap();
            assert_eq!(st.status, SessionStatus::Disconnected("Disconnected".into()));
            assert!(!st.sftp.loading);
            assert!(!st.sftp.connected);
        }
    }

    #[tokio::test]
    async fn unanswered_sftp_open_does_not_stall_session() {
        let mut fx = Fixture::start(true).await;
        fx.send(SessionCmd::SftpOpen);
        fx.expect_event("sftp-open").await;

        fx.assert_interactive().await;
        fx.session.resize(100, 30);
        fx.expect_event("resize:100x30").await;
        assert!(fx.session.state.lock().unwrap().sftp.loading);

        fx.assert_disconnects_cleanly().await;
    }

    #[tokio::test]
    async fn slow_sftp_commands_stay_ordered_without_stalling_session() {
        let mut fx = Fixture::start(false).await;
        fx.send(SessionCmd::SftpMkdir("a".into()));
        fx.send(SessionCmd::SftpMkdir("b".into()));
        fx.send(SessionCmd::SftpDelete {
            path: "c".into(),
            is_dir: true,
        });
        fx.expect_event("sftp-open").await;
        fx.expect_event("start:a").await;

        fx.assert_interactive().await;
        assert!(fx.events.try_recv().is_err(), "next command started early");

        fx.gate.add_permits(1);
        fx.expect_event("end:a").await;
        fx.expect_event("start:b").await;
        fx.gate.add_permits(1);
        fx.expect_event("end:b").await;
        fx.expect_event("start:c").await;

        // "c" is still in flight.
        fx.assert_disconnects_cleanly().await;
    }
}
