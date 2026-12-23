use tracing::warn;

/// Thin, resilient wrapper around the native Linux Wayland/X11 clipboard (`arboard`).
///
/// Degrades gracefully in headless environments where no display clipboard is available.
#[derive(Default)]
pub struct ClipboardBridge {
    inner: Option<arboard::Clipboard>,
    fallback_text: Option<String>,
}

impl ClipboardBridge {
    pub fn new() -> Self {
        let inner = match arboard::Clipboard::new() {
            Ok(cb) => Some(cb),
            Err(err) => {
                warn!("system clipboard unavailable, using in-process fallback: {err}");
                None
            }
        };
        Self {
            inner,
            fallback_text: None,
        }
    }

    pub fn set_text(&mut self, text: &str) {
        self.fallback_text = Some(text.to_string());
        if let Some(ref mut cb) = self.inner
            && let Err(err) = cb.set_text(text.to_string())
        {
            warn!("failed to write system clipboard: {err}");
        }
    }

    pub fn get_text(&mut self) -> Option<String> {
        if let Some(ref mut cb) = self.inner {
            match cb.get_text() {
                Ok(text) => return Some(text),
                Err(err) => {
                    warn!("failed to read system clipboard: {err}");
                }
            }
        }
        self.fallback_text.clone()
    }
}
