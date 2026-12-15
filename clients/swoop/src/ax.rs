//! Accessibility on Omarchy: AT-SPI over D-Bus, placed where the windows are.
//!
//! The walk itself (`read_tree`, `find`, `AtspiAx`) is the upstream Linux
//! client's: it never reads another application's tree, never touches password
//! text, skips hidden subtrees and caps the walk. This module supplies the
//! D-Bus source, with one Omarchy-specific correction:
//!
//! **AT-SPI screen coordinates are meaningless on Wayland.** A Wayland client
//! cannot know where its surface is, so GTK4 reports every element's SCREEN
//! extents as `(0, 0, w, h)` — measured on this machine: the entry, the button
//! and a label all came back at 0,0 while their WINDOW extents were correctly
//! `(12,12)`, `(12,54)` and `(12,96)`. Acting on an element does not need a
//! rectangle (it is an Action/EditableText call on the object), but the element
//! table is filtered to the frame, so window-local rectangles in a frame that
//! starts at the window's own corner are negative: every element is dropped and
//! the planner sees an app with no controls in it.
//!
//! So extents are read in WINDOW coordinates and moved to the screen by adding
//! the owning toplevel's position, which Hyprland does know (`hyprctl -j
//! clients`). Each AT-SPI toplevel is matched to a Hyprland window of the same
//! process by size and title; an XWayland window is matched too, but its SCREEN
//! extents are already correct (an X11 client does know its position), so it is
//! left alone. A toplevel that cannot be matched is not walked at all: listing
//! elements at coordinates we cannot place would be a lie, and the planner
//! then uses the screenshot.
//!
//! Connecting is lazy: a session that is not bound to one app never touches
//! AT-SPI, so it never switches accessibility on. A tree that cannot be read
//! answers with no elements rather than an error — the core asks for a table
//! with every frame and treats an error as the end of the task.

use std::collections::HashMap;
use std::time::Duration;

use freefall_client_core::backend::{Accessibility, AxAction};
use freefall_client_core::privacy::{AxNode, TargetBinding};
use freefall_client_core::protocol::AxElement;
use freefall_linux::atspi::{NodeInfo, ObjRef, Source};
use freefall_linux::ax::AtspiAx;
use serde::Serialize;
use serde::de::DeserializeOwned;
use zbus::blocking::Connection;
use zbus::zvariant::{DynamicType, OwnedObjectPath, OwnedValue, Type, Value};

use crate::hypr;
use crate::proc_probe::ProcProbe;

const REGISTRY: &str = "org.a11y.atspi.Registry";
const ROOT: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const COMPONENT: &str = "org.a11y.atspi.Component";
const TEXT: &str = "org.a11y.atspi.Text";
const EDITABLE: &str = "org.a11y.atspi.EditableText";
const ACTION: &str = "org.a11y.atspi.Action";
/// ATSPI_COORD_TYPE_SCREEN / ATSPI_COORD_TYPE_WINDOW.
const COORD_SCREEN: u32 = 0;
const COORD_WINDOW: u32 = 1;
/// A busy application must not stall the client.
const CALL_TIMEOUT: Duration = Duration::from_millis(1500);

const WHY_OFF: &str = "accessibility is off for this session";

fn e<E: std::fmt::Display>(err: E) -> String {
    format!("at-spi: {err}")
}

/// The core's `Accessibility` over AT-SPI, with the connection made on the
/// first tree read (a full-screen session must never switch accessibility on).
pub struct OmarchyAx {
    inner: Option<AtspiAx<OmarchySource>>,
    /// Why the tree is empty, for `act` and for the one warning line.
    why: Option<String>,
    warned: bool,
}

impl Default for OmarchyAx {
    fn default() -> Self {
        OmarchyAx::new()
    }
}

impl OmarchyAx {
    pub fn new() -> OmarchyAx {
        OmarchyAx {
            inner: None,
            why: None,
            warned: false,
        }
    }

    fn connect(&mut self) -> bool {
        if self.inner.is_some() {
            return true;
        }
        if self.why.is_some() {
            return false;
        }
        match OmarchySource::connect() {
            Ok(src) => {
                self.inner = Some(AtspiAx::new(src, Box::new(ProcProbe)));
                true
            }
            Err(why) => {
                self.why = Some(why);
                false
            }
        }
    }
}

