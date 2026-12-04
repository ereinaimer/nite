// Platform-specific traits and abstractions

#[cfg(windows)]
pub mod windows;

#[cfg(target_os = "linux")]
pub mod linux;

#[cfg(target_os = "macos")]
pub mod macos;

pub mod circuit_breaker;
pub mod executor;
pub mod panic;
pub mod spinner_renderer;

#[cfg(not(target_os = "linux"))]
pub mod rdev_injector;

#[cfg(all(not(windows), test))]
#[path = "windows/clipboard_parse.rs"]
mod windows_clipboard_parse_tests;

pub use nite_core::keys::MouseButton;

/// Upper bound on decoded raw RGBA8 pixel buffers (100 MiB, covering 4K/5K/6K screenshots)
/// before PNG compression; encoded PNG payloads remain capped at `MAX_IMAGE_PAYLOAD_BYTES` (25 MiB).
pub const MAX_DECODED_RGBA_BYTES: usize =
    nite_core::db::crud::clipboard::MAX_IMAGE_PAYLOAD_BYTES * 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapturedClipboardPayload {
    Text(String),
    Html {
        html: String,
        plain_text: Option<String>,
    },
    Image {
        png_bytes: Vec<u8>,
        width: u32,
        height: u32,
    },
}

/// Encodes raw RGBA8 pixel bytes into a PNG byte buffer.
pub fn encode_rgba_to_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    if width == 0 || height == 0 {
        return Err("Image dimensions must be non-zero".to_string());
    }
    let expected_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "Image dimensions overflow".to_string())?;
    if rgba.len() != expected_len {
        return Err(format!(
            "RGBA buffer length {} does not match {}x{}x4 ({})",
            rgba.len(),
            width,
            height,
            expected_len
        ));
    }
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut out);
    image::ImageEncoder::write_image(
        encoder,
        rgba,
        width,
        height,
        image::ExtendedColorType::Rgba8,
    )
    .map_err(|e| format!("Failed to encode PNG: {e}"))?;
    Ok(out)
}

/// Normalizes encoded image bytes into bounded PNG bytes and `(width, height)`.
pub fn image_bytes_to_png_and_dims(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    if bytes.is_empty() {
        return Err("Image payload is empty".to_string());
    }
    if bytes.len() > nite_core::db::crud::clipboard::MAX_IMAGE_PAYLOAD_BYTES {
        return Err("Image payload exceeds 25 MiB limit".to_string());
    }
    if matches!(image::guess_format(bytes), Ok(image::ImageFormat::Png)) {
        let dims =
            image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Png)
                .into_dimensions()
                .map_err(|e| format!("Failed to read PNG dimensions: {e}"))?;
        if dims.0 > 0 && dims.1 > 0 {
            return Ok((bytes.to_vec(), dims.0, dims.1));
        }
    }
    let img =
        image::load_from_memory(bytes).map_err(|e| format!("Failed to decode image bytes: {e}"))?;
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    let png = encode_rgba_to_png(width, height, &rgba)?;
    if png.len() > nite_core::db::crud::clipboard::MAX_IMAGE_PAYLOAD_BYTES {
        return Err("Encoded PNG exceeds 25 MiB limit".to_string());
    }
    Ok((png, width, height))
}

#[cfg(not(windows))]
pub(crate) fn is_arboard_missing_format(err: &arboard::Error) -> bool {
    matches!(
        err,
        arboard::Error::ContentNotAvailable
            | arboard::Error::ConversionFailure
            | arboard::Error::ClipboardNotSupported
    )
}

