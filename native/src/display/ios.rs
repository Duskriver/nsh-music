//! UIKit has one idle timer for the app. On the main queue, balance all
//! views and preserve an idle timer that was already disabled.

use std::cell::Cell;

use dispatch2::DispatchQueue;
use objc2::MainThreadMarker;
use objc2_ui_kit::UIApplication;

thread_local! {
    static REQUESTS: Cell<(usize, bool)> = const { Cell::new((0, false)) };
}

pub(super) struct Guard;

pub(super) fn acquire() -> Result<Guard, String> {
    let main = MainThreadMarker::new().ok_or("UIKit requires the main thread")?;
    let app = UIApplication::sharedApplication(main);
    REQUESTS.with(|requests| {
        let (count, mut previous) = requests.get();
        if count == 0 {
            previous = app.isIdleTimerDisabled();
            app.setIdleTimerDisabled(true);
        }
        requests.set((count + 1, previous));
    });
    Ok(Guard)
}

impl Drop for Guard {
    fn drop(&mut self) {
        // Also runs when a late result is dropped after the surface has gone.
        DispatchQueue::main().exec_async(|| {
            let main = MainThreadMarker::new().expect("main dispatch queue");
            REQUESTS.with(|requests| {
                let (count, previous) = requests.get();
                requests.set((count - 1, previous));
                if count == 1 {
                    UIApplication::sharedApplication(main).setIdleTimerDisabled(previous);
                }
            });
        });
    }
}