impl Accessibility for OmarchyAx {
    fn tree(
        &mut self,
        target: TargetBinding,
        region: [f64; 4],
        frame: [u32; 2],
    ) -> Result<Vec<AxNode>, String> {
        if !self.connect() {
            if !self.warned {
                self.warned = true;
                eprintln!(
                    "swoop: {}; acting by coordinates",
                    self.why.as_deref().unwrap_or(WHY_OFF)
                );
            }
            return Ok(Vec::new());
        }
        let read = match self.inner.as_mut() {
            Some(ax) => ax.tree(target, region, frame),
            None => Ok(Vec::new()),
        };
        match read {
            Ok(tree) => Ok(tree),
            Err(why) => {
                // An error here ends the whole task: the core sends a table
                // with every frame. No elements is the honest answer, and it
                // makes the planner use the screenshot.
                if !self.warned {
                    self.warned = true;
                    eprintln!("swoop: {}; acting by coordinates", why.trim_start_matches("at-spi: "));
                }
                Ok(Vec::new())
            }
        }
    }

    fn act(
        &mut self,
        target: TargetBinding,
        element: &AxElement,
        action: &AxAction,
    ) -> Result<&'static str, String> {
        match self.inner.as_mut() {
            Some(ax) => ax.act(target, element, action),
            None => Err(self.why.clone().unwrap_or_else(|| WHY_OFF.into())),
        }
    }
}

/// `swoop ax CLASS`: the bound app's elements, numbered as the core numbers
/// them, with their real offsets inside the app's own windows. Read-only: it
/// posts nothing, so it needs no stop socket. This is how
/// `scripts/verify-ax.sh` checks the Wayland correction on a real app.
pub fn dump(binding: TargetBinding) -> i32 {
    let windows = hypr::windows().unwrap_or_default();
    let mine: Vec<&hypr::Window> = windows
        .iter()
        .filter(|w| w.pid == binding.pid && w.on_screen() && w.rect()[2] > 0.0)
        .collect();
    let Some(first) = mine.first() else {
        eprintln!("no on-screen window for pid {}", binding.pid);
        return 2;
    };
    let (mut x1, mut y1) = (first.at[0], first.at[1]);
    let (mut x2, mut y2) = (x1 + first.size[0], y1 + first.size[1]);
    for w in &mine {
        x1 = x1.min(w.at[0]);
        y1 = y1.min(w.at[1]);
        x2 = x2.max(w.at[0] + w.size[0]);
        y2 = y2.max(w.at[1] + w.size[1]);
    }
    let region = [x1, y1, x2 - x1, y2 - y1];
    let size = [region[2].round() as u32, region[3].round() as u32];
    let mut ax = OmarchyAx::new();
    let tree = match ax.tree(binding, region, size) {
        Ok(t) => t,
        Err(why) => {
            eprintln!("{why}");
            return 1;
        }
    };
    if std::env::var("SWOOP_AX_TREE").is_ok() {
        fn walk(n: &AxNode, depth: usize) {
            eprintln!(
                "{:indent$}{} {:?} rect={:?} enabled={} secure={}",
                "",
                n.role,
                n.title.as_deref().unwrap_or(""),
                n.rect,
                n.enabled,
                n.secure,
                indent = depth * 2
            );
            for c in &n.children {
                walk(c, depth + 1);
            }
        }
        for r in &tree {
            walk(r, 0);
        }
    }
    let (table, truncated) = freefall_client_core::privacy::element_table(&tree, binding, size);
    println!(
        "{} element(s) in {:.0}x{:.0} points at {:.0},{:.0}{}",
        table.len(),
        region[2],
        region[3],
        region[0],
        region[1],
        if truncated { ", truncated" } else { "" }
    );
    for e in table {
        println!(
            "#{:<3} {:<9} {:?} at {},{} {}x{} (screen {},{}), enabled={}",
            e.n.unwrap_or(0),
            e.role,
            e.title.as_deref().unwrap_or(""),
            e.x,
            e.y,
            e.w,
            e.h,
            e.x + region[0].round() as i64,
            e.y + region[1].round() as i64,
            e.enabled.unwrap_or(true),
        );
    }
    0
}

/// How the extents of one AT-SPI toplevel and its subtree map to the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Placement {
    /// An application root: nothing to act on, no rectangle to place.
    Root,
    /// XWayland: SCREEN extents are already global.
    Screen,
    /// Wayland: WINDOW extents plus the toplevel's position.
    Native { x: f64, y: f64 },
}

/// The D-Bus side of AT-SPI, with Wayland extents corrected. See the module
/// doc for why that correction is needed.
pub struct OmarchySource {
    conn: Connection,
    /// Hyprland's windows, refreshed once per tree read (one `hyprctl` call).
    windows: Vec<hypr::Window>,
    pids: HashMap<String, Option<u32>>,
    /// Object path -> parent path, learned from `children`.
    parent: HashMap<String, String>,
    /// Object path -> placement, learned as the walk descends.
    placement: HashMap<String, Placement>,
    /// Application roots of the current walk.
    roots: Vec<String>,
    /// `SWOOP_AX_TREE=1`: print every node's raw role and placed extents.
    debug: bool,
}

