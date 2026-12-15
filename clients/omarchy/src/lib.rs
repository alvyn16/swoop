//! Freefall client for Omarchy: Arch + Hyprland, Wayland only.
//!
//! The session, protocol, safety and privacy rules come from
//! `freefall-client-core`, unchanged. This crate adds the Omarchy backends:
//!
//! - [`hypr`] / [`capture`]: monitors and windows from `hyprctl -j`, frames
//!   from `grim` through wlr-screencopy. No portal, so no screen-share prompt
//!   on every run.
//! - [`input`]: `wtype` and `hyprctl dispatch` (slice 3; refuses for now).
//! - [`ax`]: AT-SPI (slice 3; refuses for now).
//!
//! Slice 1 runs dry: the brain plans, we send real frames, nothing on this
//! machine is clicked or typed.

pub mod ax;
pub mod capture;
pub mod hypr;
pub mod input;
pub mod pixels;
pub mod proc_probe;

use freefall_client_core::backend::Backends;
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::runner::{Args, parse_args, run_with, RunHooks};
use freefall_client_core::session::UserMonitor;

pub const CLIENT_NAME: &str = "freefall-omarchy/0.1";

/// Shown before the first frame: what is shared, with whom, and how to stop.
pub fn disclosure(a: &Args) -> String {
    let what = match &a.private {
        Some(name) => format!("only the windows of {name}"),
        None => "your whole screen".into(),
    };
    format!(
        "Freefall is sharing {what} with the brain at {} until this run ends. \
         This build plans only: it clicks and types nothing.",
        a.brain
    )
}

/// The backends this client can offer today.
pub fn backends() -> Result<Backends, String> {
    Ok(Backends {
        capture: Box::new(capture::HyprlandCapture::new()?),
        ax: Box::new(ax::NoAccessibility),
        input: Box::new(input::HyprlandInput),
        probe: Box::new(proc_probe::ProcProbe),
    })
}

/// `--private NAME`: the one on-screen window whose class or process name
/// matches. Two matches are refused (pick a class only you run), like upstream.
pub fn resolve_target(name: &str) -> Result<TargetBinding, String> {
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
            hits.push((w.pid, w.class.clone()));
        }
    }
    match hits.len() {
        1 => {
            let (pid, _) = hits.remove(0);
            Ok(TargetBinding {
                pid,
                start_time: freefall_client_core::privacy::ProcessProbe::start_time(&probe, pid)
                    .ok_or_else(|| format!("process {pid} is already gone"))?,
            })
        }
        0 => Err(format!("no on-screen window matches {name:?}")),
        _ => Err(format!(
            "{name:?} matches {} windows ({}); be more specific",
            hits.len(),
            hits.iter().map(|(_, c)| c.as_str()).collect::<Vec<_>>().join(", ")
        )),
    }
}

pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a = match parse_args(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    eprintln!("{}", disclosure(&a));
    let target = match &a.private {
        Some(name) => match resolve_target(name) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        },
        None => freefall_client_core::runner::FAKE_TARGET,
    };
    let backends = match backends() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    // No user-input monitor yet: without one the core refuses acting modes,
    // which is exactly right for a build that cannot act.
    let hooks = RunHooks {
        target,
        user_events: Box::new(Vec::new) as UserMonitor,
    };
    match run_with(CLIENT_NAME, &a, backends, hooks) {
        Ok(lines) => {
            for l in lines {
                println!("{l}");
            }
            0
        }
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}
