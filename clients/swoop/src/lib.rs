//! Swoop: the Freefall client for Omarchy (Arch + Hyprland, Wayland).
//!
//! The session, protocol, safety and privacy rules come from
//! `freefall-client-core`, unchanged. This crate adds the Omarchy backends:
//!
//! - [`hypr`] / [`capture`]: monitors and windows from `hyprctl -j`, frames
//!   from `grim` through wlr-screencopy. No portal, so no screen-share prompt
//!   on every run.
//! - [`keys`] / [`lua`] / [`input`]: shortcuts *and* text through
//!   `hl.dsp.send_shortcut`, targeted at a window, no focus change. `wtype` is
//!   not used: it silently drops uppercase, digits and symbols on this build.
//! - [`stop`]: a stop socket bound to a Hyprland key, standing in for the
//!   Esc-twice monitor that Wayland cannot provide.
//! - [`overlay`]: the layer-shell companion surface (slice 4): visible,
//!   theme-coloured, never focused, stops cleanly.
//! - [`ax`]: AT-SPI over D-Bus, the bound app's elements only, acting without
//!   the pointer. Wayland clients cannot report screen coordinates, so
//!   toplevels are matched to Hyprland windows and their extents translated.
//!
//! Dry-run is the default and posts nothing. Acting needs `--private NAME`
//! (background mode acts in one app) and a bound stop socket.

pub mod ax;
pub mod capture;
pub mod hypr;
pub mod input;
pub mod keys;
pub mod lua;
pub mod overlay;
pub mod voice;
pub mod pixels;
pub mod proc_probe;
pub mod stop;

use std::sync::atomic::AtomicBool;
use std::time::{SystemTime, UNIX_EPOCH};

use freefall_client_core::backend::Backends;
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::runner::{Args, FAKE_TARGET, RunHooks, parse_args, run_with_output};
use freefall_client_core::session::UserMonitor;

use stop::StopChannel;

/// `client` in session.create.
///
/// The base has to stay `freefall-linux`: core's `platform_of` reads the part
/// before the slash to declare `platform: "linux"`, and the brain plans `ctrl`
/// shortcuts from it. A name core does not recognise leaves platform unset,
/// and the brain then assumes its own OS, which is macOS: every `press cmd+t`
/// it plans would be a no-op here. The fork names itself in the version part.
pub const CLIENT_NAME: &str = "freefall-linux/swoop-0.2";

/// An app instance the session is bound to: the core's binding plus the
/// Hyprland selector (`class:NAME`, or `pid:N` for an app with no class)
/// the input backend addresses.
pub struct BoundTarget {
    pub binding: TargetBinding,
    pub selector: String,
}

/// Shown before the first frame: what is shared, with whom, and how to stop.
pub fn disclosure(a: &Args) -> String {
    let what = match &a.private {
        Some(name) => format!("only the windows of {name}"),
        None => "your whole screen".into(),
    };
    let does = if a.mode.posts_nothing() {
        "This build plans only: it clicks and types nothing.".to_string()
    } else {
        format!(
            "It acts in {} only: keys through Hyprland's own injection, elements through AT-SPI. Stop it with `swoop stop`.",
            a.private.as_deref().unwrap_or("the target app")
        )
    };
    format!(
        "Swoop is sharing {what} with the brain at {}. {does}",
        a.brain
    )
}

pub fn backends(
    selector: Option<String>,
    target: Option<TargetBinding>,
    stop: Option<std::sync::Arc<AtomicBool>>,
) -> Result<Backends, String> {
    Ok(Backends {
        capture: Box::new(capture::HyprlandCapture::new(target)?),
        ax: Box::new(ax::OmarchyAx::new()),
        input: Box::new(input::HyprlandInput { selector, stop, pointer: None }),
        probe: Box::new(proc_probe::ProcProbe),
    })
}

