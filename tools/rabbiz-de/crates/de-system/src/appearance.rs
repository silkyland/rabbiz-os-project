//! Desktop appearance contract writer (M4-T6).
//!
//! The shell owns the palette; `rabbiz-appearance` translates one
//! (mode, accent) pair into the files third-party Qt/GTK/Chromium apps read
//! (`docs/DESKTOP-SHELL.md` §3.2). Requests are coalesced with a short
//! debounce and the writer runs detached: it restarts squeekboard and sleeps
//! 0.4 s, so it must never sit on the shell's frame path.

use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

/// Writer installed in the rootfs overlay (`usr/local/bin/rabbiz-appearance`).
pub const PROGRAM: &str = "rabbiz-appearance";

/// Debounce window for a burst of theme commits (mirrors the retired QML
/// service's 400 ms timer).
pub const DEBOUNCE: Duration = Duration::from_millis(400);

/// One settled appearance request; equality is the `(light, accent)` pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Light palette (`--light`).
    pub light: bool,
    /// Uppercase `#RRGGBB` accent.
    pub accent: String,
}

impl Request {
    /// Resolve a request from the active mode accent.
    #[must_use]
    pub fn new(light: bool, accent_rgb: [u8; 4]) -> Self {
        Self {
            light,
            accent: format!(
                "#{:02X}{:02X}{:02X}",
                accent_rgb[0], accent_rgb[1], accent_rgb[2]
            ),
        }
    }

    /// Writer argv (without the program name). The script takes
    /// `--accent #RRGGBB` plus `--light` for the light palette; the accent is
    /// resolved by `de-design` in de-core.
    #[must_use]
    pub fn argv(&self) -> Vec<String> {
        let mut argv = vec!["--accent".to_string(), self.accent.clone()];
        if self.light {
            argv.push("--light".to_string());
        }
        argv
    }
}

/// Pure coalescing state: remembers the last applied pair, skips unchanged
/// requests and keeps only the newest request of a burst until the debounce
/// deadline flushes it.
#[derive(Debug, Default)]
pub struct Coalescer {
    pending: Option<Request>,
    last_applied: Option<Request>,
}

impl Coalescer {
    /// Record a request. Returns `true` when it differs from the applied pair
    /// and therefore needs a (debounced) run.
    pub fn submit(&mut self, req: Request) -> bool {
        if self.last_applied.as_ref() == Some(&req) {
            // The burst settled back on the current palette: nothing to do.
            self.pending = None;
            return false;
        }
        self.pending = Some(req);
        true
    }

    /// Take the settled request at the deadline and remember it as applied.
    /// Returns `None` when the burst ended on the already-applied pair.
    pub fn flush(&mut self) -> Option<Request> {
        let req = self.pending.take()?;
        if self.last_applied.as_ref() == Some(&req) {
            return None;
        }
        self.last_applied = Some(req.clone());
        Some(req)
    }
}

type SpawnFn = Box<dyn Fn(&Request) + Send + 'static>;

/// Background writer handle. Cloning is not needed: one process-global worker
/// serves startup and every theme commit.
pub struct Appearance {
    tx: mpsc::Sender<Request>,
}

impl Appearance {
    /// Start the debounce worker. `spawn` runs off the caller's thread once
    /// per settled burst.
    pub fn start(debounce: Duration, spawn: SpawnFn) -> Self {
        let (tx, rx) = mpsc::channel::<Request>();
        let _ = thread::Builder::new()
            .name("rabbiz-appearance".into())
            .spawn(move || worker_loop(&rx, debounce, &spawn));
        Self { tx }
    }

    /// Queue a request without blocking the caller.
    pub fn request(&self, req: Request) {
        let _ = self.tx.send(req);
    }
}

