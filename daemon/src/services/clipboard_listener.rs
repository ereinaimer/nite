use std::sync::atomic::Ordering;
#[cfg(not(windows))]
use std::thread;
use std::time::Duration;

use crate::injector::IS_INJECTING;

#[cfg(target_os = "linux")]
use super::payload_content_hash;
#[cfg(not(windows))]
use super::{CLIPBOARD_CONDVAR, CLIPBOARD_SUSPENDED};
use super::{CLIPBOARD_SHOULD_SHUTDOWN, persist_captured_payload};

#[cfg(windows)]
static CLIPBOARD_HWND: std::sync::atomic::AtomicPtr<std::ffi::c_void> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

#[cfg(windows)]
static CLIPBOARD_THREAD_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[cfg(target_os = "macos")]
const INIT_RETRY_INTERVAL: Duration = Duration::from_secs(1);

pub(super) fn on_suspend() {
    #[cfg(windows)]
    {
        let hwnd = CLIPBOARD_HWND.load(Ordering::Relaxed);
        if !hwnd.is_null() {
            use windows_sys::Win32::System::DataExchange::RemoveClipboardFormatListener;
            // SAFETY: RemoveClipboardFormatListener is safe to call on a valid window handle.
            unsafe {
                let _ = RemoveClipboardFormatListener(hwnd as _);
            }
            tracing::debug!("Windows clipboard format listener removed (suspended)");
        }
    }
}

pub(super) fn on_resume() {
    #[cfg(windows)]
    {
        let hwnd = CLIPBOARD_HWND.load(Ordering::Relaxed);
        if !hwnd.is_null() {
            use windows_sys::Win32::System::DataExchange::AddClipboardFormatListener;
            // SAFETY: AddClipboardFormatListener is safe to call on a valid window handle.
            unsafe {
                let _ = AddClipboardFormatListener(hwnd as _);
            }
            tracing::debug!("Windows clipboard format listener added (resumed)");
        }
    }
}