/// `--private NAME`: the one on-screen window whose class or process name
/// matches. Two matches are refused (pick a class only you run), like upstream.
/// A window with no class (some apps report none) matches by process name and
/// is addressed by `pid:`, which Hyprland's injection accepts like `class:`.
pub fn resolve_target(name: &str) -> Result<BoundTarget, String> {
    let probe = proc_probe::ProcProbe;
    let wanted = name.to_ascii_lowercase();
    let mut hits: Vec<(u32, String)> = Vec::new();
    for w in hypr::windows().unwrap_or_default() {
        if w.pid == 0 || !w.on_screen() {
            continue;
        }
        let mut names = vec![w.class.to_ascii_lowercase()];
        names.extend(proc_probe::names(w.pid).into_iter().map(|n| n.to_ascii_lowercase()));
        if names.iter().any(|n| n.contains(&wanted)) && !hits.iter().any(|(p, _)| *p == w.pid) {
            let selector = if w.class.is_empty() {
                format!("pid:{}", w.pid)
            } else {
                format!("class:{}", w.class)
            };
            hits.push((w.pid, selector));
        }
    }
    match hits.len() {
        1 => {
            let (pid, selector) = hits.remove(0);
            let binding = TargetBinding {
                pid,
                start_time: freefall_client_core::privacy::ProcessProbe::start_time(&probe, pid)
                    .ok_or_else(|| format!("process {pid} is already gone"))?,
            };
            Ok(BoundTarget { binding, selector })
        }
        0 => Err(format!("no on-screen window matches {name:?}")),
        _ => Err(format!(
            "{name:?} matches {} windows ({}); be more specific",
            hits.len(),
            hits.iter().map(|(_, c)| c.as_str()).collect::<Vec<_>>().join(", ")
        )),
    }
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// The companion overlay for one acting session: spawned just before the
/// task runs, stopped when it ends. Cosmetic only — a spawn failure warns
/// and the session continues (the stop socket is the safety path, never
/// the indicator). The child's `--hold-ms` bound (session seconds plus a
/// grace) caps how long an orphaned companion can outlive a killed client.
struct OverlayGuard {
    child: Option<std::process::Child>,
}

impl OverlayGuard {
    fn start(seconds: u64) -> OverlayGuard {
        if std::env::var_os("SWOOP_NO_OVERLAY").is_some_and(|v| !v.is_empty()) {
            return OverlayGuard { child: None };
        }
        let exe = std::env::current_exe().unwrap_or_else(|_| "swoop".into());
        let hold_ms = seconds.saturating_mul(1000).saturating_add(5000).to_string();
        let g = Self::spawn_prog(exe, &["overlay", "--hold-ms", &hold_ms]);
        if let Some(child) = &g.child {
            eprintln!("overlay: companion {} (pid {})", overlay::NAMESPACE, child.id());
        }
        g
    }

    fn spawn_prog(program: std::path::PathBuf, args: &[&str]) -> OverlayGuard {
        match std::process::Command::new(&program).args(args).spawn() {
            Ok(child) => OverlayGuard { child: Some(child) },
            Err(e) => {
                // `program` is our own exe in production; in tests it is the
                // stand-in. Either way: warn, never block the session on it.
                eprintln!("swoop: overlay companion unavailable ({e}); continuing without it");
                OverlayGuard { child: None }
            }
        }
    }
}

impl Drop for OverlayGuard {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        // SIGTERM first: the overlay destroys its surface and exits 0.
        overlay::terminate(child.id());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return;
                }
            }
        }
    }
}

/// Remove `--summon-popover` (a swoop-level flag core's parser does not
/// know) from the argument list. Returns whether it was present.
fn take_flag(args: &mut Vec<String>, flag: &str) -> bool {
    let before = args.len();
    args.retain(|a| a != flag);
    args.len() != before
}

/// What a popover child confirmed on its stdout: the mode, the typed task
/// (when non-empty), and the window address focused at summon time.
fn parse_popover_choice(
    stdout: &str,
) -> Option<(freefall_client_core::protocol::Mode, Option<String>, Option<String>)> {
    use freefall_client_core::protocol::Mode;
    let (mut mode, mut task, mut window) = (None, None, None);
    for line in stdout.lines() {
        if let Some(m) = line.strip_prefix("popover: selected ") {
            mode = Mode::parse(m.trim());
        } else if let Some(t) = line.strip_prefix("popover: task ") {
            task = Some(t.to_string());
        } else if let Some(w) = line.strip_prefix("popover: window ") {
            window = Some(w.trim().to_string());
        }
    }
    mode.map(|m| (m, task.filter(|t| !t.is_empty()), window))
}

