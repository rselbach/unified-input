//! Own at most one Quartz hide count across capture and passive handoffs.
use objc2_core_foundation::{CFBoolean, CFBundle, CFString};
use objc2_core_graphics::{CGDisplayHideCursor, CGDisplayShowCursor, CGError, CGMainDisplayID};

// Quartz can report a successful hide without changing the visible cursor when
// the caller is in the background. These undocumented symbols are optional and
// the property is scoped to this helper's own WindowServer connection.
fn enable_background_cursor() -> bool {
    let Some(bundle) =
        CFBundle::bundle_with_identifier(Some(&CFString::from_str("com.apple.CoreGraphics")))
    else {
        return false;
    };
    let symbol = |name| bundle.function_pointer_for_name(Some(&CFString::from_str(name)));
    let connection = symbol("CGSMainConnectionID");
    let property = symbol("CGSSetConnectionProperty");
    if connection.is_null() || property.is_null() {
        return false;
    }
    type Connection = unsafe extern "C" fn() -> i32;
    type SetProperty = unsafe extern "C" fn(i32, i32, &CFString, &CFBoolean) -> i32;
    // SAFETY: Both symbols were resolved in CoreGraphics. The CF values live
    // through the synchronous call, with our connection as caller and target.
    unsafe {
        let current: Connection = std::mem::transmute(connection);
        let set: SetProperty = std::mem::transmute(property);
        let id = current();
        id != 0
            && set(
                id,
                id,
                &CFString::from_str("SetsCursorInBackground"),
                CFBoolean::new(true),
            ) == 0
    }
}

pub(super) struct Cursor {
    hidden: bool,
}

impl Cursor {
    pub fn new() -> Self {
        if !enable_background_cursor() {
            tracing::debug!("background cursor hiding unavailable");
        }
        Self { hidden: false }
    }

    pub fn set_hidden(&mut self, hidden: bool) {
        if self.hidden == hidden {
            return;
        }
        let result = if hidden {
            CGDisplayHideCursor(CGMainDisplayID())
        } else {
            CGDisplayShowCursor(CGMainDisplayID())
        };
        if result == CGError::Success {
            self.hidden = hidden;
        } else {
            tracing::warn!(?result, hidden, "could not change cursor visibility");
        }
    }
}

impl Drop for Cursor {
    fn drop(&mut self) {
        self.set_hidden(false);
    }
}