pub(super) fn on_stop() {
    #[cfg(windows)]
    {
        let tid = CLIPBOARD_THREAD_ID.load(Ordering::Relaxed);
        if tid != 0 {
            use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
            // SAFETY: PostThreadMessageW posts WM_QUIT to the valid listener thread ID.
            unsafe {
                for _ in 0..100 {
                    if PostThreadMessageW(tid, WM_QUIT, 0, 0) != 0 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
    }
}

#[cfg(not(windows))]
fn wait_while_capture_idle() {
    let observed = nite_core::settings::settings_version();
    for _ in 0..8 {
        if CLIPBOARD_SHOULD_SHUTDOWN.load(Ordering::Relaxed)
            || !IS_INJECTING.load(Ordering::Relaxed)
            || nite_core::settings::settings_version() != observed
        {
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(not(windows))]
fn wait_while_suspended() -> bool {
    let Ok(mut suspended) = CLIPBOARD_SUSPENDED.lock() else {
        tracing::warn!("Clipboard suspend lock poisoned; stopping clipboard listener");
        return false;
    };
    while *suspended {
        match CLIPBOARD_CONDVAR.wait(suspended) {
            Ok(next) => suspended = next,
            Err(_) => {
                tracing::warn!("Clipboard suspend lock poisoned; stopping clipboard listener");
                return false;
            }
        }
    }
    true
}

#[cfg(target_os = "linux")]
pub(super) fn run_once() {
    const POLL_INTERVAL: Duration = Duration::from_millis(350);
    let mut backoff = crate::platform::circuit_breaker::ExponentialBackoff::new(
        Duration::from_millis(500),
        Duration::from_secs(10),
        2.0,
        Duration::from_secs(30),
    );
    let mut last_seen_hash: Option<String> = None;

    loop {
        if CLIPBOARD_SHOULD_SHUTDOWN.load(Ordering::Relaxed) || !wait_while_suspended() {
            break;
        }
        if IS_INJECTING.load(Ordering::Relaxed) {
            wait_while_capture_idle();
            continue;
        }

        let read_result = crate::platform::linux::with_clipboard(
            crate::platform::linux::try_read_clipboard_payload_bounded,
        );

        match read_result {
            Ok(Some(payload)) => {
                backoff.record_success();
                let hash = payload_content_hash(&payload);
                if last_seen_hash.as_deref() != Some(hash.as_str()) {
                    last_seen_hash = Some(hash);
                    persist_captured_payload(payload);
                }
                thread::sleep(POLL_INTERVAL);
            }
            Ok(None) => {
                backoff.record_success();
                last_seen_hash = None;
                thread::sleep(POLL_INTERVAL);
            }
            Err(error) => {
                tracing::warn!(
                    "Clipboard history listener error: {}. Resetting connection.",
                    error
                );
                backoff.wait();
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) fn run_once() {
    use objc2_app_kit::NSPasteboard;

    const POLL_INTERVAL: Duration = Duration::from_millis(200);
    let mut clip_opt: Option<arboard::Clipboard> = None;
    let mut last_change_count = NSPasteboard::generalPasteboard().changeCount();

    loop {
        if CLIPBOARD_SHOULD_SHUTDOWN.load(Ordering::Relaxed) || !wait_while_suspended() {
            break;
        }
        if IS_INJECTING.load(Ordering::Relaxed) {
            wait_while_capture_idle();
            continue;
        }

        let current = NSPasteboard::generalPasteboard().changeCount();
        if current == last_change_count {
            thread::sleep(POLL_INTERVAL);
            continue;
        }
        last_change_count = current;

        let clip = match &mut clip_opt {
            Some(c) => c,
            None => match arboard::Clipboard::new() {
                Ok(c) => {
                    clip_opt = Some(c);
                    let Some(c) = clip_opt.as_mut() else {
                        thread::sleep(INIT_RETRY_INTERVAL);
                        continue;
                    };
                    c
                }
                Err(e) => {
                    tracing::warn!(
                        "Failed to initialize clipboard listener: {}. Retrying...",
                        e
                    );
                    thread::sleep(INIT_RETRY_INTERVAL);
                    continue;
                }
            },
        };

        match crate::platform::macos::clipboard::try_read_clipboard_payload_bounded(clip) {
            Ok(Some(payload)) => {
                persist_captured_payload(payload);
                thread::sleep(POLL_INTERVAL);
            }
            Ok(None) => thread::sleep(POLL_INTERVAL),
            Err(error) => {
                tracing::warn!(
                    "Clipboard history listener error: {}. Resetting connection.",
                    error
                );
                clip_opt = None;
                thread::sleep(INIT_RETRY_INTERVAL);
            }
        }
    }
}

#[cfg(windows)]
pub(super) fn run_once() {
    // SAFETY: GetCurrentThreadId retrieves the OS thread ID of the calling thread.
    // It always succeeds and has no failure modes.
    let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    CLIPBOARD_THREAD_ID.store(tid, Ordering::Relaxed);

    use std::ptr::null;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::DataExchange::{
        AddClipboardFormatListener, GetClipboardSequenceNumber, RemoveClipboardFormatListener,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        HWND_MESSAGE, MSG, RegisterClassW, TranslateMessage, WM_DESTROY, WNDCLASSW,
    };

    const WM_CLIPBOARDUPDATE: u32 = 0x031D;
    static LAST_EVENT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static LAST_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

    // SAFETY: Win32 window procedure called by the OS on the thread's message queue.
    // `hwnd` is a valid window handle created by CreateWindowExW below. The function
    // pointer is registered via WNDCLASSW.lpfnWndProc and must have the `system` ABI.
    unsafe extern "system" fn window_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_CLIPBOARDUPDATE {
            // SAFETY: GetClipboardSequenceNumber has no preconditions and returns the
            // system clipboard sequence counter (or 0 if inaccessible).
            let seq = unsafe { GetClipboardSequenceNumber() };
            if seq != 0 && seq == LAST_SEQ.load(Ordering::Relaxed) {
                return 0;
            }

            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            if now.saturating_sub(LAST_EVENT.load(Ordering::Relaxed)) < 50 {
                return 0;
            }

            if IS_INJECTING.load(Ordering::Relaxed) {
                if seq != 0 {
                    LAST_SEQ.store(seq, Ordering::Relaxed);
                }
                return 0;
            }

            for _ in 0..10 {
                match crate::platform::windows::clipboard::try_read_clipboard_payload_bounded() {
                    Ok(Some(payload)) => {
                        if seq != 0 {
                            LAST_SEQ.store(seq, Ordering::Relaxed);
                        }
                        LAST_EVENT.store(now, Ordering::Relaxed);
                        persist_captured_payload(payload);
                        break;
                    }
                    Ok(None) => {
                        if seq != 0 {
                            LAST_SEQ.store(seq, Ordering::Relaxed);
                        }
                        break;
                    }
                    Err(_err) => std::thread::sleep(Duration::from_millis(15)),
                }
            }
            return 0;
        } else if message == WM_DESTROY {
            return 0;
        }
        // SAFETY: DefWindowProcW forwards unhandled messages to the default window
        // procedure with the parameters passed by the OS for a valid `hwnd`.
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    }

    let class_name: Vec<u16> = "NiteClipboardMonitor"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: GetModuleHandleW(null()) returns the current executable module handle.
    let instance = unsafe { GetModuleHandleW(null()) };

    let window_class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        lpszClassName: class_name.as_ptr(),
        ..Default::default()
    };

    // SAFETY: RegisterClassW receives a stack-local initialized WNDCLASSW with valid pointers.
    let atom = unsafe { RegisterClassW(&window_class) };
    if atom == 0 {
        // SAFETY: GetLastError retrieves the calling thread's last Win32 error code.
        let err = unsafe { windows_sys::Win32::Foundation::GetLastError() };
        if err != 1410 {
            tracing::error!("Failed to register clipboard monitor window class: {}", err);
            return;
        }
    }

    // SAFETY: CreateWindowExW creates a message-only window for the registered `class_name`.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        tracing::error!("Failed to create clipboard monitor window");
        return;
    }

    // SAFETY: AddClipboardFormatListener registers the valid message-only `hwnd`.
    if unsafe { AddClipboardFormatListener(hwnd) } == 0 {
        tracing::error!("Failed to register clipboard format listener");
        // SAFETY: `hwnd` was created by CreateWindowExW on this thread and has not
        // been destroyed yet; DestroyWindow releases it before returning early.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return;
    }

    CLIPBOARD_HWND.store(hwnd as _, Ordering::Relaxed);
    tracing::debug!("Windows clipboard monitor is listening for WM_CLIPBOARDUPDATE");

    let mut message = MSG::default();
    loop {
        if CLIPBOARD_SHOULD_SHUTDOWN.load(Ordering::Relaxed) {
            break;
        }
        // SAFETY: GetMessageW reads from the current thread's queue into stack-local `MSG`.
        let status = unsafe { GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) };
        if status > 0 {
            // SAFETY: TranslateMessage and DispatchMessageW operate on the valid `MSG`.
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        } else {
            if status < 0 {
                tracing::error!("Windows clipboard monitor message loop failed");
            }
            break;
        }
    }

    // SAFETY: Unregister clipboard listener and destroy the message-only `hwnd` before exit.
    unsafe {
        let _ = RemoveClipboardFormatListener(hwnd);
        let _ = DestroyWindow(hwnd);
    }
    CLIPBOARD_HWND.store(std::ptr::null_mut(), Ordering::Relaxed);
}

#[cfg(all(not(windows), not(target_os = "linux"), not(target_os = "macos")))]
pub(super) fn run_once() {
    std::thread::sleep(Duration::from_millis(500));
}
