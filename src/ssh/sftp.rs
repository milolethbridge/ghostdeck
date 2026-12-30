//! Built-in SFTP panel state and async operations over an active `russh` session.

use std::ops::Deref;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use russh_sftp::client::SftpSession;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::task::JoinSet;

const BRIDGE_BUFFER: usize = 64 * 1024;

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct RemoteFileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    pub permissions: String,
    pub modified: Option<u32>,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct SftpPanelState {
    pub open: bool,
    pub connected: bool,
    pub loading: bool,
    pub current_dir: String,
    pub entries: Arc<Vec<RemoteFileEntry>>,
    pub status_message: Option<String>,
    pub error_message: Option<String>,
}

impl Default for SftpPanelState {
    fn default() -> Self {
        Self {
            open: false,
            connected: false,
            loading: false,
            current_dir: ".".to_string(),
            entries: Arc::new(Vec::new()),
            status_message: None,
            error_message: None,
        }
    }
}

/// An SFTP client that releases its transport as soon as it is dropped.
///
/// `SftpSession` hands its stream to detached tasks, and the writer cannot be cancelled
/// while the server's receive window is full. It therefore gets an in-memory pipe, and
/// the real stream lives in a task owned by this struct.
pub struct SftpConnection {
    session: SftpSession,
    _bridge: JoinSet<()>,
}

impl SftpConnection {
    pub async fn new<S>(mut stream: S) -> Result<Self>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (local, mut remote) = tokio::io::duplex(BRIDGE_BUFFER);
        let mut bridge = JoinSet::new();
        bridge.spawn(async move {
            let _ = tokio::io::copy_bidirectional_with_sizes(
                &mut stream,
                &mut remote,
                BRIDGE_BUFFER,
                BRIDGE_BUFFER,
            )
            .await;
        });
        let session = SftpSession::new(local).await?;
        Ok(Self {
            session,
            _bridge: bridge,
        })
    }
}

impl Deref for SftpConnection {
    type Target = SftpSession;

    fn deref(&self) -> &SftpSession {
        &self.session
    }
}

pub async fn list_remote_dir(
    sftp: &SftpSession,
    requested_path: &str,
) -> Result<(String, Vec<RemoteFileEntry>)> {
    let canonical = sftp
        .canonicalize(requested_path)
        .await
        .map(|s| s.to_string())
        .unwrap_or_else(|_| requested_path.to_string());

    let read_dir = sftp
        .read_dir(&canonical)
        .await
        .with_context(|| format!("SFTP read_dir failed for {canonical}"))?;

    let mut entries = Vec::new();
    for entry in read_dir {
        let name = entry.file_name();
        if name == "." || name == ".." {
            continue;
        }
        let meta = entry.metadata();
        let is_dir = meta.is_dir();
        let is_symlink = meta.is_symlink();
        let size = meta.size.unwrap_or(0);
        let perms = meta
            .permissions
            .map(format_unix_mode)
            .unwrap_or_else(|| "---------".to_string());

        let full_path = if canonical == "/" {
            format!("/{name}")
        } else {
            format!("{}/{name}", canonical.trim_end_matches('/'))
        };

        entries.push(RemoteFileEntry {
            name,
            path: full_path,
            is_dir,
            is_symlink,
            size,
            permissions: perms,
            modified: meta.mtime,
        });
    }

    // Directories first, then alphabetical case-insensitive
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    Ok((canonical, entries))
}

pub async fn upload_file(sftp: &SftpSession, local_path: &Path, remote_dir: &str) -> Result<String> {
    let file_name = local_path
        .file_name()
        .context("local file has no filename")?
        .to_string_lossy()
        .into_owned();
    let remote_path = if remote_dir == "/" {
        format!("/{file_name}")
    } else {
        format!("{}/{file_name}", remote_dir.trim_end_matches('/'))
    };

    let mut local = tokio::fs::File::open(local_path)
        .await
        .with_context(|| format!("open local file {}", local_path.display()))?;
    let mut remote = sftp
        .create(&remote_path)
        .await
        .with_context(|| format!("create remote file {remote_path}"))?;

    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = local.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        remote.write_all(&buf[..n]).await?;
    }
    remote.flush().await?;
    Ok(remote_path)
}

pub async fn download_file(
    sftp: &SftpSession,
    remote_path: &str,
    local_path: &Path,
) -> Result<()> {
    let mut remote = sftp
        .open(remote_path)
        .await
        .with_context(|| format!("open remote file {remote_path}"))?;
    let mut local = tokio::fs::File::create(local_path)
        .await
        .with_context(|| format!("create local file {}", local_path.display()))?;

    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = remote.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        local.write_all(&buf[..n]).await?;
    }
    local.flush().await?;
    Ok(())
}

pub fn format_unix_mode(mode: u32) -> String {
    let chars = [
        if mode & 0o400 != 0 { 'r' } else { '-' },
        if mode & 0o200 != 0 { 'w' } else { '-' },
        if mode & 0o100 != 0 { 'x' } else { '-' },
        if mode & 0o040 != 0 { 'r' } else { '-' },
        if mode & 0o020 != 0 { 'w' } else { '-' },
        if mode & 0o010 != 0 { 'x' } else { '-' },
        if mode & 0o004 != 0 { 'r' } else { '-' },
        if mode & 0o002 != 0 { 'w' } else { '-' },
        if mode & 0o001 != 0 { 'x' } else { '-' },
    ];
    chars.into_iter().collect()
}

pub fn format_file_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;
    if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::{sleep, timeout};

    use super::*;

    #[tokio::test]
    async fn dropping_connection_ends_tasks_blocked_on_writing() {
        let metrics = tokio::runtime::Handle::current().metrics();
        let baseline = metrics.num_alive_tasks();

        // The peer never reads, and the pipe is too small for the SFTP init packet.
        let (stream, _peer) = tokio::io::duplex(4);
        let connecting = tokio::spawn(SftpConnection::new(stream));
        sleep(Duration::from_millis(50)).await;
        assert!(!connecting.is_finished());

        connecting.abort();
        let _ = connecting.await;
        timeout(Duration::from_secs(5), async {
            while metrics.num_alive_tasks() > baseline {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("SFTP tasks outlived the connection");
    }
}