/// Bind the window that was focused when the popover was summoned (the
/// keybind flow, where no `--private` was given). Returns the binding and
/// the name `--private` would have carried (its class, or the pid selector
/// for a classless window) so the session scope stays Private.
fn resolve_at(address: &str) -> Result<(BoundTarget, String), String> {
    let probe = proc_probe::ProcProbe;
    let w = hypr::windows()
        .unwrap_or_default()
        .into_iter()
        .find(|w| w.address == address)
        .ok_or_else(|| format!("the window chosen at the popover ({address}) is gone"))?;
    if w.pid == 0 {
        return Err("the window chosen at the popover has no process".into());
    }
    let selector = if w.class.is_empty() {
        format!("pid:{}", w.pid)
    } else {
        format!("class:{}", w.class)
    };
    let binding = TargetBinding {
        pid: w.pid,
        start_time: freefall_client_core::privacy::ProcessProbe::start_time(&probe, w.pid)
            .ok_or("that process is already gone")?,
    };
    let name = if w.class.is_empty() {
        selector.clone()
    } else {
        w.class.clone()
    };
    Ok((BoundTarget { binding, selector }, name))
}

/// Summon the popover before a session starts and return the mode it
/// confirmed. The popover holds the keyboard only because the user asked
/// for it with `--summon-popover`; it gives focus back on the way out, and
/// dismissal here cancels the launch instead of starting anything.
fn choose_mode_with_popover() -> Result<(freefall_client_core::protocol::Mode, Option<String>, Option<String>), String> {
    let exe = std::env::current_exe().unwrap_or_else(|_| "swoop".into());
    let output = std::process::Command::new(&exe)
        .args(["popover", "--hold-ms", "120000"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|child| child.wait_with_output())
        .map_err(|e| format!("cannot run the popover ({e}); pass a mode with --mode instead"))?;
    if !output.status.success() {
        return Err(format!(
            "the popover exited with {} before a mode was chosen; pass a mode with --mode instead",
            output.status
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_popover_choice(&text).ok_or_else(|| {
        "popover dismissed; session not started (choose a mode, or pass --mode)".to_string()
    })
}

/// True when the arguments ask for drive mode (`--mode drive`).
fn drive_requested(args: &[String]) -> bool {
    args.windows(2).any(|w| w[0] == "--mode" && w[1] == "drive")
}

/// The terminal confirm for drive mode: the user must type DRIVE (the env
/// var or an explicit --drive-consent flag also count, handled by the
/// caller). Returns false on anything else, including EOF.
fn drive_confirmed_by_typing(answer: &str) -> bool {
    answer.trim() == "DRIVE"
}

pub fn main() -> i32 {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // `--summon-popover` is consumed below, before the session starts; pull
    // it out so core's flag parser never sees it.
    let summon_popover = take_flag(&mut args, "--summon-popover");
    // `swoop stop` is the key binding's half of the stop channel.
    if args.first().map(String::as_str) == Some("stop") {
        return match stop::request_stop(&stop::path()) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    // `swoop overlay [--color HEX] [--hold-ms N]`: the companion surface.
    // Runs until the hold expires or SIGTERM/SIGINT; takes no focus.
    if args.first().map(String::as_str) == Some("overlay") {
        return overlay::main_overlay(&args[1..]);
    }
    // `swoop globals [SUBSTR]`: compositor globals (drive-mode prerequisite
    // probe: is a virtual pointer even offered here?).
    if args.first().map(String::as_str) == Some("globals") {
        return overlay::main_globals(&args[1..]);
    }
    // `swoop popover [--hold-ms N]`: mode switcher; takes the keyboard while
    // summoned, gives focus back on dismiss.
    if args.first().map(String::as_str) == Some("popover") {
        return overlay::main_popover(&args[1..]);
    }
    // `swoop voice [--brain URL] [--wav FILE | --seconds N]`: dictate one
    // phrase; the brain transcribes and plans it (dry-run: nothing posted).
    if args.first().map(String::as_str) == Some("voice") {
        return voice::main_voice(&args[1..]);
    }
    // Push-to-talk halves: voice-start (key press) / voice-stop (release).
    if args.first().map(String::as_str) == Some("voice-start") {
        return voice::main_voice_start(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("voice-stop") {
        return voice::main_voice_stop(&args[1..]);
    }
    // `swoop type CLASS TEXT`: type into a window without focusing it. This is
    // the text half of the input path on its own, which is how
    // scripts/verify-input.sh checks it against a real window.
    if args.first().map(String::as_str) == Some("type") {
        return match args.as_slice() {
            [_, class, text, ..] => {
                let input = input::HyprlandInput {
                    selector: Some(input::HyprlandInput::selector_for(class)),
                    stop: None,
                    pointer: None,
                };
                match input.type_text(text) {
                    Ok(()) => 0,
                    Err(e) => {
                        eprintln!("{e}");
                        1
                    }
                }
            }
            _ => {
                eprintln!("usage: swoop type CLASS TEXT");
                2
            }
        };
    }
    // `swoop ax CLASS`: the app's accessibility elements, as the brain sees
    // them. Read-only, so no stop socket is needed; scripts/verify-ax.sh uses
    // it to check that elements are placed where the windows are.
    if args.first().map(String::as_str) == Some("ax") {
        return match args.as_slice() {
            [_, class, ..] => match resolve_target(class) {
                Ok(t) => ax::dump(t.binding),
                Err(e) => {
                    eprintln!("{e}");
                    2
                }
            },
            _ => {
                eprintln!("usage: swoop ax CLASS");
                2
            }
        };
    }
    // Drive consent: typing DRIVE here (or SWOOP_DRIVE_CONSENT=1, or an
    // explicit --drive-consent) is what lifts core's refusal. Without it
    // nothing is started — no socket, no connection.
    if drive_requested(&args) && !args.iter().any(|a| a == "--drive-consent") {
        let env_ok = std::env::var("SWOOP_DRIVE_CONSENT").is_ok_and(|v| v == "1");
        if env_ok {
            args.push("--drive-consent".into());
        } else {
            use std::io::Write as _;
            let mut stderr = std::io::stderr();
            let _ = write!(
                stderr,
                "swoop: DRIVE mode moves your real cursor and clicks where the brain says.\n\
                 The stop socket still ends the session (bind SUPER+Escape to `swoop stop`).\n\
                 Type DRIVE to consent: "
            );
            let _ = stderr.flush();
            let mut answer = String::new();
            let _ = std::io::stdin().read_line(&mut answer);
            if drive_confirmed_by_typing(&answer) {
                args.push("--drive-consent".into());
            } else {
                eprintln!("drive mode not consented; nothing started");
                return 2;
            }
        }
    }
    let mut a = match parse_args(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let mut bound = match &a.private {
        Some(name) => match resolve_target(name) {
            Ok(t) => Some(t),
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        },
        None => None,
    };
    // Optional mode choice at launch: the popover (which holds the keyboard
    // only because --summon-popover asked it to) picks the session mode
    // before anything connects. Dismissal cancels the launch outright.
    if summon_popover && !a.fake {
        if std::env::var_os("SWOOP_NO_POPOVER").is_some_and(|v| !v.is_empty()) {
            eprintln!("swoop: SWOOP_NO_POPOVER is set; using --mode {}", a.mode.as_str());
        } else {
            match choose_mode_with_popover() {
                Ok((mode, task, window_addr)) => {
                    eprintln!("popover: session mode {}", mode.as_str());
                    a.mode = mode;
                    // The typed task fills --text when none was given; an
                    // explicit --text always wins over the popover field.
                    match (a.text.is_none(), task) {
                        (true, Some(t)) => {
                            eprintln!("popover: task adopted: {t}");
                            a.text = Some(t);
                        }
                        (false, Some(_)) => {
                            eprintln!("popover: task ignored (--text was given)");
                        }
                        _ => {}
                    }
                    // No --private: act in the window focused at summon time.
                    if bound.is_none() {
                        if let Some(addr) = window_addr {
                            match resolve_at(&addr) {
                                Ok((b, name)) => {
                                    bound = Some(b);
                                    // The runner derives its Private scope
                                    // (and the brain its target app) from
                                    // --private; without this the session
                                    // would run full-screen.
                                    a.private = Some(name);
                                }
                                Err(e) => {
                                    eprintln!("{e}");
                                    return 2;
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    eprintln!("{e}");
                    return 2;
                }
            }
        }
    }
    // Background mode acts in one app, so it needs one: core refuses
    // `no_target_app` anyway, but saying why here is friendlier than a
    // command that comes back refused.
    if !a.mode.posts_nothing() && bound.is_none() {
        eprintln!(
            "{} needs a target app on Omarchy: pass --private NAME (a window class or process name, e.g. --private zen)",
            a.mode.as_str()
        );
        return 2;
    }
    // Acting without a way to stop is not allowed. The socket is the stop.
    let mut stop_channel = None;
    let mut stop_flag = None;
    if !a.mode.posts_nothing() {
        let path = stop::path();
        match StopChannel::bind(&path) {
            Ok(c) => {
                // The input backend checks this while it waits, so a stop does
                // not have to wait for the current command to finish.
                stop_flag = Some(c.stopped_flag());
                stop_channel = Some(c);
            }
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        }
        let exe = std::env::current_exe()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "swoop".into());
        eprintln!(
            "stop key: bind = SUPER, Escape, exec, {exe} stop   (then reload Hyprland)"
        );
    }
    eprintln!("{}", disclosure(&a));

    let backends = match backends(
        bound.as_ref().map(|b| b.selector.clone()),
        bound.as_ref().map(|b| b.binding),
        stop_flag,
    ) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let monitor: UserMonitor = match stop_channel {
        Some(mut channel) => Box::new(move || {
            let n = channel.drain();
            if n == 0 {
                Vec::new()
            } else {
                StopChannel::escape_events(n, now())
            }
        }),
        None => Box::new(Vec::new),
    };
    let hooks = RunHooks {
        target: bound.as_ref().map(|b| b.binding).unwrap_or(FAKE_TARGET),
        user_events: monitor,
    };
    // The companion shows for the life of an acting task (not a connection
    // check, not dry-run): spawned here, dropped when the run returns —
    // including after `swoop stop` ends it.
    let _overlay = if !a.mode.posts_nothing() && a.text.is_some() {
        OverlayGuard::start(a.seconds)
    } else {
        OverlayGuard { child: None }
    };
    // Stream lines as they happen: a task that fails half way still shows
    // which command failed and why, instead of buffering until the end.
    match run_with_output(CLIENT_NAME, &a, backends, hooks, |line| println!("{line}")) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// If this fails, the brain plans macOS shortcuts: `press cmd+t` does
    /// nothing on Hyprland, and the failure looks like the model being stupid.
    #[test]
    fn the_client_name_declares_linux() {
        assert_eq!(freefall_client_core::protocol::platform_of(CLIENT_NAME), Some("linux"));
    }

    #[test]
    fn a_spawned_companion_is_stopped_on_drop() {
        // Mechanics only: `sleep` stands in for the overlay child (same
        // spawn/SIGTERM/reap path, no compositor required).
        let started = std::time::Instant::now();
        {
            let _g = OverlayGuard::spawn_prog("/usr/bin/sleep".into(), &["30"]);
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(3),
            "drop took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_companion_that_already_exited_drops_quietly() {
        let _g = OverlayGuard::spawn_prog("/usr/bin/true".into(), &[]);
        // Reaching here without hanging means drop handled the exited child.
    }

    #[test]
    fn a_missing_companion_program_only_warns() {
        let g = OverlayGuard::spawn_prog("/nonexistent/swoop-companion".into(), &[]);
        assert!(g.child.is_none());
    }

    #[test]
    fn a_popovers_choice_parses_to_a_mode() {
        use freefall_client_core::protocol::Mode;
        assert_eq!(
            parse_popover_choice("popover: selected background\n"),
            Some((Mode::Background, None, None))
        );
        assert_eq!(
            parse_popover_choice(
                "noise\npopover: selected guide\npopover: task fix the window\npopover: window 0x1234\n"
            ),
            Some((
                Mode::Guide,
                Some("fix the window".into()),
                Some("0x1234".into())
            ))
        );
        assert_eq!(parse_popover_choice(""), None, "dismissal prints no choice");
        assert_eq!(parse_popover_choice("popover: selected banana\n"), None);
    }

    #[test]
    fn the_summon_flag_is_taken_out_of_the_args() {
        let mut args = vec!["--brain".to_string(), "ws://x".into(), "--summon-popover".into()];
        assert!(take_flag(&mut args, "--summon-popover"));
        assert_eq!(args, vec!["--brain".to_string(), "ws://x".to_string()]);
        assert!(!take_flag(&mut args, "--summon-popover"));
    }

    #[test]
    fn drive_consent_needs_the_exact_word_or_env() {
        assert!(drive_requested(&["--mode".into(), "drive".into()]));
        assert!(!drive_requested(&["--mode".into(), "background".into()]));
        assert!(!drive_requested(&["--mode".into()]));
        assert!(drive_confirmed_by_typing("DRIVE\n"));
        assert!(!drive_confirmed_by_typing("drive\n"));
        assert!(!drive_confirmed_by_typing(""));
        assert!(!drive_confirmed_by_typing("DRIVE please\n"));
    }

    #[test]
    fn dry_run_does_not_post_input() {
        assert!(freefall_client_core::protocol::Mode::DryRun.posts_nothing());
    }
}
