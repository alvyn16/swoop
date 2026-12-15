//! The Hyprland seam: monitors and windows from `hyprctl -j`, frames from
//! `grim`. Both ship with Omarchy, and neither asks for a screen-share
//! permission per run: grim reads wlr-screencopy, which Hyprland implements.
//!
//! One frame: ~25 ms at 1920x1080 on an integrated GPU, in logical pixels.
//! A logical pixel is a screen point, so frames need no scale mapping.

use serde::Deserialize;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Monitor {
    /// Hyprland's own monitor id (0-based, stable within a session).
    pub id: i64,
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub scale: f64,
    #[serde(default)]
    pub focused: bool,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Window {
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub pid: u32,
    #[serde(default)]
    pub class: String,
    #[serde(default)]
    pub title: String,
    pub at: [f64; 2],
    pub size: [f64; 2],
    #[serde(default)]
    pub mapped: bool,
    #[serde(default)]
    pub hidden: bool,
    /// An X11 client knows its own screen position; a Wayland one does not.
    /// AT-SPI extents are global for XWayland and window-local otherwise.
    #[serde(default)]
    pub xwayland: bool,
    /// Hyprland's stable toplevel identifier, which `grim -T` captures. Unlike
    /// the address it survives the window being re-created.
    #[serde(default, rename = "stableId")]
    pub stable_id: String,
}

impl Monitor {
    /// Hyprland reports the physical size and the output scale; windows and
    /// the compositor's own layout use points, so this is what frames of the
    /// whole monitor must be measured in.
    pub fn scale(&self) -> f64 {
        if self.scale > 0.0 { self.scale } else { 1.0 }
    }

    pub fn logical_width(&self) -> f64 {
        self.width / self.scale()
    }

    pub fn logical_height(&self) -> f64 {
        self.height / self.scale()
    }
}

impl Window {
    /// A window the user could be looking at: mapped, not on a hidden workspace.
    pub fn on_screen(&self) -> bool {
        self.mapped && !self.hidden
    }

    pub fn rect(&self) -> [f64; 4] {
        [self.at[0], self.at[1], self.size[0], self.size[1]]
    }
}

fn hyprctl(args: &[&str]) -> Result<String, String> {
    let out = Command::new("hyprctl")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| {
            format!(
                "cannot run hyprctl ({e}): the Omarchy client needs a running Hyprland session on PATH"
            )
        })?;
    if !out.status.success() {
        return Err(format!(
            "hyprctl {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn monitors() -> Result<Vec<Monitor>, String> {
    let json = hyprctl(&["-j", "monitors"])?;
    let list: Vec<Monitor> = serde_json::from_str(&json)
        .map_err(|e| format!("unexpected `hyprctl -j monitors` output: {e}"))?;
    if list.is_empty() {
        return Err("Hyprland reports no monitors".into());
    }
    Ok(list)
}

pub fn windows() -> Result<Vec<Window>, String> {
    let json = hyprctl(&["-j", "clients"])?;
    serde_json::from_str(&json).map_err(|e| format!("unexpected `hyprctl -j clients` output: {e}"))
}

pub fn active_window() -> Result<Option<Window>, String> {
    let json = hyprctl(&["-j", "activewindow"])?;
    if json.trim().is_empty() || json.trim() == "{}" {
        return Ok(None);
    }
    serde_json::from_str(&json)
        .map(Some)
        .map_err(|e| format!("unexpected `hyprctl -j activewindow` output: {e}"))
}

/// One window as a binary PPM. This is the only capture that cannot include
/// anything but the window's own pixels, which is exactly what Private mode
/// promises.
pub fn grab_toplevel(identifier: &str) -> Result<crate::pixels::Canvas, String> {
    let out = Command::new("grim")
        .args(["-T", identifier, "-t", "ppm", "-"])
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("cannot run grim ({e}): install grim (Omarchy ships it)"))?;
    if !out.status.success() {
        return Err(format!(
            "grim could not capture window {identifier}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    crate::pixels::parse_ppm(&out.stdout)
}

/// One monitor as a binary PPM, straight into memory (no temp file).
pub fn grab_ppm(output: &str) -> Result<crate::pixels::Canvas, String> {
    let out = Command::new("grim")
        .args(["-o", output, "-s", "1", "-t", "ppm", "-"])
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("cannot run grim ({e}): install grim (Omarchy ships it)"))?;
    if !out.status.success() {
        return Err(format!(
            "grim could not capture {output}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    crate::pixels::parse_ppm(&out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_shape_hyprctl_reports() {
        // Trimmed from a real `hyprctl -j monitors` / `-j clients` reply.
        let m: Vec<Monitor> = serde_json::from_str(
            r#"[{"id":0,"name":"eDP-1","x":0,"y":0,"width":1920,"height":1080,"scale":1.25,"focused":true}]"#,
        )
        .unwrap();
        assert_eq!(m[0].name, "eDP-1");
        assert_eq!((m[0].width, m[0].height), (1920.0, 1080.0));

        let w: Vec<Window> = serde_json::from_str(
            r#"[{"mapped":true,"hidden":false,"at":[0,26],"size":[1536,838],"pid":13932,"class":"zen"}]"#,
        )
        .unwrap();
        assert!(w[0].on_screen());
        assert_eq!(w[0].rect(), [0.0, 26.0, 1536.0, 838.0]);
    }

    #[test]
    fn a_hidden_window_is_not_on_screen() {
        let w: Window =
            serde_json::from_str(r#"{"at":[0,0],"size":[10,10],"mapped":true,"hidden":true}"#)
                .unwrap();
        assert!(!w.on_screen());
    }
}
