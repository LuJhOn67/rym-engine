use std::{borrow::Cow, cell::RefCell};

use arboard::{Clipboard, ImageData};

thread_local! {
    // The app that last copied data must hold its clipboard connection open.
    static CLIPBOARD: RefCell<Option<Clipboard>> = const { RefCell::new(None) };
}

fn with_clipboard<T>(operation: impl FnOnce(&mut Clipboard) -> Result<T, arboard::Error>) -> Option<T> {
    CLIPBOARD.with(|slot| {
        let mut clipboard = slot.borrow_mut();
        if clipboard.is_none() {
            *clipboard = Some(Clipboard::new().ok()?);
        }
        operation(clipboard.as_mut()?).ok()
    })
}

pub fn copy_text_to_clipboard(text: &str) {
    let _ = with_clipboard(|clipboard| clipboard.set_text(text));
}

pub fn paste_text_from_clipboard() -> Option<String> {
    with_clipboard(Clipboard::get_text)
}

pub fn copy_rgba_to_clipboard(rgba: &[u8], width: u32, height: u32) -> bool {
    let (width, height) = (width as usize, height as usize);
    let size = width.checked_mul(height).and_then(|pixels| pixels.checked_mul(4));
    if rgba.is_empty() || size != Some(rgba.len()) {
        return false;
    }
    with_clipboard(|clipboard| clipboard.set_image(ImageData { width, height, bytes: Cow::Borrowed(rgba) })).is_some()
}

pub fn working_set() -> usize {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            let mut rss = status.lines().find_map(|line| line.strip_prefix("VmRSS:"))?.split_whitespace();
            let kib = rss.next()?.parse::<usize>().ok()?;
            (rss.next()? == "kB").then(|| kib.saturating_mul(1024))
        })
        .unwrap_or_default()
}