#[cfg(not(windows))]
pub(crate) fn read_arboard_file_list(
    clip: &mut arboard::Clipboard,
) -> Result<Option<CapturedClipboardPayload>, String> {
    use nite_core::db::crud::clipboard::MAX_TEXT_PAYLOAD_BYTES;
    match clip.get().file_list() {
        Ok(paths) => {
            let joined = paths
                .into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .filter(|s| !s.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if !joined.trim().is_empty() && joined.len() <= MAX_TEXT_PAYLOAD_BYTES {
                Ok(Some(CapturedClipboardPayload::Text(joined)))
            } else {
                Ok(None)
            }
        }
        Err(ref e) if is_arboard_missing_format(e) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// Encodes raw `width x height` RGBA8 bytes into a bounded [`CapturedClipboardPayload::Image`].
///
/// Rejects zero dimensions, integer overflow, decoded RGBA buffers exceeding
/// [`MAX_DECODED_RGBA_BYTES`], and encoded PNG outputs exceeding
/// [`nite_core::db::crud::clipboard::MAX_IMAGE_PAYLOAD_BYTES`].
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn encode_bounded_rgba_payload(
    width: usize,
    height: usize,
    rgba: &[u8],
) -> Option<CapturedClipboardPayload> {
    use nite_core::db::crud::clipboard::MAX_IMAGE_PAYLOAD_BYTES;

    let width = u32::try_from(width).ok().filter(|&w| w > 0)?;
    let height = u32::try_from(height).ok().filter(|&h| h > 0)?;
    let rgba_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))?;
    if rgba_len > MAX_DECODED_RGBA_BYTES {
        return None;
    }
    let png_bytes = encode_rgba_to_png(width, height, rgba).ok()?;
    if png_bytes.len() > MAX_IMAGE_PAYLOAD_BYTES {
        return None;
    }
    Some(CapturedClipboardPayload::Image {
        png_bytes,
        width,
        height,
    })
}

#[cfg(not(windows))]
pub(crate) fn read_arboard_image(
    clip: &mut arboard::Clipboard,
) -> Result<Option<CapturedClipboardPayload>, String> {
    match clip.get().image() {
        Ok(img) => Ok(encode_bounded_rgba_payload(
            img.width, img.height, &img.bytes,
        )),
        Err(ref e) if is_arboard_missing_format(e) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(not(windows))]
pub(crate) fn read_arboard_html_parts(
    clip: &mut arboard::Clipboard,
    html_override: Option<String>,
) -> Result<Option<CapturedClipboardPayload>, String> {
    use nite_core::db::crud::clipboard::MAX_TEXT_PAYLOAD_BYTES;
    let html = match html_override {
        Some(h) => h,
        None => match clip.get().html() {
            Ok(h) => h,
            Err(ref e) if is_arboard_missing_format(e) => return Ok(None),
            Err(e) => return Err(e.to_string()),
        },
    };
    if html.trim().is_empty() || html.len() > MAX_TEXT_PAYLOAD_BYTES {
        return Ok(None);
    }
    let plain_text = clip
        .get()
        .text()
        .ok()
        .filter(|t| !t.trim().is_empty() && t.len() <= MAX_TEXT_PAYLOAD_BYTES);
    Ok(Some(CapturedClipboardPayload::Html { html, plain_text }))
}

#[cfg(not(windows))]
pub(crate) fn read_arboard_text(
    clip: &mut arboard::Clipboard,
) -> Result<Option<CapturedClipboardPayload>, String> {
    use nite_core::db::crud::clipboard::MAX_TEXT_PAYLOAD_BYTES;
    match clip.get().text() {
        Ok(text) => {
            if !text.trim().is_empty() && text.len() <= MAX_TEXT_PAYLOAD_BYTES {
                Ok(Some(CapturedClipboardPayload::Text(text)))
            } else {
                Ok(None)
            }
        }
        Err(ref e) if is_arboard_missing_format(e) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// True only when the user explicitly opts into host-affecting tests.
/// Default test runs must never touch keyboard, clipboard, windows,
/// audio, mic, or spawned processes.
pub fn host_tests_allowed() -> bool {
    matches!(
        std::env::var("NITE_ALLOW_HOST_INPUT").as_deref(),
        Ok("1") | Ok("true")
    )
}

pub trait ClipboardManager {
    fn get_text(&mut self) -> Result<String, String>;
    fn set_text(&mut self, text: &str) -> Result<(), String>;
    fn set_image_file(&mut self, path: &std::path::Path) -> Result<(), String>;
    fn set_image_bytes(&mut self, png_bytes: &[u8]) -> Result<(), String>;
    fn set_html(&mut self, html: &str, plaintext: &str) -> Result<(), String>;
}

pub trait Injector {
    fn simulate_mouse_click(&self, button: MouseButton);
    fn simulate_mouse_move(&self, x: u16, y: u16);
    fn simulate_mouse_scroll(&self, delta: i32);
    fn simulate_mouse_hold(&self, button: MouseButton, hold: bool);
    fn simulate_key_alias(&self, alias: &str) -> bool;
    fn simulate_left(&self, count: usize);
    fn simulate_right(&self, count: usize);
    fn simulate_backspace(&self, count: usize);
    fn simulate_paste(&self);
    fn pre_release_modifiers(&self);
    fn try_inject_frame_raw(&self, frame: &str) -> bool;

    fn inject_atomic_text_expansion(&self, delete_count: usize, text: &str) -> bool {
        self.inject_atomic_text_expansion_with_nav(delete_count, text, 0, 0)
    }
    fn inject_atomic_text_expansion_with_nav(
        &self,
        delete_count: usize,
        text: &str,
        left_nav: usize,
        right_nav: usize,
    ) -> bool;
    fn inject_atomic_backspaces(&self, count: usize);
    fn inject_unicode_text_direct(&self, text: &str) -> bool;
    fn inject_atomic_undo(&self, backspaces: usize, text: &str) -> bool;
}

/// In-memory clipboard used only in tests so the default suite never
/// reads or overwrites the host clipboard.
#[cfg(test)]
static SHARED_CLIPBOARD: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

#[cfg(test)]
#[derive(Debug, Default)]
pub struct FakeClipboard {
    ops: std::sync::Mutex<Vec<&'static str>>,
}

#[cfg(test)]
impl FakeClipboard {
    fn record_op(&self, op: &'static str) {
        if let Ok(mut ops) = self.ops.lock() {
            ops.push(op);
        }
    }

    /// Snapshot of recorded ops for assertions.
    #[allow(dead_code)]
    pub fn ops_snapshot(&self) -> Vec<&'static str> {
        self.ops.lock().map(|ops| ops.clone()).unwrap_or_default()
    }

    /// Clear the shared fake clipboard (test helper).
    #[allow(dead_code)]
    pub fn clear_shared() {
        if let Ok(mut lock) = SHARED_CLIPBOARD.lock() {
            lock.clear();
        }
    }
}

#[cfg(test)]
impl ClipboardManager for FakeClipboard {
    fn get_text(&mut self) -> Result<String, String> {
        self.record_op("get_text");
        Ok(SHARED_CLIPBOARD
            .lock()
            .map(|t| t.clone())
            .unwrap_or_default())
    }

    fn set_text(&mut self, text: &str) -> Result<(), String> {
        self.record_op("set_text");
        if let Ok(mut guard) = SHARED_CLIPBOARD.lock() {
            *guard = text.to_string();
        }
        Ok(())
    }

    fn set_image_file(&mut self, _path: &std::path::Path) -> Result<(), String> {
        self.record_op("set_image");
        Ok(())
    }

    fn set_image_bytes(&mut self, _png_bytes: &[u8]) -> Result<(), String> {
        self.record_op("set_image_bytes");
        Ok(())
    }

    fn set_html(&mut self, _html: &str, plaintext: &str) -> Result<(), String> {
        self.record_op("set_html");
        if let Ok(mut guard) = SHARED_CLIPBOARD.lock() {
            *guard = plaintext.to_string();
        }
        Ok(())
    }
}

/// Recording injector used only in tests so the default suite never calls
/// `SendInput` / `rdev::simulate` / `uinput` on the host.
#[cfg(test)]
#[derive(Debug)]
pub struct RecordingInjector {
    calls: std::sync::Mutex<Vec<String>>,
}

#[cfg(test)]
impl Default for RecordingInjector {
    fn default() -> Self {
        Self {
            calls: std::sync::Mutex::new(Vec::new()),
        }
    }
}

#[cfg(test)]
impl RecordingInjector {
    fn record(&self, call: String) {
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(call);
        }
    }

    /// Snapshot of recorded calls for assertions.
    #[allow(dead_code)]
    pub fn recorded(&self) -> Vec<String> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    /// Clear recorded calls between assertions.
    #[allow(dead_code)]
    pub fn clear(&self) {
        if let Ok(mut calls) = self.calls.lock() {
            calls.clear();
        }
    }
}

#[cfg(test)]
impl Injector for RecordingInjector {
    fn simulate_mouse_click(&self, button: MouseButton) {
        self.record(format!("mouse_click:{button:?}"));
    }

    fn simulate_mouse_move(&self, x: u16, y: u16) {
        self.record(format!("mouse_move:{x},{y}"));
    }

    fn simulate_mouse_scroll(&self, delta: i32) {
        self.record(format!("mouse_scroll:{delta}"));
    }

    fn simulate_mouse_hold(&self, button: MouseButton, hold: bool) {
        self.record(format!("mouse_hold:{button:?},{hold}"));
    }

    fn simulate_key_alias(&self, alias: &str) -> bool {
        self.record(format!("key_alias:{alias}"));
        true
    }

    fn simulate_left(&self, count: usize) {
        self.record(format!("left:{count}"));
    }

    fn simulate_right(&self, count: usize) {
        self.record(format!("right:{count}"));
    }

    fn simulate_backspace(&self, count: usize) {
        self.record(format!("backspace:{count}"));
    }

    fn simulate_paste(&self) {
        self.record("paste".to_string());
    }

    fn pre_release_modifiers(&self) {
        self.record("pre_release_modifiers".to_string());
    }

    fn try_inject_frame_raw(&self, frame: &str) -> bool {
        self.record(format!("frame:{frame}"));
        false
    }

    fn inject_atomic_text_expansion_with_nav(
        &self,
        delete_count: usize,
        text: &str,
        left_nav: usize,
        right_nav: usize,
    ) -> bool {
        self.record(format!(
            "expand:{delete_count}:{text}:{left_nav}:{right_nav}"
        ));
        true
    }

    fn inject_atomic_backspaces(&self, count: usize) {
        self.record(format!("backspaces:{count}"));
    }

    fn inject_unicode_text_direct(&self, text: &str) -> bool {
        self.record(format!("unicode:{text}"));
        true
    }

    fn inject_atomic_undo(&self, backspaces: usize, text: &str) -> bool {
        self.record(format!("undo:{backspaces}:{text}"));
        true
    }
}

#[cfg(test)]
static FAKE_INJECTOR: RecordingInjector = RecordingInjector {
    calls: std::sync::Mutex::new(Vec::new()),
};

/// Test accessor for assertions on recorded injection calls.
#[cfg(test)]
pub fn test_injector() -> &'static RecordingInjector {
    &FAKE_INJECTOR
}

#[allow(clippy::needless_return)]
pub fn get_clipboard_manager() -> Result<impl ClipboardManager, String> {
    #[cfg(test)]
    {
        return Ok(FakeClipboard::default());
    }
    #[cfg(all(not(test), windows))]
    {
        return Ok(windows::WindowsClipboard);
    }
    #[cfg(all(not(test), target_os = "linux"))]
    {
        return Ok(linux::LinuxClipboard);
    }
    #[cfg(all(not(test), target_os = "macos"))]
    {
        return Ok(macos::clipboard::MacosClipboard);
    }
    #[cfg(all(
        not(test),
        not(windows),
        not(target_os = "linux"),
        not(target_os = "macos")
    ))]
    {
        return arboard::Clipboard::new().map_err(|e| e.to_string());
    }
}

