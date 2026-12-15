//! One client session with the brain: send frames and element tables, run the
//! brain's commands through the mode gate, answer confirmations and queries.
//!
//! Defaults are the safe ones: dry-run mode (plan, post nothing), full-screen
//! capture unless the user picks Private mode, confirmations denied by a
//! client without UI, Esc twice stops everything.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::backend::{AxAction, Backends};
use crate::lines::{self, Line};
use crate::media::{self, MediaKind};
use crate::plan::{self, Mapping};
use crate::privacy::{self, AxNode, CaptureScope, FrameGuard, TargetBinding};
use crate::protocol::*;
use crate::safety::{self, ConfirmPolicy, Decision, InputArbiter, UserEvent};
use crate::transport::{Incoming, Transport};

#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// `client` in session.create, e.g. "freefall-windows/0.1".
    pub client_name: String,
    pub mode: Mode,
    pub scope: CaptureScope,
    pub drive_consent: bool,
    pub confirm: ConfirmPolicy,
    /// `platform` in session.create (macos, windows, linux): the brain plans
    /// ctrl shortcuts on Windows and Linux. From the client name by default.
    pub platform: Option<String>,
}

impl ClientConfig {
    pub fn new(client_name: &str) -> Self {
        ClientConfig {
            client_name: client_name.to_string(),
            mode: Mode::DryRun,
            scope: CaptureScope::FullScreen { display: 1 },
            drive_consent: false,
            confirm: ConfirmPolicy::Deny,
            platform: platform_of(client_name).map(str::to_string),
        }
    }
}

/// Drains the user's input since the last call (the OS monitor).
pub type UserMonitor = Box<dyn FnMut() -> Vec<UserEvent>>;

const KEEP_FRAMES: usize = 16;
const KEEP_TABLES: usize = 8;

pub struct Client<T: Transport> {
    pub cfg: ClientConfig,
    t: T,
    b: Backends,
    started: Instant,
    ids: u64,
    pub session: Option<String>,
    seq: u32,
    frames: VecDeque<(u32, Mapping)>,
    guard: FrameGuard,
    tables: VecDeque<(String, Vec<AxElement>)>,
    last_table: Option<(Vec<AxElement>, [u32; 2])>,
    table_serial: u32,
    arbiter: InputArbiter,
    in_flight: Vec<String>,
    stopped: bool,
    /// The OS user-input monitor (low-level hooks on Windows), polled between
    /// brain messages and before every command, so takeover and Esc twice
    /// fire while a batch runs.
    monitor: Option<UserMonitor>,
    /// Local-only notes (never sent to the brain or a model).
    pub log: Vec<String>,
    pub said: Vec<String>,
    pub labels: Vec<String>,
    pub results: Vec<CommandResult>,
    /// Keyboard focus last read from the target's tree (see `note_focus`).
    ax_focus: Option<AxFocus>,
    /// Whether the last `client.state` carried focus: a clearing report is
    /// owed when focus disappears, and silence otherwise (the brain keeps
    /// the last report, and its serial checks reject it once stale).
    focus_sent: bool,
    /// Last command run, named in focus reports so the brain can tell a
    /// report read after that command from one read before it.
    last_cmd_id: Option<String>,
}

impl<T: Transport> Client<T> {
    pub fn new(cfg: ClientConfig, t: T, b: Backends) -> Self {
        let guard = FrameGuard::new(&cfg.scope);
        Client {
            cfg,
            t,
            b,
            started: Instant::now(),
            ids: 0,
            session: None,
            seq: 0,
            frames: VecDeque::new(),
            guard,
            tables: VecDeque::new(),
            last_table: None,
            table_serial: 0,
            arbiter: InputArbiter::new(),
            in_flight: Vec::new(),
            stopped: false,
            monitor: None,
            log: Vec::new(),
            said: Vec::new(),
            labels: Vec::new(),
            results: Vec::new(),
            ax_focus: None,
            focus_sent: false,
            last_cmd_id: None,
        }
    }

    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    fn send(&mut self, kind: &str, data: &impl Serialize) -> Result<(), String> {
        self.ids += 1;
        let text = encode(kind, self.session.as_deref(), self.now(), self.ids, data);
        self.t.send_text(text)
    }

