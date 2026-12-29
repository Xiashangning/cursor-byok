use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};
use tauri::WebviewWindow;
use webkit2gtk::{
    glib::{self, object::ObjectExt},
    WebProcessTerminationReason, WebViewExt,
};

const INITIAL_RELOAD_DELAY: Duration = Duration::from_millis(300);
const MIN_RELOAD_INTERVAL: Duration = Duration::from_secs(3);

/// WebKitGTK leaves a dead web process unrestarted unless the application handles it,
/// leaving the window frozen on its last frame. Reload on crash or memory-limit exit,
/// throttling repeated crashes without dropping follow-up recoveries.
pub fn install(window: &WebviewWindow) -> tauri::Result<()> {
    window.with_webview(|platform| {
        let view = platform.inner();
        let pending = Rc::new(Cell::new(false));
        let last_reload_at = Rc::new(Cell::new(None::<Instant>));

        view.connect_web_process_terminated(move |view, reason| {
            if matches!(reason, WebProcessTerminationReason::TerminatedByApi) {
                return;
            }
            tracing::warn!(?reason, "Linux WebKit web process terminated; scheduling webview reload");
            if pending.replace(true) {
                return;
            }

            let delay = reload_delay(last_reload_at.get(), Instant::now());
            let weak_view = view.downgrade();
            let timer_pending = Rc::clone(&pending);
            let timer_last_reload_at = Rc::clone(&last_reload_at);
            glib::timeout_add_local_once(delay, move || {
                timer_pending.set(false);
                timer_last_reload_at.set(Some(Instant::now()));
                if let Some(view) = weak_view.upgrade() {
                    view.reload();
                }
            });
        });
    })
}

fn reload_delay(last_reload_at: Option<Instant>, now: Instant) -> Duration {
    let Some(last) = last_reload_at else {
        return INITIAL_RELOAD_DELAY;
    };
    MIN_RELOAD_INTERVAL
        .saturating_sub(now.saturating_duration_since(last))
        .max(INITIAL_RELOAD_DELAY)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_termination_reloads_after_initial_delay() {
        assert_eq!(reload_delay(None, Instant::now()), INITIAL_RELOAD_DELAY);
    }

    #[test]
    fn immediate_second_termination_is_delayed_not_dropped() {
        let now = Instant::now();
        assert_eq!(reload_delay(Some(now), now), MIN_RELOAD_INTERVAL);
        assert_eq!(
            reload_delay(Some(now), now + Duration::from_secs(1)),
            MIN_RELOAD_INTERVAL - Duration::from_secs(1)
        );
    }

    #[test]
    fn later_termination_uses_initial_delay() {
        let last = Instant::now();
        assert_eq!(
            reload_delay(Some(last), last + MIN_RELOAD_INTERVAL + Duration::from_secs(10)),
            INITIAL_RELOAD_DELAY
        );
    }
}