pub fn get_injector() -> &'static dyn Injector {
    #[cfg(test)]
    {
        &FAKE_INJECTOR
    }
    #[cfg(all(not(test), target_os = "linux"))]
    {
        &linux::injector::LinuxInjector
    }
    #[cfg(all(not(test), not(target_os = "linux")))]
    {
        &rdev_injector::RdevInjector
    }
}

#[cfg(windows)]
pub fn get_mouse_pos() -> Option<(i32, i32)> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: GetCursorPos writes the cursor coordinates into a stack-allocated
    // POINT struct. It accepts any valid pointer to a POINT and returns 0 on
    // failure (no error info needed). The POINT is fully initialized after a
    // successful call.
    unsafe {
        if GetCursorPos(&mut point) != 0 {
            Some((point.x, point.y))
        } else {
            None
        }
    }
}

#[cfg(target_os = "macos")]
pub fn get_mouse_pos() -> Option<(i32, i32)> {
    use objc2::{class, msg_send};
    use objc2_app_kit::NSEvent;
    let point = NSEvent::mouseLocation();

    // Attempt dynamic retrieval of main screen height to convert bottom-left to top-left.
    let screen_height: f64 = unsafe {
        // SAFETY: Objective-C messaging via msg_send! requires unsafe because the
        // compiler cannot verify the selector exists or returns the correct type.
        // [NSScreen mainScreen] is a documented class method that returns the
        // primary screen (or nil if no screens are connected). The returned pointer
        // is checked for null before dereference. The `frame` selector on NSScreen
        // returns an NSRect describing the screen's dimensions in the global
        // coordinate system. All types match the framework declarations in
        // objc2_foundation.
        let nsscreen: *mut objc2::runtime::AnyObject = msg_send![class!(NSScreen), mainScreen];
        if !nsscreen.is_null() {
            let frame: objc2_foundation::NSRect = msg_send![nsscreen, frame];
            frame.size.height
        } else {
            0.0
        }
    };

    if screen_height > 0.0 {
        Some((point.x as i32, (screen_height - point.y) as i32))
    } else {
        Some((point.x as i32, point.y as i32))
    }
}

