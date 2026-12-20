//! Non-blocking Unix-socket + optional TCP runtime control server and emulator
//! frame bridge (`docs/DE-IPC.md`, Tier 1.6 + Wave S2/S6).
//!
//! Binds `$XDG_RUNTIME_DIR/rabbiz-de-ctl.sock` (`0600`) and optionally
//! `--ctl-listen` / `--emu-listen` TCP listeners (restricted to
//! `--backend=virtual`), polling accepted connections synchronously inside
//! `de-core`'s event loop.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use de_api::Size;
use de_config::flags::BackendSelect;
use de_config::ipc::{
    decode_request, encode_response, socket_path, InsetSummary, IpcCommand, IpcResponse, PanelKind,
    ShellStateSnapshot, TouchInjectPhase, WindowSummary, MAX_MESSAGE_BYTES,
};
use de_ui::hun::{HunCandidate, HunContext, HunPriority};

use crate::hun_ui::HunBannerData;
use crate::state::{De, Foreground};

/// Non-blocking stream for a connected `rabbiz-de ctl` client.
pub(crate) enum CtlStream {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl Read for CtlStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Unix(s) => s.read(buf),
            Self::Tcp(s) => s.read(buf),
        }
    }
}

impl Write for CtlStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Unix(s) => s.write(buf),
            Self::Tcp(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Unix(s) => s.flush(),
            Self::Tcp(s) => s.flush(),
        }
    }
}

/// Maximum idle duration before a stalled `CtlClient` is evicted (`SVC-007`).
const CTL_CLIENT_IDLE_TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum concurrent `--emu-listen` viewer/control clients (`SVC-007`).
const MAX_EMU_CLIENTS: usize = 8;

struct CtlClient {
    stream: CtlStream,
    rx_buf: Vec<u8>,
    last_activity: Instant,
}

/// Bound non-blocking Unix (+ optional TCP) listener for runtime `rabbiz-de ctl` requests.
pub(crate) struct CtlIpc {
    listener: UnixListener,
    path: PathBuf,
    tcp_listener: Option<TcpListener>,
    clients: Vec<CtlClient>,
}

impl CtlIpc {
    /// Bind the user-scoped control socket (`0600`), replacing any stale socket file.
    #[allow(dead_code)]
    pub(crate) fn bind() -> Option<Self> {
        Self::bind_with_tcp(None)
    }

    /// Bind the user-scoped Unix socket plus an optional TCP control listener.
    ///
    /// Returns `None` if `XDG_RUNTIME_DIR` is unset (refuses `/tmp` fallback).
    pub(crate) fn bind_with_tcp(tcp_addr: Option<&str>) -> Option<Self> {
        let Some(path) = socket_path() else {
            eprintln!("rabbiz-de: XDG_RUNTIME_DIR is unset; disabling control IPC");
            return None;
        };
        Self::bind_at_with_tcp(path, tcp_addr)
    }

    #[cfg(test)]
    pub(crate) fn bind_at(path: PathBuf) -> Option<Self> {
        Self::bind_at_with_tcp(path, None)
    }

