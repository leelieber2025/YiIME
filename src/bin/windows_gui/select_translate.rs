//! Global selection translation (including PDF text cleanup) and lightweight popup window.
use super::*;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::GlobalFree;
use windows_sys::Win32::Graphics::Gdi::LOGFONTW;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, CountClipboardFormats, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey,
    UnregisterHotKey, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_RCONTROL, VK_RMENU, VK_RSHIFT,
};
use yiime_core::{TranslateDirection, clean_pdf_text, detect_direction, normalize_ligatures};

pub(super) const SELECT_CLASS: &str = "YiIMESelectTranslate";
pub(super) const HOTKEY_ID_SELECT: i32 = 1;

const SEL_DIR_BTN: i32 = 401;
const SEL_PDF_CLEAN: i32 = 402;
const SEL_RETRANSLATE: i32 = 403;
const SEL_SOURCE: i32 = 404;
const SEL_RESULT: i32 = 405;
const SEL_STATUS: i32 = 406;
const SEL_COPY: i32 = 407;
const SEL_CLOSE: i32 = 408;

const CF_UNICODETEXT: u32 = 13;
const CF_BITMAP: u32 = 2;
const CF_METAFILEPICT: u32 = 3;
const CF_PALETTE: u32 = 9;
const CF_ENHMETAFILE: u32 = 14;
const CF_OWNERDISPLAY: u32 = 0x80;
const CF_DSPBITMAP: u32 = 0x82;
const CF_DSPMETAFILEPICT: u32 = 0x83;
const CF_DSPENHMETAFILE: u32 = 0x8E;
const CF_GDIOBJFIRST: u32 = 0x0300;
const CF_GDIOBJLAST: u32 = 0x03FF;
const CF_DIB: u32 = 8;
const CF_DIBV5: u32 = 17;
const SAVED_BYTES_MAX: usize = 32 * 1024 * 1024;
const VK_C: u16 = 0x43;

static CAPTURING: AtomicBool = AtomicBool::new(false);
static CAPTURED_TEXT: Mutex<Option<String>> = Mutex::new(None);
/// Finished translation replies not yet shown. A queue, so a late older reply can never
/// overwrite a newer one before the popup reads it.
static TRANSLATE_RESULT: Mutex<Vec<SelectReply>> = Mutex::new(Vec::new());

/// `(modifiers, vk)` of the selection-translation hotkey currently registered on the tray window.
static REGISTERED_SELECT_HOTKEY: Mutex<Option<(u32, u32)>> = Mutex::new(None);

struct SelectReply {
    request_id: u64,
    outcome: yiime_core::Outcome,
}

struct PopupState {
    owner_tray: HWND,
    font: HFONT,
    raw_text: String,
    direction: TranslateDirection,
    pdf_clean: bool,
    request_id: u64,
    /// Source text last written into the source box by the popup itself (CRLF line endings).
    auto_source: String,
    /// The user flipped the direction with the direction button; keep it until a new selection arrives.
    manual_direction: bool,
}

thread_local! {
    static SELECT_WINDOW: Cell<HWND> = const { Cell::new(null_mut()) };
    static POPUP_STATE: RefCell<Option<PopupState>> = const { RefCell::new(None) };
}

pub(super) fn is_select_open() -> bool {
    !SELECT_WINDOW.with(Cell::get).is_null()
}

pub(super) fn select_window() -> HWND {
    SELECT_WINDOW.with(Cell::get)
}

pub(super) unsafe fn close_select_popup() {
    let window = SELECT_WINDOW.with(Cell::get);
    if !window.is_null() {
        unsafe {
            DestroyWindow(window);
        }
    }
}

fn registered_select_hotkey() -> Option<(u32, u32)> {
    REGISTERED_SELECT_HOTKEY.lock().ok().and_then(|slot| *slot)
}

fn set_registered_select_hotkey(value: Option<(u32, u32)>) {
    if let Ok(mut slot) = REGISTERED_SELECT_HOTKEY.lock() {
        *slot = value;
    }
}

