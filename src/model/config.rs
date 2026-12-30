//! Hierarchical RDCMan-style connection tree with inherited group settings and TOML persistence.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMethod {
    /// Try Windows SSH Agent -> identity key(s) -> Windows Credential Manager -> interactive prompt.
    Auto,
    /// Authenticate exclusively via system SSH agent (Windows OpenSSH / Bitwarden / 1Password).
    Agent,
    /// Authenticate with a specific private key file (plus optional passphrase in Windows Credential Manager).
    KeyFile,
    /// Authenticate with a password stored in Windows Credential Manager (DPAPI) or prompted interactively.
    Password,
}

impl AuthMethod {
    pub fn label(&self) -> &'static str {
        match self {
            AuthMethod::Auto => "Auto (Agent -> Key -> Password)",
            AuthMethod::Agent => "System SSH Agent",
            AuthMethod::KeyFile => "Private Key File",
            AuthMethod::Password => "Password (Windows Credential Manager)",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortForwardDirection {
    /// Local port forward (-L bind_host:bind_port -> target_host:target_port)
    Local,
    /// Remote port forward (-R bind_host:bind_port -> target_host:target_port)
    Remote,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortForwardRule {
    pub id: Uuid,
    pub label: String,
    pub direction: PortForwardDirection,
    pub bind_host: String,
    pub bind_port: u16,
    pub target_host: String,
    pub target_port: u16,
    #[serde(default = "default_true")]
    pub auto_start: bool,
}

fn default_true() -> bool {
    true
}

#[allow(dead_code)]
impl PortForwardRule {
    pub fn new_local(label: impl Into<String>, bind_port: u16, target_host: impl Into<String>, target_port: u16) -> Self {
        Self {
            id: Uuid::new_v4(),
            label: label.into(),
            direction: PortForwardDirection::Local,
            bind_host: "127.0.0.1".to_string(),
            bind_port,
            target_host: target_host.into(),
            target_port,
            auto_start: true,
        }
    }

    pub fn summary(&self) -> String {
        let arrow = match self.direction {
            PortForwardDirection::Local => "L",
            PortForwardDirection::Remote => "R",
        };
        format!(
            "-{} {}:{} -> {}:{}",
            arrow, self.bind_host, self.bind_port, self.target_host, self.target_port
        )
    }
}

/// Inheritable connection settings shared by both groups and individual hosts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
    /// Reference key into Windows Credential Manager (never stores plaintext secrets in TOML).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_key: Option<String>,
    /// Jump host spec (`user@bastion:port`) or another saved host's UUID string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keepalive_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward_agent: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub port_forwards: Vec<PortForwardRule>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GroupNode {
    pub id: Uuid,
    pub name: String,
    #[serde(default)]
    pub notes: String,
    #[serde(default = "default_true")]
    pub expanded: bool,
    #[serde(default)]
    pub settings: GroupSettings,
    #[serde(default)]
    pub children: Vec<TreeNode>,
}

impl GroupNode {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            notes: String::new(),
            expanded: true,
            settings: GroupSettings::default(),
            children: Vec::new(),
        }
    }

    pub fn host_count(&self) -> usize {
        self.children
            .iter()
            .map(|c| match c {
                TreeNode::Host(_) => 1,
                TreeNode::Group(g) => g.host_count(),
            })
            .sum()
    }

