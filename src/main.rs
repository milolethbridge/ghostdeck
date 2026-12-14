#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod model;
mod security;
mod ssh;
mod ui;
mod vt;

use tracing_subscriber::EnvFilter;

fn main() -> eframe::Result<()> {
    // Hidden elevated ConPTY helper mode launched via UAC ("runas") for Admin local terminals.
    // Exits before initializing tracing, eframe, or wgpu so overhead is minimal (<3 MB RAM).
    if let Some(code) = ssh::local::maybe_run_elevated_conpty_helper() {
        std::process::exit(code);
    }

    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("ghostdeck=info".parse().unwrap()))
        .init();

    let workspace = model::Workspace::load_or_default();
    let w = workspace.window.width.unwrap_or(1360.0).clamp(800.0, 3840.0);
    let h = workspace.window.height.unwrap_or(840.0).clamp(520.0, 2160.0);

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("GhostDeck")
        .with_decorations(false)
        .with_icon(build_app_icon())
        .with_inner_size([w, h])
        .with_min_inner_size([800.0, 520.0])
        .with_maximized(workspace.window.maximized);

    if let (Some(x), Some(y)) = (workspace.window.x, workspace.window.y) {
        if (-3840.0..=7680.0).contains(&x) && (-2160.0..=4320.0).contains(&y) {
            viewport = viewport.with_position([x, y]);
        }
    }

    let mut wgpu_options = eframe::egui_wgpu::WgpuConfiguration::default();
    wgpu_options.surface = eframe::egui_wgpu::SurfaceConfig {
        // Fifo pacing with 1-frame latency keeps swapchain buffers minimal (2) and avoids uncapped spin.
        present_mode: eframe::wgpu::PresentMode::Fifo,
        desired_maximum_frame_latency: Some(1),
    };
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(ref mut setup) = wgpu_options.wgpu_setup {
        // Use DX12 DirectComposition (DxgiFromVisual) so DWM composites the swapchain visual
        // 1:1 top-left without DXGI_SCALING_STRETCH jittering static titlebar/sidebar panels.
        #[cfg(windows)]
        {
            setup.instance_descriptor.backends = eframe::wgpu::Backends::DX12;
            setup.instance_descriptor.flags = eframe::wgpu::InstanceFlags::empty();
            setup
                .instance_descriptor
                .backend_options
                .dx12
                .presentation_system = eframe::wgpu::Dx12SwapchainKind::DxgiFromVisual;
            setup
                .instance_descriptor
                .backend_options
                .dx12
                .shader_compiler = eframe::wgpu::Dx12Compiler::Fxc;
        }
        setup.power_preference = eframe::wgpu::PowerPreference::HighPerformance;
        // Favor minimal RAM/VRAM allocation slabs instead of game-sized pools.
        setup.device_descriptor = std::sync::Arc::new(|_adapter| eframe::wgpu::DeviceDescriptor {
            label: Some("ghostdeck_dx12"),
            required_limits: eframe::wgpu::Limits {
                max_texture_dimension_2d: 8192,
                ..eframe::wgpu::Limits::downlevel_defaults()
            },
            memory_hints: eframe::wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        });
    }

    let native_options = eframe::NativeOptions {
        viewport,
        wgpu_options,
        dithering: false,
        ..Default::default()
    };

    eframe::run_native(
        "GhostDeck",
        native_options,
        Box::new(move |cc| Ok(Box::new(ui::GhostDeckApp::new(cc, workspace)))),
    )
}

fn build_app_icon() -> egui::IconData {
    const S: usize = 32;
    let mut rgba = vec![0u8; S * S * 4];
    for y in 0..S {
        for x in 0..S {
            let i = (y * S + x) * 4;
            let border = x <= 1 || x >= S - 2 || y <= 1 || y >= S - 2;
            let (r, g, b) = if border {
                (0x31, 0x38, 0x4C)
            } else {
                (0x0B, 0x0D, 0x11)
            };
            rgba[i] = r;
            rgba[i + 1] = g;
            rgba[i + 2] = b;
            rgba[i + 3] = 255;
        }
    }
    // Draw `>` chevron in indigo (#6E8BFF)
    let mut plot = |x: usize, y: usize, r: u8, g: u8, b: u8| {
        for dy in 0..2 {
            for dx in 0..2 {
                if x + dx < S && y + dy < S {
                    let i = ((y + dy) * S + (x + dx)) * 4;
                    rgba[i] = r;
                    rgba[i + 1] = g;
                    rgba[i + 2] = b;
                    rgba[i + 3] = 255;
                }
            }
        }
    };
    for step in 0..7 {
        plot(7 + step, 9 + step, 0x6E, 0x8B, 0xFF);
        plot(7 + step, 21 - step, 0x6E, 0x8B, 0xFF);
    }
    // Draw `_` bar in cyan (#38BDF8)
    for x in 17..25 {
        plot(x, 21, 0x38, 0xBD, 0xF8);
    }
    egui::IconData {
        rgba,
        width: S as u32,
        height: S as u32,
    }
}