    fn binding(&self) -> Option<TargetBinding> {
        self.cfg.scope.binding()
    }

    /// Send `session.create` and wait for `session.created`.
    pub fn start(&mut self, timeout: Duration) -> Result<SessionCreated, String> {
        let mut modes = vec![Mode::DryRun];
        if self.cfg.mode != Mode::DryRun {
            modes.push(self.cfg.mode);
        }
        let target_app = match &self.cfg.scope {
            CaptureScope::Private { name, .. } => Some(name.clone()),
            CaptureScope::FullScreen { .. } => None,
        };
        let mut capabilities = vec![CAPABILITIES[0].to_string()];
        if target_app.is_some() {
            capabilities.push(CAPABILITIES[1].to_string()); // element tables need a bound target
        }
        let create = SessionCreate {
            client: self.cfg.client_name.clone(),
            displays: self.b.capture.displays(),
            modes,
            mode: self.cfg.mode,
            input_backend: if self.cfg.mode.posts_nothing() {
                "dry-run".into()
            } else {
                self.b.input.name().into()
            },
            target_app,
            capabilities,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            platform: self.cfg.platform.clone(),
        };
        self.send(ev::SESSION_CREATE, &create)?;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(BrainEvent::SessionCreated(c)) = self.pump(deadline - Instant::now())? {
                return Ok(c);
            }
        }
        Err("no session.created from the brain".into())
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.send(ev::INPUT_TEXT_APPEND, &json!({ "text": text }))
    }

    /// Like `send_text`, with the pointer the user was holding when they
    /// spoke/typed: instant commands ("click") land there. Global points.
    pub fn send_text_with_pointer(
        &mut self,
        text: &str,
        pointer: Option<Point>,
    ) -> Result<(), String> {
        self.send(ev::INPUT_TEXT_APPEND, &json!({ "text": text, "pointer": pointer }))
    }

    /// One chunk of push-to-talk PCM (24 kHz mono s16) for the brain to
    /// buffer until `send_audio_end`. An odd byte count is refused here
    /// rather than discarding the whole utterance brain-side.
    pub fn send_audio_chunk(&mut self, pcm: &[u8], seq: u32) -> Result<(), String> {
        if pcm.len() % 2 == 1 {
            return Err("bad_command: odd PCM byte count".into());
        }
        self.t
            .send_binary(media::encode(MediaKind::AudioIn, self.now(), seq, pcm))
    }

    /// End one push-to-talk utterance: the brain transcribes everything
    /// buffered so far and starts a task from the transcript (or answers
    /// with an audio error when it heard nothing).
    pub fn send_audio_end(&mut self) -> Result<(), String> {
        self.send(ev::INPUT_AUDIO_END, &json!({}))
    }

    /// Capture and send one frame if the scope allows it, then the target's
    /// element table (Private mode). Returns whether a frame was sent.
    pub fn capture_once(&mut self) -> Result<bool, String> {
        if self.stopped || self.guard.tripped().is_some() {
            return Ok(false);
        }
        let display = self.cfg.scope.display();
        let bounds = self.b.capture.display_bounds(display).ok_or("unknown display")?;
        let windows = self.b.capture.windows();
        let plan = match privacy::plan_capture(&self.cfg.scope, bounds, &windows) {
            Ok(p) => p,
            Err(why) => {
                self.log.push(format!("no frame: {why:?}"));
                return Ok(false);
            }
        };
        let frame = self.b.capture.grab(display, &plan)?;
        if !self.guard.allow(frame.owner, self.b.probe.as_ref()) {
            self.log
                .push(format!("capture stopped: {}", self.guard.tripped().unwrap_or("guard")));
            return Ok(false);
        }
        if frame.unchanged {
            // Change-gated heartbeat: same pixels as the last frame sent,
            // so send only meta on that frame's seq (changed_rect [] =
            // unchanged). The brain's ring keeps the picture it has; no
            // table or focus report is refreshed (nothing moved).
            if self.seq == 0 {
                self.log
                    .push("backend claimed an unchanged first frame; holding".into());
                return Ok(false);
            }
            let meta = FrameMeta {
                seq: self.seq,
                width: frame.width,
                height: frame.height,
                display,
                scale: frame.width as f64 / plan.region[2],
                changed_rect: Some(Vec::new()),
                region: plan.keep.is_some().then_some(plan.region),
                windows: plan.windows,
            };
            self.send(ev::FRAME_META, &meta)?;
            return Ok(true);
        }
        self.seq += 1;
        let seq = self.seq;
        let size = [frame.width, frame.height];
        self.t
            .send_binary(media::encode(MediaKind::ScreenFrame, self.now(), seq, &frame.jpeg))?;
        let private = plan.keep.is_some();
        let meta = FrameMeta {
            seq,
            width: frame.width,
            height: frame.height,
            display,
            scale: frame.width as f64 / plan.region[2],
            changed_rect: None,
            region: private.then_some(plan.region),
            windows: plan.windows,
        };
        self.send(ev::FRAME_META, &meta)?;
        self.frames.push_back((
            seq,
            Mapping {
                region: plan.region,
                frame: size,
            },
        ));
        while self.frames.len() > KEEP_FRAMES {
            self.frames.pop_front();
        }
        if let Some(target) = self.binding() {
            self.send_table(target, seq, plan.region, size)?;
            self.send_focus_state(target)?;
        }
        Ok(true)
    }

    fn send_table(&mut self, target: TargetBinding, seq: u32, region: [f64; 4], size: [u32; 2]) -> Result<(), String> {
        let tree = self.b.ax.tree(target, region, size)?;
        self.note_focus(&tree);
        let (elements, truncated) = privacy::element_table(&tree, target, size);
        if self.last_table.as_ref() == Some(&(elements.clone(), size))
            && let Some((table, _)) = self.tables.back()
        {
            let table = table.clone();
            return self.send(
                ev::AX_ELEMENTS,
                &AxElements {
                    table,
                    frame_seq: seq,
                    frame: size,
                    elements: None,
                    truncated: None,
                    unchanged: Some(true),
                },
            );
        }
        self.table_serial += 1;
        let table = format!("t{}", self.table_serial);
        self.tables.push_back((table.clone(), elements.clone()));
        while self.tables.len() > KEEP_TABLES {
            self.tables.pop_front();
        }
        self.last_table = Some((elements.clone(), size));
        self.send(
            ev::AX_ELEMENTS,
            &AxElements {
                table,
                frame_seq: seq,
                frame: size,
                elements: Some(elements),
                truncated: truncated.then_some(true),
                unchanged: None,
            },
        )
    }

    /// Receive and handle at most one message.
    pub fn pump(&mut self, timeout: Duration) -> Result<Option<BrainEvent>, String> {
        let text = match self.t.recv(timeout)? {
            None | Some(Incoming::Binary(_)) => return Ok(None), // agent voice: not in this skeleton
            Some(Incoming::Closed) => return Err("brain closed the session".into()),
            Some(Incoming::Text(t)) => t,
        };
        let event = BrainEvent::parse(&text)?;
        self.handle(&event)?;
        Ok(Some(event))
    }

    fn handle(&mut self, event: &BrainEvent) -> Result<(), String> {
        match event {
            BrainEvent::SessionCreated(c) => self.session = Some(c.session.clone()),
            BrainEvent::Label(l) => self.labels.push(l.label.clone()),
            BrainEvent::Say(s) => self.said.push(s.text.clone()),
            BrainEvent::Error(e) => self.log.push(format!("brain error {}: {}", e.code, e.message)),
            BrainEvent::Commands(c) => {
                let mut results: Vec<CommandResult> = Vec::new();
                for (i, cmd) in c.cmds.iter().enumerate() {
                    // In flight: this command and the ones after it.
                    self.in_flight = c.cmds[i..].iter().map(|c| c.cmd_id.clone()).collect();
                    // The user moves first: a takeover or Esc twice since the
                    // last command NACKs the rest, which then never run.
                    if self.poll_user()? != Decision::Ignore {
                        let at = self.now();
                        results.extend(c.cmds[i..].iter().map(|c| CommandResult {
                            cmd_id: c.cmd_id.clone(),
                            ok: false,
                            at,
                            error: Some("bad_command: interrupted by the user".into()),
                            observed: None,
                        }));
                        break;
                    }
                    results.push(self.execute(cmd));
                }
                self.in_flight.clear();
                self.results.extend(results.iter().cloned());
                self.send(ev::COMMAND_RESULTS, &CommandResults { results })?;
            }
            BrainEvent::ConfirmRequest(r) => {
                let approved = self.cfg.confirm == ConfirmPolicy::Approve && !self.stopped;
                self.log.push(format!("confirm {:?}: {}", approved, r.summary));
                self.send(
                    ev::CONFIRM_REPLY,
                    &ConfirmReply {
                        confirm_id: r.confirm_id.clone(),
                        approved,
                    },
                )?;
            }
            BrainEvent::AxQuery(q) => {
                // Only the bound target's elements; without one, nothing (no other app is read).
                let (elements, frame) = match (self.binding(), self.frames.back().map(|(_, m)| *m)) {
                    (Some(target), Some(m)) => {
                        let tree = self.b.ax.tree(target, m.region, m.frame)?;
                        self.note_focus(&tree);
                        (privacy::element_table(&tree, target, m.frame).0, Some(m.frame))
                    }
                    _ => (Vec::new(), None),
                };
                let app = match &self.cfg.scope {
                    CaptureScope::Private { name, .. } => Some(name.clone()),
                    CaptureScope::FullScreen { .. } => None,
                };
                self.send(
                    ev::AX_RESULT,
                    &AxResult {
                        query_id: q.query_id.clone(),
                        app,
                        elements,
                        frame,
                    },
                )?;
            }
            BrainEvent::TaskUpdated(_) | BrainEvent::Other(_) => {}
        }
        Ok(())
    }

    fn execute(&mut self, c: &WireCommand) -> CommandResult {
        self.last_cmd_id = Some(c.cmd_id.clone());
        let outcome = self.run(c);
        let at = self.now();
        match outcome {
            Ok(observed) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: true,
                at,
                error: None,
                observed: Some(observed),
            },
            Err(error) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: false,
                at,
                error: Some(error),
                observed: None,
            },
        }
    }

    fn run(&mut self, c: &WireCommand) -> Result<Value, String> {
        if self.stopped {
            return Err("bad_command: stopped by the user".into());
        }
        let line = lines::parse(&c.line).map_err(|e| format!("bad_command: {e}"))?;
        if !line.posts_input() {
            return Ok(json!({ "via": "noop" }));
        }
        let target = self.binding();
        safety::check_mode(self.cfg.mode, c.mode, self.cfg.drive_consent, target.is_some())?;
        if line.is_element() {
            return self.run_element(c, &line);
        }
        if matches!(&line, Line::Release { key } if key == "all") {
            if self.cfg.mode == Mode::DryRun {
                return Ok(json!({ "via": "dry-run", "planned": ["release all"] }));
            }
            let released = self.release_input();
            return Ok(json!({ "via": "hid-events", "released": released }));
        }
        if let Line::Open { target } = &line {
            return self.open(target);
        }
        let seq = c.frame_seq.or(c.seq).ok_or("no_frame_mapping")?;
        let mapping = self
            .frames
            .iter()
            .find(|(s, _)| *s == seq)
            .map(|(_, m)| *m)
            .ok_or("no_frame_mapping")?;
        let events = plan::plan(&line, &mapping)?;
        if self.cfg.mode == Mode::DryRun {
            let planned: Vec<String> = events.iter().map(ToString::to_string).collect();
            return Ok(json!({ "via": "dry-run", "planned": planned }));
        }
        match self.b.input.post(&events, self.cfg.mode, target) {
            Ok(via) => Ok(json!({ "via": via })),
            Err(e) => {
                // Part of the events may have gone out: let go of anything
                // the agent still holds before reporting the failure.
                let released = self.release_input();
                if !released.is_empty() {
                    self.log.push(format!("released after a failed post: {released:?}"));
                }
                Err(e)
            }
        }
    }

    /// Let go of every key and button the agent holds (drive mode). Returns
    /// the names released; a failure is logged, never fatal.
    pub fn release_input(&mut self) -> Vec<String> {
        if self.cfg.mode.posts_nothing() {
            return Vec::new();
        }
        match self.b.input.release_all() {
            Ok(names) => names,
            Err(e) => {
                self.log.push(format!("release failed: {e}"));
                Vec::new()
            }
        }
    }

    /// The OS user-input monitor, polled between brain messages and before
    /// every command.
    pub fn set_user_monitor(&mut self, monitor: UserMonitor) {
        self.monitor = Some(monitor);
    }

    /// Feed everything the user did since the last poll to the session.
    /// Returns the strongest decision (KillAll over Interrupt over Ignore).
    pub fn poll_user(&mut self) -> Result<Decision, String> {
        let events = match self.monitor.as_mut() {
            Some(m) => m(),
            None => return Ok(Decision::Ignore),
        };
        let mut strongest = Decision::Ignore;
        for e in events {
            match self.on_user_event(e)? {
                Decision::KillAll => strongest = Decision::KillAll,
                Decision::Interrupt if strongest == Decision::Ignore => strongest = Decision::Interrupt,
                _ => {}
            }
        }
        Ok(strongest)
    }

    /// `open "name"`: no input events. A session with a target app opens only
    /// that app (`Notepad` is `notepad.exe`). Dry-run plans it; the clients
    /// have no launcher yet, so acting says so instead of acknowledging it.
    fn open(&self, name: &str) -> Result<Value, String> {
        let app = |s: &str| s.trim().to_lowercase().trim_end_matches(".exe").to_string();
        if let CaptureScope::Private { name: target, .. } = &self.cfg.scope
            && app(name) != app(target)
        {
            return Err("off_target_app".into());
        }
        if self.cfg.mode == Mode::DryRun {
            return Ok(json!({ "via": "dry-run", "planned": ["open"] }));
        }
        Err("bad_command: this client cannot open apps or folders yet".into())
    }

    fn run_element(&mut self, c: &WireCommand, line: &Line) -> Result<Value, String> {
        let target = self.binding().ok_or("no_target_app")?;
        let r = c.element.as_ref().ok_or("bad_command: element line without a table")?;
        let n = match line {
            Line::PressElement { n } | Line::TypeElement { n, .. } | Line::FocusElement { n } => *n,
            _ => unreachable!(),
        };
        if n != r.n {
            return Err("bad_command: element id differs from the table reference".into());
        }
        let (_, table) = self.tables.iter().find(|(t, _)| *t == r.table).ok_or("stale_target")?;
        let el = table.iter().find(|e| e.n == Some(n)).cloned().ok_or("stale_target")?;
        // Re-read: the element must still be there with the same role, name and frame.
        let m = self.frames.back().map(|(_, m)| *m).ok_or("no_frame_mapping")?;
        let tree = self.b.ax.tree(target, m.region, m.frame)?;
        self.note_focus(&tree);
        let (now, _) = privacy::element_table(&tree, target, m.frame);
        let same = |e: &AxElement| {
            e.role == el.role
                && (
                    e.title.as_ref(),
                    e.label.as_ref(),
                    e.placeholder.as_ref(),
                    e.id.as_ref(),
                ) == (
                    el.title.as_ref(),
                    el.label.as_ref(),
                    el.placeholder.as_ref(),
                    el.id.as_ref(),
                )
                && (e.x - el.x).abs() <= 1
                && (e.y - el.y).abs() <= 1
                && (e.w - el.w).abs() <= 1
                && (e.h - el.h).abs() <= 1
        };
        let current = now.into_iter().find(same).ok_or("stale_target")?;
        let action = match line {
            Line::PressElement { .. } => AxAction::Press,
            Line::FocusElement { .. } => AxAction::Focus,
            Line::TypeElement { text, .. } => AxAction::Insert(text.clone()),
            _ => unreachable!(),
        };
        if current.enabled == Some(false) && action != AxAction::Focus {
            return Err("element_disabled".into());
        }
        let read_back = json!({ "role": current.role, "title": current.title, "label": current.label });
        if self.cfg.mode == Mode::DryRun {
            let verb = match action {
                AxAction::Press => "press",
                AxAction::Focus => "focus",
                AxAction::Insert(_) => "insert",
            };
            return Ok(json!({ "via": "dry-run", "planned": [format!("ax {verb} #{n}")], "element": read_back }));
        }
        let via = self.b.ax.act(target, &current, &action)?;
        Ok(json!({ "via": via, "element": read_back }))
    }

    /// Feed one user input event from the OS monitor. Esc twice stops the
    /// session for good; other user input NACKs what is in flight.
    ///
    /// Takeover follows the macOS client: it applies while commands are in
    /// flight or the agent holds a key or button, and not in background or
    /// guide mode (the user keeps working elsewhere there). Esc twice applies
    /// in every mode. Both let go of whatever the agent holds.
    pub fn on_user_event(&mut self, e: UserEvent) -> Result<Decision, String> {
        let interrupts = !matches!(self.cfg.mode, Mode::Background | Mode::Guide);
        let busy = interrupts && (!self.in_flight.is_empty() || !self.b.input.held().is_empty());
        let d = self.arbiter.observe(e, busy);
        let scope = match d {
            Decision::Ignore => return Ok(d),
            Decision::Interrupt => NackScope::UserInput,
            Decision::KillAll => {
                self.stopped = true;
                NackScope::Escape
            }
        };
        let released = self.release_input();
        let nack = InputNack {
            scope,
            cmd_ids: self.in_flight.clone(),
            released,
        };
        self.send(ev::INPUT_NACK, &nack)?;
        Ok(d)
    }

    /// Remember the keyboard focus in a tree just read, with the last
    /// command run before the read. The brain rejects a report read before
    /// its last focus-moving line and one arriving under 1.2 s after it, so
    /// reports refresh on every frame (see `send_focus_state`).
    fn note_focus(&mut self, roots: &[AxNode]) {
        self.ax_focus = focused_in(roots, self.last_cmd_id.clone());
    }

    /// `client.state` after a frame, carrying the target's keyboard focus
    /// for the gate's Space/Return floor. Sent while focus is present (the
    /// brain only accepts a report arriving 1.2 s after its last
    /// focus-moving line, so reports refresh with frames), once more when
    /// focus disappears (which clears the brain's), and not otherwise.
    /// The pointer is unknown to a headless client (0,0 placeholder; no
    /// mode that needs a real pointer runs headless).
    fn send_focus_state(&mut self, target: TargetBinding) -> Result<(), String> {
        if self.ax_focus.is_none() && !self.focus_sent {
            return Ok(());
        }
        let held = self.b.input.held();
        self.send_state(held, Point { x: 0.0, y: 0.0 }, Some(target))?;
        self.focus_sent = self.ax_focus.is_some();
        Ok(())
    }

    /// `client.state` with the pointer and held keys. `frontmost` is the
    /// frontmost app instance; only the target's name is ever sent.
    pub fn send_state(
        &mut self,
        held: Vec<String>,
        pointer: Point,
        frontmost: Option<TargetBinding>,
    ) -> Result<(), String> {
        let state = ClientState {
            held,
            frontmost_app: privacy::frontmost_for_wire(frontmost, &self.cfg.scope),
            pointer,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            ax_focus: self.ax_focus.clone(),
        };
        self.send(ev::CLIENT_STATE, &state)
    }
}