    pub(crate) fn bind_at_with_tcp(path: PathBuf, tcp_addr: Option<&str>) -> Option<Self> {
        let _ = std::fs::remove_file(&path);
        // Set restrictive umask around bind() so the socket is created 0600 atomically
        // with no window between bind and chmod.
        let listener = {
            #[allow(unsafe_code)]
            let old_umask = unsafe { libc::umask(0o177) };
            let res = UnixListener::bind(&path);
            #[allow(unsafe_code)]
            unsafe {
                libc::umask(old_umask);
            }
            match res {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("rabbiz-de: ctl ipc bind {} failed: {e}", path.display());
                    return None;
                }
            }
        };
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        if let Err(e) = listener.set_nonblocking(true) {
            eprintln!("rabbiz-de: ctl ipc nonblocking failed: {e}");
            let _ = std::fs::remove_file(&path);
            return None;
        }
        let tcp_listener = tcp_addr.and_then(|addr| {
            let Ok(sock_addr) = addr.parse::<std::net::SocketAddr>() else {
                eprintln!("rabbiz-de: ctl tcp invalid address '{addr}'");
                return None;
            };
            if !sock_addr.ip().is_loopback() {
                eprintln!("rabbiz-de: ctl tcp non-loopback address '{addr}' rejected");
                return None;
            }
            match TcpListener::bind(sock_addr) {
                Ok(l) => {
                    if let Err(e) = l.set_nonblocking(true) {
                        eprintln!("rabbiz-de: ctl tcp nonblocking {addr} failed: {e}");
                        None
                    } else {
                        Some(l)
                    }
                }
                Err(e) => {
                    eprintln!("rabbiz-de: ctl tcp bind {addr} failed: {e}");
                    None
                }
            }
        });
        Some(Self {
            listener,
            path,
            tcp_listener,
            clients: Vec::new(),
        })
    }

    fn evict_idle_clients(&mut self, now: Instant) {
        self.clients
            .retain(|c| now.saturating_duration_since(c.last_activity) < CTL_CLIENT_IDLE_TIMEOUT);
    }

    fn accept_pending(&mut self, now: Instant) {
        const MAX_CLIENTS: usize = 64;
        self.evict_idle_clients(now);
        for _ in 0..8 {
            if self.clients.len() >= MAX_CLIENTS {
                break;
            }
            if let Some(s) = self.try_accept() {
                if s.set_nonblocking(true).is_ok() {
                    self.clients.push(CtlClient {
                        stream: CtlStream::Unix(s),
                        rx_buf: Vec::new(),
                        last_activity: now,
                    });
                }
            } else {
                break;
            }
        }
        for _ in 0..8 {
            if self.clients.len() >= MAX_CLIENTS {
                break;
            }
            if let Some(s) = self.try_accept_tcp() {
                if s.set_nonblocking(true).is_ok() {
                    self.clients.push(CtlClient {
                        stream: CtlStream::Tcp(s),
                        rx_buf: Vec::new(),
                        last_activity: now,
                    });
                }
            } else {
                break;
            }
        }
    }

    /// Accept new connections and drain any complete `\n`-terminated requests
    /// without blocking. Stalled clients idle longer than `CTL_CLIENT_IDLE_TIMEOUT`
    /// are evicted so they cannot exhaust `MAX_CLIENTS` (`SVC-007`).
    pub(crate) fn poll_ready_requests(&mut self) -> Vec<(CtlStream, String)> {
        let now = Instant::now();
        self.accept_pending(now);
        let mut ready = Vec::new();
        let mut i = 0;
        let mut tmp = [0_u8; 4096];
        while i < self.clients.len() {
            let mut drop_client = false;
            let mut complete_line: Option<String> = None;
            loop {
                match self.clients[i].stream.read(&mut tmp) {
                    Ok(0) => {
                        drop_client = true;
                        break;
                    }
                    Ok(n) => {
                        self.clients[i].last_activity = now;
                        if self.clients[i].rx_buf.len() + n > MAX_MESSAGE_BYTES + 1 {
                            drop_client = true;
                            break;
                        }
                        self.clients[i].rx_buf.extend_from_slice(&tmp[..n]);
                        if let Some(nl) = self.clients[i].rx_buf.iter().position(|&b| b == b'\n') {
                            let raw: Vec<u8> = self.clients[i].rx_buf.drain(..=nl).collect();
                            match String::from_utf8(raw) {
                                Ok(s) => complete_line = Some(s),
                                Err(_) => drop_client = true,
                            }
                            break;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {
                        if now.saturating_duration_since(self.clients[i].last_activity)
                            >= CTL_CLIENT_IDLE_TIMEOUT
                        {
                            drop_client = true;
                        }
                        break;
                    }
                    Err(_) => {
                        drop_client = true;
                        break;
                    }
                }
            }
            if let Some(line) = complete_line {
                let client = self.clients.swap_remove(i);
                ready.push((client.stream, line));
            } else if drop_client {
                self.clients.swap_remove(i);
            } else {
                i += 1;
            }
        }
        ready
    }

    fn try_accept(&self) -> Option<UnixStream> {
        match self.listener.accept() {
            Ok((stream, _)) => Some(stream),
            Err(e) if e.kind() == ErrorKind::WouldBlock => None,
            Err(e) => {
                eprintln!("rabbiz-de: ctl ipc accept error: {e}");
                None
            }
        }
    }

    fn try_accept_tcp(&self) -> Option<TcpStream> {
        let listener = self.tcp_listener.as_ref()?;
        match listener.accept() {
            Ok((stream, _)) => Some(stream),
            Err(e) if e.kind() == ErrorKind::WouldBlock => None,
            Err(e) => {
                eprintln!("rabbiz-de: ctl tcp accept error: {e}");
                None
            }
        }
    }
}

impl Drop for CtlIpc {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Persistent TCP viewer/control connection on `--emu-listen`.
struct EmuClient {
    stream: TcpStream,
    rx_buf: Vec<u8>,
}

/// Non-blocking TCP server for `--emu-listen` speaking `"HELLO\n"`, `"FRAME\n"`
/// (length-prefixed PNG frames), `"RAW\n"`, `"RAW_IF_NEWER <seq>\n"`, and
/// line-delimited JSON [`IpcRequest`]s.
pub(crate) struct EmuFrameServer {
    listener: TcpListener,
    clients: Vec<EmuClient>,
    seq: u64,
    dirty: bool,
    cached_px: Option<de_api::Pixels>,
}

impl EmuFrameServer {
    pub(crate) fn bind(addr: &str) -> Option<Self> {
        let Ok(sock_addr) = addr.parse::<std::net::SocketAddr>() else {
            eprintln!("rabbiz-de: emu-listen invalid address '{addr}'");
            return None;
        };
        if !sock_addr.ip().is_loopback() {
            eprintln!("rabbiz-de: emu-listen non-loopback address '{addr}' rejected");
            return None;
        }
        let listener = match TcpListener::bind(sock_addr) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("rabbiz-de: emu-listen bind {addr} failed: {e}");
                return None;
            }
        };
        if let Err(e) = listener.set_nonblocking(true) {
            eprintln!("rabbiz-de: emu-listen nonblocking {addr} failed: {e}");
            return None;
        }
        Some(Self {
            listener,
            clients: Vec::new(),
            seq: 1,
            dirty: true,
            cached_px: None,
        })
    }

    fn accept_pending(&mut self) {
        for _ in 0..4 {
            if self.clients.len() >= MAX_EMU_CLIENTS {
                break;
            }
            match self.listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(true);
                    let _ = stream.set_nodelay(true);
                    self.clients.push(EmuClient {
                        stream,
                        rx_buf: Vec::with_capacity(512),
                    });
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => {
                    eprintln!("rabbiz-de: emu-listen accept error: {e}");
                    break;
                }
            }
        }
    }
}

fn write_emu_bytes(stream: &mut TcpStream, bytes: &[u8]) -> bool {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let ok = stream.write_all(bytes).is_ok() && stream.flush().is_ok();
    let _ = stream.set_nonblocking(true);
    ok
}

impl De {
    /// Drain pending non-blocking control requests without blocking on stalled clients.
    pub(crate) fn poll_ctl_ipc(&mut self) {
        let ready = match self.ctl_ipc.as_mut() {
            Some(ipc) => ipc.poll_ready_requests(),
            None => return,
        };
        for (mut stream, line) in ready {
            let resp = match decode_request(&line) {
                Ok(req) => self.dispatch_ctl(req.id, req.command),
                Err(err) => IpcResponse::err(0, err),
            };
            if let Ok(encoded) = encode_response(&resp) {
                let _ = stream.write_all(encoded.as_bytes());
            }
        }
    }