    pub fn collect_host_ids(&self, out: &mut Vec<Uuid>) {
        for child in &self.children {
            match child {
                TreeNode::Host(h) => out.push(h.id),
                TreeNode::Group(g) => g.collect_host_ids(out),
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HostNode {
    pub id: Uuid,
    pub name: String,
    pub hostname: String,
    #[serde(default)]
    pub notes: String,
    /// Per-host overrides; any `None` field inherits from parent groups.
    #[serde(default)]
    pub overrides: GroupSettings,
}

impl HostNode {
    pub fn new(name: impl Into<String>, hostname: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            hostname: hostname.into(),
            notes: String::new(),
            overrides: GroupSettings::default(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TreeNode {
    Group(GroupNode),
    Host(HostNode),
}

#[allow(dead_code)]
impl TreeNode {
    pub fn id(&self) -> Uuid {
        match self {
            TreeNode::Group(g) => g.id,
            TreeNode::Host(h) => h.id,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            TreeNode::Group(g) => &g.name,
            TreeNode::Host(h) => &h.name,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct InheritedSources {
    pub username: Option<String>,
    pub port: Option<String>,
    pub auth: Option<String>,
    pub identity_file: Option<String>,
    pub credential_key: Option<String>,
    pub jump_host: Option<String>,
    pub keepalive_secs: Option<String>,
    pub forward_agent: Option<String>,
    pub startup_command: Option<String>,
    pub color_tag: Option<String>,
}

/// Fully resolved settings for connecting to a host, after walking the ancestor group chain.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct EffectiveHostSettings {
    pub host_id: Uuid,
    pub display_name: String,
    pub hostname: String,
    pub username: String,
    pub port: u16,
    pub auth: AuthMethod,
    pub identity_file: Option<String>,
    pub credential_key: String,
    pub jump_host: Option<String>,
    pub keepalive_secs: u64,
    pub forward_agent: bool,
    pub startup_command: Option<String>,
    pub color_tag: Option<String>,
    pub port_forwards: Vec<PortForwardRule>,
    pub sources: InheritedSources,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct WindowState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
    #[serde(default)]
    pub maximized: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveTarget {
    Before(Uuid),
    After(Uuid),
    InsideGroup(Uuid),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Workspace {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default = "default_font_size")]
    pub terminal_font_size: f32,
    #[serde(default)]
    pub theme: crate::ui::theme::ThemeId,
    #[serde(default)]
    pub window: WindowState,
    /// When `false` (default), remote hosts & groups are kept sorted alphabetically.
    /// Flips to `true` when the user drags-and-drops to customize the order.
    #[serde(default)]
    pub custom_order: bool,
    #[serde(default)]
    pub defaults: GroupSettings,
    #[serde(default)]
    pub nodes: Vec<TreeNode>,
    /// Why the config on disk could not be loaded. While set, `save` never touches that file.
    #[serde(skip)]
    load_error: Option<String>,
}

/// A group removed by [`Workspace::delete_group`], with enough context to put it back into a tree
/// that may have been edited since.
#[derive(Clone, Debug)]
pub struct DeletedGroup {
    pub group: GroupNode,
    /// Parent groups, outermost first.
    ancestors: Vec<Uuid>,
    preceding_siblings: Vec<Uuid>,
    following_siblings: Vec<Uuid>,
}

fn default_version() -> u32 {
    1
}

fn default_font_size() -> f32 {
    15.0
}

impl Default for Workspace {
    fn default() -> Self {
        let mut defaults = GroupSettings::default();
        defaults.port = Some(22);
        defaults.auth = Some(AuthMethod::Auto);
        defaults.keepalive_secs = Some(30);
        defaults.forward_agent = Some(false);

        Self {
            version: 1,
            terminal_font_size: 15.0,
            theme: crate::ui::theme::ThemeId::GhostDeck,
            window: WindowState::default(),
            custom_order: false,
            defaults,
            nodes: Vec::new(),
            load_error: None,
        }
    }
}

impl Workspace {
    pub fn config_path() -> PathBuf {
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        base.join("GhostDeck").join("connections.toml")
    }

    /// Load the saved workspace, or start with defaults when there is none yet.
    /// If a config exists but can't be read, defaults are returned with [`Self::load_error`] set.
    pub fn load_or_default() -> Self {
        Self::load_from(&Self::config_path())
    }

    fn load_from(path: &Path) -> Self {
        match read_config(path) {
            Ok(Some((_, mut ws))) => {
                if !ws.custom_order {
                    ws.sort_alphabetical();
                }
                ws
            }
            Ok(None) => Self::default(),
            Err(e) => {
                let mut message = format!("{e:#}");
                let backup = backup_path(path);
                if backup.exists() {
                    message.push_str(&format!("\nA backup is available at {}", backup.display()));
                }
                tracing::error!("could not load connections: {message}");
                Self {
                    load_error: Some(message),
                    ..Self::default()
                }
            }
        }
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    /// Atomically replace the saved config, keeping the previous version as `connections.toml.bak`.
    /// Fails without touching the existing file if that file is not a readable config.
    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::config_path())
    }

    fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(ref err) = self.load_error {
            bail!("not overwriting a config that could not be loaded: {err}");
        }
        let body = toml::to_string_pretty(self).context("serialize connections.toml")?;

        // Re-read the file so damage or a bad hand edit since startup is not overwritten either.
        match read_config(path).context("not overwriting the existing config")? {
            Some((old_body, _)) if old_body == body => return Ok(()),
            Some((old_body, old)) => {
                // Window geometry changes on nearly every exit; don't let that alone push the last
                // real edit out of the backup.
                let mut old_window_only = self.clone();
                old_window_only.window = old.window;
                let old_window_body = toml::to_string_pretty(&old_window_only)
                    .context("serialize connections.toml")?;
                if old_window_body != old_body {
                    write_atomic(&backup_path(path), &old_body)
                        .context("back up connections.toml")?;
                }
            }
            None => {
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)
                        .with_context(|| format!("create config directory {}", parent.display()))?;
                }
            }
        }

        // Write through a symlinked config instead of replacing the link itself.
        let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        write_atomic(&target, &body)
    }

    /// Resolve a host's effective settings by walking Workspace defaults -> ancestor groups -> host overrides.
    pub fn resolve_host(&self, host_id: Uuid) -> Option<EffectiveHostSettings> {
        let mut ancestors: Vec<(&str, &GroupSettings)> = Vec::new();
        let host = find_host_with_ancestors(&self.nodes, host_id, &mut ancestors)?;

        let mut sources = InheritedSources::default();
        let mut username = self.defaults.username.clone();
        let mut port = self.defaults.port;
        let mut auth = self.defaults.auth.clone();
        let mut identity_file = self.defaults.identity_file.clone();
        let mut credential_key = self.defaults.credential_key.clone();
        let mut jump_host = self.defaults.jump_host.clone();
        let mut keepalive_secs = self.defaults.keepalive_secs;
        let mut forward_agent = self.defaults.forward_agent;
        let mut startup_command = self.defaults.startup_command.clone();
        let mut color_tag = self.defaults.color_tag.clone();
        let mut port_forwards = self.defaults.port_forwards.clone();

        for (group_name, gs) in &ancestors {
            if let Some(ref v) = gs.username {
                username = Some(v.clone());
                sources.username = Some((*group_name).to_string());
            }
            if let Some(v) = gs.port {
                port = Some(v);
                sources.port = Some((*group_name).to_string());
            }
            if let Some(ref v) = gs.auth {
                auth = Some(v.clone());
                sources.auth = Some((*group_name).to_string());
            }
            if let Some(ref v) = gs.identity_file {
                identity_file = Some(v.clone());
                sources.identity_file = Some((*group_name).to_string());
            }
            if let Some(ref v) = gs.credential_key {
                credential_key = Some(v.clone());
                sources.credential_key = Some((*group_name).to_string());
            }
            if let Some(ref v) = gs.jump_host {
                jump_host = Some(v.clone());
                sources.jump_host = Some((*group_name).to_string());
            }
            if let Some(v) = gs.keepalive_secs {
                keepalive_secs = Some(v);
                sources.keepalive_secs = Some((*group_name).to_string());
            }
            if let Some(v) = gs.forward_agent {
                forward_agent = Some(v);
                sources.forward_agent = Some((*group_name).to_string());
            }
            if let Some(ref v) = gs.startup_command {
                startup_command = Some(v.clone());
                sources.startup_command = Some((*group_name).to_string());
            }
            if let Some(ref v) = gs.color_tag {
                color_tag = Some(v.clone());
                sources.color_tag = Some((*group_name).to_string());
            }
            port_forwards.extend(gs.port_forwards.iter().cloned());
        }

        // Apply direct host overrides (clears "inherited from" badge for overridden fields)
        let ov = &host.overrides;
        if let Some(ref v) = ov.username {
            username = Some(v.clone());
            sources.username = None;
        }
        if let Some(v) = ov.port {
            port = Some(v);
            sources.port = None;
        }
        if let Some(ref v) = ov.auth {
            auth = Some(v.clone());
            sources.auth = None;
        }
        if let Some(ref v) = ov.identity_file {
            identity_file = Some(v.clone());
            sources.identity_file = None;
        }
        if let Some(ref v) = ov.credential_key {
            credential_key = Some(v.clone());
            sources.credential_key = None;
        }
        if let Some(ref v) = ov.jump_host {
            jump_host = Some(v.clone());
            sources.jump_host = None;
        }
        if let Some(v) = ov.keepalive_secs {
            keepalive_secs = Some(v);
            sources.keepalive_secs = None;
        }
        if let Some(v) = ov.forward_agent {
            forward_agent = Some(v);
            sources.forward_agent = None;
        }
        if let Some(ref v) = ov.startup_command {
            startup_command = Some(v.clone());
            sources.startup_command = None;
        }
        if let Some(ref v) = ov.color_tag {
            color_tag = Some(v.clone());
            sources.color_tag = None;
        }
        port_forwards.extend(ov.port_forwards.iter().cloned());

        let default_user = std::env::var("USERNAME")
            .or_else(|_| std::env::var("USER"))
            .unwrap_or_else(|_| "root".to_string());

        Some(EffectiveHostSettings {
            host_id: host.id,
            display_name: host.name.clone(),
            hostname: host.hostname.clone(),
            username: username.unwrap_or(default_user),
            port: port.unwrap_or(22),
            auth: auth.unwrap_or(AuthMethod::Auto),
            identity_file,
            credential_key: credential_key
                .unwrap_or_else(|| format!("ghostdeck:host:{}", host.id)),
            jump_host,
            keepalive_secs: keepalive_secs.unwrap_or(30),
            forward_agent: forward_agent.unwrap_or(false),
            startup_command,
            color_tag,
            port_forwards,
            sources,
        })
    }

    /// Resolve a `jump_host` value (which may be a saved host UUID or a `user@host:port` spec).
    pub fn resolve_jump_spec(&self, spec: &str) -> Option<EffectiveHostSettings> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(uuid) = Uuid::parse_str(trimmed) {
            return self.resolve_host(uuid);
        }
        // Match by host display name
        if let Some(id) = self.find_host_id_by_name(trimmed) {
            return self.resolve_host(id);
        }
        // Parse ad-hoc [user@]host[:port]
        Some(parse_adhoc_target(trimmed))
    }

    pub fn find_host_id_by_name(&self, name: &str) -> Option<Uuid> {
        fn walk(nodes: &[TreeNode], name: &str) -> Option<Uuid> {
            for n in nodes {
                match n {
                    TreeNode::Host(h) if h.name.eq_ignore_ascii_case(name) => return Some(h.id),
                    TreeNode::Group(g) => {
                        if let Some(id) = walk(&g.children, name) {
                            return Some(id);
                        }
                    }
                    _ => {}
                }
            }
            None
        }
        walk(&self.nodes, name)
    }

    pub fn contains_host(&self, host_id: Uuid) -> bool {
        fn walk(nodes: &[TreeNode], host_id: Uuid) -> bool {
            for n in nodes {
                match n {
                    TreeNode::Host(h) if h.id == host_id => return true,
                    TreeNode::Group(g) if walk(&g.children, host_id) => return true,
                    _ => {}
                }
            }
            false
        }
        walk(&self.nodes, host_id)
    }

    pub fn all_hosts(&self) -> Vec<(Uuid, String, String, Option<String>)> {
        let mut out = Vec::new();
        fn walk(
            nodes: &[TreeNode],
            path: &str,
            out: &mut Vec<(Uuid, String, String, Option<String>)>,
        ) {
            for n in nodes {
                match n {
                    TreeNode::Host(h) => out.push((
                        h.id,
                        h.name.clone(),
                        h.hostname.clone(),
                        if path.is_empty() {
                            None
                        } else {
                            Some(path.to_string())
                        },
                    )),
                    TreeNode::Group(g) => {
                        let next = if path.is_empty() {
                            g.name.clone()
                        } else {
                            format!("{}/{}", path, g.name)
                        };
                        walk(&g.children, &next, out);
                    }
                }
            }
        }
        walk(&self.nodes, "", &mut out);
        out
    }

    pub fn find_host_mut(&mut self, id: Uuid) -> Option<&mut HostNode> {
        fn walk(nodes: &mut [TreeNode], id: Uuid) -> Option<&mut HostNode> {
            for n in nodes {
                match n {
                    TreeNode::Host(h) if h.id == id => return Some(h),
                    TreeNode::Group(g) => {
                        if let Some(found) = walk(&mut g.children, id) {
                            return Some(found);
                        }
                    }
                    _ => {}
                }
            }
            None
        }
        walk(&mut self.nodes, id)
    }

    pub fn find_group_mut(&mut self, id: Uuid) -> Option<&mut GroupNode> {
        fn walk(nodes: &mut [TreeNode], id: Uuid) -> Option<&mut GroupNode> {
            for n in nodes {
                if let TreeNode::Group(g) = n {
                    if g.id == id {
                        return Some(g);
                    }
                    if let Some(found) = walk(&mut g.children, id) {
                        return Some(found);
                    }
                }
            }
            None
        }
        walk(&mut self.nodes, id)
    }

    pub fn add_node(&mut self, parent_group_id: Option<Uuid>, node: TreeNode) {
        if let Some(pid) = parent_group_id {
            if let Some(group) = self.find_group_mut(pid) {
                group.children.push(node);
                group.expanded = true;
                if !self.custom_order {
                    self.sort_alphabetical();
                }
                return;
            }
        }
        self.nodes.push(node);
        if !self.custom_order {
            self.sort_alphabetical();
        }
    }

    /// Sort all remote hosts and groups alphabetically (groups first, case-insensitive).
    pub fn sort_alphabetical(&mut self) {
        fn sort_list(nodes: &mut [TreeNode]) {
            nodes.sort_by(|a, b| {
                let a_is_group = matches!(a, TreeNode::Group(_));
                let b_is_group = matches!(b, TreeNode::Group(_));
                b_is_group
                    .cmp(&a_is_group)
                    .then_with(|| a.name().to_lowercase().cmp(&b.name().to_lowercase()))
                    .then_with(|| a.name().cmp(b.name()))
            });
            for node in nodes.iter_mut() {
                if let TreeNode::Group(g) = node {
                    sort_list(&mut g.children);
                }
            }
        }
        sort_list(&mut self.nodes);
    }

    /// Re-order or reparent a node via drag-and-drop and switch workspace into custom order mode.
    pub fn move_node(&mut self, source_id: Uuid, target: MoveTarget) -> bool {
        let target_id = match target {
            MoveTarget::Before(id) | MoveTarget::After(id) | MoveTarget::InsideGroup(id) => id,
        };
        if source_id == target_id {
            return false;
        }
        if node_contains_descendant(&self.nodes, source_id, target_id) {
            return false;
        }
        let Some(node) = take_node(&mut self.nodes, source_id) else {
            return false;
        };
        let inserted = match target {
            MoveTarget::Before(tid) => insert_relative(&mut self.nodes, tid, node, false),
            MoveTarget::After(tid) => insert_relative(&mut self.nodes, tid, node, true),
            MoveTarget::InsideGroup(gid) => insert_into_group(&mut self.nodes, gid, node),
        };
        match inserted {
            Ok(()) => {
                self.custom_order = true;
                true
            }
            Err(returned) => {
                // Target vanished unexpectedly; restore safely at root.
                self.nodes.push(returned);
                false
            }
        }
    }

    pub fn node_name(&self, id: Uuid) -> Option<String> {
        fn walk(nodes: &[TreeNode], id: Uuid) -> Option<String> {
            for n in nodes {
                if n.id() == id {
                    return Some(n.name().to_string());
                }
                if let TreeNode::Group(g) = n {
                    if let Some(found) = walk(&g.children, id) {
                        return Some(found);
                    }
                }
            }
            None
        }
        walk(&self.nodes, id)
    }

    pub fn remove_node(&mut self, id: Uuid) -> bool {
        fn walk(nodes: &mut Vec<TreeNode>, id: Uuid) -> bool {
            if let Some(pos) = nodes.iter().position(|n| n.id() == id) {
                nodes.remove(pos);
                return true;
            }
            for n in nodes.iter_mut() {
                if let TreeNode::Group(g) = n {
                    if walk(&mut g.children, id) {
                        return true;
                    }
                }
            }
            false
        }
        walk(&mut self.nodes, id)
    }

    /// Remove a group and everything inside it, returning what [`Self::restore_group`] needs.
    pub fn delete_group(&mut self, id: Uuid) -> Option<DeletedGroup> {
        fn walk(
            nodes: &mut Vec<TreeNode>,
            id: Uuid,
            ancestors: &mut Vec<Uuid>,
        ) -> Option<DeletedGroup> {
            for idx in 0..nodes.len() {
                let TreeNode::Group(g) = &mut nodes[idx] else {
                    continue;
                };
                if g.id != id {
                    ancestors.push(g.id);
                    let found = walk(&mut g.children, id, ancestors);
                    ancestors.pop();
                    if found.is_some() {
                        return found;
                    }
                    continue;
                }
                let TreeNode::Group(group) = nodes.remove(idx) else {
                    return None;
                };
                return Some(DeletedGroup {
                    group,
                    ancestors: ancestors.clone(),
                    preceding_siblings: nodes[..idx].iter().map(TreeNode::id).collect(),
                    following_siblings: nodes[idx..].iter().map(TreeNode::id).collect(),
                });
            }
            None
        }
        walk(&mut self.nodes, id, &mut Vec::new())
    }

    /// Put a deleted group back next to its surviving neighbours, leaving every other node as it is
    /// now. If its parent is gone too, it goes into the nearest surviving ancestor (or the root).
    pub fn restore_group(&mut self, deleted: DeletedGroup) {
        let mut parent = None;
        for id in deleted.ancestors.iter().rev() {
            if self.find_group_mut(*id).is_some() {
                parent = Some(*id);
                break;
            }
        }
        let siblings = if let Some(id) = parent {
            &mut self.find_group_mut(id).expect("found above").children
        } else {
            &mut self.nodes
        };

        let mut index = siblings.len();
        if let Some(i) = first_position(siblings, deleted.preceding_siblings.iter().rev()) {
            index = i + 1;
        } else if let Some(i) = first_position(siblings, deleted.following_siblings.iter()) {
            index = i;
        }
        siblings.insert(index, TreeNode::Group(deleted.group));

        if !self.custom_order {
            self.sort_alphabetical();
        }
    }
}

/// Index of the first of `ids` that is present in `nodes`.
fn first_position<'a>(
    nodes: &[TreeNode],
    mut ids: impl Iterator<Item = &'a Uuid>,
) -> Option<usize> {
    ids.find_map(|id| nodes.iter().position(|n| n.id() == *id))
}

fn backup_path(path: &Path) -> PathBuf {
    path.with_extension("toml.bak")
}

/// Read and parse a config file. `Ok(None)` means there is no file, as opposed to an unusable one.
fn read_config(path: &Path) -> Result<Option<(String, Workspace)>> {
    let body = match std::fs::read_to_string(path) {
        Ok(body) => body,
        // A dangling symlink also reads as NotFound, but something is configured there.
        Err(e) if e.kind() == ErrorKind::NotFound && std::fs::symlink_metadata(path).is_err() => {
            return Ok(None);
        }
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    // Empty TOML parses as an empty workspace, but we never write that: it is a truncated file.
    if body.trim().is_empty() {
        bail!("{} is empty", path.display());
    }
    let workspace =
        toml::from_str(&body).with_context(|| format!("parse {}", path.display()))?;
    Ok(Some((body, workspace)))
}

/// Replace `path` in one step via a flushed temporary file in the same directory.
fn write_atomic(path: &Path, body: &str) -> Result<()> {
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(format!(".{}.tmp", Uuid::new_v4()));
    let tmp = path.with_file_name(tmp_name);

    let write_and_replace = || -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        file.write_all(body.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    };
    write_and_replace()
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
        .with_context(|| format!("write {}", path.display()))
}

fn node_contains_descendant(nodes: &[TreeNode], ancestor_id: Uuid, needle_id: Uuid) -> bool {
    fn contains_id(nodes: &[TreeNode], id: Uuid) -> bool {
        for n in nodes {
            if n.id() == id {
                return true;
            }
            if let TreeNode::Group(g) = n {
                if contains_id(&g.children, id) {
                    return true;
                }
            }
        }
        false
    }
    for n in nodes {
        if let TreeNode::Group(g) = n {
            if g.id == ancestor_id {
                return contains_id(&g.children, needle_id);
            }
            if node_contains_descendant(&g.children, ancestor_id, needle_id) {
                return true;
            }
        }
    }
    false
}

fn take_node(nodes: &mut Vec<TreeNode>, id: Uuid) -> Option<TreeNode> {
    if let Some(pos) = nodes.iter().position(|n| n.id() == id) {
        return Some(nodes.remove(pos));
    }
    for n in nodes.iter_mut() {
        if let TreeNode::Group(g) = n {
            if let Some(found) = take_node(&mut g.children, id) {
                return Some(found);
            }
        }
    }
    None
}

fn insert_relative(
    nodes: &mut Vec<TreeNode>,
    target_id: Uuid,
    node: TreeNode,
    after: bool,
) -> std::result::Result<(), TreeNode> {
    if let Some(pos) = nodes.iter().position(|n| n.id() == target_id) {
        let idx = if after { pos + 1 } else { pos };
        nodes.insert(idx, node);
        return Ok(());
    }
    let mut pending = node;
    for n in nodes.iter_mut() {
        if let TreeNode::Group(g) = n {
            match insert_relative(&mut g.children, target_id, pending, after) {
                Ok(()) => return Ok(()),
                Err(returned) => pending = returned,
            }
        }
    }
    Err(pending)
}

fn insert_into_group(
    nodes: &mut Vec<TreeNode>,
    group_id: Uuid,
    node: TreeNode,
) -> std::result::Result<(), TreeNode> {
    let mut pending = node;
    for n in nodes.iter_mut() {
        if let TreeNode::Group(g) = n {
            if g.id == group_id {
                g.children.push(pending);
                g.expanded = true;
                return Ok(());
            }
            match insert_into_group(&mut g.children, group_id, pending) {
                Ok(()) => return Ok(()),
                Err(returned) => pending = returned,
            }
        }
    }
    Err(pending)
}

fn find_host_with_ancestors<'a>(
    nodes: &'a [TreeNode],
    host_id: Uuid,
    ancestors: &mut Vec<(&'a str, &'a GroupSettings)>,
) -> Option<&'a HostNode> {
    for node in nodes {
        match node {
            TreeNode::Host(h) if h.id == host_id => return Some(h),
            TreeNode::Group(g) => {
                ancestors.push((&g.name, &g.settings));
                if let Some(found) = find_host_with_ancestors(&g.children, host_id, ancestors) {
                    return Some(found);
                }
                ancestors.pop();
            }
            _ => {}
        }
    }
    None
}

/// Parse an ad-hoc quick-connect target such as `milo@10.0.0.5:2222` or `prod.example.com`.
pub fn parse_adhoc_target(input: &str) -> EffectiveHostSettings {
    let trimmed = input.trim();
    let (user_opt, host_port) = match trimmed.split_once('@') {
        Some((u, rest)) => (Some(u.trim().to_string()), rest.trim()),
        None => (None, trimmed),
    };
    let (hostname, port) = match host_port.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok() => (h.to_string(), p.parse::<u16>().unwrap()),
        _ => (host_port.to_string(), 22),
    };
    let default_user = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "root".to_string());
    let id = Uuid::new_v4();
    EffectiveHostSettings {
        host_id: id,
        display_name: trimmed.to_string(),
        hostname,
        username: user_opt.unwrap_or(default_user),
        port,
        auth: AuthMethod::Auto,
        identity_file: None,
        credential_key: format!("ghostdeck:adhoc:{id}"),
        jump_host: None,
        keepalive_secs: 30,
        forward_agent: false,
        startup_command: None,
        color_tag: Some("#38BDF8".to_string()),
        port_forwards: Vec::new(),
        sources: InheritedSources::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_hierarchical_inheritance() {
        let mut ws = Workspace::default();
        let mut root_group = GroupNode::new("Homelab");
        root_group.settings.username = Some("milo".into());
        root_group.settings.port = Some(2222);
        root_group.settings.jump_host = Some("bastion.local".into());
        root_group.settings.color_tag = Some("#38BDF8".into());

        let mut sub = GroupNode::new("Proxmox");
        sub.settings.username = Some("root".into());

        let mut host = HostNode::new("pve01", "10.0.0.10");
        host.overrides.port = Some(22);
        let host_id = host.id;

        sub.children.push(TreeNode::Host(host));
        root_group.children.push(TreeNode::Group(sub));
        ws.nodes.push(TreeNode::Group(root_group));

        let eff = ws.resolve_host(host_id).expect("resolve host");
        assert_eq!(eff.username, "root");
        assert_eq!(eff.sources.username.as_deref(), Some("Proxmox"));
        assert_eq!(eff.port, 22);
        assert_eq!(eff.sources.port, None); // direct override
        assert_eq!(eff.jump_host.as_deref(), Some("bastion.local"));
        assert_eq!(eff.sources.jump_host.as_deref(), Some("Homelab"));
        assert_eq!(eff.color_tag.as_deref(), Some("#38BDF8"));
    }

    #[test]
    fn parses_adhoc_targets() {
        let t = parse_adhoc_target("admin@192.168.1.50:2200");
        assert_eq!(t.username, "admin");
        assert_eq!(t.hostname, "192.168.1.50");
        assert_eq!(t.port, 2200);
    }

    #[test]
    fn sorts_alphabetically_by_default_and_supports_custom_reorder() {
        let mut ws = Workspace::default();
        let h_zeta = HostNode::new("zeta", "10.0.0.3");
        let h_alpha = HostNode::new("Alpha", "10.0.0.1");
        let h_mid = HostNode::new("mid", "10.0.0.2");
        let g_prod = GroupNode::new("Prod");
        let zeta_id = h_zeta.id;
        let alpha_id = h_alpha.id;
        let prod_id = g_prod.id;

        ws.add_node(None, TreeNode::Host(h_zeta));
        ws.add_node(None, TreeNode::Host(h_alpha));
        ws.add_node(None, TreeNode::Host(h_mid));
        ws.add_node(None, TreeNode::Group(g_prod));

        // Default alphabetical: groups first, then hosts case-insensitively
        let names: Vec<&str> = ws.nodes.iter().map(|n| n.name()).collect();
        assert_eq!(names, vec!["Prod", "Alpha", "mid", "zeta"]);
        assert!(!ws.custom_order);

        // Drag zeta before Alpha -> flips to custom_order
        assert!(ws.move_node(zeta_id, MoveTarget::Before(alpha_id)));
        assert!(ws.custom_order);
        let names: Vec<&str> = ws.nodes.iter().map(|n| n.name()).collect();
        assert_eq!(names, vec!["Prod", "zeta", "Alpha", "mid"]);

        // Drag Alpha inside Prod group
        assert!(ws.move_node(alpha_id, MoveTarget::InsideGroup(prod_id)));
        let root_names: Vec<&str> = ws.nodes.iter().map(|n| n.name()).collect();
        assert_eq!(root_names, vec!["Prod", "zeta", "mid"]);
        let prod = ws.find_group_mut(prod_id).unwrap();
        assert_eq!(prod.children.len(), 1);
        assert_eq!(prod.children[0].id(), alpha_id);

        // Cannot move Prod into its own descendant
        assert!(!ws.move_node(prod_id, MoveTarget::Before(alpha_id)));
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("ghostdeck-test-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn config(&self) -> PathBuf {
            self.0.join("connections.toml")
        }

        fn file_names(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(&self.0)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn workspace_with_host(name: &str) -> Workspace {
        let mut ws = Workspace::default();
        ws.add_node(None, TreeNode::Host(HostNode::new(name, "10.0.0.1")));
        ws
    }

    fn names(nodes: &[TreeNode]) -> Vec<&str> {
        nodes.iter().map(TreeNode::name).collect()
    }

    #[test]
    fn missing_config_loads_defaults_and_can_be_saved() {
        let dir = TempDir::new();
        let path = dir.0.join("GhostDeck").join("connections.toml");
        let mut ws = Workspace::load_from(&path);
        assert!(ws.load_error().is_none());
        assert!(ws.nodes.is_empty());

        ws.add_node(None, TreeNode::Host(HostNode::new("web", "10.0.0.1")));
        ws.save_to(&path).unwrap();

        let reloaded = Workspace::load_from(&path);
        assert!(reloaded.load_error().is_none());
        assert_eq!(names(&reloaded.nodes), ["web"]);
        assert!(!backup_path(&path).exists());
    }

    #[test]
    fn unusable_config_is_reported_and_never_overwritten() {
        let cases: [&[u8]; 4] = [
            b"version = 1\nnodes = [[[ broken",
            b"version = \"not a number\"\n",
            b"\xff\xfe not utf-8",
            b"",
        ];
        for bytes in cases {
            let dir = TempDir::new();
            let path = dir.config();
            std::fs::write(&path, bytes).unwrap();

            let mut ws = Workspace::load_from(&path);
            assert!(ws.load_error().is_some(), "{bytes:?}");
            ws.add_node(None, TreeNode::Host(HostNode::new("web", "10.0.0.1")));
            assert!(ws.save_to(&path).is_err(), "{bytes:?}");
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            assert_eq!(dir.file_names(), ["connections.toml"]);
        }
    }

    #[test]
    fn read_failure_is_not_treated_as_missing() {
        let dir = TempDir::new();
        // Reading a directory fails with something other than NotFound on every platform.
        std::fs::create_dir(dir.config()).unwrap();
        let ws = Workspace::load_from(&dir.config());
        assert!(ws.load_error().is_some());
        assert!(ws.save_to(&dir.config()).is_err());
        assert!(dir.config().is_dir());
    }

    #[test]
    fn save_refuses_config_damaged_after_load() {
        let dir = TempDir::new();
        let path = dir.config();
        workspace_with_host("web").save_to(&path).unwrap();
        let ws = Workspace::load_from(&path);
        assert!(ws.load_error().is_none());

        std::fs::write(&path, "half [ edited").unwrap();
        assert!(ws.save_to(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "half [ edited");
        assert_eq!(dir.file_names(), ["connections.toml"]);
    }

    #[test]
    fn save_replaces_config_and_backs_up_previous_version() {
        let dir = TempDir::new();
        let path = dir.config();
        workspace_with_host("old").save_to(&path).unwrap();
        let old_body = std::fs::read_to_string(&path).unwrap();
        workspace_with_host("new").save_to(&path).unwrap();

        assert_eq!(names(&Workspace::load_from(&path).nodes), ["new"]);
        assert_eq!(std::fs::read_to_string(backup_path(&path)).unwrap(), old_body);
        assert_eq!(dir.file_names(), ["connections.toml", "connections.toml.bak"]);

        // The backup is offered if the main file is later damaged.
        std::fs::write(&path, "").unwrap();
        let ws = Workspace::load_from(&path);
        assert!(ws.load_error().unwrap().contains("connections.toml.bak"));
    }

    #[test]
    fn window_only_save_keeps_last_edit_backup() {
        let dir = TempDir::new();
        let path = dir.config();
        workspace_with_host("old").save_to(&path).unwrap();
        workspace_with_host("new").save_to(&path).unwrap();
        let backup = std::fs::read_to_string(backup_path(&path)).unwrap();

        let mut ws = Workspace::load_from(&path);
        ws.window.x = Some(123.4);
        ws.save_to(&path).unwrap();

        assert_eq!(Workspace::load_from(&path).window.x, Some(123.4));
        assert_eq!(std::fs::read_to_string(backup_path(&path)).unwrap(), backup);
    }

    #[test]
    fn failed_backup_leaves_config_untouched() {
        let dir = TempDir::new();
        let path = dir.config();
        workspace_with_host("old").save_to(&path).unwrap();
        let old_body = std::fs::read_to_string(&path).unwrap();
        // A non-empty directory can't be replaced by a file.
        std::fs::create_dir(backup_path(&path)).unwrap();
        std::fs::write(backup_path(&path).join("keep"), "x").unwrap();

        assert!(workspace_with_host("new").save_to(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), old_body);
        assert_eq!(dir.file_names(), ["connections.toml", "connections.toml.bak"]);
    }

    /// Root > [first, Prod > [Db > [db1, db2], web], last], in custom order.
    fn nested_workspace() -> (Workspace, Uuid, Uuid) {
        let mut db = GroupNode::new("Db");
        db.children.push(TreeNode::Host(HostNode::new("db1", "10.0.0.1")));
        db.children.push(TreeNode::Host(HostNode::new("db2", "10.0.0.2")));
        let mut prod = GroupNode::new("Prod");
        let (prod_id, db_id) = (prod.id, db.id);
        prod.children.push(TreeNode::Group(db));
        prod.children.push(TreeNode::Host(HostNode::new("web", "10.0.0.3")));

        let mut ws = Workspace::default();
        ws.custom_order = true;
        ws.nodes.push(TreeNode::Host(HostNode::new("first", "10.0.0.4")));
        ws.nodes.push(TreeNode::Group(prod));
        ws.nodes.push(TreeNode::Host(HostNode::new("last", "10.0.0.5")));
        (ws, prod_id, db_id)
    }

    #[test]
    fn delete_group_removes_nested_hosts_and_ignores_host_ids() {
        let (mut ws, prod_id, _) = nested_workspace();
        let first_id = ws.nodes[0].id();
        assert!(ws.delete_group(first_id).is_none());
        assert!(ws.delete_group(Uuid::new_v4()).is_none());
        assert_eq!(ws.all_hosts().len(), 5);

        let deleted = ws.delete_group(prod_id).unwrap();
        assert_eq!(deleted.group.host_count(), 3);
        assert_eq!(names(&ws.nodes), ["first", "last"]);
    }

    #[test]
    fn restoring_group_keeps_intervening_edits() {
        let (mut ws, prod_id, _) = nested_workspace();
        let before = toml::to_string(&ws.nodes[1]).unwrap();
        let (first_id, last_id) = (ws.nodes[0].id(), ws.nodes[2].id());
        let deleted = ws.delete_group(prod_id).unwrap();

        ws.find_host_mut(last_id).unwrap().name = "renamed".into();
        ws.add_node(None, TreeNode::Host(HostNode::new("added", "10.0.0.6")));
        assert!(ws.remove_node(first_id));
        ws.terminal_font_size = 20.0;

        ws.restore_group(deleted);
        // "first" is gone, so the group anchors before its old next neighbour.
        assert_eq!(names(&ws.nodes), ["Prod", "renamed", "added"]);
        assert_eq!(toml::to_string(&ws.nodes[0]).unwrap(), before);
        assert_eq!(ws.terminal_font_size, 20.0);
    }

    #[test]
    fn restoring_nested_group_uses_edited_parent() {
        let (mut ws, prod_id, db_id) = nested_workspace();
        let deleted = ws.delete_group(db_id).unwrap();
        let prod = ws.find_group_mut(prod_id).unwrap();
        prod.name = "Production".into();
        prod.settings.port = Some(2200);

        ws.restore_group(deleted);
        let prod = ws.find_group_mut(prod_id).unwrap();
        assert_eq!(prod.name, "Production");
        assert_eq!(prod.settings.port, Some(2200));
        assert_eq!(names(&prod.children), ["Db", "web"]);
    }

    #[test]
    fn restoring_group_survives_deleted_parent() {
        // Undone newest first, both groups return to where they were.
        let (mut ws, prod_id, db_id) = nested_workspace();
        let db = ws.delete_group(db_id).unwrap();
        let prod = ws.delete_group(prod_id).unwrap();
        ws.restore_group(prod);
        ws.restore_group(db);
        assert_eq!(names(&ws.nodes), ["first", "Prod", "last"]);
        assert_eq!(names(&ws.find_group_mut(prod_id).unwrap().children), ["Db", "web"]);

        // With the parent gone for good, the hosts still come back, at the root.
        let db = ws.delete_group(db_id).unwrap();
        ws.delete_group(prod_id).unwrap();
        ws.restore_group(db);
        assert_eq!(names(&ws.nodes), ["first", "last", "Db"]);
        assert_eq!(ws.all_hosts().len(), 4);
    }
}