/// Registers (or unregisters when disabled) the global selection-translation hotkey on `hwnd`.
///
/// If the new shortcut cannot be registered (for example another program owns it), the previously
/// working shortcut is registered again so the feature keeps working.
pub(super) unsafe fn register_select_hotkey(hwnd: HWND) -> Result<(), String> {
    let previous = registered_select_hotkey();
    if !option(Flag::SelectTranslate) {
        unsafe {
            UnregisterHotKey(hwnd, HOTKEY_ID_SELECT);
        }
        set_registered_select_hotkey(None);
        return Ok(());
    }
    let key_text = select_translate_key_text();
    let Some(hotkey) = parse_hotkey(&key_text) else {
        return Err(format!("划词翻译快捷键无效：{key_text}"));
    };
    let mut mods = MOD_NOREPEAT;
    if hotkey.ctrl {
        mods |= MOD_CONTROL;
    }
    if hotkey.shift {
        mods |= MOD_SHIFT;
    }
    if hotkey.alt {
        mods |= MOD_ALT;
    }
    let wanted = (mods, hotkey.vk as u32);
    if previous == Some(wanted) {
        // Already registered on this window; registering it again would fail.
        return Ok(());
    }
    unsafe {
        UnregisterHotKey(hwnd, HOTKEY_ID_SELECT);
    }
    set_registered_select_hotkey(None);
    if unsafe { RegisterHotKey(hwnd, HOTKEY_ID_SELECT, wanted.0, wanted.1) } != 0 {
        set_registered_select_hotkey(Some(wanted));
        return Ok(());
    }
    let mut msg = format!("划词翻译快捷键 {key_text} 注册失败，可能与其他程序冲突");
    if let Some((prev_mods, prev_vk)) = previous {
        let restored = unsafe { RegisterHotKey(hwnd, HOTKEY_ID_SELECT, prev_mods, prev_vk) } != 0;
        if restored {
            set_registered_select_hotkey(Some((prev_mods, prev_vk)));
            msg.push_str("，已保留原快捷键");
        }
    }
    service_log(&msg);
    Err(msg)
}

pub(super) unsafe fn unregister_select_hotkey(hwnd: HWND) {
    unsafe {
        UnregisterHotKey(hwnd, HOTKEY_ID_SELECT);
    }
    set_registered_select_hotkey(None);
}

/// Notifies the running tray instance (if any) to reload the global hotkey after settings change.
pub(super) unsafe fn notify_tray_reload_hotkey(current_owner: HWND) -> Result<(), String> {
    if let Some(state) = unsafe { state_of(current_owner) }
        && !state.tsf_service
    {
        return unsafe { register_select_hotkey(current_owner) };
    }
    let class = wide(yiime_core::APP_WINDOW_CLASS);
    let tray = unsafe { FindWindowW(class.as_ptr(), wide(TRAY_TITLE).as_ptr()) };
    if !tray.is_null() {
        unsafe {
            PostMessageW(tray, WM_RELOAD_SELECT_HOTKEY, 0, 0);
        }
    }
    Ok(())
}