    /// Poll the `--emu-listen` TCP bridge for `"HELLO\n"`, `"FRAME\n"`, and JSON IPC lines.
    pub(crate) fn poll_emu_server(&mut self) {
        let Some(mut server) = self.emu_server.take() else {
            return;
        };
        server.accept_pending();

        let mut i = 0;
        while i < server.clients.len() {
            let mut disconnected = false;
            let mut tmp = [0u8; 4096];
            loop {
                match server.clients[i].stream.read(&mut tmp) {
                    Ok(0) => {
                        disconnected = true;
                        break;
                    }
                    Ok(n) => {
                        if server.clients[i].rx_buf.len() + n <= MAX_MESSAGE_BYTES * 2 {
                            server.clients[i].rx_buf.extend_from_slice(&tmp[..n]);
                        } else {
                            disconnected = true;
                            break;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => {
                        disconnected = true;
                        break;
                    }
                }
            }

            while !disconnected {
                let Some(nl_pos) = server.clients[i].rx_buf.iter().position(|&b| b == b'\n') else {
                    break;
                };
                let raw_line: Vec<u8> = server.clients[i].rx_buf.drain(..=nl_pos).collect();
                let Ok(line_str) = std::str::from_utf8(&raw_line) else {
                    disconnected = true;
                    break;
                };
                let cmd = line_str.trim();
                if cmd.is_empty() {
                    continue;
                }
                if cmd.eq_ignore_ascii_case("HELLO") {
                    let reply = format!(
                        "HELLO {} {} {}\n",
                        self.output.width,
                        self.output.height,
                        self.output.refresh_hz.round() as u32
                    );
                    if !write_emu_bytes(&mut server.clients[i].stream, reply.as_bytes()) {
                        disconnected = true;
                    }
                } else if cmd.eq_ignore_ascii_case("FRAME") {
                    let png_frame = self.encode_emu_png_frame();
                    server.seq = server.seq.wrapping_add(1);
                    let header = format!(
                        "FRAME {} {} {} {}\n",
                        server.seq,
                        self.output.width,
                        self.output.height,
                        png_frame.len()
                    );
                    if !write_emu_bytes(&mut server.clients[i].stream, header.as_bytes())
                        || !write_emu_bytes(&mut server.clients[i].stream, &png_frame)
                    {
                        disconnected = true;
                    }
                } else if cmd.eq_ignore_ascii_case("RAW") {
                    if server.dirty || server.cached_px.is_none() {
                        server.cached_px = Some(self.composite_emu_pixels());
                        server.dirty = false;
                    }
                    if let Some(px) = server.cached_px.as_ref() {
                        let header = format!(
                            "RAW {} {} {} {}\n",
                            server.seq,
                            px.size.w,
                            px.size.h,
                            px.data.len()
                        );
                        if !write_emu_bytes(&mut server.clients[i].stream, header.as_bytes())
                            || !write_emu_bytes(&mut server.clients[i].stream, &px.data)
                        {
                            disconnected = true;
                        }
                    }
                } else if let Some(rest) = cmd
                    .strip_prefix("RAW_IF_NEWER ")
                    .or_else(|| cmd.strip_prefix("raw_if_newer "))
                {
                    let client_seq = rest.trim().parse::<u64>().unwrap_or(0);
                    if self.needs_present || self.shell_dirty {
                        server.dirty = true;
                        server.seq = server.seq.wrapping_add(1);
                    }
                    if !server.dirty && server.cached_px.is_some() && client_seq == server.seq {
                        let reply = format!("UNCHANGED {}\n", server.seq);
                        if !write_emu_bytes(&mut server.clients[i].stream, reply.as_bytes()) {
                            disconnected = true;
                        }
                    } else {
                        if server.dirty || server.cached_px.is_none() {
                            server.cached_px = Some(self.composite_emu_pixels());
                            server.dirty = false;
                        }
                        if let Some(px) = server.cached_px.as_ref() {
                            let header = format!(
                                "RAW {} {} {} {}\n",
                                server.seq,
                                px.size.w,
                                px.size.h,
                                px.data.len()
                            );
                            if !write_emu_bytes(&mut server.clients[i].stream, header.as_bytes())
                                || !write_emu_bytes(&mut server.clients[i].stream, &px.data)
                            {
                                disconnected = true;
                            }
                        }
                    }
                } else {
                    let resp = match decode_request(cmd) {
                        Ok(req) => {
                            let r = self.dispatch_ctl(req.id, req.command);
                            server.dirty = true;
                            server.seq = server.seq.wrapping_add(1);
                            r
                        }
                        Err(err) => IpcResponse::err(0, err),
                    };
                    if let Ok(encoded) = encode_response(&resp) {
                        if !write_emu_bytes(&mut server.clients[i].stream, encoded.as_bytes()) {
                            disconnected = true;
                        }
                    }
                }
            }

            if disconnected {
                server.clients.swap_remove(i);
            } else {
                i += 1;
            }
        }

        self.emu_server = Some(server);
    }

    /// Service any pending frame/control requests on `--emu-listen` right after virtual present.
    pub(crate) fn broadcast_emu_frame(&mut self) {
        if let Some(server) = self.emu_server.as_mut() {
            server.dirty = true;
            server.seq = server.seq.wrapping_add(1);
        }
        if self.emu_server.is_some() {
            self.poll_emu_server();
        }
    }

    /// Frame size changed (rotation): the next viewer poll must re-encode.
    pub(crate) fn on_emu_resize(&mut self) {
        if let Some(server) = self.emu_server.as_mut() {
            server.cached_px = None;
            server.dirty = true;
            server.seq = server.seq.wrapping_add(1);
        }
    }

    fn composite_emu_pixels(&mut self) -> de_api::Pixels {
        let now = Instant::now();
        let size = Size::new(self.output.width as i32, self.output.height as i32);
        if self.shell_px.is_none() || self.shell_dirty {
            self.shell_px = Some(self.shell_pixels());
            self.shell_dirty = false;
            self.shell_tex = None;
        }
        self.lock_prepare(size);
        self.menu_prepare(size);
        self.osd_prepare(now);
        self.hun_prepare(size);
        crate::composite::composite_output(self).unwrap_or_else(|| self.brand_px.clone())
    }

    fn encode_emu_png_frame(&mut self) -> Vec<u8> {
        let px = self.composite_emu_pixels();
        de_paint::encode_png(&px).unwrap_or_default()
    }

    /// Drain pending `de_system::mock` notifications and apply mocked system state.
    pub(crate) fn poll_mock_system(&mut self) {
        if self.backend != BackendSelect::Virtual || !de_system::mock::is_enabled() {
            return;
        }
        let now = Instant::now();
        let now_ms = self.uptime_ms(now);
        let drained = de_system::mock::drain_notifications();
        if !drained.is_empty() {
            let ctx = HunContext {
                dnd: self.app_prefs.prefs().do_not_disturb,
                shade_open: self.panels.shown(),
                locked: self.locked() || self.is_session_locked(),
            };
            for notif in drained {
                let id = self.next_mock_notif_id;
                self.next_mock_notif_id = self.next_mock_notif_id.wrapping_add(1);
                let candidate = HunCandidate {
                    id,
                    priority: HunPriority::Normal,
                    is_incoming_call: false,
                };
                let data = HunBannerData {
                    id,
                    app: notif.app.clone(),
                    title: notif.title.clone(),
                    body: notif.body.clone(),
                    actions: Vec::new(),
                    critical: false,
                };
                self.hun_fx.enqueue(candidate, data, ctx, now_ms);
                self.panels.notifications.insert(
                    0,
                    de_ui::panels::Notification {
                        id,
                        app: notif.app,
                        title: notif.title,
                        body: notif.body,
                        when: "now".to_string(),
                        icon: None,
                    },
                );
            }
            self.panels.mark_content_stale();
            self.lock.stale = true;
            self.meta_cache = None;
            self.shell_dirty = true;
            self.needs_present = true;
        }

        if let Some(fp_ok) = de_system::mock::take_fingerprint() {
            if fp_ok {
                if self.locked() || self.sleeping() {
                    self.power_wake();
                    self.lock.unlock_now();
                    self.shell_dirty = true;
                    self.needs_present = true;
                }
            } else if self.locked() {
                self.lock.fail_shake(now);
                self.needs_present = true;
            }
        }

        let m = de_system::mock::snapshot();
        if m.enabled {
            let mut dirty = false;
            if let Some(w) = m.wifi_enabled {
                if self.panels.control_state.wifi != Some(w) {
                    self.panels.control_state.wifi = Some(w);
                    dirty = true;
                }
            }
            if let Some(bt) = m.bluetooth_enabled {
                if self.panels.control_state.bluetooth != Some(bt) {
                    self.panels.control_state.bluetooth = Some(bt);
                    dirty = true;
                }
            }
            if let Some(ap) = m.airplane {
                if self.panels.control_state.airplane != Some(ap) {
                    self.panels.control_state.airplane = Some(ap);
                    dirty = true;
                }
            }
            if let Some(dnd) = m.dnd {
                if self.app_prefs.prefs().do_not_disturb != dnd {
                    let _ = self.app_prefs.set_do_not_disturb(dnd);
                    dirty = true;
                }
            }
            if let Some(b) = m.brightness_pct {
                let f = f32::from(b) / 100.0;
                if (self.panels.brightness - f).abs() > 0.005 {
                    self.panels.brightness = f;
                    self.panels.control_state.brightness = Some(f);
                    dirty = true;
                }
            }
            if let Some(v) = m.volume_pct {
                let f = f32::from(v) / 100.0;
                if (self.panels.volume - f).abs() > 0.005 {
                    self.panels.volume = f;
                    self.panels.control_state.volume = Some(f);
                    dirty = true;
                }
            }
            if dirty {
                self.meta_cache = None;
                self.lock.stale = true;
                self.shell_dirty = true;
                self.needs_present = true;
            }
        }
    }

    /// Persist and immediately apply a light/dark theme mode.
    ///
    /// Prefs are the live authority for app-kit's watcher; the sibling mode
    /// file is the legacy startup mirror. The two writes cannot be one
    /// filesystem transaction, so this writes the mirror first, commits prefs
    /// atomically second, and rolls the mirror back if the prefs commit fails.
    fn set_theme_mode(&mut self, mode: &str) -> Result<&'static str, String> {
        let mode = validate_theme_mode(mode)?;
        let next = persist_theme_mode(self.app_prefs.prefs(), mode)?;
        self.app_prefs = de_apps::prefs::AppPrefs::wrap(next);
        self.theme = de_design::theme::theme_for(mode);
        crate::state::schedule_appearance(self.app_prefs.prefs(), &self.theme);
        self.osd_fx.mark_stale();
        self.hun_fx.mark_stale();
        self.gesture_bar = None;
        self.meta_cache = None;
        self.lock.stale = true;
        self.shell_dirty = true;
        self.needs_present = true;
        Ok(mode)
    }

    fn dispatch_ctl(&mut self, id: u64, cmd: IpcCommand) -> IpcResponse {
        if let Err(err) = check_ipc_permission(
            self.locked() || self.is_session_locked(),
            self.backend,
            &cmd,
        ) {
            return IpcResponse::err(id, err);
        }
        match cmd {
            IpcCommand::GetState => {
                let snap = self.ctl_state_snapshot();
                match serde_json::to_value(snap) {
                    Ok(v) => IpcResponse::ok(id, Some(v)),
                    Err(e) => IpcResponse::err(id, format!("serialize state: {e}")),
                }
            }
            IpcCommand::Lock => {
                self.power_lock();
                self.needs_present = true;
                IpcResponse::ok(id, None)
            }
            IpcCommand::Launch { desktop_id } => match self.launch.begin(&desktop_id) {
                Ok(pid) => {
                    self.needs_present = true;
                    IpcResponse::ok(id, Some(serde_json::json!({ "pid": pid })))
                }
                Err(e) => IpcResponse::err(id, e),
            },
            IpcCommand::ReloadTheme => {
                self.app_prefs = de_apps::prefs::AppPrefs::load();
                self.theme = if self.app_prefs.prefs().theme_mode.trim() == "dark" {
                    de_design::tokens::DARK
                } else {
                    de_design::theme::persisted_mode().theme()
                };
                crate::state::apply_reduced_motion(
                    &mut self.motion_clock,
                    std::env::var(crate::state::REDUCED_MOTION_ENV)
                        .ok()
                        .as_deref(),
                    self.app_prefs.prefs().reduced_motion,
                );
                crate::state::schedule_appearance(self.app_prefs.prefs(), &self.theme);
                self.osd_fx.mark_stale();
                self.hun_fx.mark_stale();
                self.gesture_bar = None;
                self.shell_dirty = true;
                self.needs_present = true;
                IpcResponse::ok(id, None)
            }
            IpcCommand::ReloadApps => {
                self.catalog =
                    de_apps::catalog::Catalog::scan(&crate::state::shell_locales_vec_for(
                        self.app_prefs.prefs().language.as_deref(),
                    ));
                self.icon_cache.clear();
                self.home_ui.invalidate();
                self.shell_dirty = true;
                self.needs_present = true;
                IpcResponse::ok(
                    id,
                    Some(serde_json::json!({ "apps": self.catalog.all().len() })),
                )
            }
            IpcCommand::SetPanel { open: false, .. } => {
                self.panel_close();
                self.needs_present = true;
                IpcResponse::ok(id, None)
            }
            IpcCommand::SetPanel { panel, open: true } => {
                if self.panel_open(map_panel_kind(panel)) {
                    IpcResponse::ok(id, None)
                } else {
                    IpcResponse::err(id, "panel_not_allowed")
                }
            }
            IpcCommand::ShowOsd {
                kind,
                percent,
                muted,
            } => {
                self.osd_fx
                    .show(kind, percent.min(100), muted, Instant::now());
                self.needs_present = true;
                IpcResponse::ok(id, None)
            }
            IpcCommand::Screenshot { save } => self.ctl_screenshot(id, save),
            IpcCommand::InjectTouch { phase, slot, x, y } => {
                self.dispatch_inject_touch(id, phase, slot, x, y)
            }
            IpcCommand::InjectKey { keycode, pressed } => {
                self.dispatch_inject_key(id, keycode, pressed)
            }
            IpcCommand::InjectHwButton { button } => self.dispatch_inject_hw_button(id, button),
            IpcCommand::SetRotation { mode } => match self.set_rotation_mode(&mode) {
                Ok(()) => IpcResponse::ok(
                    id,
                    Some(serde_json::json!({ "orientation": self.rotation.current.name() })),
                ),
                Err(e) => IpcResponse::err(id, e),
            },
            IpcCommand::SetAppOrientation { app_id, request } => {
                self.rotation.app_requests.insert(
                    de_config::identity::canonical(&app_id).to_owned(),
                    request,
                );
                self.reevaluate_orientation();
                IpcResponse::ok(
                    id,
                    Some(serde_json::json!({ "orientation": self.rotation.current.name() })),
                )
            }
            IpcCommand::SetDesktopMode { enabled } => {
                self.set_desktop_mode(enabled);
                IpcResponse::ok(
                    id,
                    Some(serde_json::json!({
                        "desktop_mode": self.desktop_mode,
                        "form_factor": self.form_factor_name(),
                        "orientation": self.rotation.current.name(),
                    })),
                )
            }
            IpcCommand::SetImmersive { enabled } => {
                self.set_immersive(enabled);
                IpcResponse::ok(id, Some(serde_json::json!({ "immersive": self.immersive })))
            }
            IpcCommand::SetEmulatedDevice {
                native_width,
                native_height,
                form_factor,
                orientation,
            } => match self.set_emulated_device(
                native_width,
                native_height,
                &form_factor,
                &orientation,
            ) {
                Ok(()) => IpcResponse::ok(
                    id,
                    Some(serde_json::json!({
                        "width": self.output.width,
                        "height": self.output.height,
                        "native_width": self.rotation.native.w,
                        "native_height": self.rotation.native.h,
                        "desktop_mode": self.desktop_mode,
                        "form_factor": self.form_factor_name(),
                        "orientation": self.rotation.current.name(),
                    })),
                ),
                Err(e) => IpcResponse::err(id, e),
            },
            IpcCommand::SetThemeMode { theme_mode } => match self.set_theme_mode(&theme_mode) {
                Ok(mode) => IpcResponse::ok(id, Some(serde_json::json!({ "theme_mode": mode }))),
                Err(e) => IpcResponse::err(id, e),
            },
            IpcCommand::SetVirtualOutput { width, height } => {
                match self.set_virtual_output(width, height) {
                    Ok(()) => IpcResponse::ok(
                        id,
                        Some(serde_json::json!({
                            "width": self.output.width,
                            "height": self.output.height,
                            "desktop_mode": self.desktop_mode,
                            "form_factor": self.form_factor_name(),
                        })),
                    ),
                    Err(e) => IpcResponse::err(id, e),
                }
            }
            IpcCommand::SetMock { key, value } => self.dispatch_set_mock(id, &key, &value),
        }
    }

    #[cfg(any(feature = "emu", test))]
    fn dispatch_inject_touch(
        &mut self,
        id: u64,
        phase: TouchInjectPhase,
        slot: i32,
        x: i32,
        y: i32,
    ) -> IpcResponse {
        let time_ms = std::time::Duration::from(self.clock.now()).as_millis() as u32;
        let pos = smithay::utils::Point::<f64, smithay::utils::Logical>::from((
            f64::from(x),
            f64::from(y),
        ));
        match phase {
            TouchInjectPhase::Down => self.inject_touch_down(slot, pos, time_ms),
            TouchInjectPhase::Move => self.inject_touch_motion(slot, pos, time_ms),
            TouchInjectPhase::Up => {
                if (x != 0 || y != 0)
                    && ((self.last_touch_pos.x as i32) != x || (self.last_touch_pos.y as i32) != y)
                {
                    self.inject_touch_motion(slot, pos, time_ms);
                }
                self.inject_touch_up(slot, time_ms);
            }
            TouchInjectPhase::Cancel => self.inject_touch_cancel(slot, time_ms),
        }
        self.needs_present = true;
        IpcResponse::ok(id, None)
    }

    #[cfg(not(any(feature = "emu", test)))]
    fn dispatch_inject_touch(
        &mut self,
        id: u64,
        _phase: TouchInjectPhase,
        _slot: i32,
        _x: i32,
        _y: i32,
    ) -> IpcResponse {
        IpcResponse::err(id, "emu_feature_disabled")
    }

    #[cfg(any(feature = "emu", test))]
    fn dispatch_inject_key(&mut self, id: u64, keycode: u32, pressed: bool) -> IpcResponse {
        if !self.hw_keyboard {
            self.hw_keyboard = true;
            self.osk = None;
        }
        let time_ms = std::time::Duration::from(self.clock.now()).as_millis() as u32;
        // The ctl/viewer contract is a Linux evdev `KEY_*` code; Smithay's
        // keyboard input path expects the XKB keycode (evdev + 8).
        self.inject_key(keycode.saturating_add(8), pressed, time_ms);
        self.needs_present = true;
        IpcResponse::ok(id, None)
    }

    #[cfg(not(any(feature = "emu", test)))]
    fn dispatch_inject_key(&mut self, id: u64, _keycode: u32, _pressed: bool) -> IpcResponse {
        IpcResponse::err(id, "emu_feature_disabled")
    }

    #[cfg(any(feature = "emu", test))]
    fn dispatch_inject_hw_button(
        &mut self,
        id: u64,
        button: de_config::ipc::HwButtonKind,
    ) -> IpcResponse {
        self.inject_hw_button(button);
        self.needs_present = true;
        IpcResponse::ok(id, None)
    }

    #[cfg(not(any(feature = "emu", test)))]
    fn dispatch_inject_hw_button(
        &mut self,
        id: u64,
        _button: de_config::ipc::HwButtonKind,
    ) -> IpcResponse {
        IpcResponse::err(id, "emu_feature_disabled")
    }

    #[cfg(any(feature = "emu", test))]
    fn dispatch_set_mock(&mut self, id: u64, key: &str, value: &str) -> IpcResponse {
        if key.trim() == "fingerprint" {
            return IpcResponse::err(id, "fingerprint_mock_cannot_bypass_lock");
        }
        match de_system::mock::apply(key, value) {
            Ok(state_json) => {
                self.poll_mock_system();
                self.meta_cache = None;
                self.shell_dirty = true;
                self.needs_present = true;
                IpcResponse::ok(id, Some(state_json))
            }
            Err(e) => IpcResponse::err(id, e),
        }
    }

    #[cfg(not(any(feature = "emu", test)))]
    fn dispatch_set_mock(&mut self, id: u64, _key: &str, _value: &str) -> IpcResponse {
        IpcResponse::err(id, "emu_feature_disabled")
    }

    /// Compositor-side capture + PNG save shared by the ctl command and the
    /// Quick Settings screenshot tile. Fires the flash/toast feedback when
    /// `save` is set.
    pub(crate) fn capture_and_save_screenshot(
        &mut self,
        save: bool,
    ) -> Result<(PathBuf, u32, u32), String> {
        let Some(px) = crate::composite::capture_output(self) else {
            return Err("no_frame_available".to_string());
        };
        let png = de_paint::encode_png(&px).map_err(|e| format!("encode_png: {e}"))?;
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let path = screenshot_path(save, now_ms).map_err(str::to_string)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        std::fs::write(&path, png).map_err(|e| format!("write {}: {e}", path.display()))?;
        if save {
            let path_str = path.to_string_lossy().into_owned();
            self.shot_fx.fire(&path_str, Instant::now());
            self.needs_present = true;
        }
        Ok((path, px.size.w as u32, px.size.h as u32))
    }

    fn ctl_screenshot(&mut self, id: u64, save: bool) -> IpcResponse {
        match self.capture_and_save_screenshot(save) {
            Ok((path, w, h)) => IpcResponse::ok(
                id,
                Some(serde_json::json!({
                    "path": path.to_string_lossy(),
                    "width": w,
                    "height": h,
                    "saved": save,
                })),
            ),
            Err(e) => IpcResponse::err(id, e),
        }
    }

    fn ctl_state_snapshot(&self) -> ShellStateSnapshot {
        let foreground = match self.foreground {
            Foreground::Shell => "shell",
            Foreground::App => "app",
        }
        .to_string();
        let screen = format!("{:?}", self.nav.current).to_ascii_lowercase();
        let focused_surface = self.seat.get_keyboard().and_then(|kb| kb.current_focus());
        let windows = self
            .space
            .elements()
            .map(|w| {
                let app_id = w
                    .toplevel()
                    .map(crate::snapshots::window_app_id)
                    .unwrap_or_default();
                let focused = focused_surface
                    .as_ref()
                    .is_some_and(|fs| w.toplevel().is_some_and(|t| t.wl_surface() == fs));
                WindowSummary { app_id, focused }
            })
            .collect();

        ShellStateSnapshot {
            foreground,
            screen,
            locked: self.locked(),
            output: Size::new(self.output.width as i32, self.output.height as i32),
            native_output: self.rotation.native,
            insets: InsetSummary {
                ime_bottom: self.insets.ime.bottom,
            },
            windows,
            orientation: self.rotation.current.name().to_string(),
            auto_rotate: self.rotation.policy.auto,
            desktop_mode: self.desktop_mode,
            form_factor: self.form_factor_name().to_string(),
            immersive: self.immersive,
            theme_mode: self.app_prefs.prefs().theme_mode.clone(),
            panel: if self.panels.shown() {
                match self.panels.kind() {
                    crate::panel_ui::PanelKind::Notifications => "notifications",
                    crate::panel_ui::PanelKind::Quick => "quick",
                }
            } else {
                ""
            }
            .to_string(),
            notification_count: self.panels.notifications.len(),
            language: self.app_prefs.prefs().language.clone().unwrap_or_default(),
        }
    }
}

fn validate_theme_mode(mode: &str) -> Result<&'static str, String> {
    match mode {
        "light" => Ok("light"),
        "dark" => Ok("dark"),
        other => Err(format!("unknown theme mode '{other}'")),
    }
}

