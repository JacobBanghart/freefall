//! The core's OS seams on Android, through the accessibility service
//! (ferrotwin-accessibility): one window's screenshot for capture, its node
//! tree for the element table, node actions for background mode, and touch
//! gestures plus Back and Home for drive mode.
//!
//! The session is always bound (Private mode), to one of two reaches:
//!
//! - One app: Android reads and captures only that package (`set_readable`),
//!   so no other app's pixels or names leave. Android names an app by its
//!   package, not a pid, so the binding is the package: `pid` is a hash of
//!   the package name and `start_time` is 1 while it is installed (see
//!   [`binding_for`]). A frame from another package, or after the package
//!   is gone, trips the core's frame guard as on the desktop.
//! - The whole phone: the binding stands for whichever app is in front,
//!   never Freefall itself (its screen holds Approve and Stop). An app first
//!   seen in front becomes readable, and `open "App"` launches any app. The
//!   status bar, the notification shade and the keyboard are system windows:
//!   they are never captured or read.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ferrotwin_accessibility as a11y;

/// Packages that are part of another app's screens: Settings' search page is
/// its own package. One app's reach takes them with it, or searching Settings
/// would leave "the app".
const COMPANIONS: &[(&str, &[&str])] = &[(
    "com.android.settings",
    &[
        "com.google.android.settings.intelligence",
        "com.android.settings.intelligence",
        // Security & privacy (Safety Center) and the permission pages.
        "com.google.android.permissioncontroller",
        "com.android.permissioncontroller",
    ],
)];

/// The packages one app's reach covers: the app and its companions.
pub fn app_packages(package: &str) -> Vec<String> {
    let mut all = vec![package.to_string()];
    for (app, extra) in COMPANIONS {
        if *app == package {
            all.extend(extra.iter().map(|p| p.to_string()));
        }
    }
    all
}

/// `pkg` is the bound `package` or one of its companions.
fn of_app(package: &str, pkg: &str) -> bool {
    pkg == package || COMPANIONS.iter().any(|(app, extra)| *app == package && extra.contains(&pkg))
}

/// When the agent's last tap or swipe ended (ms since the epoch). The floating
/// accessibility button, Freefall's Stop, sits on top of every app: a tap the
/// model aims near it presses it, and that must not stop the task.
static LAST_GESTURE_MS: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

fn mark_gesture() {
    LAST_GESTURE_MS.store(now_ms(), Ordering::Relaxed);
}

/// The agent touched the screen within the last second: an accessibility
/// button press now is its tap, not the user's Stop.
pub fn agent_just_touched() -> bool {
    now_ms().saturating_sub(LAST_GESTURE_MS.load(Ordering::Relaxed)) < 1000
}
use ferrotwin_accessibility::{
    A11yAction, A11yBounds, A11yGesture, A11yGlobalAction, A11yNode, A11yTree, A11yWindowKind,
};
use freefall_client_core::backend::{Accessibility, AxAction, Backends, Capture, Frame, Input};
use freefall_client_core::lines::Button;
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::privacy::{AxNode, CapturePlan, ProcessProbe, TargetBinding, WindowInfo};
use freefall_client_core::protocol::{AxElement, DisplayInfo, Mode};

use crate::agent::APP_ID;

/// The frame's longer side, in pixels: a phone's 2400 px screen goes as 1280.
pub const MAX_LONG_EDGE: u32 = 1280;
const JPEG_QUALITY: u8 = 80;
const SHOT_TIMEOUT: Duration = Duration::from_secs(3);
/// The first wait. Android 14+ holds its screenshot listener only weakly: a
/// garbage collection during the shot loses the answer for good (logcat:
/// "ScreenCaptureListenerWrapper consumer not alive"), and the whole session
/// loop, voice included, stood still for `SHOT_TIMEOUT`. Most often in an app
/// an update started again with no screen. A shot takes well under this.
const SHOT_FIRST_WAIT: Duration = Duration::from_millis(700);
/// A long press (`click X Y right`) holds this long; a tap is ferrotwin's.
pub const LONG_PRESS_MS: u32 = 700;
const SWIPE_MS: u32 = 300;
const GESTURE_TIMEOUT: Duration = Duration::from_secs(5);

/// The binding for an app: its package, hashed (FNV-1a) into the pid slot.
pub fn binding_for(package: &str) -> TargetBinding {
    let mut h: u32 = 0x811c_9dc5;
    for b in package.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    TargetBinding { pid: h, start_time: 1 }
}

/// What a session may see and act in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    /// One app, by package.
    App(String),
    /// Whichever app is in front, except Freefall.
    Phone,
}

/// The whole phone's binding key: no package has this name.
const PHONE_KEY: &str = "*whole-phone*";

/// What the backends share: the reach and its binding, the app last seen in
/// front (where an approved line comes back to), and the last frame's scale
/// (screen pixels per frame pixel), which turns a `scroll` line's frame
/// pixels into a swipe on the screen.
#[derive(Clone)]
pub struct Shared {
    pub reach: Reach,
    pub binding: TargetBinding,
    pub last: Rc<RefCell<Option<String>>>,
    pub scale: Rc<Cell<f64>>,
    /// Element rects (frame pixels) and roles of the last tree read, with the
    /// node each came from: how `act` finds the node the core re-checked.
    nodes: Rc<RefCell<Vec<Located>>>,
}

#[derive(Debug, Clone)]
struct Located {
    rect: [i64; 4],
    role: String,
    tree: u64,
    index: u32,
    /// The node a press clicks: itself or its nearest clickable ancestor.
    press: Option<u32>,
}

