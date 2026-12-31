//! A display request belongs to one visible lyrics view. Disposing its JS
//! instance, collection and engine teardown all release the same guard.

use nsh_core::{element::lifecycle, platform::Lifecycle, prelude::*};
use nsh_wake_lock::{WakeLock, WakeLockGuard, WakeLockOptions};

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
type Lease = WakeLockGuard;

#[cfg(any(target_os = "android", target_os = "ios"))]
async fn acquire() -> Result<Lease, String> {
    hold_display(WakeLock::new()).await
}

// D-Bus and power requests can block, including release from a JS finalizer.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
struct Lease {
    runtime: tokio::runtime::Handle,
    guard: Option<WakeLockGuard>,
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
impl Drop for Lease {
    fn drop(&mut self) {
        let guard = self.guard.take();
        self.runtime.spawn_blocking(move || drop(guard));
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
async fn acquire() -> Result<Lease, String> {
    nsh_core::element::blocking(|| {
        let runtime = tokio::runtime::Handle::current();
        let guard = runtime.block_on(hold_display(WakeLock::new()))?;
        Ok(Lease {
            runtime,
            guard: Some(guard),
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

async fn hold_display(lock: WakeLock) -> Result<WakeLockGuard, String> {
    let mut options = WakeLockOptions::default();
    options.display = true;
    options.app_name = Some("NSH Music".into());
    options.app_reverse_domain = Some("io.github.duskriver.nsh-music".into());
    options.reason = Some("nsh-music is showing lyrics".into());
    lock.acquire(&options)
        .await
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_wake_lock::FakeBackend;
    use std::cell::Cell;

    #[tokio::test(flavor = "current_thread")]
    async fn each_view_holds_only_its_own_display_request() {
        let backend = FakeBackend::new();
        let lock = WakeLock::with_backend(backend.clone());
        let first = hold_display(lock.clone()).await.unwrap();
        let second = hold_display(lock).await.unwrap();
        let options = backend.last_options().unwrap();
        assert!(options.display && !options.idle && !options.sleep);
        assert_eq!(backend.active_ids().len(), 2);
        drop(first);
        assert_eq!(backend.active_ids().len(), 1);
        drop(second);
        assert!(backend.active_ids().is_empty());
        assert_eq!(backend.releases(), 2);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_late_request_releases_as_soon_as_it_finishes() {
        let backend = FakeBackend::new();
        let lock = WakeLock::with_backend(backend.clone());
        let active = Cell::new(false);
        let request = || async {
            active.set(false);
            hold_display(lock.clone()).await
        };
        assert!(while_active(|| active.get(), request).await.is_err());
        assert_eq!(backend.acquires(), 0);
        active.set(true);
        assert!(while_active(|| active.get(), request).await.is_err());
        assert!(backend.active_ids().is_empty());
        assert_eq!(backend.releases(), 1);
    }
}