impl OmarchySource {
    /// Connect to the accessibility bus (its address comes from the session
    /// bus), turning toolkit accessibility on for apps that wait for it.
    pub fn connect() -> Result<OmarchySource, String> {
        let session = Connection::session().map_err(e)?;
        // org.a11y.Status.IsEnabled = true: GTK4 and Qt only expose their
        // trees once an assistive technology is announced. Best effort: the
        // bus may already be on, and some desktops refuse the Set.
        let _ = session.call_method(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            Some("org.freedesktop.DBus.Properties"),
            "Set",
            &("org.a11y.Status", "IsEnabled", Value::from(true)),
        );
        let address: String = session
            .call_method(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                Some("org.a11y.Bus"),
                "GetAddress",
                &(),
            )
            .map_err(e)?
            .body()
            .deserialize()
            .map_err(e)?;
        let conn = zbus::blocking::connection::Builder::address(address.as_str())
            .map_err(e)?
            .method_timeout(CALL_TIMEOUT)
            .build()
            .map_err(e)?;
        Ok(OmarchySource {
            conn,
            windows: Vec::new(),
            pids: HashMap::new(),
            parent: HashMap::new(),
            placement: HashMap::new(),
            roots: Vec::new(),
            debug: std::env::var("SWOOP_AX_TREE").is_ok(),
        })
    }

    fn call<B, R>(
        &self,
        dest: &str,
        path: &str,
        iface: &str,
        method: &str,
        body: &B,
    ) -> Result<R, String>
    where
        B: Serialize + DynamicType,
        R: DeserializeOwned + Type,
    {
        self.conn
            .call_method(Some(dest), path, Some(iface), method, body)
            .map_err(e)?
            .body()
            .deserialize::<R>()
            .map_err(e)
    }

    fn prop<T>(&self, dest: &str, path: &str, iface: &str, name: &str) -> Result<T, String>
    where
        T: TryFrom<OwnedValue>,
        T::Error: std::fmt::Display,
    {
        let v: OwnedValue = self.call(
            dest,
            path,
            "org.freedesktop.DBus.Properties",
            "Get",
            &(iface, name),
        )?;
        T::try_from(v).map_err(e)
    }

    fn get_extents(&self, o: &ObjRef, coord: u32) -> Result<[i32; 4], String> {
        self.call(&o.bus, &o.path, COMPONENT, "GetExtents", &(coord,))
    }

    /// Where this object's extents live on screen. A toplevel is matched to a
    /// Hyprland window of the same process; everything below it inherits that
    /// toplevel's placement. An application root has none.
    fn placement(&mut self, o: &ObjRef) -> Result<Placement, String> {
        if let Some(p) = self.placement.get(&o.path) {
            return Ok(*p);
        }
        let parent = self.parent.get(&o.path).cloned();
        let p = match parent {
            // An application root.
            None => Placement::Root,
            Some(ref par) if !self.parent.contains_key(par) => self.frame_placement(o)?,
            Some(ref par) => match self.placement.get(par) {
                Some(p) => *p,
                None => Placement::Root,
            },
        };
        self.placement.insert(o.path.clone(), p);
        Ok(p)
    }

    /// Match an AT-SPI toplevel to the Hyprland window that owns it. GTK4 and
    /// Qt report WINDOW extents in points, the same units as `hyprctl`.
    fn frame_placement(&mut self, o: &ObjRef) -> Result<Placement, String> {
        let ext = self.get_extents(o, COORD_WINDOW)?;
        let name: String = self
            .prop(&o.bus, &o.path, ACCESSIBLE, "Name")
            .unwrap_or_default();
        let pid = self.pid(&o.bus).ok_or("the toplevel's process is gone")?;
        let mine: Vec<&hypr::Window> = self
            .windows
            .iter()
            .filter(|w| w.pid == pid && w.on_screen() && w.rect()[2] > 0.0)
            .collect();
        match pick_window(&mine, &name, ext[2] as f64, ext[3] as f64) {
            Some(w) if w.xwayland => Ok(Placement::Screen),
            Some(w) => Ok(Placement::Native {
                x: w.at[0],
                y: w.at[1],
            }),
            None => Err(format!(
                "cannot place the toplevel {name:?} ({}x{}) on screen",
                ext[2], ext[3]
            )),
        }
    }
}