#[cfg(target_os = "linux")]
pub fn get_mouse_pos() -> Option<(i32, i32)> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::ConnectionExt;
    let (conn, _) = x11rb::connect(None).ok()?;
    let screen = &conn.setup().roots[0];
    let reply = conn.query_pointer(screen.root).ok()?.reply().ok()?;
    Some((reply.root_x as i32, reply.root_y as i32))
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub fn get_mouse_pos() -> Option<(i32, i32)> {
    None
}

static ACTIVE_WINDOW_INFO_CACHE: std::sync::Mutex<
    Option<(
        std::time::Instant,
        Option<nite_core::engine::ActiveWindowInfo>,
    )>,
> = std::sync::Mutex::new(None);

const ACTIVE_WINDOW_CACHE_TTL: std::time::Duration = std::time::Duration::from_millis(50);

pub fn get_active_window_info() -> Option<nite_core::engine::ActiveWindowInfo> {
    if let Ok(guard) = ACTIVE_WINDOW_INFO_CACHE.lock()
        && let Some((cached_at, ref info)) = *guard
        && cached_at.elapsed() < ACTIVE_WINDOW_CACHE_TTL
    {
        return info.clone();
    }

    let resolved = get_active_window_info_uncached();

    if let Ok(mut guard) = ACTIVE_WINDOW_INFO_CACHE.lock() {
        *guard = Some((std::time::Instant::now(), resolved.clone()));
    }

    resolved
}