fn write_file_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path)
}

fn restore_mode_file(path: &Path, previous: Option<String>) -> std::io::Result<()> {
    match previous {
        Some(contents) => write_file_atomic(path, &contents),
        None => match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        },
    }
}

fn persist_theme_mode(prefs: &de_config::Prefs, mode: &str) -> Result<de_config::Prefs, String> {
    persist_theme_mode_at(
        prefs,
        &de_config::Prefs::path(),
        &de_design::theme::mode_file(),
        mode,
    )
}

fn persist_theme_mode_at(
    prefs: &de_config::Prefs,
    prefs_path: &Path,
    mode_path: &Path,
    mode: &str,
) -> Result<de_config::Prefs, String> {
    let previous_mode_file = std::fs::read_to_string(mode_path).ok();
    write_file_atomic(mode_path, &format!("{mode}\n"))
        .map_err(|e| format!("write theme mode file {}: {e}", mode_path.display()))?;

    let mut next = prefs.clone();
    next.theme_mode = mode.into();
    if let Err(e) = next.save_to(prefs_path) {
        return Err(match restore_mode_file(mode_path, previous_mode_file) {
            Ok(()) => format!(
                "save theme prefs {}: {e}; theme mode file rolled back",
                prefs_path.display()
            ),
            Err(rollback) => format!(
                "save theme prefs {}: {e}; theme mode file rollback failed: {rollback}",
                prefs_path.display()
            ),
        });
    }
    Ok(next)
}

