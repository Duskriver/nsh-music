//! A power request handle can be released on a different worker thread.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::{
    Foundation::INVALID_HANDLE_VALUE,
    System::{
        Power::{
            PowerClearRequest, PowerCreateRequest, PowerRequestDisplayRequired, PowerSetRequest,
        },
        Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0},
    },
};

pub(super) struct Guard(OwnedHandle);

pub(super) fn acquire() -> Result<Guard, String> {
    let mut reason: Vec<u16> = super::REASON.encode_utf16().chain([0]).collect();
    let context = REASON_CONTEXT {
        Version: 0,
        Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
        Reason: REASON_CONTEXT_0 {
            SimpleReasonString: reason.as_mut_ptr(),
        },
    };
    // SAFETY: the reason is a live NUL-terminated UTF-16 buffer.
    let raw = unsafe { PowerCreateRequest(&context) };
    if raw == INVALID_HANDLE_VALUE || raw.is_null() {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // SAFETY: the new handle is ours and closed once by OwnedHandle.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: this is a live power request handle.
    if unsafe { PowerSetRequest(raw, PowerRequestDisplayRequired) } == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(Guard(handle))
}

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: the request is active and the handle remains open.
        if unsafe { PowerClearRequest(self.0.as_raw_handle(), PowerRequestDisplayRequired) } == 0 {
            log::warn!(
                "Release lyrics display request: {}",
                std::io::Error::last_os_error()
            );
        }
    }
}