/// GTK4 exposes a `GtkEntry` as AT-SPI role "text box"; the shared walk's
/// vocabulary (GTK3, Qt, Chromium) calls that "entry". Without this, a GTK4
/// text field arrives as a generic group: not a control, so the planner can
/// never type into it.
fn walk_role_name(raw: &str) -> &str {
    match raw {
        "text box" => "entry",
        other => other,
    }
}

/// The Hyprland window an AT-SPI toplevel is: same size and title, or the only
/// window of that process with that size. Anything less certain is refused:
/// placing elements at a guessed position is worse than not listing them.
fn pick_window<'a>(
    windows: &[&'a hypr::Window],
    title: &str,
    w: f64,
    h: f64,
) -> Option<&'a hypr::Window> {
    let size = |x: &hypr::Window| (x.size[0] - w).abs() < 1.0 && (x.size[1] - h).abs() < 1.0;
    if let Some(x) = windows.iter().find(|x| size(x) && x.title == title) {
        return Some(x);
    }
    let mut same = windows.iter().filter(|x| size(x));
    match (same.next(), same.next()) {
        (Some(x), None) => Some(x),
        _ => None,
    }
}

impl Source for OmarchySource {
    fn apps(&mut self) -> Result<Vec<ObjRef>, String> {
        // One `hyprctl -j clients` per tree read; the walk asks for every node.
        self.windows = hypr::windows().unwrap_or_default();
        self.parent.clear();
        self.placement.clear();
        let kids: Vec<(String, OwnedObjectPath)> =
            self.call(REGISTRY, ROOT, ACCESSIBLE, "GetChildren", &())?;
        let roots: Vec<ObjRef> = kids
            .into_iter()
            .map(|(bus, path)| ObjRef {
                bus,
                path: path.as_str().to_string(),
            })
            .collect();
        self.roots = roots.iter().map(|r| r.path.clone()).collect();
        Ok(roots)
    }

    fn pid(&mut self, bus: &str) -> Option<u32> {
        if let Some(pid) = self.pids.get(bus) {
            return *pid;
        }
        let pid = self
            .call(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "GetConnectionUnixProcessID",
                &(bus,),
            )
            .ok();
        self.pids.insert(bus.to_string(), pid);
        pid
    }

    fn info(&mut self, o: &ObjRef) -> Result<NodeInfo, String> {
        let (b, p) = (o.bus.as_str(), o.path.as_str());
        let interfaces: Vec<String> = self.call(b, p, ACCESSIBLE, "GetInterfaces", &())?;
        let place = self.placement(o)?;
        let extents = if place != Placement::Root && interfaces.iter().any(|i| i == COMPONENT) {
            match place {
                Placement::Screen => self.get_extents(o, COORD_SCREEN).ok(),
                Placement::Native { x, y } => self.get_extents(o, COORD_WINDOW).ok().map(|e| {
                    [
                        e[0] + x.round() as i32,
                        e[1] + y.round() as i32,
                        e[2],
                        e[3],
                    ]
                }),
                Placement::Root => None,
            }
        } else {
            None
        };
        let role: u32 = self.call(b, p, ACCESSIBLE, "GetRole", &())?;
        let role_name: String = self.call(b, p, ACCESSIBLE, "GetRoleName", &())?;
        if self.debug {
            eprintln!("dbg role={role} name={role_name:?} extents={extents:?}");
        }
        Ok(NodeInfo {
            role,
            role_name: walk_role_name(&role_name).to_string(),
            name: self.prop(b, p, ACCESSIBLE, "Name").unwrap_or_default(),
            description: self.prop(b, p, ACCESSIBLE, "Description").unwrap_or_default(),
            states: self.call(b, p, ACCESSIBLE, "GetState", &())?,
            interfaces,
            extents,
        })
    }

    fn children(&mut self, o: &ObjRef) -> Result<Vec<ObjRef>, String> {
        let kids: Vec<(String, OwnedObjectPath)> =
            self.call(&o.bus, &o.path, ACCESSIBLE, "GetChildren", &())?;
        let kids: Vec<ObjRef> = kids
            .into_iter()
            .map(|(bus, path)| ObjRef {
                bus,
                path: path.as_str().to_string(),
            })
            .collect();
        for k in &kids {
            self.parent.insert(k.path.clone(), o.path.clone());
        }
        Ok(kids)
    }

    fn text(&mut self, o: &ObjRef, max: i32) -> Option<String> {
        self.call(&o.bus, &o.path, TEXT, "GetText", &(0i32, max)).ok()
    }

