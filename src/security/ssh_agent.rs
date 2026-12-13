//! System SSH Agent authentication via `russh::keys::agent::client::AgentClient`.
//!
//! Tries Windows OpenSSH named pipe (`\\.\pipe\openssh-ssh-agent`, also used by
//! 1Password and Bitwarden SSH agents on Windows), then falls back to PuTTY Pageant.

use russh::client::Handle;
use russh::keys::HashAlg;
use russh::keys::agent::client::AgentClient;
use tracing::{debug, info};

/// Attempt public-key authentication using every available system SSH agent.
pub async fn try_authenticate_with_agents<H: russh::client::Handler>(
    handle: &mut Handle<H>,
    username: &str,
) -> bool {
    let best_rsa = handle
        .best_supported_rsa_hash()
        .await
        .ok()
        .flatten()
        .flatten()
        .or(Some(HashAlg::Sha512));

    // 1. Windows OpenSSH / Bitwarden / 1Password named pipe
    #[cfg(windows)]
    {
        let pipe_name = std::env::var("SSH_AUTH_SOCK")
            .ok()
            .filter(|s| s.starts_with(r"\\.\pipe\"))
            .unwrap_or_else(|| r"\\.\pipe\openssh-ssh-agent".to_string());

        if let Ok(mut agent) = AgentClient::connect_named_pipe(&pipe_name).await {
            debug!("Connected to Windows SSH agent pipe: {pipe_name}");
            if try_agent_identities(handle, username, best_rsa, &mut agent).await {
                return true;
            }
        }

        // 2. PuTTY Pageant fallback
        if let Ok(mut agent) = AgentClient::connect_pageant().await {
            debug!("Connected to PuTTY Pageant");
            if try_agent_identities(handle, username, best_rsa, &mut agent).await {
                return true;
            }
        }
    }

    // Non-Windows fallback via SSH_AUTH_SOCK
    #[cfg(not(windows))]
    {
        if let Ok(mut agent) = AgentClient::connect_env().await {
            if try_agent_identities(handle, username, best_rsa, &mut agent).await {
                return true;
            }
        }
    }

    false
}

async fn try_agent_identities<H, S>(
    handle: &mut Handle<H>,
    username: &str,
    best_rsa: Option<HashAlg>,
    agent: &mut AgentClient<S>,
) -> bool
where
    H: russh::client::Handler,
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
{
    let identities = match agent.request_identities().await {
        Ok(list) => list,
        Err(e) => {
            debug!("Failed listing SSH agent identities: {e}");
            return false;
        }
    };

    for id in identities {
        let pubkey = id.public_key().into_owned();
        let hash_alg = if pubkey.algorithm().is_rsa() {
            best_rsa
        } else {
            None
        };
        match handle
            .authenticate_publickey_with(username, pubkey, hash_alg, agent)
            .await
        {
            Ok(res) if res.success() => {
                info!("Authenticated via SSH agent key: {}", id.comment());
                return true;
            }
            Ok(_) => {}
            Err(e) => {
                debug!("Agent key '{}' rejected: {e}", id.comment());
            }
        }
    }
    false
}