fn open_clipboard_retry(hwnd: HWND, retries: usize) -> bool {
    for attempt in 0..retries.max(1) {
        if unsafe { OpenClipboard(hwnd) } != 0 {
            return true;
        }
        if attempt + 1 < retries {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    false
}

fn read_clipboard_text(retries: usize) -> String {
    if !open_clipboard_retry(null_mut(), retries) {
        return String::new();
    }
    let text = unsafe {
        let handle = GetClipboardData(CF_UNICODETEXT);
        if handle.is_null() {
            String::new()
        } else {
            let ptr = GlobalLock(handle) as *const u16;
            if ptr.is_null() {
                String::new()
            } else {
                let max_units = GlobalSize(handle) / 2;
                let mut len = 0usize;
                while len < max_units && *ptr.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(ptr, len);
                let s = String::from_utf16_lossy(slice);
                GlobalUnlock(handle);
                s
            }
        }
    };
    unsafe {
        CloseClipboard();
    }
    text
}

/// Clipboard formats whose handle is not global memory (GDI objects or special handles);
/// they must not be read with `GlobalSize` / `GlobalLock`.
fn is_non_hglobal_format(kind: u32) -> bool {
    matches!(
        kind,
        CF_BITMAP
            | CF_METAFILEPICT
            | CF_PALETTE
            | CF_ENHMETAFILE
            | CF_OWNERDISPLAY
            | CF_DSPBITMAP
            | CF_DSPMETAFILEPICT
            | CF_DSPENHMETAFILE
    ) || (CF_GDIOBJFIRST..=CF_GDIOBJLAST).contains(&kind)
}

/// Copies one global-memory clipboard format. `Ok(None)` when the format has no data.
unsafe fn copy_clipboard_format(kind: u32) -> Result<Option<Vec<u8>>, ()> {
    let handle = unsafe { GetClipboardData(kind) };
    if handle.is_null() {
        return Ok(None);
    }
    let size = unsafe { GlobalSize(handle) };
    if size == 0 {
        return Ok(None);
    }
    let ptr = unsafe { GlobalLock(handle) } as *const u8;
    if ptr.is_null() {
        return Err(());
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec();
    unsafe {
        GlobalUnlock(handle);
    }
    Ok(Some(bytes))
}

/// Saves every restorable clipboard format (text, images as DIB, files, HTML/RTF, and private
/// application formats such as Office data, as long as they are global memory).
fn save_clipboard(hwnd: HWND) -> Option<Vec<(u32, Vec<u8>)>> {
    if !open_clipboard_retry(hwnd, 6) {
        service_log("划词翻译：无法打开剪贴板保存原内容");
        return None;
    }
    let saved = unsafe {
        if CountClipboardFormats() == 0 {
            Some(Vec::new())
        } else {
            let mut formats: Vec<u32> = Vec::new();
            let mut kind = EnumClipboardFormats(0);
            while kind != 0 {
                formats.push(kind);
                kind = EnumClipboardFormats(kind);
            }
            // A bitmap may only be stored as CF_BITMAP; ask for the synthesized DIB so it can be restored.
            if formats.contains(&CF_BITMAP) || formats.contains(&CF_DSPBITMAP) {
                if !formats.contains(&CF_DIB) && IsClipboardFormatAvailable(CF_DIB) != 0 {
                    formats.push(CF_DIB);
                }
                if !formats.contains(&CF_DIBV5) && IsClipboardFormatAvailable(CF_DIBV5) != 0 {
                    formats.push(CF_DIBV5);
                }
            }
            let mut out = Vec::new();
            let mut total = 0usize;
            let mut failed = false;
            for kind in formats {
                if is_non_hglobal_format(kind) {
                    continue;
                }
                match copy_clipboard_format(kind) {
                    Ok(Some(bytes)) => {
                        total = total.saturating_add(bytes.len());
                        if total > SAVED_BYTES_MAX {
                            failed = true;
                            break;
                        }
                        out.push((kind, bytes));
                    }
                    Ok(None) => {}
                    Err(()) => {
                        failed = true;
                        break;
                    }
                }
            }
            if failed || out.is_empty() {
                None
            } else {
                Some(out)
            }
        }
    };
    unsafe {
        CloseClipboard();
    }
    if saved.is_none() {
        service_log("划词翻译：原剪贴板内容无法备份，取词后将不恢复");
    }
    saved
}

fn restore_clipboard(hwnd: HWND, saved: &[(u32, Vec<u8>)], expected_seq: u32) -> bool {
    if !open_clipboard_retry(hwnd, 6) {
        return false;
    }
    let ok = unsafe {
        if GetClipboardSequenceNumber() != expected_seq {
            false
        } else {
            let mut blocks: Vec<(u32, *mut std::ffi::c_void)> = Vec::with_capacity(saved.len());
            let mut alloc_ok = true;
            for (kind, data) in saved {
                let handle = GlobalAlloc(GMEM_MOVEABLE, data.len());
                if handle.is_null() {
                    alloc_ok = false;
                    break;
                }
                let ptr = GlobalLock(handle) as *mut u8;
                if ptr.is_null() {
                    GlobalFree(handle);
                    alloc_ok = false;
                    break;
                }
                std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
                GlobalUnlock(handle);
                blocks.push((*kind, handle));
            }
            if !alloc_ok || EmptyClipboard() == 0 {
                for (_, block) in blocks {
                    GlobalFree(block);
                }
                false
            } else {
                for (kind, handle) in blocks {
                    if SetClipboardData(kind, handle).is_null() {
                        GlobalFree(handle);
                    }
                }
                true
            }
        }
    };
    unsafe {
        CloseClipboard();
    }
    ok
}

fn wait_for_steady_clipboard(quiet: Duration, limit: Duration) -> u32 {
    let deadline = Instant::now() + limit;
    let mut seq = unsafe { GetClipboardSequenceNumber() };
    let mut steady_since = Instant::now();
    while Instant::now() < deadline && steady_since.elapsed() < quiet {
        std::thread::sleep(Duration::from_millis(10));
        let latest = unsafe { GetClipboardSequenceNumber() };
        if latest != seq {
            seq = latest;
            steady_since = Instant::now();
        }
    }
    seq
}

fn key_event(vk: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_keys(events: &[INPUT]) {
    if !events.is_empty() {
        unsafe {
            SendInput(
                events.len() as u32,
                events.as_ptr(),
                size_of::<INPUT>() as i32,
            );
        }
    }
}

fn key_down(vk: u16) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16) & 0x8000 != 0 }
}

/// Releases held hotkey modifiers, sends Ctrl+C, reads the selected text, and restores the prior
/// clipboard content (same strategy as ReadOut's `copy_selection_to_clipboard`).
fn copy_selection(hwnd: HWND) -> String {
    let saved = save_clipboard(hwnd);
    let seq_before = unsafe { GetClipboardSequenceNumber() };

    let mod_deadline = Instant::now() + Duration::from_millis(180);
    let held_mods = [VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN];
    while Instant::now() < mod_deadline {
        if !held_mods.iter().copied().any(key_down) {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    let release: Vec<INPUT> = [
        VK_LMENU,
        VK_RMENU,
        VK_MENU,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_SHIFT,
        VK_LWIN,
        VK_RWIN,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_CONTROL,
    ]
    .into_iter()
    .filter(|&vk| key_down(vk))
    .map(|vk| key_event(vk, true))
    .collect();
    if !release.is_empty() {
        send_keys(&release);
        std::thread::sleep(Duration::from_millis(20));
    }

    send_keys(&[
        key_event(VK_CONTROL, false),
        key_event(VK_C, false),
        key_event(VK_C, true),
        key_event(VK_CONTROL, true),
    ]);

    let deadline = Instant::now() + Duration::from_millis(450);
    while Instant::now() < deadline {
        if unsafe { GetClipboardSequenceNumber() } != seq_before {
            let seq =
                wait_for_steady_clipboard(Duration::from_millis(40), Duration::from_millis(200));
            let text = read_clipboard_text(6);
            if let Some(ref saved) = saved {
                let _ = restore_clipboard(hwnd, saved, seq);
            }
            return text;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    String::new()
}

/// Starts capturing the currently selected text on a background thread; posts `WM_SELECT_CAPTURED`
/// to `tray_hwnd` when finished.
pub(super) fn trigger_selection_capture(tray_hwnd: HWND) {
    if CAPTURING
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let hwnd_raw = tray_hwnd as usize;
    std::thread::spawn(move || {
        let hwnd = hwnd_raw as HWND;
        let text = copy_selection(hwnd);
        if let Ok(mut slot) = CAPTURED_TEXT.lock() {
            *slot = Some(text);
        }
        CAPTURING.store(false, Ordering::SeqCst);
        unsafe {
            PostMessageW(hwnd, WM_SELECT_CAPTURED, 0, 0);
        }
    });
}

/// Handles `WM_SELECT_CAPTURED` on the tray window.
pub(super) unsafe fn on_selection_captured(tray_hwnd: HWND) {
    let raw = CAPTURED_TEXT
        .lock()
        .ok()
        .and_then(|mut slot| slot.take())
        .unwrap_or_default();
    unsafe {
        open_select_popup(tray_hwnd, raw);
    }
}

fn to_crlf(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\r\n")
}

fn scale_px(px: i32, dpi: u32) -> i32 {
    ((px as i64 * dpi as i64 + 48) / 96) as i32
}

fn popup_dpi(hwnd: HWND) -> u32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi >= 96 {
        dpi
    } else {
        unsafe { GetDpiForSystem() }.max(96)
    }
}

unsafe fn create_popup_font(dpi: u32) -> HFONT {
    let mut lf: LOGFONTW = unsafe { std::mem::zeroed() };
    lf.lfHeight = -scale_px(14, dpi);
    lf.lfWeight = 400;
    lf.lfQuality = CLEARTYPE_QUALITY;
    for (dst, src) in lf
        .lfFaceName
        .iter_mut()
        .zip("Microsoft YaHei UI".encode_utf16())
    {
        *dst = src;
    }
    unsafe { CreateFontIndirectW(&lf) }
}

unsafe fn layout_popup(hwnd: HWND) {
    let dpi = popup_dpi(hwnd);
    let mut rc: RECT = unsafe { std::mem::zeroed() };
    unsafe {
        GetClientRect(hwnd, &mut rc);
    }
    let cw = (rc.right - rc.left).max(scale_px(320, dpi));
    let ch = (rc.bottom - rc.top).max(scale_px(220, dpi));
    let pad = scale_px(10, dpi);
    let gap = scale_px(8, dpi);
    let top_h = scale_px(26, dpi);
    let bot_h = scale_px(28, dpi);
    let full_w = (cw - pad * 2).max(100);

    let dir_w = scale_px(96, dpi);
    let trans_w = scale_px(76, dpi);
    let pdf_x = pad + dir_w + gap;
    let pdf_w = (cw - pad - trans_w - gap - pdf_x).max(scale_px(100, dpi));

    let copy_w = scale_px(88, dpi);
    let close_w = scale_px(64, dpi);
    let close_x = cw - pad - close_w;
    let copy_x = close_x - gap - copy_w;
    let status_w = (copy_x - gap - pad).max(scale_px(60, dpi));

    let edits_top = pad + top_h + gap;
    let edits_bot = ch - pad - bot_h - gap;
    let avail_h = (edits_bot - edits_top - gap).max(scale_px(80, dpi));
    let src_h = (avail_h * 42 / 100).max(scale_px(40, dpi));
    let res_h = (avail_h - src_h).max(scale_px(40, dpi));
    let bot_y = ch - pad - bot_h;

    let mv = |id: i32, x: i32, y: i32, w: i32, h: i32| unsafe {
        let child = GetDlgItem(hwnd, id);
        if !child.is_null() {
            MoveWindow(child, x, y, w, h, 1);
        }
    };
    mv(SEL_DIR_BTN, pad, pad, dir_w, top_h);
    mv(SEL_PDF_CLEAN, pdf_x, pad, pdf_w, top_h);
    mv(SEL_RETRANSLATE, cw - pad - trans_w, pad, trans_w, top_h);
    mv(SEL_SOURCE, pad, edits_top, full_w, src_h);
    mv(SEL_RESULT, pad, edits_top + src_h + gap, full_w, res_h);
    mv(SEL_STATUS, pad, bot_y + scale_px(4, dpi), status_w, bot_h);
    mv(SEL_COPY, copy_x, bot_y, copy_w, bot_h);
    mv(SEL_CLOSE, close_x, bot_y, close_w, bot_h);
}

unsafe fn start_translation(hwnd: HWND) {
    let source = unsafe { get_text(GetDlgItem(hwnd, SEL_SOURCE)) };
    let trimmed = source.trim().to_owned();
    if trimmed.is_empty() {
        unsafe {
            set_text(GetDlgItem(hwnd, SEL_RESULT), "");
            set_text(
                GetDlgItem(hwnd, SEL_STATUS),
                "未选中文字，可在此粘贴后点击“翻译”",
            );
        }
        return;
    }
    let (owner_tray, direction, request_id) = POPUP_STATE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some(ps) = guard.as_mut() else {
            return (null_mut(), TranslateDirection::EnToZh, 0);
        };
        ps.request_id = ps.request_id.wrapping_add(1).max(1);
        (ps.owner_tray, ps.direction, ps.request_id)
    });
    if owner_tray.is_null() {
        return;
    }
    let settings = unsafe {
        state_of(owner_tray)
            .map(current_settings)
            .unwrap_or_else(load_settings)
    };
    unsafe {
        set_text(GetDlgItem(hwnd, SEL_RESULT), "翻译中…");
        set_text(
            GetDlgItem(hwnd, SEL_STATUS),
            &format!("{} · 翻译中…", direction.label()),
        );
    }
    let hwnd_raw = hwnd as usize;
    std::thread::spawn(move || {
        let outcome = yiime_core::translate_directed(&settings, &trimmed, direction);
        if let Ok(mut slot) = TRANSLATE_RESULT.lock() {
            slot.push(SelectReply {
                request_id,
                outcome,
            });
        }
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_SELECT_TRANSLATED, 0, 0);
        }
    });
}

