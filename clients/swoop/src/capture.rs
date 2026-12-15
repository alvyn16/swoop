//! Screen capture for Omarchy: `hyprctl` for geometry, `grim` for pixels.
//!
//! Full screen is one `grim` grab of the monitor (wlr-screencopy, no portal,
//! no consent dialog per run), cropped to the plan's region.
//!
//! Private mode is one `grim -T` per window of the bound app, composed onto a
//! black canvas at the plan's coordinates. That is stronger than masking a
//! screen grab: nothing but the app's own surfaces can ever be in the frame,
//! so a notification, the dock or another window cannot leak into it even if it
//! is drawn on top. Geometry stays exact because each capture is placed at the
//! window's own rect, and `grim -T` returns physical pixels, which the core's
//! region-to-frame mapping accounts for.
//!
//! Display selection: the core session always asks for display 1, so when
//! the session is bound to a target, the monitor holding that target's
//! window is ordered first — a target on a second output would otherwise
//! be invisible to plan_capture (its rect never intersects display 1).
//!
//! Change gating: the fitted frame is hashed, and a frame identical to the
//! previous one for the same display/region/owner is reported `unchanged`
//! with no JPEG — core sends only a heartbeat meta on the previous frame's
//! seq, so a static screen costs one small text event per capture instead
//! of a full JPEG. The gate keys on exactly the pixels that would be sent
//! (after fit), so a moved window or a new owner always counts as changed.
//!
//! A monitor's pixels are not points when the output is scaled: Hyprland
//! reports the physical size and a scale, and grim follows the output scale.
//! Whole-monitor grabs therefore use `grim -s 1` (logical pixels), which are
//! the same units as window rects and screen points.

use freefall_client_core::backend::{Capture, Frame};
use freefall_client_core::privacy::{CapturePlan, ProcessProbe, TargetBinding, WindowInfo};
use freefall_client_core::protocol::DisplayInfo;

use crate::pixels::{Canvas, JPEG_QUALITY, MAX_FRAME_WIDTH};
use crate::{hypr, proc_probe::ProcProbe};

pub struct HyprlandCapture {
    monitors: Vec<hypr::Monitor>,
    /// The app the session is bound to, copied onto every Private frame so the
    /// core's frame guard can check who the pixels belong to.
    target: Option<TargetBinding>,
    /// The last frame actually sent, for change gating (see module doc).
    last_sent: Option<GateKey>,
}

/// Identity of a sent frame for gating: same display, region, owner, size
/// and pixel hash means the next grab is a heartbeat, not a new frame.
#[derive(Debug, Clone, PartialEq)]
struct GateKey {
    display: u32,
    region_bits: [u64; 4],
    owner: Option<(u32, u64)>,
    width: u32,
    height: u32,
    hash: u64,
}

/// Move the monitor holding the target's first on-screen window (by its
/// centre) to the front, keeping the rest in Hyprland's order. No target,
/// no such window, or a window off every monitor: order unchanged.
fn order_for_target(
    mut monitors: Vec<hypr::Monitor>,
    windows: &[hypr::Window],
    target: Option<TargetBinding>,
) -> Vec<hypr::Monitor> {
    let Some(t) = target else { return monitors };
    let Some(w) = windows.iter().find(|w| w.pid == t.pid && w.on_screen()) else {
        return monitors;
    };
    let (cx, cy) = (w.at[0] + w.size[0] / 2.0, w.at[1] + w.size[1] / 2.0);
    let idx = monitors.iter().position(|m| {
        cx >= m.x && cx < m.x + m.logical_width() && cy >= m.y && cy < m.y + m.logical_height()
    });
    match idx {
        Some(1..) => {
            let m = monitors.remove(idx.unwrap());
            monitors.insert(0, m);
        }
        _ => {}
    }
    monitors
}

