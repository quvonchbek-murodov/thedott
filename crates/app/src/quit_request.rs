use std::ffi::c_char;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use objc2::ffi::{class_addMethod, object_getClass};
use objc2::runtime::{AnyObject, Imp, Sel};
use objc2::{class, msg_send, sel};

static REQUESTS: OnceLock<UnboundedSender<()>> = OnceLock::new();
static IS_ALLOWED: AtomicBool = AtomicBool::new(false);

/// Tells every time something else than the app’s own menu wants it to quit, such as the Dock, which would otherwise end
/// the programs in the terminals without a question. Call it once, from the main thread.
pub fn requests() -> UnboundedReceiver<()> {
    let (sender, receiver) = unbounded();
    if REQUESTS.set(sender).is_ok() {
        const TYPES: &[u8] = b"Q@:@\0";
        // SAFETY: the function has the signature that `TYPES` describes and AppKit expects for this name. The class of
        // the delegate has no such method yet, and stays as long as the app.
        unsafe {
            let app: *mut AnyObject = msg_send![class!(NSApplication), sharedApplication];
            let delegate: *mut AnyObject = msg_send![app, delegate];
            let function: extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) -> usize = should_terminate;
            let function =
                std::mem::transmute::<extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) -> usize, Imp>(function);
            let class = object_getClass(delegate).cast_mut();
            class_addMethod(class, sel!(applicationShouldTerminate:), function, TYPES.as_ptr().cast::<c_char>());
        }
    }
    receiver
}

/// The user has answered everything, so the next request may go through.
pub fn allow() {
    IS_ALLOWED.store(true, Ordering::Relaxed);
}

extern "C-unwind" fn should_terminate(_: &AnyObject, _: Sel, _: *mut AnyObject) -> usize {
    const CANCEL: usize = 0;
    const NOW: usize = 1;
    // A question would keep the Mac from restarting.
    if IS_ALLOWED.load(Ordering::Relaxed) || is_logging_out() {
        return NOW;
    }
    // Fails only if nobody listens, and then nothing would ever quit the app.
    let is_told = REQUESTS.get().is_some_and(|requests| requests.unbounded_send(()).is_ok());
    if is_told { CANCEL } else { NOW }
}

/// Whether the user logs out, restarts or shuts down. macOS gives a reason only then.
fn is_logging_out() -> bool {
    let reason = u32::from_be_bytes(*b"why?");
    // SAFETY: these only read, and accept being sent to nothing.
    unsafe {
        let manager: *mut AnyObject = msg_send![class!(NSAppleEventManager), sharedAppleEventManager];
        let event: *mut AnyObject = msg_send![manager, currentAppleEvent];
        if event.is_null() {
            return false;
        }
        let reason: *mut AnyObject = msg_send![event, attributeDescriptorForKeyword: reason];
        !reason.is_null()
    }
}