unsafe fn apply_source_from_raw(hwnd: HWND) {
    let (text, dir) = POPUP_STATE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some(ps) = guard.as_mut() else {
            return (String::new(), TranslateDirection::EnToZh);
        };
        let prepared = if ps.pdf_clean {
            clean_pdf_text(&ps.raw_text)
        } else {
            normalize_ligatures(&ps.raw_text).trim().to_owned()
        };
        if !prepared.is_empty() {
            ps.direction = detect_direction(&prepared);
        }
        (prepared, ps.direction)
    });
    let shown = to_crlf(&text);
    POPUP_STATE.with(|cell| {
        if let Some(ps) = cell.borrow_mut().as_mut() {
            ps.auto_source = shown.clone();
        }
    });
    unsafe {
        set_text(GetDlgItem(hwnd, SEL_DIR_BTN), &format!("{} ⇄", dir.label()));
        set_text(GetDlgItem(hwnd, SEL_SOURCE), &shown);
    }
}

/// Like [`apply_source_from_raw`], but keeps a direction the user chose manually.
unsafe fn apply_source_from_raw_keep_direction(hwnd: HWND) {
    let manual =
        POPUP_STATE.with(|cell| cell.borrow().as_ref().is_some_and(|ps| ps.manual_direction));
    if !manual {
        unsafe {
            apply_source_from_raw(hwnd);
        }
        return;
    }
    let text = POPUP_STATE.with(|cell| {
        let guard = cell.borrow();
        let Some(ps) = guard.as_ref() else {
            return String::new();
        };
        if ps.pdf_clean {
            clean_pdf_text(&ps.raw_text)
        } else {
            normalize_ligatures(&ps.raw_text).trim().to_owned()
        }
    });
    let shown = to_crlf(&text);
    POPUP_STATE.with(|cell| {
        if let Some(ps) = cell.borrow_mut().as_mut() {
            ps.auto_source = shown.clone();
        }
    });
    unsafe {
        set_text(GetDlgItem(hwnd, SEL_SOURCE), &shown);
    }
}