fn worker_loop(rx: &mpsc::Receiver<Request>, debounce: Duration, spawn: &SpawnFn) {
    let mut state = Coalescer::default();
    let mut deadline: Option<Instant> = None;
    loop {
        let next = match deadline {
            Some(due) => {
                let now = Instant::now();
                if now >= due {
                    deadline = None;
                    if let Some(req) = state.flush() {
                        spawn(&req);
                    }
                    continue;
                }
                match rx.recv_timeout(due - now) {
                    Ok(req) => Some(Ok(req)),
                    Err(mpsc::RecvTimeoutError::Timeout) => Some(Err(false)),
                    Err(mpsc::RecvTimeoutError::Disconnected) => None,
                }
            }
            None => rx.recv().ok().map(Ok),
        };
        match next {
            Some(Ok(req)) => {
                if state.submit(req) {
                    deadline = Some(Instant::now() + debounce);
                }
            }
            // Deadline reached: flush the settled burst.
            Some(Err(_)) => {
                deadline = None;
                if let Some(req) = state.flush() {
                    spawn(&req);
                }
            }
            None => {
                // Sender dropped (process exit/tests): apply a settled request
                // so nothing queued is lost.
                if let Some(req) = state.flush() {
                    spawn(&req);
                }
                break;
            }
        }
    }
}

static GLOBAL: OnceLock<Appearance> = OnceLock::new();

fn global() -> &'static Appearance {
    GLOBAL.get_or_init(|| Appearance::start(DEBOUNCE, Box::new(spawn_detached)))
}

/// Queue an appearance update for the process-global worker.
pub fn request(req: Request) {
    global().request(req);
}

/// Convenience for call sites: queue one `(light, accent_rgb)`.
pub fn request_for(light: bool, accent_rgb: [u8; 4]) {
    request(Request::new(light, accent_rgb));
}

/// Spawn the writer detached: own process group, null stdio, reaped off the
/// calling thread. Never blocks the shell and never panics on failure.
pub fn spawn_detached(req: &Request) {
    let argv = req.argv();
    let program = PROGRAM.to_string();
    let _ = spawn_program(&program, &argv, &failure_flag());
}

fn failure_flag() -> Arc<AtomicBool> {
    static FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();
    Arc::clone(FLAG.get_or_init(|| Arc::new(AtomicBool::new(false))))
}

/// Spawn `program` with `args` and return immediately. A launch error is
/// logged once; the child is reaped by a helper thread so a non-zero exit is
/// also logged once without blocking.
fn spawn_program(program: &str, args: &[String], warned: &Arc<AtomicBool>) -> bool {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    match cmd.spawn() {
        Ok(child) => {
            let warned = Arc::clone(warned);
            thread::spawn(move || reap(child, &warned));
            true
        }
        Err(err) => {
            log_once(warned, &format!("cannot run {program}: {err}"));
            false
        }
    }
}

fn reap(mut child: Child, warned: &AtomicBool) {
    // Fine on the dedicated reaper thread; the worker never waits.
    if let Ok(status) = child.wait() {
        if !status.success() {
            log_once(warned, &format!("{PROGRAM} exited with {status}"));
        }
    }
}