impl Shared {
    /// The app the session sees and acts in now: the bound one, or with the
    /// whole phone the app in front, once it is readable. None: nothing.
    pub fn package(&self) -> Option<String> {
        match &self.reach {
            Reach::App(p) => Some(p.clone()),
            Reach::Phone => {
                let w = front_app()?;
                let pkg = w.package_name.filter(|p| p != APP_ID)?;
                if !w.readable {
                    allow(&pkg); // the next look reads it
                    return None;
                }
                Some(pkg)
            }
        }
    }
}

impl Shared {
    /// The name of the app the session may act in when it is in front:
    /// the bound app's label, or with the whole phone the front app's (never
    /// Freefall's). The brain shows the user's notes for it.
    pub fn front_label(&self) -> Option<String> {
        let package = match &self.reach {
            Reach::App(p) => in_front(p).then(|| p.clone())?,
            Reach::Phone => self.package()?,
        };
        Some(ferrotwin_apps::label(&package).unwrap_or(package))
    }
}

/// The focused app window (an activity or dialog), if any: not the status
/// bar, the shade or the keyboard, which are system windows.
fn front_app() -> Option<a11y::A11yWindow> {
    a11y::windows()
        .into_iter()
        .find(|w| w.kind == A11yWindowKind::Application && w.focused)
}

/// Some app is on screen, Freefall's own included. Behind the lock screen, or
/// with the screen off, Android reports only its own system windows.
pub fn unlocked() -> bool {
    a11y::windows().iter().any(|w| w.kind == A11yWindowKind::Application)
}

/// Make `package` readable too (the whole phone's reach).
pub fn allow(package: &str) {
    let mut readable = a11y::readable_packages();
    if !readable.iter().any(|p| p == package) {
        readable.push(package.to_string());
        a11y::set_readable(readable);
    }
}

/// The app `name` means, from launcher entries (package, label): the label
/// or package exactly, else a label that starts with it, else one that has
/// it, the shortest first. Case and spaces at the ends don't count.
pub fn find_app(apps: &[(String, String)], name: &str) -> Option<(String, String)> {
    let want = name.trim().to_lowercase();
    if want.is_empty() {
        return None;
    }
    let pick = |test: &dyn Fn(&str, &str) -> bool| {
        apps.iter()
            .filter(|(p, l)| p != APP_ID && test(p, &l.to_lowercase()))
            .min_by_key(|(_, l)| l.len())
            .cloned()
    };
    // "Google Keep" is "Keep Notes" on the phone: without the maker's name
    // and "app", every word left in the label or the package name.
    let words: Vec<&str> = want
        .split_whitespace()
        .filter(|w| !matches!(*w, "google" | "samsung" | "microsoft" | "the" | "app"))
        .collect();
    pick(&|p, l| l == want || p == want)
        .or_else(|| pick(&|_, l| l.starts_with(&want)))
        .or_else(|| pick(&|_, l| l.contains(&want)))
        .or_else(|| {
            (!words.is_empty())
                .then(|| pick(&|p, l| words.iter().all(|w| l.contains(w) || p.split('.').any(|s| s == *w))))
                .flatten()
        })
}

/// The names of the phone's apps for the models, in alphabetical order and
/// once each. Never Freefall.
pub fn app_names(apps: impl IntoIterator<Item = (String, String)>) -> Vec<String> {
    let mut names: Vec<String> =
        apps.into_iter().filter(|(p, l)| p != APP_ID && !l.trim().is_empty()).map(|(_, l)| l).collect();
    names.sort_by_key(|n| n.to_lowercase());
    names.dedup();
    names
}

/// The launcher labels closest to `name` (at most three, best first), for
/// the planner to try when nothing matches: labels sharing the most letter
/// pairs with it. Never Freefall.
pub fn closest_apps(apps: &[(String, String)], name: &str) -> Vec<String> {
    fn pairs(s: &str) -> std::collections::HashSet<(char, char)> {
        let c: Vec<char> = s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect();
        c.windows(2).map(|w| (w[0], w[1])).collect()
    }
    let want = pairs(name);
    let mut scored: Vec<(usize, &String)> = apps
        .iter()
        .filter(|(p, _)| p != APP_ID)
        .map(|(_, l)| (pairs(l).intersection(&want).count(), l))
        .filter(|(n, _)| *n > 0)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.len().cmp(&b.1.len())));
    scored.into_iter().take(3).map(|(_, l)| l.clone()).collect()
}

pub fn backends(reach: &Reach) -> (Backends, Shared) {
    let binding = match reach {
        Reach::App(p) => binding_for(p),
        Reach::Phone => binding_for(PHONE_KEY),
    };
    let shared = Shared {
        reach: reach.clone(),
        binding,
        last: Rc::new(RefCell::new(None)),
        scale: Rc::new(Cell::new(1.0)),
        nodes: Rc::new(RefCell::new(Vec::new())),
    };
    let b = Backends {
        capture: Box::new(AndroidCapture(shared.clone())),
        ax: Box::new(AndroidAx(shared.clone())),
        input: Box::new(AndroidInput(shared.clone())),
        probe: Box::new(AndroidProbe(shared.clone())),
    };
    (b, shared)
}

/// The screen's size: the union of every window Android lists (the status
/// and navigation bars span it). 1080 x 2400 when nothing is listed yet.
fn screen() -> A11yBounds {
    let mut s = A11yBounds::default();
    for w in a11y::windows() {
        s.right = s.right.max(w.bounds.right);
        s.bottom = s.bottom.max(w.bounds.bottom);
    }
    if s.is_empty() {
        A11yBounds {
            left: 0,
            top: 0,
            right: 1080,
            bottom: 2400,
        }
    } else {
        s
    }
}