/// The focused element of a tree read, named for the gate's Space/Return
/// floor: role and title, the enclosing window/dialog title as context, and
/// the last command run when the tree was read. Protected text is never
/// reported (its focus stays unknown, so the gate asks, as it should).
fn focused_in(nodes: &[AxNode], after_cmd: Option<String>) -> Option<AxFocus> {
    fn walk(n: &AxNode, context: Option<String>, after_cmd: &Option<String>) -> Option<AxFocus> {
        if n.secure {
            return None;
        }
        if n.focused {
            // The schema's name chain: title, label, placeholder, id, else
            // the nearest named ancestor (here: the window/dialog context).
            let title = n
                .title
                .clone()
                .or_else(|| n.label.clone())
                .or_else(|| n.placeholder.clone())
                .or_else(|| n.id.clone())
                .or_else(|| context.clone())
                .unwrap_or_default();
            return Some(AxFocus {
                role: n.role.clone(),
                title,
                context: context.filter(|c| Some(c) != n.title.as_ref()),
                after_cmd: after_cmd.clone(),
            });
        }
        let context = if matches!(n.role.as_str(), "window" | "dialog") {
            n.title.clone().or(context)
        } else {
            context
        };
        n.children.iter().find_map(|c| walk(c, context.clone(), after_cmd))
    }
    nodes.iter().find_map(|n| walk(n, None, &after_cmd))
}