/// Commands permitted over the runtime control socket while Keyguard or
/// `ext-session-lock-v1` is active (`docs/DE-KEYGUARD-AUTH.md` §2.4).
#[must_use]
fn command_allowed_while_locked(cmd: &IpcCommand) -> bool {
    matches!(
        cmd,
        IpcCommand::GetState
            | IpcCommand::Lock
            | IpcCommand::ReloadTheme
            | IpcCommand::ReloadApps
            | IpcCommand::ShowOsd { .. }
            | IpcCommand::SetRotation { .. }
            | IpcCommand::SetEmulatedDevice { .. }
            | IpcCommand::SetThemeMode { .. }
            | IpcCommand::SetPanel { open: false, .. }
    )
}

#[must_use]
fn is_emu_only_command(cmd: &IpcCommand) -> bool {
    matches!(
        cmd,
        IpcCommand::InjectTouch { .. }
            | IpcCommand::InjectKey { .. }
            | IpcCommand::InjectHwButton { .. }
            | IpcCommand::SetMock { .. }
            | IpcCommand::SetRotation { .. }
            | IpcCommand::SetEmulatedDevice { .. }
            | IpcCommand::SetAppOrientation { .. }
    )
}

fn check_ipc_permission(
    locked: bool,
    backend: BackendSelect,
    cmd: &IpcCommand,
) -> Result<(), &'static str> {
    let emu_only = is_emu_only_command(cmd);
    if emu_only {
        if backend != BackendSelect::Virtual {
            return Err("virtual_backend_required");
        }
        if !cfg!(any(feature = "emu", test)) {
            return Err("emu_feature_disabled");
        }
    }
    // Emulator input/mock commands are the virtual hardware itself (touchscreen,
    // keys, sensors). Blocking them behind Keyguard makes a freshly booted
    // emulator impossible to unlock because it has no other input path. Keep
    // the locked guard for privileged shell operations, but not for virtual
    // hardware injection; these commands never exist on the DRM backend.
    if locked
        && !(emu_only && backend == BackendSelect::Virtual)
        && !command_allowed_while_locked(cmd)
    {
        return Err("device_locked");
    }
    Ok(())
}

