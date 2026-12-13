//! Parser and importer for OpenSSH `~/.ssh/config` files.

use std::path::PathBuf;

use anyhow::{Context, Result};

use super::config::{
    GroupNode, GroupSettings, HostNode, PortForwardDirection, PortForwardRule, TreeNode, Workspace,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedSshHost {
    pub alias: String,
    pub hostname: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Option<String>,
    pub proxy_jump: Option<String>,
    pub forward_agent: Option<bool>,
    pub port_forwards: Vec<PortForwardRule>,
}

pub fn default_ssh_config_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".ssh").join("config"))
}

pub fn read_default_ssh_config() -> Result<Vec<ImportedSshHost>> {
    let path = default_ssh_config_path().context("could not locate user home directory")?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let content = std::fs::read_to_string(&path)
        .with_context(|| format!("failed reading {}", path.display()))?;
    Ok(parse_ssh_config_str(&content))
}

pub fn parse_ssh_config_str(content: &str) -> Vec<ImportedSshHost> {
    let mut results = Vec::new();
    let mut current_aliases: Vec<String> = Vec::new();
    let mut hostname: Option<String> = None;
    let mut user: Option<String> = None;
    let mut port: Option<u16> = None;
    let mut identity_file: Option<String> = None;
    let mut proxy_jump: Option<String> = None;
    let mut forward_agent: Option<bool> = None;
    let mut port_forwards: Vec<PortForwardRule> = Vec::new();

    let flush = |aliases: &mut Vec<String>,
                 hostname: &mut Option<String>,
                 user: &mut Option<String>,
                 port: &mut Option<u16>,
                 identity_file: &mut Option<String>,
                 proxy_jump: &mut Option<String>,
                 forward_agent: &mut Option<bool>,
                 port_forwards: &mut Vec<PortForwardRule>,
                 results: &mut Vec<ImportedSshHost>| {
        for alias in aliases.drain(..) {
            if alias.contains('*') || alias.contains('?') || alias.starts_with('!') {
                continue;
            }
            let target_host = hostname.clone().unwrap_or_else(|| alias.clone());
            results.push(ImportedSshHost {
                alias,
                hostname: target_host,
                user: user.clone(),
                port: *port,
                identity_file: identity_file.clone(),
                proxy_jump: proxy_jump.clone(),
                forward_agent: *forward_agent,
                port_forwards: port_forwards.clone(),
            });
        }
        *hostname = None;
        *user = None;
        *port = None;
        *identity_file = None;
        *proxy_jump = None;
        *forward_agent = None;
        port_forwards.clear();
    };

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Support both `Key Value` and `Key=Value`
        let (key, val) = if let Some((k, v)) = line.split_once(char::is_whitespace) {
            (k.trim(), v.trim())
        } else if let Some((k, v)) = line.split_once('=') {
            (k.trim(), v.trim())
        } else {
            continue;
        };
        let val = val.trim_matches('"');

        match key.to_ascii_lowercase().as_str() {
            "host" => {
                flush(
                    &mut current_aliases,
                    &mut hostname,
                    &mut user,
                    &mut port,
                    &mut identity_file,
                    &mut proxy_jump,
                    &mut forward_agent,
                    &mut port_forwards,
                    &mut results,
                );
                current_aliases = val.split_whitespace().map(|s| s.to_string()).collect();
            }
            "match" => {
                flush(
                    &mut current_aliases,
                    &mut hostname,
                    &mut user,
                    &mut port,
                    &mut identity_file,
                    &mut proxy_jump,
                    &mut forward_agent,
                    &mut port_forwards,
                    &mut results,
                );
            }
            "hostname" => hostname = Some(val.to_string()),
            "user" => user = Some(val.to_string()),
            "port" => {
                if let Ok(p) = val.parse::<u16>() {
                    port = Some(p);
                }
            }
            "identityfile" => {
                if identity_file.is_none() {
                    identity_file = Some(expand_tilde(val));
                }
            }
            "proxyjump" => proxy_jump = Some(val.to_string()),
            "forwardagent" => {
                forward_agent = Some(matches!(val.to_ascii_lowercase().as_str(), "yes" | "true" | "1"));
            }
            "localforward" => {
                if let Some(rule) = parse_forward_directive(val, PortForwardDirection::Local) {
                    port_forwards.push(rule);
                }
            }
            "remoteforward" => {
                if let Some(rule) = parse_forward_directive(val, PortForwardDirection::Remote) {
                    port_forwards.push(rule);
                }
            }
            _ => {}
        }
    }

    flush(
        &mut current_aliases,
        &mut hostname,
        &mut user,
        &mut port,
        &mut identity_file,
        &mut proxy_jump,
        &mut forward_agent,
        &mut port_forwards,
        &mut results,
    );

    results
}

fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest).to_string_lossy().into_owned();
        }
    }
    path.to_string()
}

fn parse_forward_directive(val: &str, direction: PortForwardDirection) -> Option<PortForwardRule> {
    let mut parts = val.split_whitespace();
    let bind = parts.next()?;
    let target = parts.next()?;

    let (bind_host, bind_port) = match bind.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().ok()?),
        None => ("127.0.0.1".to_string(), bind.parse::<u16>().ok()?),
    };
    let (target_host, target_port) = target.rsplit_once(':')?;
    let target_port = target_port.parse::<u16>().ok()?;

    Some(PortForwardRule {
        id: uuid::Uuid::new_v4(),
        label: format!("{} -> {}", bind_port, target),
        direction,
        bind_host,
        bind_port,
        target_host: target_host.to_string(),
        target_port,
        auto_start: true,
    })
}

/// Merge parsed `~/.ssh/config` hosts into an "Imported (~/.ssh/config)" group without duplicating aliases.
pub fn import_into_workspace(ws: &mut Workspace, imported: Vec<ImportedSshHost>) -> usize {
    if imported.is_empty() {
        return 0;
    }

    const GROUP_NAME: &str = "SSH Config";
    let group_id = ws.nodes.iter().find_map(|n| match n {
        TreeNode::Group(g) if g.name == GROUP_NAME => Some(g.id),
        _ => None,
    });

    let target_group = if let Some(id) = group_id {
        ws.find_group_mut(id).unwrap()
    } else {
        let mut g = GroupNode::new(GROUP_NAME);
        g.settings.color_tag = Some("#38BDF8".to_string());
        let id = g.id;
        ws.nodes.push(TreeNode::Group(g));
        ws.find_group_mut(id).unwrap()
    };

    let mut added = 0;
    for item in imported {
        let exists = target_group
            .children
            .iter()
            .any(|c| matches!(c, TreeNode::Host(h) if h.name.eq_ignore_ascii_case(&item.alias)));
        if exists {
            continue;
        }
        let mut host = HostNode::new(item.alias, item.hostname);
        host.overrides = GroupSettings {
            username: item.user,
            port: item.port,
            identity_file: item.identity_file,
            jump_host: item.proxy_jump,
            forward_agent: item.forward_agent,
            port_forwards: item.port_forwards,
            ..Default::default()
        };
        target_group.children.push(TreeNode::Host(host));
        added += 1;
    }
    added
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ssh_config_entries() {
        let sample = r#"
# Global defaults (skipped)
Host *
    ServerAliveInterval 30

Host prod-api
    HostName 10.20.30.40
    User deploy
    Port 2222
    ProxyJump bastion
    ForwardAgent yes
    LocalForward 5432 127.0.0.1:5432

Host bastion
    HostName 203.0.113.10
    User ops
"#;
        let hosts = parse_ssh_config_str(sample);
        assert_eq!(hosts.len(), 2);
        assert_eq!(hosts[0].alias, "prod-api");
        assert_eq!(hosts[0].hostname, "10.20.30.40");
        assert_eq!(hosts[0].user.as_deref(), Some("deploy"));
        assert_eq!(hosts[0].port, Some(2222));
        assert_eq!(hosts[0].proxy_jump.as_deref(), Some("bastion"));
        assert_eq!(hosts[0].forward_agent, Some(true));
        assert_eq!(hosts[0].port_forwards.len(), 1);
        assert_eq!(hosts[0].port_forwards[0].bind_port, 5432);
    }
}
