//! What a driver backend does. Two backends answer it: `Native` (cua-driver
//! on the real Mac; needs Accessibility and Screen Recording) and
//! `Scripted` (an in-memory fixture app; needs nothing, for tests and
//! captures). The server above them does every check and all the shaping.

use crate::tools::{Delivery, LaunchParams, LaunchResult, Step, WindowRow};
use crate::tree::Node;

/// A running (or installed) app as the backend sees it.
#[derive(Clone, Debug)]
pub struct RawApp {
    pub name: String,
    pub bundle_id: String,
    pub pid: i32,
    /// The app claims `http` URLs (it is a browser).
    pub claims_http: bool,
}

/// One element of a window's tree and the backend's own handle to it.
#[derive(Clone, Debug)]
pub struct Element {
    pub node: Node,
    /// What the backend needs to act on this element again (cua's
    /// `element_token`; the scripted backend's control name).
    pub token: String,
}

/// A window image, JPEG-encoded, longest edge at most 1280 px.
#[derive(Clone, Debug)]
pub struct Shot {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The capture's own size: pixel `x,y` in steps are in the JPEG's
    /// pixels and are scaled to these before the backend sees them.
    pub source_width: u32,
    pub source_height: u32,
}

/// Where a step lands: an element of the current snapshot, or a point.
#[derive(Clone, Copy, Debug)]
pub enum Target<'a> {
    Element(&'a Element),
    Point(f64, f64),
    None,
}

/// Where keys and typed text land in an app right now, read fresh before a
/// step that types or presses a key. `None` is unknown: the server then
/// assumes the worst.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keyboard {
    /// The focused element's role and subrole.
    pub role: Option<String>,
    pub subrole: Option<String>,
    /// The focused element's title (or description), when it has one.
    pub title: Option<String>,
    /// The title of the focused window's default button (what Return
    /// presses), when it has one and it could be read.
    pub default_button: Option<String>,
}

impl Keyboard {
    /// The focus is a password field.
    pub fn secure(&self) -> bool {
        [&self.role, &self.subrole].iter().any(|r| r.as_deref().is_some_and(|r| r.eq_ignore_ascii_case("AXSecureTextField")))
    }

    /// The focus is a control Space (or Return, with no default button)
    /// presses: a button, link, menu item, box or pop-up.
    pub fn presses(&self) -> bool {
        const PRESSED: &[&str] = &["AXButton", "AXLink", "AXMenuItem", "AXCheckBox", "AXRadioButton", "AXPopUpButton", "AXMenuButton", "AXDisclosureTriangle"];
        self.role.as_deref().is_some_and(|r| PRESSED.iter().any(|p| r.eq_ignore_ascii_case(p)))
    }

    /// The focus is a field that takes text (where a plain Delete only
    /// deletes characters).
    pub fn takes_text(&self) -> bool {
        self.role.as_deref().is_some_and(|r| ["AXTextField", "AXTextArea", "AXComboBox", "AXSearchField"].iter().any(|t| r.eq_ignore_ascii_case(t)))
    }
}

pub trait Backend {
    fn apps(&mut self, running: bool) -> Result<Vec<RawApp>, String>;
    fn windows(&mut self, pid: i32) -> Result<Vec<WindowRow>, String>;
    fn launch(&mut self, params: &LaunchParams) -> Result<LaunchResult, String>;
    /// The bundle id in a `.app`'s Info.plist, read without launching it.
    fn bundle_of(&mut self, app_path: &str) -> Result<String, String>;
    /// The pid's parent, when it can be found.
    /// Whether `pid` draws a system security or consent prompt that is up
    /// now (only the person may answer one).
    fn shows_security_prompt(&mut self, _pid: i32) -> bool {
        false
    }

    fn parent_of(&mut self, _pid: i32) -> Option<i32> {
        None
    }
    /// What keys and text land on in `pid` now. The default knows nothing.
    /// The real filename (from AXURL, else AXFilename) of the item at
    /// screen point `x`,`y` in `pid`, or of the nearest element above it
    /// that has one: Finder's shown names hide extensions.
    fn file_at(&mut self, _pid: i32, _x: f64, _y: f64) -> Option<String> {
        None
    }
    fn keyboard(&mut self, _pid: i32) -> Keyboard {
        Keyboard::default()
    }
    /// The window's tree in document order; `node.index` is the position.
    fn tree(&mut self, session: &str, pid: i32, window: u32) -> Result<Vec<Element>, String>;
    /// Runs one step that the server has already checked. With `front`
    /// false a step that only lands with the app in front does nothing and
    /// answers [`NEEDS_FRONT`]; with it, the step may bring the app forward.
    fn act(&mut self, session: &str, pid: i32, window: u32, step: &Step, target: Target, front: bool) -> Result<Delivery, String>;
    fn screenshot(&mut self, session: &str, pid: i32, window: u32) -> Result<Shot, String>;
    /// Cancels the session's work in the driver.
    fn end_session(&mut self, _session: &str) {}
    /// The pids some session holds now, after every change: an app among
    /// them that brings itself to the front is put back behind what the
    /// person had in front (unless the person switched to it).
    fn guard(&mut self, _pids: &[i32]) {}
}

/// Encodes RGB pixels as a JPEG, scaled so the longest edge is at most 1280.
/// What a step answers when it lands only with its app in front, which the
/// person has not allowed.
pub const NEEDS_FRONT: &str = "this step only lands with the app in front";

pub fn jpeg(image: image::DynamicImage) -> Result<Shot, String> {
    const LONGEST: u32 = 1280;
    let (source_width, source_height) = (image.width(), image.height());
    let image = if image.width().max(image.height()) > LONGEST {
        image.resize(LONGEST, LONGEST, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    let rgb = image.to_rgb8();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80)
        .encode_image(&rgb)
        .map_err(|e| format!("encode screenshot: {e}"))?;
    Ok(Shot { jpeg, width: rgb.width(), height: rgb.height(), source_width, source_height })
}