/// Opens (or updates) the lightweight selection-translation popup near the mouse cursor.
pub(super) unsafe fn open_select_popup(owner_tray: HWND, raw_text: String) {
    let existing = SELECT_WINDOW.with(Cell::get);
    let hwnd = if !existing.is_null() && unsafe { IsWindow(existing) } != 0 {
        existing
    } else {
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME;
        let ex_style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let mut pt = POINT { x: 0, y: 0 };
        unsafe {
            GetCursorPos(&mut pt);
        }
        let monitor = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
        let mut mi: MONITORINFO = unsafe { std::mem::zeroed() };
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        let work = if !monitor.is_null() && unsafe { GetMonitorInfoW(monitor, &mut mi) } != 0 {
            mi.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: unsafe { GetSystemMetrics(SM_CXSCREEN) },
                bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) },
            }
        };
        let dpi = unsafe { GetDpiForSystem() }.max(96);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: scale_px(480, dpi),
            bottom: scale_px(330, dpi),
        };
        unsafe {
            AdjustWindowRectExForDpi(&mut rect, style, 0, ex_style, dpi);
        }
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        let x = (pt.x + scale_px(12, dpi))
            .min(work.right - w - scale_px(8, dpi))
            .max(work.left + scale_px(8, dpi));
        let y = (pt.y + scale_px(18, dpi))
            .min(work.bottom - h - scale_px(8, dpi))
            .max(work.top + scale_px(8, dpi));

        POPUP_STATE.with(|cell| {
            *cell.borrow_mut() = Some(PopupState {
                owner_tray,
                font: null_mut(),
                raw_text: String::new(),
                direction: TranslateDirection::EnToZh,
                pdf_clean: true,
                request_id: 0,
                auto_source: String::new(),
                manual_direction: false,
            });
        });

        let window = unsafe {
            CreateWindowExW(
                ex_style,
                wide(SELECT_CLASS).as_ptr(),
                wide("YiIME 译 · 划词翻译").as_ptr(),
                style,
                x,
                y,
                w,
                h,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null()),
                null(),
            )
        };
        if window.is_null() {
            POPUP_STATE.with(|cell| *cell.borrow_mut() = None);
            return;
        }
        SELECT_WINDOW.with(|cell| cell.set(window));
        window
    };

    POPUP_STATE.with(|cell| {
        if let Some(ps) = cell.borrow_mut().as_mut() {
            ps.owner_tray = owner_tray;
            ps.raw_text = raw_text;
            ps.manual_direction = false;
        }
    });

    unsafe {
        let checked = POPUP_STATE.with(|cell| cell.borrow().as_ref().is_none_or(|ps| ps.pdf_clean));
        SendMessageW(
            GetDlgItem(hwnd, SEL_PDF_CLEAN),
            BM_SETCHECK,
            checked as usize,
            0,
        );
        apply_source_from_raw(hwnd);
        ShowWindow(hwnd, SW_SHOWNORMAL);
        SetForegroundWindow(hwnd);
        if get_text(GetDlgItem(hwnd, SEL_SOURCE)).trim().is_empty() {
            SetFocus(GetDlgItem(hwnd, SEL_SOURCE));
        }
        start_translation(hwnd);
    }
}

