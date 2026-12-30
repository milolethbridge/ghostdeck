# GhostDeck

Minimalist native Windows SSH & local terminal manager inspired by Sysinternals RDCMan, powered by [`libghostty-vt`](https://lib.ghostty.org/vt/) 1.1 and a single-draw-call DX12 `wgpu` terminal renderer in Rust (`eframe` + `russh`).

![GhostDeck Workspace — Default Obsidian Dark Theme](docs/screenshots/workspace-default.png)

## Features

- **`libghostty-vt` 1.1 + DX12 GPU renderer** — Ghostty's VT parser, reflow engine, 256-color/truecolor styles, key encoder, and bracketed paste paired with a custom single-draw-call instanced DX12 `wgpu` shader and persistent GPU glyph atlas, statically linked into one native `.exe` (no Electron, no WebView).
- **RDCMan-style hierarchical groups** — Nest groups arbitrarily deep and inherit username, port, auth method, Windows Credential Manager password, identity key, jump host, startup command, colour tag, and port forwards. Hosts sort alphabetically by default and support drag-and-drop custom ordering.
- **Sidebar sessions & split panes** — Active sessions nest directly under each host in the left tree, with horizontal/vertical split panes and draggable dividers.
- **Local & Administrator ConPTY terminals** — Open standard or UAC-elevated Administrator PowerShell sessions on your local PC directly inside GhostDeck alongside remote SSH hosts.
- **Full auth support** — Windows OpenSSH Agent (`\\.\pipe\openssh-ssh-agent`, compatible with 1Password & Bitwarden SSH agents), PuTTY Pageant, private key files, and username/password (including `keyboard-interactive`) stored securely in **Windows Credential Manager (DPAPI)** — never plaintext on disk.
- **17 built-in themes** — GhostDeck Obsidian Dark (default), 14 official [Omarchy](https://github.com/basecamp/omarchy) palettes (Tokyo Night, Catppuccin Mocha & Latte, Ethereal, Gruvbox, Nord, Kanagawa, Everforest, Rosé Pine, Flexoki Light, Matte Black, Osaka Jade, Ristretto, Hackerman), plus Miami Vice and Cobalt2 — switching updates UI chrome and every live terminal ANSI palette instantly.
- **ProxyJump, port forwarding & SFTP** — Chain through bastion hosts, manage local (`-L`) and remote (`-R`) port forwards, browse/upload/download files over SFTP, and import from `~/.ssh/config`.

## Connection safety and transfers (0.1.1)

- GhostDeck saves connections by replacing the file atomically. The previous configuration is kept alongside it as `connections.toml.bak`. If the file cannot be read or parsed, GhostDeck warns you and refuses to overwrite it. To recover, close GhostDeck, keep a copy of the damaged file, then copy the backup to `connections.toml` and reopen the app.
- Deleting a group shows the number of affected hosts. Use **Undo** in the sidebar before closing the app to restore the group.
- SFTP jobs run in order without blocking the shell. Disconnecting cancels unfinished transfers and may leave a partial file.
- Copying and rendering now track changed rows separately. Dragging a selection only repacks rows whose highlighting changes.

## Themes

Click **Theme** in the titlebar (or press `Ctrl+K` and type a theme name) for live preview across both UI chrome and open terminals:

| Theme Picker (Tokyo Night) | Cobalt2 |
|---|---|
| ![Theme Picker — Tokyo Night](docs/screenshots/theme-picker.png) | ![Cobalt2 Theme](docs/screenshots/theme-cobalt2.png) |

| Miami Vice | Catppuccin Latte (Light) |
|---|---|
| ![Miami Vice Theme](docs/screenshots/theme-miami-vice.png) | ![Catppuccin Latte Light Theme](docs/screenshots/theme-catppuccin-latte.png) |

## Shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl+K` | Quick connect / command palette / theme switcher |
| `Ctrl+B` | Toggle connection tree sidebar |
| `Ctrl+Shift+D` | Split active pane right |
| `Ctrl+Shift+E` | Split active pane down |
| `Ctrl+Shift+C` / `V` | Copy selection / bracketed paste |
| `Ctrl+` / `Ctrl-` / `Ctrl+0` | Zoom / reset terminal font size |

## Install

Download the latest Windows installer (`GhostDeck-Setup-*-x64.exe`) or portable zip (`ghostdeck-windows-x64.zip`) from the [Releases](https://github.com/milolethbridge/ghostdeck/releases) page.

## Building on Windows

```powershell
# 1. Download and verify libghostty-vt 1.1.0 (x86_64-windows-gnu)
powershell -File scripts/fetch-libghostty-vt.ps1

# 2. Run tests and build release binary
cargo test
cargo build --release
```

Connections and theme preferences are saved as human-readable TOML at `%APPDATA%\GhostDeck\connections.toml` (passwords stay exclusively in Windows Credential Manager).

## Windows Code Signing (Zero SmartScreen Warnings)

Two zero-cost open-source distribution paths are wired into `.github/workflows/release.yml`:

1. **SignPath Foundation (recommended for GitHub Releases)** — Apply at [signpath.org](https://signpath.org/) for this public MIT repo, then add `SIGNPATH_API_TOKEN` and `SIGNPATH_ORG_ID` to GitHub repository secrets. Tagged releases (`v*`) will automatically submit for EV-backed signing.
2. **Microsoft Store MSIX** — Each release builds `ghostdeck-windows-x64.msix` from `packaging/AppxManifest.xml`. Upload to Partner Center (update `Publisher` in `AppxManifest.xml` to match your Store publisher ID) and Microsoft signs the package directly.

## License

MIT