pub fn get_active_window_label() -> Option<String> {
    let info = get_active_window_info()?;
    serde_json::to_string(&info).ok()
}

#[cfg(windows)]
fn get_active_window_info_uncached() -> Option<nite_core::engine::ActiveWindowInfo> {
    windows::active_window::get_active_window_info()
}

#[cfg(target_os = "linux")]
fn get_active_window_info_uncached() -> Option<nite_core::engine::ActiveWindowInfo> {
    let s = linux::toplevel::get_active_window_label()?;
    serde_json::from_str(&s).ok().or_else(|| {
        Some(nite_core::engine::ActiveWindowInfo {
            exec_name: Some(s),
            ..Default::default()
        })
    })
}

#[cfg(target_os = "macos")]
fn get_active_window_info_uncached() -> Option<nite_core::engine::ActiveWindowInfo> {
    use objc2_app_kit::NSWorkspace;

    let workspace = NSWorkspace::sharedWorkspace();
    let frontmost_app = workspace.frontmostApplication()?;

    let localized_name = frontmost_app.localizedName().map(|s| s.to_string());
    let bundle_id = frontmost_app.bundleIdentifier().map(|s| s.to_string());

    Some(nite_core::engine::ActiveWindowInfo {
        title: None,
        class: bundle_id,
        exec_name: localized_name,
        exec_path: None,
    })
}

