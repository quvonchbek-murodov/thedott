use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde::{Deserialize, Serialize};

/// The keys that show the app while another one is in front. macOS then keeps them from every other app, so there are
/// none unless the user chooses some.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GlobalShortcut {
    Off,
    OptionSpace,
    ShiftOptionSpace,
    ControlBacktick,
}

impl GlobalShortcut {
    pub const ALL: [Self; 4] = [Self::Off, Self::OptionSpace, Self::ShiftOptionSpace, Self::ControlBacktick];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::OptionSpace => "⌥Space",
            Self::ShiftOptionSpace => "⇧⌥Space",
            Self::ControlBacktick => "⌃` (backtick)",
        }
    }

    /// The number of the key and of the keys held with it.
    fn keys(self) -> Option<(u32, u32)> {
        const SPACE: u32 = 49;
        const BACKTICK: u32 = 50;
        const SHIFT: u32 = 1 << 9;
        const OPTION: u32 = 1 << 11;
        const CONTROL: u32 = 1 << 12;
        match self {
            Self::Off => None,
            Self::OptionSpace => Some((SPACE, OPTION)),
            Self::ShiftOptionSpace => Some((SPACE, SHIFT | OPTION)),
            Self::ControlBacktick => Some((BACKTICK, CONTROL)),
        }
    }

    /// Uses these keys instead of the ones before. Returns whether macOS allows it. Call it from the main thread.
    pub fn apply(self) -> bool {
        let previous = CURRENT.swap(null_mut(), Ordering::Relaxed);
        if !previous.is_null() {
            // SAFETY: it was registered below, and is forgotten now.
            unsafe { UnregisterEventHotKey(previous) };
        }
        let Some((key, modifiers)) = self.keys() else { return true };
        // Otherwise macOS doesn’t tell if another app has taken them, and other apps would still get them.
        const EXCLUSIVE: u32 = 1;
        let mut registered = null_mut();
        let id = HotKeyId { signature: u32::from_be_bytes(*b"tdot"), id: 1 };
        // SAFETY: `registered` outlives the call, which only writes to it.
        let status = unsafe {
            RegisterEventHotKey(key, modifiers, id, GetApplicationEventTarget(), EXCLUSIVE, &raw mut registered)
        };
        CURRENT.store(registered, Ordering::Relaxed);
        status == 0
    }

    /// Whether another app has taken the keys that were chosen.
    pub fn is_taken(self) -> bool {
        self != Self::Off && CURRENT.load(Ordering::Relaxed).is_null()
    }
}

/// What macOS has registered.
static CURRENT: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static PRESSES: OnceLock<UnboundedSender<()>> = OnceLock::new();

/// Tells every time the keys are pressed. Call it once, from the main thread.
pub fn presses() -> UnboundedReceiver<()> {
    let (sender, receiver) = unbounded();
    if PRESSES.set(sender).is_ok() {
        let pressed = EventType { class: u32::from_be_bytes(*b"keyb"), kind: 5 };
        // SAFETY: macOS copies the kind of event, and the handler is there as long as the app.
        unsafe {
            InstallEventHandler(GetApplicationEventTarget(), handle, 1, &raw const pressed, null_mut(), null_mut())
        };
    }
    receiver
}

extern "C" fn handle(_: *mut c_void, _: *mut c_void, _: *mut c_void) -> i32 {
    if let Some(presses) = PRESSES.get() {
        // Fails only while the app quits.
        let _ = presses.unbounded_send(());
    }
    0
}

#[repr(C)]
struct HotKeyId {
    signature: u32,
    id: u32,
}

#[repr(C)]
struct EventType {
    class: u32,
    kind: u32,
}

type Handler = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

// There is still nothing newer for this that works without the right to watch every key.
#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: Handler,
        count: usize,
        kinds: *const EventType,
        data: *mut c_void,
        installed: *mut *mut c_void,
    ) -> i32;
    fn RegisterEventHotKey(
        key: u32,
        modifiers: u32,
        id: HotKeyId,
        target: *mut c_void,
        options: u32,
        registered: *mut *mut c_void,
    ) -> i32;
    fn UnregisterEventHotKey(registered: *mut c_void) -> i32;
}
