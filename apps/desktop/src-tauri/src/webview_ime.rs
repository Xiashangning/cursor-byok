use tauri::WebviewWindow;
use webkit2gtk::{InputMethodContextExt, WebViewExt};

/// wry disables input preedit on every WebKitGTK webview so fcitx places its
/// candidate window at the cursor itself. On WebKitGTK 2.52 that makes the
/// IM context swallow composition key presses before they reach the page, so
/// Chinese input produces no preedit, no key events, and no usable candidate UI.
/// Re-enable preedit on the main webview to restore IME composition.
pub fn install(window: &WebviewWindow) -> tauri::Result<()> {
    window.with_webview(|platform| {
        let view = platform.inner();
        match view.input_method_context() {
            Some(context) => context.set_enable_preedit(true),
            None => tracing::warn!(
                "Linux WebKit webview has no input method context; IME input may not work"
            ),
        }
    })
}
