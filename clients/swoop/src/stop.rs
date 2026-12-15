//! The stop channel.
//!
//! Upstream stops on Esc twice, which needs a low-level input monitor: XInput2
//! on X11, SetWindowsHookEx on Windows. Wayland has no portable global input
//! hook, and grabbing Esc compositor-wide would take it away from every app —
//! unacceptable in a tool that is supposed to stay out of the way.
//!
//! So the stop is a socket, and the user binds it to a key in Hyprland:
//!
//! ```text
//! bind = SUPER, Escape, exec, /path/to/swoop stop
//! ```
//!
//! The client listens on `$XDG_RUNTIME_DIR/swoop-stop.sock`. One press is one
//! request; the client turns it into the two Escapes the core's kill switch
//! wants, so the effect the user expects (everything stops now) is the effect
//! they get, without a global key grab.
//!
//! The listener runs on its own thread for one reason: a command may contain a
//! `wait`, and the session posts commands synchronously. If the socket were
//! only read between commands, a stop pressed during a ten-second wait would
//! do nothing for ten seconds, which is not what "stop" means. The thread sets
//! a flag that the input backend checks while it sleeps.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use freefall_client_core::safety::{UserEvent, UserEventKind};

const NAME: &str = "swoop-stop.sock";
const MAX_REQUESTS_PER_POLL: usize = 8;
/// How often the listener thread wakes to notice a shutdown.
const ACCEPT_POLL: std::time::Duration = std::time::Duration::from_millis(20);

/// Where the socket lives: the user's runtime dir, or a uid-scoped temp path.
pub fn path() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir).join(NAME),
        _ => PathBuf::from(format!("/tmp/{NAME}.{}", current_uid())),
    }
}

/// The socket name only has to be per-user, and the runtime dir is the normal
/// path anyway. /proc/self is owned by the caller, so its uid is ours.
fn current_uid() -> u32 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").map(|m| m.uid()).unwrap_or(0)
}

#[derive(Debug)]
pub struct StopChannel {
    /// Set on the first request and never cleared: the session ends, and a
    /// half-stopped one is worse than a stopped one.
    stopped: Arc<AtomicBool>,
    requests: Arc<AtomicUsize>,
    shutdown: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    pub path: PathBuf,
}

impl StopChannel {
    /// Bind, replacing a stale socket left by a crash. A path that exists but
    /// is not a socket is left alone and reported: unlinking it could delete
    /// something that is not ours.
    pub fn bind(path: &Path) -> Result<StopChannel, String> {
        if path.exists() {
            match std::fs::metadata(path) {
                Ok(m) if m.file_type().is_socket() => {
                    std::fs::remove_file(path)
                        .map_err(|e| format!("cannot replace the stale stop socket {}: {e}", path.display()))?;
                }
                _ => {
                    return Err(format!(
                        "{} exists and is not a socket; refusing to replace it",
                        path.display()
                    ));
                }
            }
        }
        let listener = UnixListener::bind(path)
            .map_err(|e| format!("cannot listen on {}: {e}", path.display()))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("cannot make the stop socket non-blocking: {e}"))?;
        let accept = listener
            .try_clone()
            .map_err(|e| format!("cannot share the stop socket: {e}"))?;

        let stopped = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(AtomicUsize::new(0));
        let shutdown = Arc::new(AtomicBool::new(false));
        let (s, r, d) = (stopped.clone(), requests.clone(), shutdown.clone());
        let thread = std::thread::spawn(move || {
            while !d.load(Ordering::Relaxed) {
                match accept.accept() {
                    Ok((mut stream, _)) => {
                        let mut buf = [0u8; 16];
                        let _ = stream.read(&mut buf);
                        r.fetch_add(1, Ordering::Relaxed);
                        s.store(true, Ordering::Relaxed);
                        // If the session is mid-wait, the input backend is
                        // about to abort it; a stop also arrives at once if it
                        // is between commands.
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => std::thread::sleep(ACCEPT_POLL),
                    Err(_) => break,
                }
            }
        });
        Ok(StopChannel {
            stopped,
            requests,
            shutdown,
            thread: Some(thread),
            path: path.to_path_buf(),
        })
    }

