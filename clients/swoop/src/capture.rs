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
}

impl HyprlandCapture {
    pub fn new(target: Option<TargetBinding>) -> Result<HyprlandCapture, String> {
        let monitors = hypr::monitors()?;
        for m in &monitors {
            if m.logical_width() <= 0.0 || m.logical_height() <= 0.0 {
                return Err(format!("monitor {} reports a zero size", m.name));
            }
        }
        Ok(HyprlandCapture { monitors, target })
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
        let jpeg = small.jpeg(JPEG_QUALITY)?;
        Ok(Frame {
            jpeg,
            width,
            height,
            owner,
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
    fn overlapping_rects_are_detected_and_touching_ones_are_not() {
        let a = [0.0, 0.0, 10.0, 10.0];
        assert!(intersect(a, [5.0, 5.0, 10.0, 10.0]).is_some());
        assert!(intersect(a, [10.0, 0.0, 5.0, 5.0]).is_none(), "touching is not covering");
        assert!(intersect(a, [20.0, 20.0, 5.0, 5.0]).is_none());
    }
}
