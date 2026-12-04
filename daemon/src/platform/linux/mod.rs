use self::xkb::XkbMapper;
use crate::platform::{
    CapturedClipboardPayload, ClipboardManager, read_arboard_file_list, read_arboard_html_parts,
    read_arboard_image, read_arboard_text,
};
use ::evdev::KeyCode;
use arboard::Clipboard;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

pub mod evdev;
pub mod injector;
pub mod input_supervisor;
pub mod toplevel;
pub mod uinput;
pub mod xkb;

static CLIPBOARD: Mutex<Option<Clipboard>> = Mutex::new(None);
static REVERSE_LOOKUP: OnceLock<HashMap<char, (KeyCode, bool)>> = OnceLock::new();

pub const VIRTUAL_DEVICE_NAME: &str = "Nite Virtual Keyboard";

pub fn init() -> Result<(), String> {
    let _ = get_reverse_lookup();
    uinput::init_uinput()?;
    Ok(())
}

pub fn get_reverse_lookup() -> Option<&'static HashMap<char, (KeyCode, bool)>> {
    Some(REVERSE_LOOKUP.get_or_init(|| XkbMapper::default().get_reverse_map().clone()))
}

/// Safely runs a closure with the shared Linux clipboard connection.
/// Initializes the connection on-demand, returning a Result instead of panicking on failure.
/// Resets the connection cache if the closure returns an Err, allowing future retries.
pub fn with_clipboard<F, R>(f: F) -> Result<R, String>
where
    F: FnOnce(&mut Clipboard) -> Result<R, String>,
{
    let mut lock = CLIPBOARD
        .lock()
        .map_err(|e| format!("Clipboard mutex poisoned: {}", e))?;

    if lock.is_none() {
        let clipboard = Clipboard::new().map_err(|e| format!("Failed to open clipboard: {}", e))?;
        *lock = Some(clipboard);
    }

    let clip = match lock.as_mut() {
        Some(clip) => clip,
        None => {
            return Err("Failed to initialize clipboard handle".to_string());
        }
    };
    let result = f(clip);
    if result.is_err() {
        *lock = None;
    }
    result
}

pub struct LinuxClipboard;

impl ClipboardManager for LinuxClipboard {
    fn get_text(&mut self) -> Result<String, String> {
        with_clipboard(|clip| clip.get_text().map_err(|e| e.to_string()))
    }

    fn set_text(&mut self, text: &str) -> Result<(), String> {
        with_clipboard(|clip| clip.set_text(text.to_owned()).map_err(|e| e.to_string()))
    }

    fn set_image_file(&mut self, path: &std::path::Path) -> Result<(), String> {
        let bytes = std::fs::read(path).map_err(|e| format!("Failed to read image: {}", e))?;
        self.set_image_bytes(&bytes)
    }

    fn set_image_bytes(&mut self, png_bytes: &[u8]) -> Result<(), String> {
        let img = image::load_from_memory(png_bytes)
            .map_err(|e| format!("Failed to decode image for Linux clipboard: {}", e))?;
        let rgba = img.to_rgba8();
        let (width, height) = rgba.dimensions();
        with_clipboard(|clip| {
            let img_data = arboard::ImageData {
                width: width as usize,
                height: height as usize,
                bytes: std::borrow::Cow::Borrowed(&rgba),
            };
            clip.set_image(img_data).map_err(|e| e.to_string())
        })
    }

    fn set_html(&mut self, html: &str, plaintext: &str) -> Result<(), String> {
        match with_clipboard(|clip| {
            clip.set()
                .html(html, Some(plaintext))
                .map_err(|e| e.to_string())
        }) {
            Ok(()) => Ok(()),
            Err(_) => self.set_text(plaintext),
        }
    }
}

/// Reads the current Linux clipboard payload in priority order (`file_list`, `image`, `html`, `text`).
pub fn try_read_clipboard_payload_bounded(
    clip: &mut Clipboard,
) -> Result<Option<CapturedClipboardPayload>, String> {
    if let Some(files) = read_arboard_file_list(clip)? {
        return Ok(Some(files));
    }
    if let Some(image) = read_arboard_image(clip)? {
        return Ok(Some(image));
    }
    if let Some(html) = read_arboard_html_parts(clip, None)? {
        return Ok(Some(html));
    }
    read_arboard_text(clip)
}