/// The bound app's windows, topmost first: its activities and dialogs.
fn target_windows(package: &str) -> Vec<a11y::A11yWindow> {
    a11y::windows()
        .into_iter()
        .filter(|w| {
            w.kind == A11yWindowKind::Application
                && w.package_name.as_deref().is_some_and(|p| of_app(package, p))
                && w.readable
        })
        .collect()
}

/// What Android reports in front, for the log when no frame comes: kind,
/// package and whether Freefall may read it, topmost first.
pub fn front_windows() -> String {
    a11y::windows()
        .into_iter()
        .take(4)
        .map(|w| {
            format!(
                "{:?} {}{}{}",
                w.kind,
                w.package_name.as_deref().unwrap_or("?"),
                if w.readable { "" } else { " unreadable" },
                if w.focused { " focused" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

fn rect(b: &A11yBounds) -> [f64; 4] {
    [b.left as f64, b.top as f64, b.width() as f64, b.height() as f64]
}

pub struct AndroidCapture(Shared);

impl Capture for AndroidCapture {
    fn displays(&self) -> Vec<DisplayInfo> {
        let s = screen();
        vec![DisplayInfo {
            id: 1,
            width_pt: s.width() as f64,
            height_pt: s.height() as f64,
            scale: 1.0,
            origin: [0.0, 0.0],
        }]
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        (display == 1).then(|| rect(&screen()))
    }

    /// Only the topmost window of the bound app: the frame is that window's
    /// screenshot, so the capture plan's region is that window.
    fn windows(&self) -> Vec<WindowInfo> {
        let Some(package) = self.0.package() else { return Vec::new() };
        target_windows(&package)
            .first()
            .map(|w| WindowInfo {
                owner: self.0.binding,
                rect: rect(&w.bounds),
                on_screen: true,
            })
            .into_iter()
            .collect()
    }

    fn grab(&mut self, _display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        let package = self.0.package().ok_or("no app Freefall may see is in front")?;
        let window = target_windows(&package)
            .into_iter()
            .next()
            .ok_or("no window of the target app")?;
        let take = |wait| {
            a11y::screenshot(
                window.id,
                MAX_LONG_EDGE,
                a11y::A11yImageFormat::Jpeg { quality: JPEG_QUALITY },
                wait,
            )
            .map_err(|e| format!("screenshot: {e}"))
        };
        let shot = match take(SHOT_FIRST_WAIT) {
            Err(e) if e.contains("in time") => {
                log::info!("freefall: screenshot lost, taking it again");
                take(SHOT_TIMEOUT)?
            }
            r => r?,
        };
        // The plan's region is the window plus the core's crop padding,
        // clipped to the screen; the shot is the window alone. Keep frame
        // pixels and screen points in step with the region the core maps.
        if shot.width > 0 {
            self.0.scale.set(plan.region[2] / shot.width as f64);
        }
        let owner = of_app(&package, &shot.package_name).then_some(self.0.binding);
        if owner.is_some() {
            *self.0.last.borrow_mut() = Some(package);
        }
        Ok(Frame {
            jpeg: shot.bytes,
            width: shot.width,
            height: shot.height,
            owner,
        })
    }
}

pub struct AndroidProbe(Shared);

impl ProcessProbe for AndroidProbe {
    fn start_time(&self, pid: u32) -> Option<u64> {
        if pid != self.0.binding.pid {
            return None;
        }
        match &self.0.reach {
            // Still installed: the package is the identity on Android.
            Reach::App(p) => ferrotwin_apps::installed(p).map(|_| self.0.binding.start_time),
            // The phone is always there.
            Reach::Phone => Some(self.0.binding.start_time),
        }
    }
}

/// A node's role in the core's vocabulary (privacy.rs CONTROLS and CONTENT).
pub fn role(n: &A11yNode) -> &'static str {
    let class = n.class_name.as_deref().unwrap_or_default();
    let short = class.rsplit('.').next().unwrap_or(class);
    if n.editable {
        return "field";
    }
    match short {
        "CheckBox" | "Switch" | "SwitchCompat" | "ToggleButton" | "CompoundButton" | "SwitchMaterial" => "checkbox",
        "RadioButton" => "radio",
        "SeekBar" | "Slider" | "RatingBar" => "slider",
        "Spinner" => "combobox",
        // A Compose toggle row: a View by class, checkable with its state.
        _ if n.checkable => "checkbox",
        _ if n.clickable || n.long_clickable => "button",
        "ImageView" | "ImageButton" if n.description.is_some() => "image",
        _ if n.text.as_deref().is_some_and(|t| !t.trim().is_empty()) => "text",
        _ if n.description.as_deref().is_some_and(|t| !t.trim().is_empty()) => "text",
        _ => "group",
    }
}

fn some(s: &Option<String>) -> Option<String> {
    s.as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| t.chars().take(200).collect())
}

/// What a nameless clickable row says: its descendants' text, joined (as
/// TalkBack reads a row). At most 120 characters.
fn inner_text(tree: &A11yTree, index: u32) -> Option<String> {
    let parts: Vec<String> = tree.subtree(index)[1..]
        .iter()
        .filter(|n| n.shown && !n.password)
        .filter_map(|n| some(&n.text).or_else(|| some(&n.description)))
        .collect();
    let joined = parts.join(" · ");
    (!joined.is_empty()).then(|| joined.chars().take(120).collect())
}

/// Screen pixels to frame pixels: `region` (screen) is shown at `frame` size.
fn to_frame(b: &A11yBounds, region: [f64; 4], frame: [u32; 2]) -> [i64; 4] {
    let sx = frame[0] as f64 / region[2].max(1.0);
    let sy = frame[1] as f64 / region[3].max(1.0);
    let x = ((b.left as f64 - region[0]) * sx).round() as i64;
    let y = ((b.top as f64 - region[1]) * sy).round() as i64;
    [
        x,
        y,
        (b.width() as f64 * sx).round() as i64,
        (b.height() as f64 * sy).round() as i64,
    ]
}

/// One window's tree as the core's nodes, with where each came from. Nodes
/// that aren't shown, or have no area, are left out with their subtrees;
/// password fields are marked secure (the core drops them and everything
/// under them) and their text is never read.
pub fn convert(
    tree: &A11yTree,
    owner: TargetBinding,
    region: [f64; 4],
    frame: [u32; 2],
) -> (Vec<AxNode>, Vec<(AxNode, u64, u32, Option<u32>)>) {
    let mut flat = Vec::new();
    fn build(
        tree: &A11yTree,
        index: u32,
        owner: TargetBinding,
        region: [f64; 4],
        frame: [u32; 2],
        flat: &mut Vec<(AxNode, u64, u32, Option<u32>)>,
    ) -> Option<AxNode> {
        let n = tree.node(index)?;
        if !n.shown || n.bounds.is_empty() {
            return None;
        }
        let role = role(n);
        let text = if n.password || n.showing_hint {
            None
        } else {
            some(&n.text)
        };
        let (title, value) = match role {
            "field" => (None, text.clone()),
            "checkbox" | "radio" => (text.clone(), Some(if n.checked { "on" } else { "off" }.to_string())),
            _ => (
                text.clone()
                    .or_else(|| if n.clickable { inner_text(tree, index) } else { None }),
                None,
            ),
        };
        let placeholder = some(&n.hint).or_else(|| if n.showing_hint { some(&n.text) } else { None });
        let id = n
            .view_id
            .as_deref()
            .map(|v| v.rsplit_once(":id/").map_or(v, |(_, s)| s).to_string());
        let mut node = AxNode {
            role: role.to_string(),
            title,
            label: some(&n.description),
            placeholder,
            id,
            value,
            enabled: n.enabled,
            secure: n.password,
            owner: Some(owner),
            rect: to_frame(&n.bounds, region, frame),
            children: Vec::new(),
        };
        if !n.password {
            node.children = tree
                .children(index)
                .filter_map(|c| build(tree, c.index, owner, region, frame, flat))
                .collect();
        }
        let press = tree.pressable(index).map(|p| p.index);
        let mut leaf = node.clone();
        leaf.children.clear();
        flat.push((leaf, tree.id, index, press));
        Some(node)
    }
    let root = build(tree, 0, owner, region, frame, &mut flat);
    (root.into_iter().collect(), flat)
}

pub struct AndroidAx(Shared);

impl Accessibility for AndroidAx {
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        if target != self.0.binding {
            return Err("not the bound app".into());
        }
        // A system window (the shade, a volume or mic panel) can hold focus
        // for a moment, which leaves no app in front. Coded, the brain tells
        // the planner and it looks again; uncoded, it stopped the task.
        let package = self
            .0
            .package()
            .ok_or("off_target_window: no app Freefall may see is in front (a system window has focus)")?;
        let mut roots = Vec::new();
        let mut located = Vec::new();
        for w in target_windows(&package) {
            let tree = match a11y::tree(w.id) {
                Ok(t) => t,
                Err(a11y::A11yError::Gone) => continue,
                Err(e) => return Err(format!("accessibility: {e}")),
            };
            if !of_app(&package, &tree.package_name) {
                continue;
            }
            let (r, flat) = convert(&tree, target, region, frame);
            roots.extend(r);
            located.extend(flat.into_iter().map(|(n, tree, index, press)| Located {
                rect: n.rect,
                role: n.role,
                tree,
                index,
                press,
            }));
        }
        *self.0.nodes.borrow_mut() = located;
        Ok(roots)
    }

    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        if target != self.0.binding {
            return Err("off_target_element".into());
        }
        let found = self
            .0
            .nodes
            .borrow()
            .iter()
            .find(|l| l.role == element.role && l.rect == [element.x, element.y, element.w, element.h])
            .cloned()
            .ok_or("stale_target")?;
        if let AxAction::Insert(text) = action
            && found.role != "field"
        {
            return type_through(&self.0, &found, text);
        }
        let (node, a, via) = match action {
            AxAction::Press => (found.press.unwrap_or(found.index), A11yAction::Click, "ax-press"),
            AxAction::Focus => (found.index, A11yAction::Focus, "ax-focus"),
            AxAction::Insert(text) => (found.index, A11yAction::SetText { text: text.clone() }, "ax-value"),
        };
        let done = match a {
            A11yAction::SetText { text } => set_text(found.tree, node, text),
            a => a11y::perform(found.tree, node, a),
        };
        done.map_err(|e| match e {
            a11y::A11yError::Gone => "stale_target".to_string(),
            e => format!("accessibility: {e}"),
        })?;
        Ok(via)
    }
}

/// Touch gestures from the core's planned events: a press and release at
/// one point is a tap (a long press with the right button), a press, a move
/// and a release is a swipe, and a scroll swipes the content the other way.
#[derive(Debug, Clone, PartialEq)]
pub enum Touch {
    Gesture(A11yGesture),
    /// A scroll: in drive mode the swipe, in background mode the scrollable
    /// node under the point scrolls itself (no finger, no focus change).
    Scroll {
        swipe: A11yGesture,
        x: f32,
        y: f32,
        forward: bool,
    },
    Global(A11yGlobalAction),
    /// Text into the focused field of the bound app (appended).
    Text(String),
    /// The keyboard's Enter on that field: search, go, send.
    Enter,
    Sleep(u64),
}

/// Turn planned events (screen pixels) into touches. `scale` is screen
/// pixels per frame pixel, for scroll amounts.
pub fn touches(events: &[PlannedEvent], scale: f64) -> Result<Vec<Touch>, String> {
    let mut out = Vec::new();
    let mut at: Option<(f32, f32)> = None;
    let mut down: Option<(f32, f32, Button)> = None;
    for e in events {
        match e {
            PlannedEvent::MouseMove { x, y } => at = Some((*x as f32, *y as f32)),
            PlannedEvent::MouseDown { button } => {
                let (x, y) = at.ok_or("bad_command: a press with no point")?;
                down = Some((x, y, *button));
            }
            PlannedEvent::MouseUp { .. } => {
                let (x0, y0, button) = down.take().ok_or("bad_command: a release with nothing pressed")?;
                let (x1, y1) = at.unwrap_or((x0, y0));
                out.push(Touch::Gesture(if (x1 - x0).abs() < 1.0 && (y1 - y0).abs() < 1.0 {
                    let ms = if button == Button::Right {
                        LONG_PRESS_MS
                    } else {
                        a11y::TAP_MILLIS
                    };
                    A11yGesture::Tap {
                        x: x0,
                        y: y0,
                        duration_ms: ms,
                    }
                } else {
                    A11yGesture::Drag {
                        from_x: x0,
                        from_y: y0,
                        to_x: x1,
                        to_y: y1,
                        duration_ms: SWIPE_MS,
                        hold_ms: 0,
                    }
                }));
            }
            PlannedEvent::Scroll { dx, dy } => {
                let (x, y) = at.ok_or("bad_command: a scroll with no point")?;
                // Showing what is further down moves the finger up.
                let (tx, ty) = (x - (*dx as f64 * scale) as f32, y - (*dy as f64 * scale) as f32);
                let swipe = A11yGesture::Drag {
                    from_x: x,
                    from_y: y,
                    to_x: tx.max(1.0),
                    to_y: ty.max(1.0),
                    duration_ms: SWIPE_MS,
                    hold_ms: 150,
                };
                out.push(Touch::Scroll {
                    swipe,
                    x,
                    y,
                    forward: *dy > 0 || (*dy == 0 && *dx > 0),
                });
            }
            PlannedEvent::KeyDown { key } => match key.as_str() {
                "escape" | "esc" | "back" => out.push(Touch::Global(A11yGlobalAction::Back)),
                "home" => out.push(Touch::Global(A11yGlobalAction::Home)),
                "enter" | "return" => out.push(Touch::Enter),
                k => {
                    return Err(format!(
                        "bad_command: no {k} key on Android (escape is Back, home is Home, enter is the keyboard's Enter on the focused field; tap on-screen buttons)"
                    ));
                }
            },
            PlannedEvent::KeyUp { .. } => {}
            PlannedEvent::Unicode { text } => out.push(Touch::Text(text.clone())),
            PlannedEvent::Sleep { ms } => out.push(Touch::Sleep(*ms)),
        }
    }
    if down.is_some() {
        return Err("bad_command: Android holds no finger down between lines; use drag".into());
    }
    Ok(out)
}

/// How long typing or Enter waits for a field to take focus: a tap on a box
/// (Chrome's address bar) focuses it a moment after the tap returns.
const FOCUS_WAIT: Duration = Duration::from_millis(1500);

/// The focused, editable, shown field in the app in front (as a tree and the
/// node's place in it), waiting up to [`FOCUS_WAIT`] for one.
fn focused_field(shared: &Shared) -> Option<(a11y::A11yTree, usize)> {
    let until = std::time::Instant::now() + FOCUS_WAIT;
    loop {
        let package = shared.package().unwrap_or_default();
        for w in target_windows(&package) {
            let Ok(tree) = a11y::tree(w.id) else { continue };
            if let Some(i) = tree.nodes.iter().position(|n| n.focused && n.editable && n.shown) {
                return Some((tree, i));
            }
        }
        if std::time::Instant::now() >= until {
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub struct AndroidInput(Shared);

impl AndroidInput {
    /// The bound app's scrollable node under (x, y) scrolls itself (the
    /// smallest one, so a carousel inside a page wins); with none under the
    /// point, the largest. Most apps move a page.
    fn scroll_node(&self, x: f32, y: f32, forward: bool) -> Result<(), String> {
        let (x, y) = (x as i32, y as i32);
        let mut best: Option<(i64, bool, u64, u32)> = None; // (area, under the point, tree, node)
        let package = self.0.package().unwrap_or_default();
        for w in target_windows(&package) {
            let Ok(tree) = a11y::tree(w.id) else { continue };
            for (i, n) in tree.nodes.iter().enumerate() {
                if !n.scrollable || !n.shown || n.bounds.is_empty() {
                    continue;
                }
                let b = &n.bounds;
                let under = b.left <= x && x < b.right && b.top <= y && y < b.bottom;
                let area = b.width() as i64 * b.height() as i64;
                let better = match best {
                    None => true,
                    Some((a, u, ..)) => (under && !u) || (under == u && if under { area < a } else { area > a }),
                };
                if better {
                    best = Some((area, under, tree.id, i as u32));
                }
            }
        }
        let (_, _, tree, node) = best.ok_or("bad_command: nothing scrolls here")?;
        let action = if forward {
            A11yAction::ScrollForward
        } else {
            A11yAction::ScrollBackward
        };
        a11y::perform(tree, node, action).map_err(|e| match e {
            a11y::A11yError::Gone => "stale_target".to_string(),
            e => format!("accessibility: {e}"),
        })
    }

    /// The keyboard's Enter (search, go, send) on the bound app's focused
    /// text field. Never anywhere else: with no field focused there is nothing
    /// to press it on.
    fn enter(&self) -> Result<(), String> {
        let Some((tree, i)) = focused_field(&self.0) else {
            return Err("bad_command: no focused text field in the app for Enter; tap one first".into());
        };
        a11y::perform(tree.id, tree.nodes[i].index, A11yAction::ImeEnter).map_err(|e| match e {
            a11y::A11yError::Refused => {
                "bad_command: the field takes no Enter (Android 11 or later); tap the app's search or send button".to_string()
            }
            e => format!("accessibility: {e}"),
        })
    }

    /// Append text to the bound app's focused editable field (SetText).
    fn type_text(&self, text: &str) -> Result<(), String> {
        let Some((tree, i)) = focused_field(&self.0) else {
            return Err("bad_command: no focused text field in the app; tap one first".into());
        };
        let n = &tree.nodes[i];
        if n.password {
            return Err("bad_command: the focused field is a password field".into());
        }
        let before = if n.showing_hint {
            String::new()
        } else {
            n.text.clone().unwrap_or_default()
        };
        set_text(tree.id, n.index, before + text).map_err(|e| format!("accessibility: {e}"))
    }

    fn on_target(&self) -> Result<(), String> {
        let ok = match &self.0.reach {
            Reach::App(p) => in_front(p),
            // Never on Freefall's own screen, the shade or the keyboard.
            Reach::Phone => self.0.package().is_some_and(|p| in_front(&p)),
        };
        if ok {
            Ok(())
        } else {
            Err("off_target_window: the bound app is not in front".into())
        }
    }
}

/// SetText on a box that has just taken focus (a search screen still
/// opening) can be refused for a moment: try again briefly before failing.
fn set_text(tree: u64, index: u32, text: String) -> Result<(), a11y::A11yError> {
    let mut tries = 0;
    loop {
        match a11y::perform(tree, index, A11yAction::SetText { text: text.clone() }) {
            Err(a11y::A11yError::Refused) if tries < 4 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(150));
            }
            r => return r,
        }
    }
}

/// Typing into something that is not a text box: many apps show a search
/// bar that is a button opening a search screen. Tap it, wait for a text
/// box to take focus, and type there (replacing what it held).
fn type_through(shared: &Shared, found: &Located, text: &str) -> Result<&'static str, String> {
    a11y::perform(found.tree, found.press.unwrap_or(found.index), A11yAction::Click).map_err(|e| match e {
        a11y::A11yError::Gone => "stale_target".to_string(),
        e => format!("accessibility: {e}"),
    })?;
    let package = shared.package().unwrap_or_default();
    let until = std::time::Instant::now() + Duration::from_millis(2500);
    loop {
        std::thread::sleep(Duration::from_millis(150));
        for w in target_windows(&package) {
            let Ok(tree) = a11y::tree(w.id) else { continue };
            if let Some(n) = tree.nodes.iter().find(|n| n.focused && n.editable && n.shown) {
                if n.password {
                    return Err("bad_command: the focused field is a password field".into());
                }
                set_text(tree.id, n.index, text.to_string()).map_err(|e| format!("accessibility: {e}"))?;
                return Ok("ax-value");
            }
        }
        if std::time::Instant::now() >= until {
            // Coded so the brain looks again: a slow search screen may have
            // opened by then (as bad_command it ended the task).
            return Err("accessibility: that element is not a text field, and tapping it focused none yet".into());
        }
    }
}


/// Whether `package` owns the focused application window.
pub fn in_front(package: &str) -> bool {
    a11y::windows()
        .into_iter()
        .find(|w| w.kind == A11yWindowKind::Application && w.focused)
        .is_some_and(|w| w.package_name.as_deref().is_some_and(|p| of_app(package, p)))
}

impl Input for AndroidInput {
    fn name(&self) -> &'static str {
        "android-accessibility"
    }

    /// The bound app (one app's reach: the core checked the name), or with
    /// the whole phone any app the launcher lists, except Freefall.
    fn open(&mut self, name: &str) -> Result<(&'static str, String), String> {
        let (package, label) = match &self.0.reach {
            Reach::App(p) => (p.clone(), ferrotwin_apps::label(p).unwrap_or_else(|| p.clone())),
            Reach::Phone => {
                let apps: Vec<(String, String)> = ferrotwin_apps::launcher_apps()
                    .into_iter()
                    .map(|a| (a.package_name, a.label))
                    .collect();
                let found = find_app(&apps, name).ok_or_else(|| {
                    let near = closest_apps(&apps, name);
                    if near.is_empty() {
                        format!("open_not_found: no app named \"{name}\" on the phone")
                    } else {
                        format!("open_not_found: no app named \"{name}\"; closest: {}", near.join(", "))
                    }
                })?;
                allow(&found.0);
                found
            }
        };
        ferrotwin_apps::launch(&package).map_err(|e| format!("bad_command: could not open {label}: {e:?}"))?;
        let until = std::time::Instant::now() + Duration::from_secs(4);
        while !in_front(&package) && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(100));
        }
        // The open animation moves the app's elements for a moment.
        std::thread::sleep(Duration::from_millis(500));
        *self.0.last.borrow_mut() = Some(package);
        Ok(("ax-press", label))
    }

    fn opens_any(&self) -> bool {
        self.0.reach == Reach::Phone
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        if target != Some(self.0.binding) {
            return Err("no_target_app".into());
        }
        let list = touches(events, self.0.scale.get())?;
        // Background mode never touches the screen: Back and typing into the
        // focused field go through accessibility; taps and swipes are drive.
        if mode == Mode::Background && list.iter().any(|t| matches!(t, Touch::Gesture(_))) {
            return Err(
                "bad_command: background mode on Android acts through accessibility only: use press #N, type #N or scroll, or drive mode for taps"
                    .into(),
            );
        }
        self.on_target()?;
        let mut via = "noop";
        for t in list {
            match t {
                Touch::Gesture(g) => {
                    mark_gesture();
                    let r = a11y::gesture_wait(g, GESTURE_TIMEOUT);
                    mark_gesture();
                    r.map_err(|e| format!("gesture: {e}"))?;
                    via = "hid-events";
                }
                Touch::Scroll { swipe, .. } if mode != Mode::Background => {
                    mark_gesture();
                    let r = a11y::gesture_wait(swipe, GESTURE_TIMEOUT);
                    mark_gesture();
                    r.map_err(|e| format!("gesture: {e}"))?;
                    via = "hid-events";
                }
                Touch::Scroll { x, y, forward, .. } => {
                    self.scroll_node(x, y, forward)?;
                    via = "ax-press";
                }
                Touch::Global(g) => {
                    if !a11y::global_action(g) {
                        return Err("bad_command: Android refused the global action".into());
                    }
                    via = "ax-press";
                }
                Touch::Text(text) => {
                    self.type_text(&text)?;
                    via = "ax-value";
                }
                Touch::Enter => {
                    self.enter()?;
                    via = "ax-press";
                }
                Touch::Sleep(ms) => std::thread::sleep(Duration::from_millis(ms)),
            }
        }
        Ok(via)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(index: u32, parent: Option<u32>, depth: u32, f: impl FnOnce(&mut A11yNode)) -> A11yNode {
        let mut n = A11yNode {
            index,
            parent,
            depth,
            shown: true,
            visible: true,
            enabled: true,
            bounds: A11yBounds {
                left: 0,
                top: 0,
                right: 1080,
                bottom: 2400,
            },
            ..Default::default()
        };
        f(&mut n);
        n
    }

    fn tree() -> A11yTree {
        A11yTree {
            id: 7,
            window_id: 3,
            package_name: "com.example".into(),
            own_windows: vec![],
            truncated: false,
            nodes: vec![
                node(0, None, 0, |n| n.class_name = Some("android.widget.FrameLayout".into())),
                // A row with no text of its own: named by its children.
                node(1, Some(0), 1, |n| {
                    n.clickable = true;
                    n.class_name = Some("android.widget.LinearLayout".into());
                    n.bounds = A11yBounds {
                        left: 0,
                        top: 200,
                        right: 1080,
                        bottom: 400,
                    };
                }),
                node(2, Some(1), 2, |n| {
                    n.text = Some("Network & internet".into());
                    n.bounds = A11yBounds {
                        left: 100,
                        top: 220,
                        right: 900,
                        bottom: 300,
                    };
                }),
                node(3, Some(0), 1, |n| {
                    n.editable = true;
                    n.password = true;
                    n.text = Some("hunter2".into());
                    n.bounds = A11yBounds {
                        left: 0,
                        top: 500,
                        right: 1080,
                        bottom: 600,
                    };
                }),
                node(4, Some(0), 1, |n| {
                    n.editable = true;
                    n.showing_hint = true;
                    n.text = Some("Search settings".into());
                    n.view_id = Some("com.example:id/search".into());
                    n.bounds = A11yBounds {
                        left: 0,
                        top: 50,
                        right: 1080,
                        bottom: 150,
                    };
                }),
                node(5, Some(0), 1, |n| {
                    n.visible = false;
                    n.shown = false;
                    n.text = Some("offscreen".into());
                }),
            ],
        }
    }

    #[test]
    fn settings_search_is_part_of_settings() {
        assert!(of_app("com.android.settings", "com.google.android.settings.intelligence"));
        assert!(of_app("com.android.settings", "com.google.android.permissioncontroller"));
        assert!(of_app("com.example", "com.example"));
        assert!(!of_app("com.example", "com.google.android.settings.intelligence"));
        assert_eq!(app_packages("com.example"), vec!["com.example".to_string()]);
        assert_eq!(app_packages("com.android.settings").len(), 5);
    }

    #[test]
    fn a_compose_toggle_row_is_a_checkbox_with_its_state() {
        let row = node(1, None, 0, |n| {
            n.class_name = Some("android.view.View".into());
            n.clickable = true;
            n.checkable = true;
            n.checked = true;
        });
        assert_eq!(role(&row), "checkbox");
        let plain = node(2, None, 0, |n| {
            n.class_name = Some("android.view.View".into());
            n.clickable = true;
        });
        assert_eq!(role(&plain), "button");
    }

    #[test]
    fn a_tree_becomes_core_nodes_in_frame_pixels_without_secrets() {
        let owner = binding_for("com.example");
        // The whole 1080 x 2400 screen shown at 576 x 1280.
        let (roots, flat) = convert(&tree(), owner, [0.0, 0.0, 1080.0, 2400.0], [576, 1280]);
        assert_eq!(roots.len(), 1);
        let row = flat.iter().find(|(_, _, i, _)| *i == 1).unwrap();
        assert_eq!(row.0.role, "button");
        assert_eq!(row.0.title.as_deref(), Some("Network & internet"));
        assert_eq!(row.0.rect, [0, 107, 576, 107]);
        let field = flat.iter().find(|(_, _, i, _)| *i == 4).unwrap();
        assert_eq!((field.0.role.as_str(), field.0.value.as_deref()), ("field", None));
        assert_eq!(field.0.placeholder.as_deref(), Some("Search settings"));
        assert_eq!(field.0.id.as_deref(), Some("search"));
        let pw = flat.iter().find(|(_, _, i, _)| *i == 3).unwrap();
        assert!(pw.0.secure && pw.0.value.is_none() && pw.0.title.is_none());
        assert!(flat.iter().all(|(_, _, i, _)| *i != 5), "a node not shown is left out");
        // The core's table drops the password field and keeps the rest.
        let (table, _) = freefall_client_core::privacy::element_table(&roots, owner, [576, 1280]);
        assert!(table.iter().all(|e| e.value.as_deref() != Some("hunter2")));
        assert!(table.iter().any(|e| e.title.as_deref() == Some("Network & internet")));
    }

    #[test]
    fn the_package_is_the_binding() {
        assert_eq!(binding_for("com.example"), binding_for("com.example"));
        assert_ne!(binding_for("com.example"), binding_for("com.example.evil"));
        assert_ne!(binding_for(PHONE_KEY), binding_for("com.example"));
    }

    #[test]
    fn open_finds_an_app_by_its_name_and_never_freefall() {
        let apps: Vec<(String, String)> = [
            ("com.instacart.client", "Instacart"),
            ("com.google.android.keep", "Keep Notes"),
            ("com.android.settings", "Settings"),
            ("com.example.settingsplus", "Settings Plus"),
            (APP_ID, "Freefall"),
        ]
        .iter()
        .map(|(p, l)| (p.to_string(), l.to_string()))
        .collect();
        let find = |n: &str| find_app(&apps, n).map(|(p, _)| p);
        assert_eq!(find(" instacart ").as_deref(), Some("com.instacart.client"));
        assert_eq!(find("Keep").as_deref(), Some("com.google.android.keep"));
        assert_eq!(find("notes").as_deref(), Some("com.google.android.keep"));
        assert_eq!(find("Google Keep").as_deref(), Some("com.google.android.keep"));
        assert_eq!(find("the Instacart app").as_deref(), Some("com.instacart.client"));
        assert_eq!(find("Google"), None);
        assert_eq!(closest_apps(&apps, "Settngs")[0], "Settings");
        assert_eq!(closest_apps(&apps, "Kep notes app")[0], "Keep Notes");
        assert!(!closest_apps(&apps, "Freefall").contains(&"Freefall".to_string()));
        assert!(closest_apps(&apps, "zzz").is_empty());
        assert_eq!(find("settings").as_deref(), Some("com.android.settings"));
        assert_eq!(find("com.instacart.client").as_deref(), Some("com.instacart.client"));
        assert_eq!(find("Freefall"), None);
        assert_eq!(find(APP_ID), None);
        assert_eq!(find("Costco"), None);
        assert_eq!(find(""), None);
    }

    #[test]
    fn lines_become_taps_long_presses_swipes_and_back() {
        use freefall_client_core::lines::parse;
        use freefall_client_core::plan::{Mapping, plan};
        let map = Mapping {
            region: [0.0, 0.0, 1080.0, 2400.0],
            frame: [540, 1200],
        };
        let t = |line: &str| touches(&plan(&parse(line).unwrap(), &map).unwrap(), 2.0).unwrap();
        assert_eq!(
            t("click 100 200"),
            [Touch::Gesture(A11yGesture::Tap {
                x: 201.0,
                y: 401.0,
                duration_ms: a11y::TAP_MILLIS
            })]
        );
        assert_eq!(
            t("click 100 200 right"),
            [Touch::Gesture(A11yGesture::Tap {
                x: 201.0,
                y: 401.0,
                duration_ms: LONG_PRESS_MS
            })]
        );
        assert_eq!(t("double 100 200").len(), 2);
        assert!(matches!(t("drag 10 10 10 500")[0], Touch::Gesture(A11yGesture::Drag { to_y, .. }) if to_y == 1001.0));
        // Scrolling down 300 frame pixels: the finger goes up 600 screen pixels.
        assert!(matches!(
            t("scroll 270 900 0 300")[0],
            Touch::Scroll { swipe: A11yGesture::Drag { from_y, to_y, .. }, forward: true, .. } if from_y == 1801.0 && to_y == 1201.0
        ));
        assert!(matches!(
            t("scroll 270 900 0 -300")[0],
            Touch::Scroll { forward: false, .. }
        ));
        assert_eq!(t("press escape"), [Touch::Global(A11yGlobalAction::Back)]);
        assert_eq!(t("press home"), [Touch::Global(A11yGlobalAction::Home)]);
        assert_eq!(t("type \"hi\""), [Touch::Text("hi".into())]);
        assert_eq!(t("press enter"), [Touch::Enter]);
        assert!(touches(&plan(&parse("press cmd+t").unwrap(), &map).unwrap(), 1.0).is_err());
        assert!(touches(&plan(&parse("hold mouse").unwrap(), &map).unwrap(), 1.0).is_err());
    }
}
