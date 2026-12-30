//! Waiting beside the window, on the desktop and in the browser.

use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
pub(super) async fn pause(time: Duration) {
    tokio::time::sleep(time).await;
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn pause(time: Duration) {
    let milliseconds = u32::try_from(time.as_millis()).unwrap_or(i32::MAX as u32);
    gloo_timers::future::TimeoutFuture::new(milliseconds).await;
}