    fn do_action(&mut self, o: &ObjRef, preferred: &[&str]) -> Result<(), String> {
        let actions: Vec<(String, String, String)> =
            self.call(&o.bus, &o.path, ACTION, "GetActions", &())?;
        if actions.is_empty() {
            return Err("bad_command: the element has no action".into());
        }
        let names: HashMap<String, i32> = actions
            .iter()
            .enumerate()
            .map(|(i, a)| (a.0.to_lowercase(), i as i32))
            .collect();
        // Only a known press-like action: the first action of an unknown
        // element could do anything (delete, expand, open a menu).
        let index = preferred
            .iter()
            .find_map(|p| names.get(*p).copied())
            .ok_or("bad_command: the element has no press action (click, press, activate, toggle, jump or open)")?;
        let ok: bool = self.call(&o.bus, &o.path, ACTION, "DoAction", &(index,))?;
        if ok {
            Ok(())
        } else {
            Err("bad_command: the action was refused".into())
        }
    }

    fn grab_focus(&mut self, o: &ObjRef) -> Result<(), String> {
        let ok: bool = self.call(&o.bus, &o.path, COMPONENT, "GrabFocus", &())?;
        if ok {
            Ok(())
        } else {
            Err("bad_command: focus was refused".into())
        }
    }

    fn insert_text(&mut self, o: &ObjRef, text: &str) -> Result<(), String> {
        let caret: i32 = self.prop(&o.bus, &o.path, TEXT, "CaretOffset").unwrap_or(-1);
        let position = if caret >= 0 {
            caret
        } else {
            self.prop(&o.bus, &o.path, TEXT, "CharacterCount").unwrap_or(0)
        };
        let length = text.chars().count() as i32;
        let ok: bool = self
            .call(&o.bus, &o.path, EDITABLE, "InsertText", &(position, text, length))?;
        if ok {
            Ok(())
        } else {
            Err("bad_command: the field refused the text".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn win(pid: u32, title: &str, at: [f64; 2], size: [f64; 2], xwayland: bool) -> hypr::Window {
        hypr::Window {
            address: String::new(),
            at,
            size,
            pid,
            title: title.into(),
            class: "app".into(),
            mapped: true,
            hidden: false,
            xwayland,
            stable_id: "1".into(),
        }
    }

    #[test]
    fn a_gtk4_entry_is_a_field_not_a_group() {
        // GTK4 says "text box"; upstream's map only knows "entry"/"text".
        assert_eq!(walk_role_name("text box"), "entry");
        assert_eq!(freefall_linux::atspi::role(walk_role_name("text box")).0, "field");
        assert_eq!(walk_role_name("password text"), "password text");
        assert_eq!(walk_role_name("button"), "button");
    }

    #[test]
    fn a_toplevel_is_matched_by_size_and_title() {
        let a = win(7, "Inbox", [100.0, 50.0], [800.0, 600.0], false);
        let b = win(7, "Settings", [0.0, 0.0], [400.0, 300.0], false);
        let ws = [&a, &b];
        assert_eq!(pick_window(&ws, "Inbox", 800.0, 600.0), Some(&a));
        assert_eq!(pick_window(&ws, "Settings", 400.0, 300.0), Some(&b));
    }

    #[test]
    fn a_title_that_changed_falls_back_to_a_unique_size() {
        let a = win(7, "New title", [10.0, 20.0], [800.0, 600.0], false);
        let b = win(7, "Other", [0.0, 0.0], [400.0, 300.0], false);
        assert_eq!(pick_window(&[&a, &b], "Old title", 800.0, 600.0), Some(&a));
    }

    #[test]
    fn two_identical_sizes_and_no_title_match_are_refused() {
        // A guess would put every element of one window over the other.
        let a = win(7, "A", [0.0, 0.0], [800.0, 600.0], false);
        let b = win(7, "B", [900.0, 0.0], [800.0, 600.0], false);
        assert_eq!(pick_window(&[&a, &b], "C", 800.0, 600.0), None);
    }

    #[test]
    fn a_dialog_does_not_borrow_the_main_windows_place() {
        let main = win(7, "Inbox", [0.0, 0.0], [800.0, 600.0], false);
        assert_eq!(pick_window(&[&main], "Save as", 400.0, 200.0), None);
    }

    #[test]
    fn xwayland_windows_keep_their_screen_extents() {
        let x = win(7, "Legacy", [0.0, 0.0], [800.0, 600.0], true);
        let p = pick_window(&[&x], "Legacy", 800.0, 600.0).map(|w| {
            if w.xwayland {
                Placement::Screen
            } else {
                Placement::Native {
                    x: w.at[0],
                    y: w.at[1],
                }
            }
        });
        assert_eq!(p, Some(Placement::Screen));
    }
}