unsafe extern "system" fn popup_edit_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let prev = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if msg == WM_KEYDOWN {
        let vk = w as u16;
        let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) < 0 };
        if vk == 0x1B {
            // Esc closes the popup.
            let parent = unsafe { GetParent(hwnd) };
            if !parent.is_null() {
                unsafe {
                    PostMessageW(parent, WM_CLOSE, 0, 0);
                }
                return 0;
            }
        } else if ctrl && vk == b'A' as u16 {
            unsafe {
                SendMessageW(hwnd, EM_SETSEL, 0, -1);
            }
            return 0;
        } else if ctrl && vk == 0x0D {
            // Ctrl+Enter re-translates.
            let parent = unsafe { GetParent(hwnd) };
            if !parent.is_null() {
                unsafe {
                    PostMessageW(parent, WM_COMMAND, SEL_RETRANSLATE as usize, 0);
                }
                return 0;
            }
        }
    }
    if prev != 0 {
        let proc: WNDPROC = Some(unsafe {
            std::mem::transmute::<
                isize,
                unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
            >(prev)
        });
        unsafe { CallWindowProcW(proc, hwnd, msg, w, l) }
    } else {
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }
}

pub(super) unsafe extern "system" fn select_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => unsafe {
            let dpi = popup_dpi(hwnd);
            let font = create_popup_font(dpi);
            POPUP_STATE.with(|cell| {
                if let Some(ps) = cell.borrow_mut().as_mut() {
                    ps.font = font;
                }
            });
            let dir_btn = control(
                hwnd,
                "BUTTON",
                "英 → 中 ⇄",
                WS_TABSTOP,
                0,
                0,
                96,
                26,
                SEL_DIR_BTN,
            );
            let pdf_chk = control(
                hwnd,
                "BUTTON",
                "PDF 去空格/换行",
                BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
                0,
                0,
                140,
                26,
                SEL_PDF_CLEAN,
            );
            SendMessageW(pdf_chk, BM_SETCHECK, 1, 0);
            let trans_btn = control(
                hwnd,
                "BUTTON",
                "翻译",
                BS_DEFPUSHBUTTON as u32 | WS_TABSTOP,
                0,
                0,
                76,
                26,
                SEL_RETRANSLATE,
            );
            let src_edit = control(
                hwnd,
                "EDIT",
                "",
                ES_MULTILINE as u32
                    | ES_AUTOVSCROLL as u32
                    | ES_WANTRETURN as u32
                    | WS_VSCROLL
                    | WS_TABSTOP,
                0,
                0,
                400,
                100,
                SEL_SOURCE,
            );
            let res_edit = control(
                hwnd,
                "EDIT",
                "",
                ES_MULTILINE as u32
                    | ES_AUTOVSCROLL as u32
                    | ES_READONLY as u32
                    | WS_VSCROLL
                    | WS_TABSTOP,
                0,
                0,
                400,
                140,
                SEL_RESULT,
            );
            let status = control(hwnd, "STATIC", "", 0, 0, 0, 200, 24, SEL_STATUS);
            let copy_btn = control(
                hwnd,
                "BUTTON",
                "复制译文",
                WS_TABSTOP,
                0,
                0,
                88,
                28,
                SEL_COPY,
            );
            let close_btn = control(hwnd, "BUTTON", "关闭", WS_TABSTOP, 0, 0, 64, 28, SEL_CLOSE);

            for child in [
                dir_btn, pdf_chk, trans_btn, src_edit, res_edit, status, copy_btn, close_btn,
            ] {
                if !child.is_null() && !font.is_null() {
                    SendMessageW(child, WM_SETFONT, font as usize, 1);
                }
            }
            for edit in [src_edit, res_edit] {
                if !edit.is_null() {
                    SendMessageW(edit, EM_LIMITTEXT, 65536, 0);
                    let prev = SetWindowLongPtrW(
                        edit,
                        GWLP_WNDPROC,
                        popup_edit_proc as *const () as isize,
                    );
                    SetWindowLongPtrW(edit, GWLP_USERDATA, prev);
                }
            }
            layout_popup(hwnd);
            0
        },
        WM_SIZE => {
            if w != SIZE_MINIMIZED as usize {
                unsafe {
                    layout_popup(hwnd);
                }
            }
            0
        }
        WM_GETMINMAXINFO => {
            let dpi = popup_dpi(hwnd);
            let info = l as *mut MINMAXINFO;
            unsafe {
                (*info).ptMinTrackSize.x = scale_px(360, dpi);
                (*info).ptMinTrackSize.y = scale_px(240, dpi);
            }
            0
        }
        WM_SELECT_TRANSLATED => {
            let replies: Vec<SelectReply> = TRANSLATE_RESULT
                .lock()
                .map(|mut slot| std::mem::take(&mut *slot))
                .unwrap_or_default();
            let current_id =
                POPUP_STATE.with(|cell| cell.borrow().as_ref().map_or(0, |ps| ps.request_id));
            let reply = replies
                .into_iter()
                .rev()
                .find(|reply| reply.request_id == current_id);
            if let Some(reply) = reply {
                match reply.outcome.result {
                    Ok(translated) => unsafe {
                        set_text(GetDlgItem(hwnd, SEL_RESULT), &to_crlf(&translated));
                        let status = reply
                            .outcome
                            .status
                            .unwrap_or_else(|| "翻译完成".to_owned());
                        set_text(GetDlgItem(hwnd, SEL_STATUS), &status);
                    },
                    Err(err) => unsafe {
                        set_text(GetDlgItem(hwnd, SEL_RESULT), &to_crlf(&err));
                        set_text(GetDlgItem(hwnd, SEL_STATUS), "翻译失败");
                    },
                }
            }
            0
        }
        WM_COMMAND => {
            let id = (w & 0xffff) as i32;
            match id {
                SEL_DIR_BTN => {
                    let next_dir = POPUP_STATE.with(|cell| {
                        let mut guard = cell.borrow_mut();
                        let ps = guard.as_mut()?;
                        ps.direction = ps.direction.flip();
                        ps.manual_direction = true;
                        Some(ps.direction)
                    });
                    if let Some(dir) = next_dir {
                        unsafe {
                            set_text(GetDlgItem(hwnd, SEL_DIR_BTN), &format!("{} ⇄", dir.label()));
                            start_translation(hwnd);
                        }
                    }
                }
                SEL_PDF_CLEAN => unsafe {
                    let on = SendMessageW(GetDlgItem(hwnd, SEL_PDF_CLEAN), BM_GETCHECK, 0, 0) == 1;
                    let current = get_text(GetDlgItem(hwnd, SEL_SOURCE));
                    let has_raw = POPUP_STATE.with(|cell| {
                        if let Some(ps) = cell.borrow_mut().as_mut() {
                            ps.pdf_clean = on;
                            !ps.raw_text.is_empty()
                        } else {
                            false
                        }
                    });
                    if has_raw {
                        let edited = POPUP_STATE.with(|cell| {
                            cell.borrow()
                                .as_ref()
                                .is_some_and(|ps| current != ps.auto_source)
                        });
                        if edited {
                            // Keep the user's edits in the source box; only re-clean untouched text.
                            start_translation(hwnd);
                        } else {
                            apply_source_from_raw_keep_direction(hwnd);
                            start_translation(hwnd);
                        }
                    }
                },
                SEL_RETRANSLATE => unsafe {
                    start_translation(hwnd);
                },
                SEL_COPY => unsafe {
                    let text = get_text(GetDlgItem(hwnd, SEL_RESULT));
                    if !text.trim().is_empty() && set_clipboard(hwnd, &text) {
                        set_text(GetDlgItem(hwnd, SEL_STATUS), "已复制译文");
                    }
                },
                SEL_CLOSE | ID_CANCEL => unsafe {
                    DestroyWindow(hwnd);
                },
                _ => {}
            }
            0
        }
        WM_CLOSE => unsafe {
            DestroyWindow(hwnd);
            0
        },
        WM_DESTROY => unsafe {
            SELECT_WINDOW.with(|cell| cell.set(null_mut()));
            POPUP_STATE.with(|cell| {
                if let Some(ps) = cell.borrow_mut().take()
                    && !ps.font.is_null()
                {
                    DeleteObject(ps.font as _);
                }
            });
            0
        },
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}
