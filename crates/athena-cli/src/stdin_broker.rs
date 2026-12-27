use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::thread::JoinHandle;

use tokio::sync::{Mutex, mpsc};

/// Scoped poll-based stdin coordinator active **strictly during an agent turn**.
///
/// While idle at `athena>`, this broker is NOT running so `rustyline` has 100%
/// exclusive control of terminal modes and fd 0. During an active turn on Unix,
/// it uses `rustix::event::poll` (50ms timeout) so it ONLY calls `stdin.read_line()`
/// when `POLLIN` is ready AND no HITL prompt / `$EDITOR` holds `exclusive_depth`.
#[derive(Clone)]
pub struct StdinBroker {
    inner: Arc<StdinBrokerInner>,
}

struct BrokerState {
    exclusive_depth: usize,
    reading_bg: bool,
}

struct StdinBrokerInner {
    exclusive_mutex: Mutex<()>,
    state: StdMutex<BrokerState>,
    stop_flag: AtomicBool,
    bg_rx: Mutex<mpsc::UnboundedReceiver<String>>,
    bg_tx: mpsc::UnboundedSender<String>,
    thread: StdMutex<Option<JoinHandle<()>>>,
}

/// RAII guard keeping `exclusive_depth > 0` while a HITL prompt or `$EDITOR` owns stdin.
pub struct ExclusiveGuard<'a> {
    _lock: tokio::sync::MutexGuard<'a, ()>,
    state: &'a StdMutex<BrokerState>,
}

impl Drop for ExclusiveGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut st) = self.state.lock() {
            st.exclusive_depth = st.exclusive_depth.saturating_sub(1);
        }
    }
}

impl StdinBroker {
    /// Starts the scoped poll-based background stdin reader for a single active turn.
    pub fn start_for_turn() -> Self {
        let (bg_tx, bg_rx) = mpsc::unbounded_channel::<String>();
        let inner = Arc::new(StdinBrokerInner {
            exclusive_mutex: Mutex::new(()),
            state: StdMutex::new(BrokerState {
                exclusive_depth: 0,
                reading_bg: false,
            }),
            stop_flag: AtomicBool::new(false),
            bg_rx: Mutex::new(bg_rx),
            bg_tx,
            thread: StdMutex::new(None),
        });

        #[cfg(unix)]
        {
            let thread_inner = Arc::clone(&inner);
            let handle = std::thread::Builder::new()
                .name("athena-turn-stdin".to_string())
                .spawn(move || poll_stdin_loop(thread_inner))
                .expect("spawn active-turn stdin thread");
            if let Ok(mut slot) = inner.thread.lock() {
                *slot = Some(handle);
            }
        }

        Self { inner }
    }

    /// Cleanly stops and joins the active-turn stdin thread before returning to `rustyline`.
    pub async fn stop(&self) {
        self.inner.stop_flag.store(true, Ordering::SeqCst);
        let handle = self.inner.thread.lock().ok().and_then(|mut s| s.take());
        if let Some(h) = handle {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = h.join();
            })
            .await;
        }
    }

    /// Priority stdin read for `CliInteractionHandler` during an active turn.
    /// Waits for any in-flight poll tick to park so reads never race.
    pub async fn read_line(&self, prompt: &str) -> io::Result<Option<String>> {
        let _guard = self.hold_exclusive().await;
        let p = prompt.to_string();
        tokio::task::spawn_blocking(move || {
            if !p.is_empty() {
                print!("{p}");
                io::stdout().flush()?;
            }
            let mut buf = String::new();
            let n = io::stdin().read_line(&mut buf)?;
            if n == 0 { Ok(None) } else { Ok(Some(buf)) }
        })
        .await
        .map_err(|e| io::Error::other(format!("stdin task failed: {e}")))?
    }

    /// Reads the next background steering / `/btw` line submitted mid-turn.
    pub async fn read_background_line(&self) -> Option<String> {
        let mut rx = self.inner.bg_rx.lock().await;
        rx.recv().await
    }

    /// Acquires exclusive stdin ownership for a HITL prompt or `$EDITOR`,
    /// waiting briefly if a background `read_line` just started.
    pub async fn hold_exclusive(&self) -> ExclusiveGuard<'_> {
        let lock = self.inner.exclusive_mutex.lock().await;
        if let Ok(mut st) = self.inner.state.lock() {
            st.exclusive_depth += 1;
        }
        // Wait for any in-progress background read_line to finish before proceeding.
        loop {
            let busy = self
                .inner
                .state
                .lock()
                .map(|st| st.reading_bg)
                .unwrap_or(false);
            if !busy {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        ExclusiveGuard {
            _lock: lock,
            state: &self.inner.state,
        }
    }
}

#[cfg(unix)]
fn poll_stdin_loop(inner: Arc<StdinBrokerInner>) {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use std::os::fd::AsFd;

    let stdin = io::stdin();
    let timeout = Timespec {
        tv_sec: 0,
        tv_nsec: 50_000_000, // 50ms
    };

    while !inner.stop_flag.load(Ordering::SeqCst) {
        let exclusive = inner
            .state
            .lock()
            .map(|st| st.exclusive_depth > 0)
            .unwrap_or(true);
        if exclusive {
            std::thread::sleep(std::time::Duration::from_millis(25));
            continue;
        }

        let stdin_fd = stdin.as_fd();
        let mut fds = [PollFd::new(&stdin_fd, PollFlags::IN)];
        let ready = poll(&mut fds, Some(&timeout)).unwrap_or(0);
        if ready == 0 || inner.stop_flag.load(Ordering::SeqCst) {
            continue;
        }
        if !fds[0].revents().contains(PollFlags::IN) {
            continue;
        }

        // Re-check exclusive flag right before reading.
        {
            let Ok(mut st) = inner.state.lock() else {
                break;
            };
            if st.exclusive_depth > 0 {
                continue;
            }
            st.reading_bg = true;
        }

        let mut buf = String::new();
        let read_res = stdin.read_line(&mut buf);

        if let Ok(mut st) = inner.state.lock() {
            st.reading_bg = false;
        }

        match read_res {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let _ = inner.bg_tx.send(buf);
            }
        }
    }
}