/// Exit, an error or a panic: never leave a key or button down.
impl<T: Transport> Drop for Client<T> {
    fn drop(&mut self) {
        let _ = self.release_input();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(role: &str, title: Option<&str>) -> AxNode {
        AxNode {
            role: role.into(),
            title: title.map(str::to_string),
            enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn focused_in_names_the_focused_node_and_its_window() {
        let mut field = node("field", None);
        field.focused = true;
        let win = AxNode {
            role: "window".into(),
            title: Some("Compose".into()),
            enabled: true,
            children: vec![field],
            ..Default::default()
        };
        let f = focused_in(&[win], Some("c_000000000007".into())).unwrap();
        assert_eq!(f.role, "field");
        assert_eq!(f.title, "Compose", "unnamed: nearest named ancestor");
        assert_eq!(f.context.as_deref(), Some("Compose"));
        assert_eq!(f.after_cmd.as_deref(), Some("c_000000000007"));
    }

    #[test]
    fn focused_in_prefers_the_elements_own_name() {
        let mut btn = node("button", Some("Delete selected"));
        btn.focused = true;
        let f = focused_in(&[btn], None).unwrap();
        assert_eq!(f.title, "Delete selected");
        assert_eq!(f.context, None);
    }

    #[test]
    fn focused_in_never_reports_protected_text() {
        let mut pw = node("field", Some("Password"));
        pw.focused = true;
        pw.secure = true;
        assert!(focused_in(&[pw], None).is_none());
    }

    #[test]
    fn focused_in_is_none_without_a_focused_node() {
        assert!(focused_in(&[node("window", Some("Inbox"))], None).is_none());
    }

    /// An ax backend whose tree always has one focused field.
    struct FocusAx;
    impl crate::backend::Accessibility for FocusAx {
        fn tree(
            &mut self,
            target: TargetBinding,
            _region: [f64; 4],
            _frame: [u32; 2],
        ) -> Result<Vec<AxNode>, String> {
            let mut field = node("field", Some("Name"));
            field.focused = true;
            field.owner = Some(target);
            field.rect = [10, 10, 100, 20];
            field.enabled = true;
            Ok(vec![AxNode {
                role: "window".into(),
                title: Some("Compose".into()),
                owner: Some(target),
                enabled: true,
                children: vec![field],
                ..Default::default()
            }])
        }
        fn act(
            &mut self,
            _t: TargetBinding,
            _e: &AxElement,
            _a: &crate::backend::AxAction,
        ) -> Result<&'static str, String> {
            Err("unused".into())
        }
    }

    #[test]
    fn audio_chunks_go_out_as_audio_media_then_end() {
        use crate::fakes;
        use crate::media::{self, MediaKind};
        use crate::transport::{Incoming, Transport, mem_pair};
        let (client_end, mut brain) = mem_pair();
        let (backends, _h) = fakes::backends(None);
        let mut c = Client::new(ClientConfig::new("freefall-test/0.1"), client_end, backends);
        c.send_audio_chunk(&[1, 0, 2, 0], 7).unwrap();
        assert!(c.send_audio_chunk(&[1], 8).is_err(), "odd PCM is refused client-side");
        c.send_audio_end().unwrap();
        match brain.recv(Duration::from_secs(1)).unwrap().expect("chunk frame") {
            Incoming::Binary(b) => {
                let (kind, _ts, seq, payload) = media::decode(&b).unwrap();
                assert_eq!(kind, MediaKind::AudioIn);
                assert_eq!(seq, 7);
                assert_eq!(payload, [1, 0, 2, 0]);
            }
            other => panic!("expected the audio chunk, got {other:?}"),
        }
        match brain.recv(Duration::from_secs(1)).unwrap().expect("end event") {
            Incoming::Text(t) => {
                let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                assert_eq!(v["type"], ev::INPUT_AUDIO_END);
            }
            other => panic!("expected input.audio.end, got {other:?}"),
        }
    }

    /// Capture stub: real frame, unchanged frame, real frame.
    struct GateCapture {
        calls: usize,
    }
    impl crate::backend::Capture for GateCapture {
        fn displays(&self) -> Vec<DisplayInfo> {
            vec![DisplayInfo {
                id: 1,
                width_pt: 800.0,
                height_pt: 600.0,
                scale: 1.0,
                origin: [0.0, 0.0],
            }]
        }
        fn display_bounds(&self, _d: u32) -> Option<[f64; 4]> {
            Some([0.0, 0.0, 800.0, 600.0])
        }
        fn windows(&self) -> Vec<crate::privacy::WindowInfo> {
            Vec::new()
        }
        fn grab(
            &mut self,
            _d: u32,
            _p: &crate::privacy::CapturePlan,
        ) -> Result<crate::backend::Frame, String> {
            use crate::backend::Frame;
            self.calls += 1;
            Ok(match self.calls {
                2 => Frame {
                    jpeg: Vec::new(),
                    width: 800,
                    height: 600,
                    owner: None,
                    unchanged: true,
                },
                n => Frame {
                    jpeg: vec![n as u8],
                    width: 800,
                    height: 600,
                    owner: None,
                    unchanged: false,
                },
            })
        }
    }

    #[test]
    fn an_unchanged_frame_sends_only_a_heartbeat_meta() {
        use crate::fakes;
        use crate::media;
        use crate::transport::{Incoming, Transport, mem_pair};
        let (client_end, mut brain) = mem_pair();
        let (mut backends, _h) = fakes::backends(None);
        backends.capture = Box::new(GateCapture { calls: 0 });
        let mut c = Client::new(ClientConfig::new("freefall-test/0.1"), client_end, backends);
        c.session = Some("s_1".into());
        for _ in 0..3 {
            assert!(c.capture_once().unwrap());
        }
        // Wire: binary, meta, meta(heartbeat), binary, meta. The heartbeat
        // carries the first frame's seq and an empty changed_rect, and no
        // binary frame is sent for the unchanged grab.
        let mut seen: Vec<String> = Vec::new();
        let mut metas: Vec<serde_json::Value> = Vec::new();
        for _ in 0..5 {
            match brain.recv(Duration::from_secs(1)).unwrap().expect("wire message") {
                Incoming::Binary(b) => {
                    let (_k, _ts, seq, _p) = media::decode(&b).unwrap();
                    seen.push(format!("binary:{seq}"));
                }
                Incoming::Text(t) => {
                    let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                    assert_eq!(v["type"], ev::FRAME_META);
                    metas.push(v["data"].clone());
                    seen.push(format!("meta:{}", v["data"]["seq"]));
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert_eq!(seen, ["binary:1", "meta:1", "meta:1", "binary:2", "meta:2"]);
        assert_eq!(metas[1]["changed_rect"], serde_json::json!([]));
        assert_ne!(metas[0]["changed_rect"], serde_json::json!([]));
        assert_eq!(metas[2]["seq"], 2);
    }

    #[test]
    fn a_private_frame_reports_keyboard_focus_to_the_brain() {
        use crate::fakes;
        use crate::transport::{Incoming, Transport, mem_pair};
        let target = TargetBinding { pid: 4242, start_time: 1 };
        let (client_end, mut brain) = mem_pair();
        let (mut backends, _handles) = fakes::backends(Some(target));
        backends.ax = Box::new(FocusAx);
        let mut cfg = ClientConfig::new("freefall-test/0.1");
        cfg.mode = Mode::Background;
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: target,
            name: "FixtureApp".into(),
        };
        let mut c = Client::new(cfg, client_end, backends);
        // No session.created: capture_once does not need one to send frames.
        c.session = Some("s_1".into());
        assert!(c.capture_once().unwrap());
        // Drain until the client.state that follows the frame and table.
        let mut found = None;
        for _ in 0..8 {
            match brain.recv(Duration::from_millis(200)).unwrap() {
                Some(Incoming::Text(t)) => {
                    let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                    if v["type"] == ev::CLIENT_STATE {
                        found = Some(v["data"].clone());
                        break;
                    }
                }
                Some(_) => continue,
                None => break,
            }
        }
        let data = found.expect("client.state with ax_focus");
        assert_eq!(data["ax_focus"]["role"], "field");
        assert_eq!(data["ax_focus"]["title"], "Name");
        assert_eq!(data["ax_focus"]["context"], "Compose");
        // No command has run yet, so no after_cmd is claimed.
        assert!(data["ax_focus"].get("after_cmd").is_none(), "{data}");
    }
}