/// FNV-1a over the frame's RGB bytes. Collision risk is acceptable for a
/// gate (a collision sends a heartbeat instead of a frame one capture
/// late); what matters is that equal pixels always hash equal.
fn canvas_hash(rgb: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in rgb {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// True when `key` is a changed frame relative to `last` (or there is none).
fn gate_changed(last: Option<&GateKey>, key: &GateKey) -> bool {
    last != Some(key)
}

impl HyprlandCapture {
    pub fn new(target: Option<TargetBinding>) -> Result<HyprlandCapture, String> {
        let monitors = hypr::monitors()?;
        for m in &monitors {
            if m.logical_width() <= 0.0 || m.logical_height() <= 0.0 {
                return Err(format!("monitor {} reports a zero size", m.name));
            }
        }
        // Bound target first: display 1 must be the monitor the target
        // window is on (see module doc).
        let monitors = order_for_target(monitors, &hypr::windows().unwrap_or_default(), target);
        Ok(HyprlandCapture {
            monitors,
            target,
            last_sent: None,
        })
    }

    fn monitor(&self, display: u32) -> Result<&hypr::Monitor, String> {
        // Protocol display ids are 1-based.
        self.monitors
            .get((display.max(1) - 1) as usize)
            .ok_or_else(|| format!("no display {display}: {} monitor(s)", self.monitors.len()))
    }
}

impl Capture for HyprlandCapture {
    fn displays(&self) -> Vec<DisplayInfo> {
        self.monitors
            .iter()
            .enumerate()
            .map(|(i, m)| DisplayInfo {
                id: i as u32 + 1,
                width_pt: m.logical_width(),
                height_pt: m.logical_height(),
                // A logical pixel is a screen point: one frame pixel covers
                // one point (Private frames are physical, and the mapping
                // between region and frame size is what resolves that).
                scale: 1.0,
                origin: [m.x, m.y],
            })
            .collect()
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        let m = self.monitors.get((display.max(1) - 1) as usize)?;
        Some([m.x, m.y, m.logical_width(), m.logical_height()])
    }

    fn windows(&self) -> Vec<WindowInfo> {
        let probe = ProcProbe;
        hypr::windows()
            .unwrap_or_default()
            .into_iter()
            .filter(|w| w.pid != 0)
            .map(|w| WindowInfo {
                owner: TargetBinding {
                    pid: w.pid,
                    start_time: probe.start_time(w.pid).unwrap_or(0),
                },
                rect: w.rect(),
                on_screen: w.on_screen(),
            })
            .collect()
    }

    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        let monitor = self.monitor(display)?.clone();
        let (owner, canvas) = match &plan.keep {
            Some(_) => {
                let target = self
                    .target
                    .ok_or("Private mode needs a bound target app; pass --private NAME")?;
                (Some(target), self.grab_private(target, &monitor, plan)?)
            }
            None => {
                let canvas = self.grab_monitor(&monitor)?;
                let full = [monitor.x, monitor.y, monitor.logical_width(), monitor.logical_height()];
                (None, crop_to_plan(canvas, plan.region, full))
            }
        };
        let small = canvas.fit_width(MAX_FRAME_WIDTH);
        let (width, height) = (small.width, small.height);
        let key = GateKey {
            display,
            region_bits: plan.region.map(f64::to_bits),
            owner: owner.map(|o| (o.pid, o.start_time)),
            width,
            height,
            hash: canvas_hash(&small.rgb),
        };
        if std::env::var_os("SWOOP_CAPTURE_LOG").is_some() {
            eprintln!(
                "capture: display {display} {} hash={:016x} {}x{}",
                if gate_changed(self.last_sent.as_ref(), &key) { "changed" } else { "held" },
                key.hash,
                width,
                height
            );
        }
        if !gate_changed(self.last_sent.as_ref(), &key) {
            eprintln!("capture: unchanged frame held (display {display}, heartbeat only)");
            return Ok(Frame {
                jpeg: Vec::new(),
                width,
                height,
                owner,
                unchanged: true,
            });
        }
        self.last_sent = Some(key);
        let jpeg = small.jpeg(JPEG_QUALITY)?;
        Ok(Frame {
            jpeg,
            width,
            height,
            owner,
            unchanged: false,
        })
    }
}

impl HyprlandCapture {
    /// One frame from the bound app's own windows only.
    fn grab_private(
        &self,
        target: TargetBinding,
        monitor: &hypr::Monitor,
        plan: &CapturePlan,
    ) -> Result<Canvas, String> {
        let scale = monitor.scale();
        let mut parts = Vec::new();
        for w in hypr::windows()? {
            if w.pid != target.pid || !w.on_screen() || w.stable_id.is_empty() {
                continue;
            }
            let rect = w.rect();
            if rect[2] <= 0.0 || rect[3] <= 0.0 || intersect(rect, plan.region).is_none() {
                continue;
            }
            let canvas = hypr::grab_toplevel(&w.stable_id)?;
            // grim -T follows the output scale, so the capture is the window in
            // physical pixels. If that ever stops being true, the frame would
            // put every click in the wrong place; say so instead.
            let want_w = (rect[2] * scale).round();
            if (canvas.width as f64 - want_w).abs() > 1.0 {
                return Err(format!(
                    "grim captured {}x{} for a {}x{} window at scale {scale}; refusing a frame that would misplace every click",
                    canvas.width, canvas.height, rect[2], rect[3]
                ));
            }
            parts.push((rect, canvas));
        }
        if parts.is_empty() {
            return Err("Private mode: none of the target's windows could be captured".into());
        }
        compose_private(plan.region, scale, &parts)
    }

    fn grab_monitor(&self, monitor: &hypr::Monitor) -> Result<Canvas, String> {
        let canvas = hypr::grab_ppm(&monitor.name)?;
        if (canvas.width as f64 - monitor.logical_width()).abs() > 1.0
            || (canvas.height as f64 - monitor.logical_height()).abs() > 1.0
        {
            // A frame that is not 1:1 with the monitor would put every click in
            // the wrong place. Say so instead of clicking somewhere random.
            return Err(format!(
                "grim captured {}x{} for {}, which reports {}x{} at scale {:.2}",
                canvas.width,
                canvas.height,
                monitor.name,
                monitor.logical_width(),
                monitor.logical_height(),
                monitor.scale()
            ));
        }
        Ok(canvas)
    }
}

/// Compose the app's windows onto a black canvas the size of the plan's region.
/// Physical pixels at `scale`, placed at their own rect relative to the region.
fn compose_private(
    region: [f64; 4],
    scale: f64,
    parts: &[([f64; 4], Canvas)],
) -> Result<Canvas, String> {
    let w = (region[2] * scale).round().max(1.0) as u32;
    let h = (region[3] * scale).round().max(1.0) as u32;
    let mut canvas = Canvas::new(w, h, vec![0; w as usize * h as usize * 3])?;
    for (rect, part) in parts {
        canvas.blit(
            part,
            ((rect[0] - region[0]) * scale).round() as i64,
            ((rect[1] - region[1]) * scale).round() as i64,
        );
    }
    Ok(canvas)
}

fn intersect(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let x1 = a[0].max(b[0]);
    let y1 = a[1].max(b[1]);
    let x2 = (a[0] + a[2]).min(b[0] + b[2]);
    let y2 = (a[1] + a[3]).min(b[1] + b[3]);
    (x2 > x1 && y2 > y1).then_some([x1, y1, x2 - x1, y2 - y1])
}

/// Crop the captured monitor to the plan's region, which is in global points.
fn crop_to_plan(canvas: Canvas, region: [f64; 4], monitor: [f64; 4]) -> Canvas {
    let same = (region[0] - monitor[0]).abs() < 0.5
        && (region[1] - monitor[1]).abs() < 0.5
        && (region[2] - monitor[2]).abs() < 0.5
        && (region[3] - monitor[3]).abs() < 0.5;
    if same {
        return canvas;
    }
    // The monitor starts at its origin in the frame, so a global region maps
    // to the frame by subtracting the monitor origin.
    canvas.crop([
        (region[0] - monitor[0]).round() as i64,
        (region[1] - monitor[1]).round() as i64,
        region[2].round() as i64,
        region[3].round() as i64,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_monitor_region_is_not_cropped() {
        let c = Canvas::new(4, 4, vec![7; 48]).unwrap();
        let out = crop_to_plan(c.clone(), [0.0, 0.0, 4.0, 4.0], [0.0, 0.0, 4.0, 4.0]);
        assert_eq!(out, c);
    }

    #[test]
    fn a_region_inside_the_monitor_is_offset_by_the_origin() {
        let c = Canvas::new(4, 4, (0..48).collect()).unwrap();
        // Monitor at (100, 50), region [101, 51, 2, 2] -> frame [1, 1, 2, 2].
        let out = crop_to_plan(c, [101.0, 51.0, 2.0, 2.0], [100.0, 50.0, 4.0, 4.0]);
        assert_eq!((out.width, out.height), (2, 2));
        assert_eq!(out.rgb, vec![15, 16, 17, 18, 19, 20, 27, 28, 29, 30, 31, 32]);
    }

    #[test]
    fn a_private_frame_places_each_window_where_it_is() {
        // Region [0,0,6,6] at scale 1; one 2x2 window at (1,1).
        let win = Canvas::new(2, 2, vec![5; 12]).unwrap();
        let out = compose_private([0.0, 0.0, 6.0, 6.0], 1.0, &[([1.0, 1.0, 2.0, 2.0], win)]).unwrap();
        assert_eq!((out.width, out.height), (6, 6));
        let at = |x: usize, y: usize| out.rgb[(y * 6 + x) * 3];
        assert_eq!(at(1, 1), 5);
        assert_eq!(at(2, 2), 5);
        assert_eq!(at(0, 0), 0, "the padding stays black");
        assert_eq!(at(3, 3), 0);
    }

    #[test]
    fn a_scaled_private_frame_keeps_points_and_pixels_in_step() {
        // 2x2 points at scale 2 is a 4x4 physical frame, window still at (1,1).
        let win = Canvas::new(4, 4, vec![7; 48]).unwrap();
        let out = compose_private([0.0, 0.0, 2.0, 2.0], 2.0, &[([0.0, 0.0, 2.0, 2.0], win)]).unwrap();
        assert_eq!((out.width, out.height), (4, 4));
        assert!(out.rgb.iter().all(|b| *b == 7));
    }

    #[test]
    fn the_hash_sees_every_pixel_and_only_pixels() {
        let a = Canvas::new(2, 1, vec![1, 2, 3, 4, 5, 6]).unwrap();
        let mut b = a.clone();
        assert_eq!(canvas_hash(&a.rgb), canvas_hash(&b.rgb));
        b.rgb[5] = 7;
        assert_ne!(canvas_hash(&a.rgb), canvas_hash(&b.rgb));
    }

    #[test]
    fn the_gate_holds_only_the_identical_frame() {
        let key = |display, hash| GateKey {
            display,
            region_bits: [0; 4],
            owner: None,
            width: 800,
            height: 600,
            hash,
        };
        let first = key(1, 42);
        assert!(gate_changed(None, &first), "first frame always sends");
        assert!(!gate_changed(Some(&first), &first), "identical frame holds");
        assert!(gate_changed(Some(&first), &key(1, 43)), "new pixels send");
        assert!(gate_changed(Some(&first), &key(2, 42)), "other display sends");
        let mut moved = first.clone();
        moved.region_bits[0] = 1;
        assert!(gate_changed(Some(&first), &moved), "moved region sends");
    }

    fn mon(id: i64, name: &str, x: f64, y: f64, w: f64, h: f64, scale: f64) -> hypr::Monitor {
        hypr::Monitor {
            id,
            name: name.into(),
            x,
            y,
            width: w,
            height: h,
            scale,
            focused: false,
        }
    }

    fn win_at(pid: u32, at: [f64; 2], size: [f64; 2]) -> hypr::Window {
        hypr::Window {
            address: String::new(),
            pid,
            class: "app".into(),
            title: String::new(),
            at,
            size,
            mapped: true,
            hidden: false,
            xwayland: false,
            stable_id: "1".into(),
        }
    }

    #[test]
    fn the_targets_monitor_comes_first() {
        // eDP-like 1536x864 logical at 0,0; second output logical 960x540
        // (1920x1080 physical at scale 2) starting at x=1536.
        let mons = vec![
            mon(0, "eDP-1", 0.0, 0.0, 1920.0, 1080.0, 1.25),
            mon(1, "HEADLESS-2", 1536.0, 0.0, 1920.0, 1080.0, 2.0),
        ];
        let target = TargetBinding { pid: 7, start_time: 1 };
        // Window centred on the second monitor.
        let wins = [win_at(7, [1600.0, 100.0], [400.0, 300.0])];
        let got = order_for_target(mons.clone(), &wins, Some(target));
        assert_eq!(got[0].name, "HEADLESS-2");
        assert_eq!(got[1].name, "eDP-1");
        // No target / no matching window: order untouched.
        assert_eq!(order_for_target(mons.clone(), &wins, None)[0].name, "eDP-1");
        assert_eq!(
            order_for_target(mons.clone(), &[win_at(9, [1600.0, 100.0], [400.0, 300.0])], Some(target))[0].name,
            "eDP-1"
        );
        // Centre decides for a straddling window: 1500+100=1600 -> second.
        let straddle = [win_at(7, [1500.0, 100.0], [200.0, 300.0])];
        assert_eq!(order_for_target(mons, &straddle, Some(target))[0].name, "HEADLESS-2");
    }

    #[test]
    fn overlapping_rects_are_detected_and_touching_ones_are_not() {
        let a = [0.0, 0.0, 10.0, 10.0];
        assert!(intersect(a, [5.0, 5.0, 10.0, 10.0]).is_some());
        assert!(intersect(a, [10.0, 0.0, 5.0, 5.0]).is_none(), "touching is not covering");
        assert!(intersect(a, [20.0, 20.0, 5.0, 5.0]).is_none());
    }
}
