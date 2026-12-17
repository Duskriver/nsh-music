//! A display request belongs to one visible lyrics view. Disposing its JS
//! instance, collection and engine teardown all release the same guard.

use nsh_core::{element::lifecycle, platform::Lifecycle, prelude::*};

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "android")]
use android as platform;
#[cfg(target_os = "ios")]
use ios as platform;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(target_os = "windows")]
use windows as platform;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
const REASON: &str = "nsh-music is showing lyrics";

/// Keeps the display on while the user follows the lyrics. Call `dispose()`
/// as soon as playback pauses or the lyrics leave the foreground.
#[class]
pub struct LyricsDisplay {
    _lease: Lease,
}

#[class]
impl LyricsDisplay {
    /// Takes a foreground display request, or rejects if unavailable.
    pub async fn acquire() -> Result<Instance<Self>, String> {
        let lease = while_active(|| lifecycle() == Lifecycle::Active, acquire).await?;
        Ok(Instance::new(Self { _lease: lease }))
    }
}

// A system request started in the foreground can finish after a pause.
// A late guard is dropped here even if the JS caller has already gone.
async fn while_active<T, F: Future<Output = Result<T, String>>>(
    active: impl Fn() -> bool,
    request: impl FnOnce() -> F,
) -> Result<T, String> {
    const INACTIVE: &str = "Lyrics display requires the foreground";
    if !active() {
        return Err(INACTIVE.into());
    }
    let guard = request().await?;
    if !active() {
        return Err(INACTIVE.into());
    }
    Ok(guard)
}

#[cfg(any(target_os = "android", target_os = "ios"))]
type Lease = platform::Guard;

#[cfg(any(target_os = "android", target_os = "ios"))]
async fn acquire() -> Result<Lease, String> {
    nsh_core::element::run_on_main_thread(platform::acquire)
        .await
        .map_err(|error| error.to_string())?
}

// A D-Bus round trip or system power request must never stall the player.
// Keep the runtime handle for release from a JS finalizer, outside a task.
#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
struct Lease {
    runtime: tokio::runtime::Handle,
    guard: Option<platform::Guard>,
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
impl Drop for Lease {
    fn drop(&mut self) {
        let guard = self.guard.take();
        self.runtime.spawn_blocking(move || drop(guard));
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
async fn acquire() -> Result<Lease, String> {
    nsh_core::element::blocking(|| {
        Ok(Lease {
            runtime: tokio::runtime::Handle::current(),
            guard: Some(platform::acquire()?),
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    target_os = "linux",
    target_os = "android",
    target_os = "ios"
)))]
type Lease = ();

#[cfg(not(any(
    target_os = "macos",
    target_os = "windows",
    target_os = "linux",
    target_os = "android",
    target_os = "ios"
)))]
async fn acquire() -> Result<Lease, String> {
    Err("Display requests are unavailable on this platform".into())
}

#[cfg(test)]
mod tests {
    use super::while_active;
    use std::cell::Cell;

    struct TestGuard<'a>(&'a Cell<bool>);
    impl Drop for TestGuard<'_> {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_late_request_releases_as_soon_as_it_finishes() {
        let active = Cell::new(false);
        let held = Cell::new(false);
        let request = || async {
            held.set(true);
            active.set(false);
            Ok(TestGuard(&held))
        };
        let inactive: Result<(), String> =
            while_active(|| active.get(), || async { panic!("inactive request") }).await;
        assert!(inactive.is_err());
        active.set(true);
        assert!(while_active(|| active.get(), request).await.is_err());
        assert!(!held.get());
        let guard = while_active(|| true, request).await.unwrap();
        assert!(held.get());
        drop(guard);
        assert!(!held.get());
    }
}
