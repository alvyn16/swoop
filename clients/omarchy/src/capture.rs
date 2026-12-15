//! Screen capture for Omarchy: `hyprctl` for geometry, `grim` for pixels.
//!
//! Private mode is refused until the fork implements it. Upstream's Linux
//! client gets one app's windows from X11 Composite (X11 only) or from the
//! ScreenCast portal's window source; on Hyprland the portal does not say
//! which process owns the window the user picked, so it fails open, not shut.
//! Claiming Private mode and shipping the whole screen would be worse than
//! saying no, so the capture refuses and the session runs full-screen only.

use freefall_client_core::backend::{Capture, Frame};
use freefall_client_core::privacy::{CapturePlan, ProcessProbe, TargetBinding, WindowInfo};
use freefall_client_core::protocol::DisplayInfo;

use crate::pixels::{Canvas, JPEG_QUALITY, MAX_FRAME_WIDTH};
use crate::{hypr, proc_probe::ProcProbe};

pub struct HyprlandCapture {
    monitors: Vec<hypr::Monitor>,
}

impl HyprlandCapture {
    pub fn new() -> Result<HyprlandCapture, String> {
        let monitors = hypr::monitors()?;
        for m in &monitors {
            if m.width <= 0.0 || m.height <= 0.0 {
                return Err(format!("monitor {} reports a zero size", m.name));
            }
        }
        Ok(HyprlandCapture { monitors })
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
                width_pt: m.width,
                height_pt: m.height,
                // grim hands back logical pixels, and a logical pixel is a
                // screen point: one frame pixel covers one point.
                scale: 1.0,
                origin: [m.x, m.y],
            })
            .collect()
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        let m = self.monitors.get((display.max(1) - 1) as usize)?;
        Some([m.x, m.y, m.width, m.height])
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
        if plan.keep.is_some() {
            return Err(
                "Private mode is not implemented on Omarchy yet: run full-screen (Settings > Privacy in the macOS app has the equivalent)"
                    .into(),
            );
        }
        let monitor = self.monitor(display)?.clone();
        let canvas = self.grab_monitor(&monitor)?;
        let full = [monitor.x, monitor.y, monitor.width, monitor.height];
        let cropped = crop_to_plan(canvas, plan.region, full);
        let small = cropped.fit_width(MAX_FRAME_WIDTH);
        let (width, height) = (small.width, small.height);
        let jpeg = small.jpeg(JPEG_QUALITY)?;
        Ok(Frame {
            jpeg,
            width,
            height,
            owner: None,
        })
    }
}

impl HyprlandCapture {
    fn grab_monitor(&self, monitor: &hypr::Monitor) -> Result<Canvas, String> {
        let canvas = hypr::grab_ppm(&monitor.name)?;
        if (canvas.width as f64 - monitor.width).abs() > 1.0
            || (canvas.height as f64 - monitor.height).abs() > 1.0
        {
            // A frame that is not 1:1 with the monitor would put every click in
            // the wrong place. Say so instead of clicking somewhere random.
            return Err(format!(
                "grim captured {}x{} for {}, which reports {}x{}",
                canvas.width, canvas.height, monitor.name, monitor.width, monitor.height
            ));
        }
        Ok(canvas)
    }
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
}
