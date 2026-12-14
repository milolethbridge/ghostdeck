//! Hierarchical RDCMan-style connection tree with inherited group settings and TOML persistence.

use std::path::PathBuf;

use anyhow::{Context, Result};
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
        }
    }
}

impl Workspace {
    pub fn config_path() -> PathBuf {
        let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
        base.join("GhostDeck").join("connections.toml")
    }

    pub fn load_or_default() -> Self {
        let path = Self::config_path();
        if path.exists() {
            if let Some(mut ws) = std::fs::read_to_string(&path)
                .ok()
                .and_then(|s| toml::from_str::<Workspace>(&s).ok())
            {
                if !ws.custom_order {
                    ws.sort_alphabetical();
                }
                return ws;
            }
        }
        Self::default()
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create config directory {}", parent.display()))?;
        }
        let body = toml::to_string_pretty(self).context("serialize connections.toml")?;
        std::fs::write(&path, body)
            .with_context(|| format!("write {}", path.display()))?;
        Ok(())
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
}
