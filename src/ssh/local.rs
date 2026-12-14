//! Native local terminal sessions using Windows ConPTY (`CreatePseudoConsole`),
//! supporting both standard user shells and UAC-elevated Administrator shells
//! hosted directly inside GhostDeck via a minimal hidden helper process.

use uuid::Uuid;

/// Well-known synthetic host ID identifying the local machine in the sidebar & session list.
pub const LOCAL_HOST_ID: Uuid = Uuid::from_u128(0x6c6f6361_6c5f7063_00000000_00000001);

/// Return the current machine's computer name (never a hardcoded "local" label).
pub fn local_computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "This PC".to_string())
}

#[cfg(windows)]
mod win {
    use std::ffi::{OsStr, c_void};
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use anyhow::{Context, Result};
    use tokio::sync::mpsc;
    use uuid::Uuid;
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_PIPE_CONNECTED, FALSE, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
        S_OK, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE, OPEN_EXISTING,
        PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND, ReadFile, WriteFile,
    };
    use windows_sys::Win32::System::Console::{
        COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
    };
    use windows_sys::Win32::System::IO::CancelIoEx;
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, CreatePipe, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
        GetCurrentProcess, INFINITE, InitializeProcThreadAttributeList,
        LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcessToken, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
        PROCESS_INFORMATION, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
        WaitForSingleObject,
    };
    use windows_sys::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    use super::{LOCAL_HOST_ID, local_computer_name};
    use crate::ssh::session::{
        SessionCmd, SessionHandle, SessionSharedState, SessionStatus, request_repaint,
        request_repaint_coalesced,
    };
    use crate::ssh::sftp::SftpPanelState;
    use crate::vt::GhosttyTerm;

    const CMD_DATA: u8 = 1;
    const CMD_RESIZE: u8 = 2;
    const CMD_CLOSE: u8 = 3;

    #[derive(Clone, Copy)]
    struct SendHandle(HANDLE);
    unsafe impl Send for SendHandle {}
    impl SendHandle {
        #[inline]
        fn raw(self) -> HANDLE {
            self.0
        }
    }

    #[derive(Clone, Copy)]
    struct SendHpcon(HPCON);
    unsafe impl Send for SendHpcon {}
    impl SendHpcon {
        #[inline]
        fn raw(self) -> HPCON {
            self.0
        }
    }

    fn to_wide_null(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    fn pick_shell_command() -> (String, &'static str) {
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                if dir.join("pwsh.exe").is_file() {
                    return ("pwsh.exe -NoLogo".to_string(), "PowerShell 7");
                }
            }
        }
        if let Some(path_var) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_var) {
                if dir.join("powershell.exe").is_file() {
                    return ("powershell.exe -NoLogo".to_string(), "PowerShell");
                }
            }
        }
        let comspec = std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string());
        (comspec, "Command Prompt")
    }

    fn is_process_elevated() -> bool {
        unsafe {
            let mut token: HANDLE = ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == FALSE {
                return false;
            }
            let mut elev = TOKEN_ELEVATION { TokenIsElevated: 0 };
            let mut ret_len: u32 = 0;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                &mut elev as *mut _ as *mut c_void,
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret_len,
            );
            CloseHandle(token);
            ok != FALSE && elev.TokenIsElevated != 0
        }
    }

    fn write_all_handle(handle: HANDLE, bytes: &[u8]) -> bool {
        let mut offset = 0usize;
        while offset < bytes.len() {
            let mut written: u32 = 0;
            let ok = unsafe {
                WriteFile(
                    handle,
                    bytes[offset..].as_ptr(),
                    (bytes.len() - offset) as u32,
                    &mut written,
                    ptr::null_mut(),
                )
            };
            if ok == FALSE || written == 0 {
                return false;
            }
            offset += written as usize;
        }
        true
    }

    fn read_exact_handle(handle: HANDLE, buf: &mut [u8]) -> bool {
        let mut offset = 0usize;
        while offset < buf.len() {
            let mut read_bytes: u32 = 0;
            let ok = unsafe {
                ReadFile(
                    handle,
                    buf[offset..].as_mut_ptr(),
                    (buf.len() - offset) as u32,
                    &mut read_bytes,
                    ptr::null_mut(),
                )
            };
            if ok == FALSE || read_bytes == 0 {
                return false;
            }
            offset += read_bytes as usize;
        }
        true
    }

    fn create_conpty_and_shell(
        cols: u16,
        rows: u16,
        shell_cmd: &str,
    ) -> Result<(SendHpcon, SendHandle, SendHandle, SendHandle)> {
        unsafe {
            let mut pty_in_read: HANDLE = INVALID_HANDLE_VALUE;
            let mut pty_in_write: HANDLE = INVALID_HANDLE_VALUE;
            let mut pty_out_read: HANDLE = INVALID_HANDLE_VALUE;
            let mut pty_out_write: HANDLE = INVALID_HANDLE_VALUE;

            if CreatePipe(&mut pty_in_read, &mut pty_in_write, ptr::null(), 0) == FALSE {
                anyhow::bail!("CreatePipe (stdin) failed");
            }
            if CreatePipe(&mut pty_out_read, &mut pty_out_write, ptr::null(), 0) == FALSE {
                CloseHandle(pty_in_read);
                CloseHandle(pty_in_write);
                anyhow::bail!("CreatePipe (stdout) failed");
            }

            let mut hpc: HPCON = 0;
            let size = COORD {
                X: cols.max(10) as i16,
                Y: rows.max(4) as i16,
            };
            let hr = CreatePseudoConsole(size, pty_in_read, pty_out_write, 0, &mut hpc);
            // ConPTY duplicates/owns its ends; close parent copies so EOF propagates cleanly.
            CloseHandle(pty_in_read);
            CloseHandle(pty_out_write);
            if hr != S_OK {
                CloseHandle(pty_in_write);
                CloseHandle(pty_out_read);
                anyhow::bail!("CreatePseudoConsole failed (HRESULT 0x{:08X})", hr as u32);
            }

            let mut attr_size: usize = 0;
            InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut attr_size);
            let mut attr_buf = vec![0u8; attr_size.max(64)];
            let attr_list = attr_buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;

            if InitializeProcThreadAttributeList(attr_list, 1, 0, &mut attr_size) == FALSE {
                ClosePseudoConsole(hpc);
                CloseHandle(pty_in_write);
                CloseHandle(pty_out_read);
                anyhow::bail!("InitializeProcThreadAttributeList failed");
            }

            if UpdateProcThreadAttribute(
                attr_list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                hpc as *const c_void,
                std::mem::size_of::<HPCON>(),
                ptr::null_mut(),
                ptr::null(),
            ) == FALSE
            {
                DeleteProcThreadAttributeList(attr_list);
                ClosePseudoConsole(hpc);
                CloseHandle(pty_in_write);
                CloseHandle(pty_out_read);
                anyhow::bail!("UpdateProcThreadAttribute failed");
            }

            let mut si: STARTUPINFOEXW = std::mem::zeroed();
            si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            si.lpAttributeList = attr_list;

            let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
            let mut cmd_wide = to_wide_null(OsStr::new(shell_cmd));
            let cwd_wide = dirs::home_dir().map(|p| to_wide_null(p.as_os_str()));
            let cwd_ptr = cwd_wide.as_ref().map_or(ptr::null(), |v| v.as_ptr());

            let created = CreateProcessW(
                ptr::null(),
                cmd_wide.as_mut_ptr(),
                ptr::null(),
                ptr::null(),
                FALSE,
                EXTENDED_STARTUPINFO_PRESENT,
                ptr::null(),
                cwd_ptr,
                &si.StartupInfo,
                &mut pi,
            );

            DeleteProcThreadAttributeList(attr_list);

            if created == FALSE {
                ClosePseudoConsole(hpc);
                CloseHandle(pty_in_write);
                CloseHandle(pty_out_read);
                anyhow::bail!("CreateProcessW failed for `{shell_cmd}`");
            }

            CloseHandle(pi.hThread);
            Ok((
                SendHpcon(hpc),
                SendHandle(pty_in_write),
                SendHandle(pty_out_read),
                SendHandle(pi.hProcess),
            ))
        }
    }

    pub fn spawn_local_session(
        cols: u16,
        rows: u16,
        admin: bool,
        repaint_ctx: Option<egui::Context>,
    ) -> Result<Arc<SessionHandle>> {
        let already_elevated = is_process_elevated();
        if admin && !already_elevated {
            spawn_elevated_local_session(cols, rows, repaint_ctx)
        } else {
            spawn_direct_local_session(cols, rows, admin || already_elevated, repaint_ctx)
        }
    }

    fn spawn_direct_local_session(
        cols: u16,
        rows: u16,
        is_admin: bool,
        repaint_ctx: Option<egui::Context>,
    ) -> Result<Arc<SessionHandle>> {
        let cols = cols.max(10);
        let rows = rows.max(4);
        let id = Uuid::new_v4();
        let pc_name = local_computer_name();
        let (shell_cmd, shell_label) = pick_shell_command();

        let term = GhosttyTerm::new(cols, rows)?;
        let terminal = Arc::new(Mutex::new(term));
        let state = Arc::new(Mutex::new(SessionSharedState {
            status: SessionStatus::Connected,
            host_key_prompt: None,
            password_prompt: None,
            forwards: Vec::new(),
            sftp: SftpPanelState::default(),
            remote_title: String::new(),
        }));

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<SessionCmd>();
        let (hpc, pty_in_write, pty_out_read, h_process) =
            create_conpty_and_shell(cols, rows, &shell_cmd)?;

        let handle = Arc::new(SessionHandle {
            id,
            host_id: LOCAL_HOST_ID,
            is_local: true,
            is_admin,
            display_name: pc_name,
            target_summary: shell_label.to_string(),
            color_tag: Some(if is_admin { "#FBBF24" } else { "#34D399" }.to_string()),
            terminal: terminal.clone(),
            state: state.clone(),
            cmd_tx: cmd_tx.clone(),
        });

        // Waiter thread: sleeps in kernel until shell exits, then wakes control thread.
        {
            let exit_tx = cmd_tx.clone();
            let proc_h = h_process;
            std::thread::Builder::new()
                .name("ghostdeck-pty-wait".into())
                .spawn(move || unsafe {
                    WaitForSingleObject(proc_h.raw(), INFINITE);
                    let _ = exit_tx.send(SessionCmd::Disconnect);
                })
                .context("spawn ConPTY waiter thread")?;
        }

        // Reader thread: pumps ConPTY VT output into libghostty-vt.
        spawn_vt_reader_thread(pty_out_read, terminal, state, cmd_tx, repaint_ctx)?;

        // Control/writer thread: owns HPCON + stdin pipe.
        std::thread::Builder::new()
            .name("ghostdeck-pty-ctl".into())
            .spawn(move || {
                while let Some(cmd) = cmd_rx.blocking_recv() {
                    match cmd {
                        SessionCmd::SendInput(bytes) => {
                            if !write_all_handle(pty_in_write.raw(), &bytes) {
                                break;
                            }
                        }
                        SessionCmd::Resize { cols, rows } => {
                            let size = COORD {
                                X: cols.max(10) as i16,
                                Y: rows.max(4) as i16,
                            };
                            unsafe {
                                let _ = ResizePseudoConsole(hpc.raw(), size);
                            }
                        }
                        SessionCmd::Disconnect => break,
                        _ => {}
                    }
                }

                unsafe {
                    if WaitForSingleObject(h_process.raw(), 0) != WAIT_OBJECT_0 {
                        TerminateProcess(h_process.raw(), 0);
                    }
                    CloseHandle(pty_in_write.raw());
                    ClosePseudoConsole(hpc.raw());
                    let _ = WaitForSingleObject(h_process.raw(), 1000);
                    CloseHandle(h_process.raw());
                }
            })
            .context("spawn ConPTY control thread")?;

        Ok(handle)
    }

    fn spawn_elevated_local_session(
        cols: u16,
        rows: u16,
        repaint_ctx: Option<egui::Context>,
    ) -> Result<Arc<SessionHandle>> {
        let cols = cols.max(10);
        let rows = rows.max(4);
        let id = Uuid::new_v4();
        let pc_name = local_computer_name();
        let (_shell_cmd, shell_label) = pick_shell_command();
        let exe_path = std::env::current_exe().context("resolve current ghostdeck.exe path")?;

        let mut term = GhosttyTerm::new(cols, rows)?;
        let _ = term.write(b"\x1b[2mWaiting for Administrator (UAC) approval...\x1b[0m\r\n");
        let terminal = Arc::new(Mutex::new(term));
        let state = Arc::new(Mutex::new(SessionSharedState {
            status: SessionStatus::Connecting("Waiting for UAC...".into()),
            host_key_prompt: None,
            password_prompt: None,
            forwards: Vec::new(),
            sftp: SftpPanelState::default(),
            remote_title: String::new(),
        }));

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<SessionCmd>();

        let handle = Arc::new(SessionHandle {
            id,
            host_id: LOCAL_HOST_ID,
            is_local: true,
            is_admin: true,
            display_name: pc_name,
            target_summary: shell_label.to_string(),
            color_tag: Some("#FBBF24".to_string()),
            terminal: terminal.clone(),
            state: state.clone(),
            cmd_tx: cmd_tx.clone(),
        });

        let pipe_token = Uuid::new_v4().simple().to_string();
        let out_pipe_name = format!(r"\\.\pipe\ghostdeck-pty-out-{pipe_token}");
        let in_pipe_name = format!(r"\\.\pipe\ghostdeck-pty-in-{pipe_token}");

        // Create both single-instance, local-only named pipes BEFORE triggering UAC so there is no race.
        let (out_pipe, in_pipe) = unsafe {
            let out_w = to_wide_null(OsStr::new(&out_pipe_name));
            let out_h = CreateNamedPipeW(
                out_w.as_ptr(),
                PIPE_ACCESS_INBOUND,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                64 * 1024,
                64 * 1024,
                0,
                ptr::null(),
            );
            if out_h == INVALID_HANDLE_VALUE {
                anyhow::bail!("CreateNamedPipeW (out) failed");
            }

            let in_w = to_wide_null(OsStr::new(&in_pipe_name));
            let in_h = CreateNamedPipeW(
                in_w.as_ptr(),
                PIPE_ACCESS_OUTBOUND,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                64 * 1024,
                64 * 1024,
                0,
                ptr::null(),
            );
            if in_h == INVALID_HANDLE_VALUE {
                CloseHandle(out_h);
                anyhow::bail!("CreateNamedPipeW (in) failed");
            }

            (SendHandle(out_h), SendHandle(in_h))
        };

        // Run UAC ShellExecuteExW + pipe handshake on a background thread so UI stays responsive.
        std::thread::Builder::new()
            .name("ghostdeck-uac-ctl".into())
            .spawn(move || {
                let verb = to_wide_null(OsStr::new("runas"));
                let file = to_wide_null(exe_path.as_os_str());
                let params_str = format!("--elevated-conpty {pipe_token} {cols} {rows}");
                let params = to_wide_null(OsStr::new(&params_str));

                let mut sei: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
                sei.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
                sei.fMask = SEE_MASK_NOCLOSEPROCESS;
                sei.lpVerb = verb.as_ptr();
                sei.lpFile = file.as_ptr();
                sei.lpParameters = params.as_ptr();
                sei.nShow = SW_HIDE;

                let ok = unsafe { ShellExecuteExW(&mut sei) };
                if ok == FALSE || sei.hProcess.is_null() {
                    unsafe {
                        CloseHandle(out_pipe.raw());
                        CloseHandle(in_pipe.raw());
                    }
                    if let Ok(mut st) = state.lock() {
                        st.status = SessionStatus::Disconnected("Elevation cancelled".into());
                    }
                    request_repaint(&repaint_ctx);
                    return;
                }

                let helper_proc = SendHandle(sei.hProcess);
                let connected_flag = Arc::new(AtomicBool::new(false));

                // Guard against the elevated helper exiting before connecting both pipes.
                {
                    let flag = connected_flag.clone();
                    let out_h = out_pipe;
                    let in_h = in_pipe;
                    let proc_h = helper_proc;
                    std::thread::Builder::new()
                        .name("ghostdeck-uac-guard".into())
                        .spawn(move || unsafe {
                            WaitForSingleObject(proc_h.raw(), INFINITE);
                            if !flag.load(Ordering::Acquire) {
                                let _ = CancelIoEx(out_h.raw(), ptr::null());
                                let _ = CancelIoEx(in_h.raw(), ptr::null());
                            }
                        })
                        .ok();
                }

                let connect_pipe = |h: HANDLE| -> bool {
                    unsafe {
                        ConnectNamedPipe(h, ptr::null_mut()) != FALSE
                            || GetLastError() == ERROR_PIPE_CONNECTED
                    }
                };

                if !connect_pipe(out_pipe.raw()) || !connect_pipe(in_pipe.raw()) {
                    connected_flag.store(true, Ordering::Release);
                    unsafe {
                        CloseHandle(out_pipe.raw());
                        CloseHandle(in_pipe.raw());
                        CloseHandle(helper_proc.raw());
                    }
                    if let Ok(mut st) = state.lock() {
                        st.status = SessionStatus::Disconnected("Elevated helper closed".into());
                    }
                    request_repaint(&repaint_ctx);
                    return;
                }
                connected_flag.store(true, Ordering::Release);

                // Clear the UAC waiting message cleanly and mark connected.
                if let Ok(mut t) = terminal.lock() {
                    let _ = t.write(b"\x1b[2J\x1b[H");
                }
                if let Ok(mut st) = state.lock() {
                    st.status = SessionStatus::Connected;
                }
                request_repaint(&repaint_ctx);

                // Start VT reader thread reading from out_pipe into libghostty-vt.
                if spawn_vt_reader_thread(
                    out_pipe,
                    terminal,
                    state.clone(),
                    cmd_tx,
                    repaint_ctx.clone(),
                )
                .is_err()
                {
                    unsafe {
                        CloseHandle(out_pipe.raw());
                        CloseHandle(in_pipe.raw());
                        CloseHandle(helper_proc.raw());
                    }
                    return;
                }

                // Forward keystrokes, resizes, and close commands to the elevated helper over in_pipe.
                while let Some(cmd) = cmd_rx.blocking_recv() {
                    match cmd {
                        SessionCmd::SendInput(bytes) => {
                            let mut hdr = [0u8; 5];
                            hdr[0] = CMD_DATA;
                            hdr[1..5].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
                            if !write_all_handle(in_pipe.raw(), &hdr)
                                || !write_all_handle(in_pipe.raw(), &bytes)
                            {
                                break;
                            }
                        }
                        SessionCmd::Resize { cols, rows } => {
                            let mut pkt = [0u8; 5];
                            pkt[0] = CMD_RESIZE;
                            pkt[1..3].copy_from_slice(&cols.max(10).to_le_bytes());
                            pkt[3..5].copy_from_slice(&rows.max(4).to_le_bytes());
                            if !write_all_handle(in_pipe.raw(), &pkt) {
                                break;
                            }
                        }
                        SessionCmd::Disconnect => {
                            let _ = write_all_handle(in_pipe.raw(), &[CMD_CLOSE]);
                            break;
                        }
                        _ => {}
                    }
                }

                unsafe {
                    CloseHandle(in_pipe.raw());
                    let _ = WaitForSingleObject(helper_proc.raw(), 1000);
                    CloseHandle(helper_proc.raw());
                }
            })
            .context("spawn elevated ConPTY thread")?;

        Ok(handle)
    }

    fn spawn_vt_reader_thread(
        out_h: SendHandle,
        term: Arc<Mutex<GhosttyTerm>>,
        st_arc: Arc<Mutex<SessionSharedState>>,
        reply_tx: mpsc::UnboundedSender<SessionCmd>,
        r_ctx: Option<egui::Context>,
    ) -> Result<()> {
        std::thread::Builder::new()
            .name("ghostdeck-pty-read".into())
            .spawn(move || {
                let mut buf = [0u8; 16 * 1024];
                let mut last_title = String::new();
                let mut last_repaint = std::time::Instant::now()
                    .checked_sub(Duration::from_secs(1))
                    .unwrap_or_else(std::time::Instant::now);

                loop {
                    let mut read_bytes: u32 = 0;
                    let ok = unsafe {
                        ReadFile(
                            out_h.raw(),
                            buf.as_mut_ptr(),
                            buf.len() as u32,
                            &mut read_bytes,
                            ptr::null_mut(),
                        )
                    };
                    if ok == FALSE || read_bytes == 0 {
                        break;
                    }
                    let slice = &buf[..read_bytes as usize];
                    let (replies, new_title) = if let Ok(mut t) = term.lock() {
                        let replies = t.write(slice);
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
                        let _ = reply_tx.send(SessionCmd::SendInput(replies));
                    }
                    if let Some(title) = new_title {
                        if let Ok(mut st) = st_arc.lock() {
                            st.remote_title = title;
                        }
                    }
                    request_repaint_coalesced(&r_ctx, &mut last_repaint);
                }

                unsafe {
                    CloseHandle(out_h.raw());
                }
                if let Ok(mut st) = st_arc.lock() {
                    st.status = SessionStatus::Disconnected("Session closed".into());
                }
                request_repaint(&r_ctx);
            })
            .context("spawn ConPTY reader thread")?;
        Ok(())
    }

    /// Entry point for `--elevated-conpty <token> <cols> <rows>`.
    /// Returns `Some(exit_code)` when invoked as the hidden elevated helper, or `None` for normal GUI launch.
    pub fn maybe_run_elevated_conpty_helper() -> Option<i32> {
        let args: Vec<String> = std::env::args().collect();
        if args.get(1).map(|s| s.as_str()) != Some("--elevated-conpty") {
            return None;
        }
        let token = args.get(2)?.as_str();
        let cols: u16 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(120);
        let rows: u16 = args.get(4).and_then(|s| s.parse().ok()).unwrap_or(36);

        Some(match run_elevated_helper(token, cols, rows) {
            Ok(()) => 0,
            Err(_) => 1,
        })
    }

    fn open_pipe_with_retry(name: &str, access: u32) -> Result<SendHandle> {
        let wide = to_wide_null(OsStr::new(name));
        for _ in 0..40 {
            let h = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    access,
                    0,
                    ptr::null(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    ptr::null_mut(),
                )
            };
            if h != INVALID_HANDLE_VALUE {
                return Ok(SendHandle(h));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        anyhow::bail!("timed out opening pipe {name}")
    }

    fn run_elevated_helper(token: &str, cols: u16, rows: u16) -> Result<()> {
        let out_pipe_name = format!(r"\\.\pipe\ghostdeck-pty-out-{token}");
        let in_pipe_name = format!(r"\\.\pipe\ghostdeck-pty-in-{token}");

        let out_pipe = open_pipe_with_retry(&out_pipe_name, FILE_GENERIC_WRITE)?;
        let in_pipe = open_pipe_with_retry(&in_pipe_name, FILE_GENERIC_READ)?;

        let (shell_cmd, _) = pick_shell_command();
        let (hpc, pty_in_write, pty_out_read, h_process) =
            create_conpty_and_shell(cols, rows, &shell_cmd)?;

        // Waiter thread: when the elevated shell exits, cancel blocking ReadFile on in_pipe.
        {
            let proc_h = h_process;
            let in_h = in_pipe;
            std::thread::spawn(move || unsafe {
                WaitForSingleObject(proc_h.raw(), INFINITE);
                let _ = CancelIoEx(in_h.raw(), ptr::null());
            });
        }

        // Pump ConPTY stdout -> parent out_pipe.
        let pump_out = std::thread::spawn(move || {
            let mut buf = [0u8; 16 * 1024];
            loop {
                let mut read_bytes: u32 = 0;
                let ok = unsafe {
                    ReadFile(
                        pty_out_read.raw(),
                        buf.as_mut_ptr(),
                        buf.len() as u32,
                        &mut read_bytes,
                        ptr::null_mut(),
                    )
                };
                if ok == FALSE || read_bytes == 0 {
                    break;
                }
                if !write_all_handle(out_pipe.raw(), &buf[..read_bytes as usize]) {
                    break;
                }
            }
            unsafe {
                CloseHandle(pty_out_read.raw());
                CloseHandle(out_pipe.raw());
            }
        });

        // Main thread reads framed commands from parent in_pipe and drives ConPTY.
        let mut tag = [0u8; 1];
        let mut payload = Vec::new();
        while read_exact_handle(in_pipe.raw(), &mut tag) {
            match tag[0] {
                CMD_DATA => {
                    let mut len_buf = [0u8; 4];
                    if !read_exact_handle(in_pipe.raw(), &mut len_buf) {
                        break;
                    }
                    let len = u32::from_le_bytes(len_buf) as usize;
                    if len > 4 * 1024 * 1024 {
                        break;
                    }
                    payload.resize(len, 0);
                    if !read_exact_handle(in_pipe.raw(), &mut payload) {
                        break;
                    }
                    if !write_all_handle(pty_in_write.raw(), &payload) {
                        break;
                    }
                }
                CMD_RESIZE => {
                    let mut sz = [0u8; 4];
                    if !read_exact_handle(in_pipe.raw(), &mut sz) {
                        break;
                    }
                    let c = u16::from_le_bytes([sz[0], sz[1]]).max(10);
                    let r = u16::from_le_bytes([sz[2], sz[3]]).max(4);
                    unsafe {
                        let _ = ResizePseudoConsole(
                            hpc.raw(),
                            COORD {
                                X: c as i16,
                                Y: r as i16,
                            },
                        );
                    }
                }
                CMD_CLOSE => break,
                _ => break,
            }
        }

        unsafe {
            if WaitForSingleObject(h_process.raw(), 0) != WAIT_OBJECT_0 {
                TerminateProcess(h_process.raw(), 0);
            }
            CloseHandle(pty_in_write.raw());
            ClosePseudoConsole(hpc.raw());
            CloseHandle(in_pipe.raw());
            let _ = WaitForSingleObject(h_process.raw(), 1000);
            CloseHandle(h_process.raw());
        }
        let _ = pump_out.join();
        Ok(())
    }
}

#[cfg(windows)]
pub use win::{maybe_run_elevated_conpty_helper, spawn_local_session};

#[cfg(not(windows))]
pub fn spawn_local_session(
    _cols: u16,
    _rows: u16,
    _admin: bool,
    _repaint_ctx: Option<egui::Context>,
) -> Result<Arc<SessionHandle>> {
    anyhow::bail!("Local ConPTY terminal is currently supported on Windows")
}

#[cfg(not(windows))]
pub fn maybe_run_elevated_conpty_helper() -> Option<i32> {
    None
}