fn log_once(warned: &AtomicBool, message: &str) {
    if !warned.swap(true, Ordering::Relaxed) {
        eprintln!("rabbiz-appearance: {message}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn req(light: bool, accent: &str) -> Request {
        Request {
            light,
            accent: accent.to_string(),
        }
    }

    #[test]
    fn request_argv_uses_palette_accent_and_light_flag() {
        // Copper light accent from de_design::tokens::LIGHT (#A65A2E).
        assert_eq!(
            Request::new(true, [0xA6, 0x5A, 0x2E, 0xFF]).argv(),
            vec!["--accent".to_string(), "#A65A2E".to_string(), "--light".to_string()]
        );
        // Blue dark (#60A5FA) and emerald dark (#4ADE80) from de-design.
        assert_eq!(
            Request::new(false, [0x60, 0xA5, 0xFA, 0xFF]).argv(),
            vec!["--accent".to_string(), "#60A5FA".to_string()]
        );
        assert_eq!(
            Request::new(false, [0x4A, 0xDE, 0x80, 0xFF]).argv(),
            vec!["--accent", "#4ADE80"]
        );
    }

    #[test]
    fn request_argv_is_uppercase_hex_and_ignores_alpha() {
        assert_eq!(
            Request::new(false, [0x12, 0x34, 0x56, 0xFF]).argv(),
            vec!["--accent".to_string(), "#123456".to_string()]
        );
        assert_eq!(
            Request::new(true, [0xAB, 0xCD, 0xEF, 0x00]).argv(),
            vec!["--accent".to_string(), "#ABCDEF".to_string(), "--light".to_string()]
        );
    }

    #[test]
    fn coalescer_skips_unchanged_changed_once_and_collapses_burst() {
        let mut c = Coalescer::default();
        let light = req(true, "#A65A2E");
        let dark = req(false, "#60A5FA");
        let other = req(false, "#4ADE80");

        // First request runs once.
        assert!(c.submit(light.clone()));
        assert_eq!(c.flush(), Some(light.clone()));
        // Same pair -> no run.
        assert!(!c.submit(light.clone()));
        assert_eq!(c.flush(), None);
        // Changed pair -> one run.
        assert!(c.submit(dark.clone()));
        assert_eq!(c.flush(), Some(dark.clone()));
        assert_eq!(c.flush(), None);
        // Burst of three (middle one equals the applied pair) -> one run with
        // the newest pair.
        assert!(c.submit(light.clone()));
        assert!(!c.submit(dark.clone()));
        assert!(c.submit(other.clone()));
        assert_eq!(c.flush(), Some(other.clone()));
        assert_eq!(c.flush(), None);
        // Burst that settles back on the applied pair -> no run.
        assert!(c.submit(light.clone()));
        assert!(!c.submit(other.clone()));
        assert_eq!(c.flush(), None);
    }

    #[test]
    fn startup_pair_schedules_at_most_one_run() {
        let runs = Arc::new(Mutex::new(Vec::<Request>::new()));
        let sink = Arc::clone(&runs);
        let appearance = Appearance::start(
            Duration::from_millis(20),
            Box::new(move |req| sink.lock().unwrap().push(req.clone())),
        );
        let startup = Request::new(false, [0xD0, 0x8A, 0x5A, 0xFF]);
        // Startup + an unchanged reload must collapse into one writer run.
        appearance.request(startup.clone());
        appearance.request(startup.clone());
        appearance.request(startup.clone());
        thread::sleep(Duration::from_millis(120));
        assert_eq!(runs.lock().unwrap().len(), 1);
        assert_eq!(runs.lock().unwrap()[0], startup);
        // A later change still runs, once.
        let changed = req(true, "#A65A2E");
        appearance.request(changed.clone());
        thread::sleep(Duration::from_millis(120));
        let seen = runs.lock().unwrap().clone();
        assert_eq!(seen, vec![startup, changed]);
    }

    #[test]
    fn spawn_failure_is_logged_once_and_non_fatal() {
        let warned = Arc::new(AtomicBool::new(false));
        assert!(!spawn_program(
            "/nonexistent/rabbiz-appearance-test",
            &["--accent".to_string(), "#60A5FA".to_string()],
            &warned,
        ));
        assert!(warned.load(Ordering::Relaxed));
        // A second failure is not logged again and still does not panic.
        assert!(!spawn_program(
            "/nonexistent/rabbiz-appearance-test",
            &[],
            &warned,
        ));
        assert!(warned.load(Ordering::Relaxed));
    }

    #[test]
    fn worker_survives_a_spawning_closure_error() {
        let runs = Arc::new(Mutex::new(Vec::<Request>::new()));
        let sink = Arc::clone(&runs);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let appearance = Appearance::start(
            Duration::from_millis(20),
            Box::new(move |req| {
                if calls.fetch_add(1, Ordering::Relaxed) == 0 {
                    // Simulate the first launch failing; the worker must live.
                    return;
                }
                sink.lock().unwrap().push(req.clone());
            }),
        );
        appearance.request(req(false, "#60A5FA"));
        thread::sleep(Duration::from_millis(90));
        appearance.request(req(true, "#A65A2E"));
        thread::sleep(Duration::from_millis(90));
        let seen = runs.lock().unwrap().clone();
        assert_eq!(seen, vec![req(true, "#A65A2E")]);
    }
}
