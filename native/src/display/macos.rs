//! IOKit display assertion. It does not light up a sleeping display.

use core_foundation::{
    base::TCFType,
    string::{CFString, CFStringRef},
};

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionCreateWithName(
        kind: CFStringRef,
        level: u32,
        reason: CFStringRef,
        id: *mut u32,
    ) -> i32;
    fn IOPMAssertionRelease(id: u32) -> i32;
}

pub(super) struct Guard(u32);

pub(super) fn acquire() -> Result<Guard, String> {
    let kind = CFString::new("PreventUserIdleDisplaySleep");
    let reason = CFString::new(super::REASON);
    let mut id = 0;
    // SAFETY: both strings and the output id live through the call.
    let status = unsafe {
        IOPMAssertionCreateWithName(
            kind.as_concrete_TypeRef(),
            255,
            reason.as_concrete_TypeRef(),
            &mut id,
        )
    };
    if status != 0 {
        return Err(format!("IOKit display request failed ({status:#x})"));
    }
    Ok(Guard(id))
}

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: this guard owns one successful assertion.
        let status = unsafe { IOPMAssertionRelease(self.0) };
        if status != 0 {
            log::warn!("Release lyrics display assertion: {status:#x}");
        }
    }
}
