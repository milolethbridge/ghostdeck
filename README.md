# GhostDeck

Minimalist native Windows SSH connection manager inspired by Sysinternals RDCMan, powered by [`libghostty-vt`](https://lib.ghostty.org/vt/) 1.1 and native Rust (`wgpu` + `russh`).

## Features

- **`libghostty-vt` 1.1 core** - Ghostty's VT parser, reflow engine, 256-color/truecolor styles, key encoder, and bracketed paste, statically linked into a single native `.exe` (no Electron, no WebView).
- **RDCMan-style hierarchical groups** - Nest groups arbitrarily deep and inherit username, port, auth method, Windows Credential Manager password, identity key, jump host, startup command, colour tag, and port forwards.
- **Full auth support** - Windows OpenSSH Agent (`\\.\pipe\openssh-ssh-agent`, compatible with 1Password & Bitwarden SSH agents), PuTTY Pageant, private key files, and username/password (including `keyboard-interactive`) stored securely in **Windows Credential Manager (DPAPI)** - never plaintext on disk.
- **Tabs, split panes & Ctrl+K palette** - Split sessions horizontally or vertically with draggable dividers, fuzzy-search hosts or quick-connect with `user@host:port`.
- **ProxyJump & port forwarding** - Chain through bastion hosts (saved or ad-hoc) and run local (`-L`) or remote (`-R`) port forwards.
- **Built-in SFTP browser** - Browse, upload, download, create folders, and delete files over the active SSH session.
- **OpenSSH config import** - One-click import from `~/.ssh/config`.

## Shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl+K` | Quick connect / command palette |
| `Ctrl+B` | Toggle connection tree sidebar |
| `Ctrl+Shift+D` | Split active pane right |
| `Ctrl+Shift+E` | Split active pane down |
| `Ctrl+Shift+C` / `V` | Copy selection / bracketed paste |
| `Ctrl+` / `Ctrl-` | Zoom terminal font size |

## Building on Windows

```powershell
# 1. Download and verify libghostty-vt 1.1.0 (x86_64-windows-gnu)
powershell -File scripts/fetch-libghostty-vt.ps1

# 2. Run tests and build release binary
cargo test
cargo build --release
```

Connections are saved as human-readable TOML at `%APPDATA%\GhostDeck\connections.toml` (passwords stay exclusively in Windows Credential Manager).

## Windows Code Signing (Zero SmartScreen Warnings)

Two zero-cost open-source distribution paths are wired into `.github/workflows/release.yml`:

1. **SignPath Foundation (recommended for GitHub Releases)** - Apply at [signpath.org](https://signpath.org/) for this public MIT repo, then add `SIGNPATH_API_TOKEN` and `SIGNPATH_ORG_ID` to GitHub repository secrets. Tagged releases (`v*`) will automatically submit for EV-backed signing.
2. **Microsoft Store MSIX** - Each release builds `ghostdeck-windows-x64.msix` from `packaging/AppxManifest.xml`. Upload to Partner Center (update `Publisher` in `AppxManifest.xml` to match your Store publisher ID) and Microsoft signs the package directly.

## License

MIT