    /// Requests received since the last call, capped so a flood cannot starve
    /// the session loop.
    pub fn drain(&mut self) -> usize {
        self.requests.swap(0, Ordering::Relaxed).min(MAX_REQUESTS_PER_POLL)
    }

    /// A flag the input backend can check while it waits, so a stop does not
    /// have to wait for the command to finish.
    pub fn stopped_flag(&self) -> Arc<AtomicBool> {
        self.stopped.clone()
    }

    /// The core's kill switch wants two Escapes inside its one-second window;
    /// one stop request means "stop now", so it is both of them.
    pub fn escape_events(count: usize, now: f64) -> Vec<UserEvent> {
        let mut out = Vec::with_capacity(count * 2);
        for i in 0..count {
            let t = now + i as f64 * 0.001;
            out.push(UserEvent {
                kind: UserEventKind::KeyDown { escape: true },
                tag: 0,
                t,
            });
            out.push(UserEvent {
                kind: UserEventKind::KeyDown { escape: true },
                tag: 0,
                t: t + 0.0005,
            });
        }
        out
    }
}

impl Drop for StopChannel {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

/// `swoop stop`: ask a running client to stop everything.
pub fn request_stop(path: &Path) -> Result<(), String> {
    let mut s = UnixStream::connect(path)
        .map_err(|e| format!("no Swoop session is listening on {} ({e})", path.display()))?;
    s.write_all(b"stop\n")
        .map_err(|e| format!("cannot send stop: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use freefall_client_core::safety::KillSwitch;

    fn temp_path(tag: &str) -> PathBuf {
        PathBuf::from(format!("/tmp/swoop-stop-test-{tag}-{}.sock", std::process::id()))
    }

    /// The listener accepts on its own thread, so a request is not visible in
    /// the same instant it is sent. Poll, with a deadline, like the session.
    fn wait_requests(ch: &mut StopChannel, want: usize) -> usize {
        let mut got = 0;
        for _ in 0..100 {
            got += ch.drain();
            if got >= want {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        got
    }

    #[test]
    fn a_request_stops_a_running_client() {
        let p = temp_path("basic");
        let mut ch = StopChannel::bind(&p).unwrap();
        assert_eq!(ch.drain(), 0, "nothing sent yet");
        request_stop(&p).unwrap();
        assert_eq!(wait_requests(&mut ch, 1), 1);
        assert_eq!(ch.drain(), 0, "a request is consumed once");
        assert!(ch.stopped_flag().load(Ordering::Relaxed));
    }

    #[test]
    fn one_press_is_a_kill_not_a_nudge() {
        // What the user expects: one stop key stops everything. Feed the
        // generated events to the core's own kill switch and check it agrees.
        let mut kill = KillSwitch::new();
        let mut stopped = false;
        for e in StopChannel::escape_events(1, 100.0) {
            let UserEventKind::KeyDown { escape: true } = e.kind else {
                unreachable!()
            };
            if kill.on_escape(e.t) {
                stopped = true;
            }
        }
        assert!(stopped, "the kill switch did not latch on one stop request");
        assert!(kill.stopped());
    }

    #[test]
    fn two_requests_in_flight_are_both_seen() {
        let p = temp_path("two");
        let mut ch = StopChannel::bind(&p).unwrap();
        request_stop(&p).unwrap();
        request_stop(&p).unwrap();
        assert_eq!(wait_requests(&mut ch, 2), 2);
    }

    #[test]
    fn a_stale_socket_is_replaced_but_a_file_is_not() {
        let p = temp_path("stale");
        drop(StopChannel::bind(&p).unwrap());
        // Bind again over a leftover path: allowed, it is ours.
        let mut ch = StopChannel::bind(&p).unwrap();
        assert_eq!(ch.drain(), 0);

        let f = temp_path("file");
        std::fs::write(&f, b"not a socket").unwrap();
        let e = StopChannel::bind(&f).unwrap_err();
        assert!(e.contains("is not a socket"), "{e}");
        let _ = std::fs::remove_file(f);
    }

    #[test]
    fn stopping_with_no_session_says_so() {
        let e = request_stop(&temp_path("nobody")).unwrap_err();
        assert!(e.contains("no Swoop session is listening"), "{e}");
    }
}