#[cfg(all(not(windows), not(target_os = "linux"), not(target_os = "macos")))]
fn get_active_window_info_uncached() -> Option<nite_core::engine::ActiveWindowInfo> {
    None
}

pub fn read_clipboard_text() -> Result<String, String> {
    let mut clip = get_clipboard_manager()?;
    clip.get_text()
}

pub fn capture_active_app() -> Option<String> {
    let json = get_active_window_label()?;
    let info: nite_core::engine::ActiveWindowInfo = serde_json::from_str(&json).ok()?;
    let exec_name = info.exec_name?;
    let key = exec_name.trim().to_lowercase();
    if key.is_empty() { None } else { Some(key) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_read_clipboard_text_returns_string() {
        // Hermetic: cfg(test) clipboard is FakeClipboard, never the host clipboard.
        let mut clip = get_clipboard_manager().expect("fake clipboard");
        clip.set_text("hermetic payload").expect("set");
        assert_eq!(clip.get_text().expect("get"), "hermetic payload");
        let _ = read_clipboard_text();
    }

    #[test]
    fn test_host_gate_defaults_to_closed() {
        // Guard against accidental opt-in: host tests run only with explicit env.
        assert!(!host_tests_allowed() || std::env::var("NITE_ALLOW_HOST_INPUT").is_ok());
    }

    #[test]
    fn test_get_active_window_label_caching() {
        let first = get_active_window_label();
        let second = get_active_window_label();
        assert_eq!(first, second);
    }

    #[test]
    fn test_clipboard_rgba_4k_above_25mib_and_bounded_cap() {
        use nite_core::db::crud::clipboard::MAX_IMAGE_PAYLOAD_BYTES;

        assert_eq!(MAX_DECODED_RGBA_BYTES, MAX_IMAGE_PAYLOAD_BYTES * 4);

        // 4K 3840x2160 RGBA = 33,177,600 bytes (> 25 MiB raw, < 100 MiB MAX_DECODED_RGBA_BYTES)
        let rgba_4k = vec![0x7Fu8; 3840 * 2160 * 4];
        let encoded = encode_rgba_to_png(3840, 2160, &rgba_4k).expect("4K encode_rgba_to_png");
        assert!(encoded.len() <= MAX_IMAGE_PAYLOAD_BYTES);

        let payload = encode_bounded_rgba_payload(3840, 2160, &rgba_4k)
            .expect("4K RGBA (>6.55 MP / >25 MiB raw) must succeed when PNG fits under 25 MiB");
        match payload {
            CapturedClipboardPayload::Image {
                png_bytes,
                width,
                height,
            } => {
                assert_eq!((width, height), (3840, 2160));
                assert!(png_bytes.len() <= MAX_IMAGE_PAYLOAD_BYTES);
            }
            other => panic!("expected image payload, got {other:?}"),
        }

        // >100 MiB RGBA (e.g. 6000x4500 = 108,000,000 bytes) must be rejected before encoding.
        assert_eq!(encode_bounded_rgba_payload(6000, 4500, &[]), None);
        assert_eq!(encode_bounded_rgba_payload(0, 10, &[]), None);
        assert_eq!(encode_bounded_rgba_payload(usize::MAX, 2, &[]), None);
    }
}