fn map_panel_kind(panel: PanelKind) -> crate::panel_ui::PanelKind {
    match panel {
        PanelKind::Notifications => crate::panel_ui::PanelKind::Notifications,
        PanelKind::Quick => crate::panel_ui::PanelKind::Quick,
    }
}

/// Resolve the screenshot destination path (`SVC-012` — never falls back to `/tmp`):
/// - `save == true`: `$XDG_PICTURES_DIR/Screenshots` (or `$HOME/Pictures/Screenshots`), timestamped PNG.
/// - `save == false`: `$XDG_RUNTIME_DIR/rabbiz-de-shot.png` (ephemeral, fails closed if unset).
fn screenshot_path(save: bool, timestamp_ms: u128) -> Result<PathBuf, &'static str> {
    if save {
        let pictures = std::env::var_os("XDG_PICTURES_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join("Pictures"))
            })
            .ok_or("no_pictures_dir")?;
        Ok(pictures
            .join("Screenshots")
            .join(format!("Screenshot_{timestamp_ms}.png")))
    } else {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .ok_or("xdg_runtime_dir_unset")?;
        Ok(runtime.join("rabbiz-de-shot.png"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_kind_maps_both_variants() {
        assert_eq!(
            map_panel_kind(PanelKind::Notifications),
            crate::panel_ui::PanelKind::Notifications
        );
        assert_eq!(
            map_panel_kind(PanelKind::Quick),
            crate::panel_ui::PanelKind::Quick
        );
    }

    #[test]
    fn screenshot_paths_distinguish_saved_and_ephemeral() {
        if let Ok(saved) = screenshot_path(true, 1_700_000_000_123) {
            assert!(saved.ends_with("Screenshots/Screenshot_1700000000123.png"));
            if let Ok(ephemeral) = screenshot_path(false, 1_700_000_000_123) {
                assert!(ephemeral.ends_with("rabbiz-de-shot.png"));
                assert_ne!(saved, ephemeral);
            }
        }
    }

    #[test]
    fn lock_guard_blocks_sensitive_commands_while_locked() {
        use de_config::ipc::{HwButtonKind, OsdKind};

        // Allowed while locked: state query, re-lock, theme/app reload, OSD, panel close.
        assert!(command_allowed_while_locked(&IpcCommand::GetState));
        assert!(command_allowed_while_locked(&IpcCommand::Lock));
        assert!(command_allowed_while_locked(&IpcCommand::ReloadTheme));
        assert!(command_allowed_while_locked(&IpcCommand::ReloadApps));
        assert!(command_allowed_while_locked(&IpcCommand::SetRotation {
            mode: "landscape_ccw".into(),
        }));
        assert!(command_allowed_while_locked(
            &IpcCommand::SetEmulatedDevice {
                native_width: 720,
                native_height: 1600,
                form_factor: "handset".into(),
                orientation: "landscape_ccw".into(),
            }
        ));
        assert!(command_allowed_while_locked(&IpcCommand::SetThemeMode {
            theme_mode: "dark".into(),
        }));
        assert!(command_allowed_while_locked(&IpcCommand::ShowOsd {
            kind: OsdKind::Volume,
            percent: 50,
            muted: false,
        }));
        assert!(command_allowed_while_locked(&IpcCommand::SetPanel {
            panel: PanelKind::Notifications,
            open: false,
        }));
        assert!(command_allowed_while_locked(&IpcCommand::SetPanel {
            panel: PanelKind::Quick,
            open: false,
        }));

        // Blocked while locked on every backend: mock, input injection, launch, screenshot, opening panels.
        assert!(!command_allowed_while_locked(
            &IpcCommand::SetVirtualOutput {
                width: 1920,
                height: 1080,
            }
        ));
        assert!(!command_allowed_while_locked(&IpcCommand::InjectTouch {
            phase: TouchInjectPhase::Down,
            slot: 0,
            x: 100,
            y: 200,
        }));
        assert!(!command_allowed_while_locked(&IpcCommand::InjectKey {
            keycode: 28,
            pressed: true,
        }));
        assert!(!command_allowed_while_locked(&IpcCommand::InjectHwButton {
            button: HwButtonKind::Power,
        }));
        assert!(!command_allowed_while_locked(&IpcCommand::SetMock {
            key: "fingerprint".to_string(),
            value: "pass".to_string(),
        }));
        assert!(!command_allowed_while_locked(&IpcCommand::Launch {
            desktop_id: "org.example.app".to_string(),
        }));
        assert!(!command_allowed_while_locked(&IpcCommand::Screenshot {
            save: true,
        }));
        assert!(!command_allowed_while_locked(&IpcCommand::Screenshot {
            save: false,
        }));
        assert!(!command_allowed_while_locked(&IpcCommand::SetPanel {
            panel: PanelKind::Notifications,
            open: true,
        }));
        assert!(!command_allowed_while_locked(&IpcCommand::SetPanel {
            panel: PanelKind::Quick,
            open: true,
        }));
    }

    #[test]
    fn drm_backend_rejects_mock_and_inject_even_when_unlocked() {
        let mock_fp = IpcCommand::SetMock {
            key: "fingerprint".to_string(),
            value: "pass".to_string(),
        };
        let touch = IpcCommand::InjectTouch {
            phase: TouchInjectPhase::Down,
            slot: 0,
            x: 10,
            y: 20,
        };
        let key = IpcCommand::InjectKey {
            keycode: 28,
            pressed: true,
        };
        assert_eq!(
            check_ipc_permission(false, BackendSelect::Drm, &mock_fp),
            Err("virtual_backend_required")
        );
        assert_eq!(
            check_ipc_permission(false, BackendSelect::Drm, &touch),
            Err("virtual_backend_required")
        );
        assert_eq!(
            check_ipc_permission(false, BackendSelect::Drm, &key),
            Err("virtual_backend_required")
        );
    }

    #[test]
    fn virtual_backend_allows_mock_and_inject_while_locked() {
        let mock_bat = IpcCommand::SetMock {
            key: "battery".to_string(),
            value: "75".to_string(),
        };
        let touch = IpcCommand::InjectTouch {
            phase: TouchInjectPhase::Down,
            slot: 0,
            x: 10,
            y: 20,
        };
        assert_eq!(
            check_ipc_permission(false, BackendSelect::Virtual, &mock_bat),
            Ok(())
        );
        assert_eq!(
            check_ipc_permission(false, BackendSelect::Virtual, &touch),
            Ok(())
        );
        assert_eq!(
            check_ipc_permission(true, BackendSelect::Virtual, &mock_bat),
            Ok(())
        );
        assert_eq!(
            check_ipc_permission(true, BackendSelect::Virtual, &touch),
            Ok(())
        );
    }

    #[test]
    fn emulator_device_permission_is_virtual_only_but_allowed_while_locked() {
        let device = IpcCommand::SetEmulatedDevice {
            native_width: 1600,
            native_height: 2560,
            form_factor: "tablet".into(),
            orientation: "portrait".into(),
        };
        assert_eq!(
            check_ipc_permission(false, BackendSelect::Drm, &device),
            Err("virtual_backend_required")
        );
        assert_eq!(
            check_ipc_permission(false, BackendSelect::Virtual, &device),
            Ok(())
        );
        assert_eq!(
            check_ipc_permission(true, BackendSelect::Virtual, &device),
            Ok(())
        );

        let rotate = IpcCommand::SetRotation {
            mode: "landscape_ccw".into(),
        };
        assert_eq!(
            check_ipc_permission(true, BackendSelect::Virtual, &rotate),
            Ok(())
        );

        let theme = IpcCommand::SetThemeMode {
            theme_mode: "dark".into(),
        };
        assert_eq!(
            check_ipc_permission(true, BackendSelect::Virtual, &theme),
            Ok(())
        );
    }

    #[test]
    fn theme_mode_validation_is_exact_light_or_dark() {
        assert_eq!(validate_theme_mode("light"), Ok("light"));
        assert_eq!(validate_theme_mode("dark"), Ok("dark"));
        for bad in ["", "auto", "Light", " dark", "dark "] {
            assert!(validate_theme_mode(bad).is_err(), "accepted {bad:?}");
        }
    }

    fn unique_test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "rabbiz-de-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).expect("create test dir");
        // `bind_at` briefly tightens the process-wide umask in a sibling unit
        // test. If that races with `create_dir_all`, restore the owner-traversable
        // mode before the test starts writing into its private directory.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .expect("test dir permissions");
        dir
    }

    #[test]
    fn theme_persistence_writes_prefs_and_legacy_mode_file() {
        let dir = unique_test_dir("theme-save");
        let prefs_path = dir.join("prefs.json");
        let mode_path = dir.join("theme");
        let prefs = de_config::Prefs::default();

        let next = persist_theme_mode_at(&prefs, &prefs_path, &mode_path, "dark")
            .expect("persist dark theme");
        assert_eq!(next.theme_mode, "dark");
        assert_eq!(
            std::fs::read_to_string(&mode_path).expect("mode file"),
            "dark\n"
        );
        let saved =
            de_config::Prefs::from_json(&std::fs::read_to_string(&prefs_path).expect("prefs file"))
                .expect("parse saved prefs");
        assert_eq!(saved.theme_mode, "dark");

        std::fs::remove_dir_all(dir).expect("cleanup test dir");
    }

    #[test]
    fn theme_persistence_rolls_mode_file_back_when_prefs_write_fails() {
        let dir = unique_test_dir("theme-rollback");
        let mode_path = dir.join("theme");
        write_file_atomic(&mode_path, "light\n").expect("seed old mode");
        let blocked = dir.join("blocked");
        std::fs::write(&blocked, "not a directory").expect("create blocking file");
        let prefs_path = blocked.join("prefs.json");
        let prefs = de_config::Prefs::default();

        let err = persist_theme_mode_at(&prefs, &prefs_path, &mode_path, "dark")
            .expect_err("prefs write must fail");
        assert!(err.contains("save theme prefs"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&mode_path).expect("mode file"),
            "light\n"
        );

        std::fs::remove_dir_all(dir).expect("cleanup test dir");
    }

    #[test]
    fn bind_at_sets_mode_0600_and_removes_on_drop() {
        let path = std::env::temp_dir().join(format!(
            "rabbiz-de-ctl-test-{}-{}.sock",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        {
            let ipc = CtlIpc::bind_at(path.clone()).expect("bind_at");
            let mode = std::fs::metadata(&path)
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
            assert!(ipc.try_accept().is_none());
        }
        assert!(!path.exists(), "socket must be unlinked on Drop");
    }

    #[test]
    fn stalled_partial_client_does_not_block_poll() {
        let path = std::env::temp_dir().join(format!(
            "rabbiz-de-ctl-nonblock-{}-{}.sock",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let mut ipc = CtlIpc::bind_at(path).expect("bind_at");

        // Client 1 sends half a line and stalls without closing or sending '\n'.
        let mut stalled = UnixStream::connect(&ipc.path).expect("connect stalled");
        stalled.write_all(b"{\"id\":1,").expect("partial write");

        // Client 2 sends a complete request.
        let mut complete = UnixStream::connect(&ipc.path).expect("connect complete");
        complete
            .write_all(b"{\"id\":2,\"cmd\":\"get_state\"}\n")
            .expect("full write");

        let t0 = Instant::now();
        let ready = ipc.poll_ready_requests();
        assert!(
            t0.elapsed() < std::time::Duration::from_millis(50),
            "poll_ready_requests must not block on stalled client"
        );
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].1, "{\"id\":2,\"cmd\":\"get_state\"}\n");

        // Once the stalled client finishes its line, the next poll delivers it.
        stalled
            .write_all(b"\"cmd\":\"lock\"}\n")
            .expect("finish write");
        let ready2 = ipc.poll_ready_requests();
        assert_eq!(ready2.len(), 1);
        assert_eq!(ready2[0].1, "{\"id\":1,\"cmd\":\"lock\"}\n");
    }
}
