use super::*;
use crate::candidate_draw::{
    ACCENT, BACKGROUND, BORDER, DISABLED, DIVIDER, GRAY, HIGHLIGHT, INK, MUTED, apply_window_shape,
    create_font, draw_text, fill_round, scale_px, stroke_border, text_width, window_dpi,
};
use std::path::PathBuf;
use std::sync::Mutex;
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, GetDC, GetStockObject,
    GetTextMetricsW, HFONT, InvalidateRect, PAINTSTRUCT, ReleaseDC, SelectObject, SetBkMode,
    TEXTMETRICW, TRANSPARENT, WHITE_BRUSH,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_DROPSHADOW, CS_HREDRAW, CS_VREDRAW, GA_ROOTOWNER, GetClientRect, GetCursorPos,
    GetWindowRect, MA_NOACTIVATE, SW_SHOWNA, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_NCDESTROY,
    WM_PAINT,
};
use yiime_core::inline_ui::{
    CandidateView, DisplayCandidate, HitTarget, InlineKey, InlineKeyOutcome, LogicalInline,
    build_candidates_with_learned, layout_candidate_bar,
};

static CANDIDATE_GUID: GUID = GUID::from_u128(0xd39fb88b_09bb_4ca2_a050_174b5ab3b7c0);
const CANDIDATE_CLASS: &str = "YiIMECandidate";
const FONT_PX: i32 = 14;
const SMALL_FONT_PX: i32 = 11;
const PAD_X: i32 = 8;
const PAD_Y: i32 = 4;
const ITEM_GAP: i32 = 16;
const NUM_GAP: i32 = 4;
const HINT_GAP: i32 = 2;
const PILL_PAD_X: i32 = 5;
const TRAIL_SLOT: i32 = 18;
static DICTIONARY: DictionaryLock<yiime_core::MixedInput> = DictionaryLock::new();
static USER_WORDS: Mutex<Option<yiime_core::UserWordsReloader>> = Mutex::new(None);
static LEARNED: Mutex<Option<yiime_core::Learned>> = Mutex::new(None);

struct TsfDpapi;
impl yiime_core::Sealer for TsfDpapi {
    fn seal(&self, data: &[u8]) -> Option<Vec<u8>> {
        unsafe { tsf_dpapi(data, true) }
    }
    fn open(&self, data: &[u8]) -> Option<Vec<u8>> {
        unsafe { tsf_dpapi(data, false) }
    }
}

unsafe fn tsf_dpapi(data: &[u8], encrypt: bool) -> Option<Vec<u8>> {
    #[repr(C)]
    struct CryptBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }
    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CryptProtectData(
            data_in: *const CryptBlob,
            desc: *const u16,
            entropy: *const CryptBlob,
            reserved: *mut std::ffi::c_void,
            prompt: *const std::ffi::c_void,
            flags: u32,
            data_out: *mut CryptBlob,
        ) -> i32;
        fn CryptUnprotectData(
            data_in: *const CryptBlob,
            desc: *mut *mut u16,
            entropy: *const CryptBlob,
            reserved: *mut std::ffi::c_void,
            prompt: *const std::ffi::c_void,
            flags: u32,
            data_out: *mut CryptBlob,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(hmem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    }
    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;
    let input = CryptBlob {
        cb_data: data.len() as u32,
        pb_data: data.as_ptr() as *mut u8,
    };
    let mut output = CryptBlob {
        cb_data: 0,
        pb_data: std::ptr::null_mut(),
    };
    let ok = if encrypt {
        unsafe {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    } else {
        unsafe {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if ok == 0 || output.pb_data.is_null() {
        return None;
    }
    let slice = unsafe { std::slice::from_raw_parts(output.pb_data, output.cb_data as usize) };
    let out = slice.to_vec();
    unsafe { LocalFree(output.pb_data as *mut std::ffi::c_void) };
    Some(out)
}

fn learned_path() -> Option<PathBuf> {
    let appdata = PathBuf::from(std::env::var_os("APPDATA")?);
    let dir = appdata.join("YiIME");
    let legacy = appdata.join("InputTranslation");
    let folder = if !dir.exists() && legacy.is_dir() {
        legacy
    } else {
        dir
    };
    Some(folder.join(yiime_core::LEARNED_FILE))
}

fn with_learned<R>(f: impl FnOnce(&mut yiime_core::Learned) -> R) -> R {
    let mut guard = LEARNED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let learned =
        guard.get_or_insert_with(|| yiime_core::Learned::load(learned_path(), Box::new(TsfDpapi)));
    f(learned)
}

fn remember_inline_pick(code: &str, word: &str) {
    if option(Flag::Learn) && !code.is_empty() && !word.is_empty() {
        let input = dictionary();
        with_learned(|learned| {
            learned.record_with_phrase_wubi(code, word, |phrase| input.wubi_code(phrase));
        });
    }
}

fn break_inline_phrase() {
    if option(Flag::Learn) {
        with_learned(|learned| learned.break_phrase());
    }
}

fn user_words_path() -> Option<PathBuf> {
    let appdata = PathBuf::from(std::env::var_os("APPDATA")?);
    let dir = appdata.join("YiIME");
    let legacy = appdata.join("InputTranslation");
    let folder = if !dir.exists() && legacy.is_dir() {
        legacy
    } else {
        dir
    };
    Some(folder.join(yiime_core::USER_WORDS_FILE))
}

fn extra_word_dirs(
    words_path: Option<&std::path::Path>,
    module_dir: Option<&std::path::Path>,
) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(parent) = words_path.and_then(|p| p.parent()) {
        dirs.push(parent.join("dicts"));
    }
    if let Some(dir) = module_dir {
        dirs.push(dir.join("dicts"));
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        dirs.push(PathBuf::from(appdata).join("YiIME").join("dicts"));
    }
    dirs
}

fn dictionary() -> &'static yiime_core::MixedInput {
    let input = DICTIONARY.get_or_init(|| {
        let bundled = yiime_core::MixedInput::bundled();
        let dir = module_path()
            .ok()
            .and_then(|path| PathBuf::from(path).parent().map(PathBuf::from));
        let found = dir.as_deref().and_then(|dir| {
            [
                dir.join("YiIME-words.txt"),
                dir.join("data").join("frost").join("YiIME-words.txt"),
            ]
            .into_iter()
            .find_map(|path| std::fs::read_to_string(&path).ok().map(|text| (path, text)))
        });
        let (words_path, mut words) = match found {
            Some((path, text)) => (Some(path), text),
            None => (None, String::new()),
        };
        let extra_dirs = extra_word_dirs(words_path.as_deref(), dir.as_deref());
        let dir_refs: Vec<&std::path::Path> = extra_dirs.iter().map(PathBuf::as_path).collect();
        yiime_core::append_extra_word_dirs(&mut words, &dir_refs);
        if words.is_empty() {
            bundled
        } else {
            bundled.with_frequency_words(words)
        }
    });
    refresh_user_words(input);
    input
}

/// Loads the dictionaries on a background thread, once per process, so the first key does not wait
/// for them. A key that comes earlier waits inside [`dictionary`] for the same load. The DLL is
/// never unloaded (DllCanUnloadNow returns S_FALSE); it is also pinned, because the thread runs
/// its code.
pub(super) fn preload_dictionary() {
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
    };
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let mut module = null_mut();
        let pinned = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
                (&raw const CANDIDATE_GUID).cast(),
                &mut module,
            )
        } != 0;
        if !pinned {
            log("词库预加载：无法固定模块，改为首次按键时加载");
            return;
        }
        let spawned = std::thread::Builder::new()
            .name("YiIME-preload".into())
            .spawn(|| {
                let loaded = std::panic::catch_unwind(|| dictionary().warm_up());
                if loaded.is_err() {
                    let _ = std::panic::catch_unwind(|| log("panic in preload_dictionary"));
                }
            });
        if spawned.is_err() {
            log("词库预加载：无法创建线程，改为首次按键时加载");
        }
    });
}

fn refresh_user_words(input: &yiime_core::MixedInput) {
    let mut guard = USER_WORDS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.is_none() {
        let (reloader, contents) = yiime_core::UserWordsReloader::load(user_words_path());
        if let Some(contents) = contents {
            input.set_user_words(&contents);
        }
        *guard = Some(reloader);
    } else if let Some(reloader) = guard.as_mut()
        && let Some(contents) = reloader.check_path(user_words_path())
    {
        input.set_user_words(&contents);
    }
}

fn candidates(code: &str) -> Vec<DisplayCandidate> {
    if option(Flag::Learn) {
        with_learned(|learned| {
            build_candidates_with_learned(
                dictionary(),
                code,
                page_size(),
                option(Flag::FuzzyPinyin),
                option(Flag::Traditional),
                option(Flag::CommonOnly),
                option(Flag::PinyinFirst),
                shuangpin_scheme(),
                Some(learned),
            )
        })
    } else {
        build_candidates_with_learned(
            dictionary(),
            code,
            page_size(),
            option(Flag::FuzzyPinyin),
            option(Flag::Traditional),
            option(Flag::CommonOnly),
            option(Flag::PinyinFirst),
            shuangpin_scheme(),
            None,
        )
    }
}

fn page_len() -> usize {
    page_size().max(1)
}

fn box_dpi(hwnd: HWND) -> u32 {
    yiime_core::scaled_dpi(window_dpi(hwnd), ui_scale())
}

struct BarLayout {
    width: i32,
    height: i32,
    text_y: i32,
    hint_y: i32,
    pill_top: i32,
    pill_bottom: i32,
    items: Vec<(i32, i32, i32)>,
    divider_x: i32,
    prev: (i32, i32),
    next: (i32, i32),
    icon: (i32, i32),
    row_h: i32,
    radius: i32,
}

fn measure_fonts(
    hdc: windows_sys::Win32::Graphics::Gdi::HDC,
    font: HFONT,
    small: HFONT,
    dpi: u32,
) -> (i32, i32, i32) {
    let old = unsafe { SelectObject(hdc, font as _) };
    let mut metrics: TEXTMETRICW = unsafe { std::mem::zeroed() };
    unsafe { GetTextMetricsW(hdc, &mut metrics) };
    let text_h = metrics.tmHeight.max(scale_px(FONT_PX, dpi));
    unsafe { SelectObject(hdc, small as _) };
    unsafe { GetTextMetricsW(hdc, &mut metrics) };
    let small_h = metrics.tmHeight.max(scale_px(SMALL_FONT_PX, dpi));
    unsafe { SelectObject(hdc, old) };
    let pad_y = scale_px(PAD_Y, dpi);
    (text_h, small_h, (text_h + 2 * pad_y).max(scale_px(24, dpi)))
}

fn item_width(
    hdc: windows_sys::Win32::Graphics::Gdi::HDC,
    font: HFONT,
    small: HFONT,
    index: usize,
    row: &DisplayCandidate,
    dpi: u32,
) -> i32 {
    let num = format!("{}", index + 1);
    let num_gap = scale_px(NUM_GAP, dpi);
    let hint_gap = scale_px(HINT_GAP, dpi);
    unsafe { SelectObject(hdc, font as _) };
    let mut w = unsafe { text_width(hdc, &num) } + num_gap + unsafe { text_width(hdc, &row.text) };
    if !row.hint.is_empty() {
        unsafe { SelectObject(hdc, small as _) };
        w += hint_gap + unsafe { text_width(hdc, &row.hint) };
        unsafe { SelectObject(hdc, font as _) };
    }
    w
}

fn layout_bar(
    hdc: windows_sys::Win32::Graphics::Gdi::HDC,
    font: HFONT,
    small: HFONT,
    view: &CandidateView,
    dpi: u32,
    max_width: i32,
) -> BarLayout {
    let (text_h, small_h, height) = measure_fonts(hdc, font, small, dpi);
    let pad_x = scale_px(PAD_X, dpi);
    let pad_y = scale_px(PAD_Y, dpi);
    let gap = scale_px(ITEM_GAP, dpi);
    let slot = scale_px(TRAIL_SLOT, dpi);
    let radius = scale_px(8, dpi);
    let text_y = (height - text_h) / 2;
    let hint_y = (height - small_h) / 2 + scale_px(1, dpi);
    let pill_top = pad_y.max(1);
    let pill_bottom = height - pad_y.max(1);
    let widths: Vec<i32> = view
        .page_items()
        .iter()
        .enumerate()
        .map(|(index, row)| item_width(hdc, font, small, index, row, dpi))
        .collect();
    // Same trail as the old single row: a short gap, the divider, then ◀ ▶ and the menu.
    let before_buttons = gap / 2 + scale_px(2, dpi) + scale_px(8, dpi);
    let placed = layout_candidate_bar(
        &widths,
        height,
        gap,
        pad_x,
        slot,
        before_buttons,
        max_width.max(scale_px(80, dpi)),
    );
    BarLayout {
        width: placed.width.max(scale_px(80, dpi)),
        height: placed.height,
        text_y,
        hint_y,
        pill_top,
        pill_bottom,
        items: placed
            .items
            .iter()
            .map(|slot| (slot.x, slot.y, slot.w))
            .collect(),
        divider_x: placed.divider_x,
        prev: (placed.prev.x, placed.prev.y),
        next: (placed.next.x, placed.next.y),
        icon: (placed.menu.x, placed.menu.y),
        row_h: placed.row_h,
        radius,
    }
}

fn monitor_work_width(hwnd: HWND) -> i32 {
    unsafe {
        let monitor = windows_sys::Win32::Graphics::Gdi::MonitorFromWindow(
            hwnd,
            windows_sys::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST,
        );
        let mut info: windows_sys::Win32::Graphics::Gdi::MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<windows_sys::Win32::Graphics::Gdi::MONITORINFO>() as u32;
        if windows_sys::Win32::Graphics::Gdi::GetMonitorInfoW(monitor, &mut info) != 0 {
            (info.rcWork.right - info.rcWork.left - 2).max(1)
        } else {
            4096
        }
    }
}

fn store_hit_spans(view: &mut CandidateView, layout: &BarLayout, dpi: u32) {
    let pill = scale_px(PILL_PAD_X, dpi);
    let slot = scale_px(TRAIL_SLOT, dpi);
    let items: Vec<(i32, i32, i32, i32)> = layout
        .items
        .iter()
        .map(|&(x, y, w)| (x - pill, y, x + w + pill, y + layout.row_h))
        .collect();
    let prev = (
        layout.prev.0,
        layout.prev.1,
        layout.prev.0 + slot,
        layout.prev.1 + layout.row_h,
    );
    let next = (
        layout.next.0,
        layout.next.1,
        layout.next.0 + slot,
        layout.next.1 + layout.row_h,
    );
    view.publish_click_rects(&items, prev, next, layout.height);
    view.publish_menu_rect((
        layout.icon.0,
        layout.icon.1,
        layout.icon.0 + slot,
        layout.icon.1 + layout.row_h,
    ));
}

fn measure_view(hwnd: HWND, view: &mut CandidateView) -> (i32, i32) {
    let dpi = box_dpi(hwnd);
    let hdc = unsafe { GetDC(hwnd) };
    if hdc.is_null() {
        return (scale_px(200, dpi), scale_px(26, dpi));
    }
    let font = unsafe { create_font(scale_px(FONT_PX, dpi)) };
    let small = unsafe { create_font(scale_px(SMALL_FONT_PX, dpi)) };
    let layout = layout_bar(hdc, font, small, view, dpi, monitor_work_width(hwnd));
    store_hit_spans(view, &layout, dpi);
    unsafe {
        if !font.is_null() {
            DeleteObject(font as _);
        }
        if !small.is_null() {
            DeleteObject(small as _);
        }
        ReleaseDC(hwnd, hdc);
    }
    (layout.width, layout.height)
}

fn log_hresult(action: &str, error: &windows::core::Error) {
    log(&format!("{action}：{:#010x}", error.code().0 as u32));
}

fn request_session(
    context: &ITfContext,
    client_id: u32,
    session: ITfEditSession,
    action: &str,
) -> bool {
    match unsafe { context.RequestEditSession(client_id, &session, TF_ES_READWRITE) } {
        Ok(status) => match status.ok() {
            Ok(()) => {
                trace(&format!("{action}：会话已受理"));
                true
            }
            Err(error) => {
                log_hresult(&format!("{action}：会话返回"), &error);
                false
            }
        },
        Err(error) => {
            log_hresult(&format!("{action}：会话未被受理"), &error);
            false
        }
    }
}

/// Microsoft SampleIME `CSampleIME` implements `ITfCompositionSink` and passes `this` to
/// `StartComposition` (`StartComposition.cpp` `CStartCompositionEditSession::DoEditSession`;
/// `Composition.cpp` `OnCompositionTerminated`). Weasel and qingjian do the same.
#[implement(ITfCompositionSink)]
struct CompositionSink {
    ui: CandidateUi,
}
impl ITfCompositionSink_Impl for CompositionSink_Impl {
    fn OnCompositionTerminated(
        &self,
        _ecwrite: u32,
        composition: Ref<'_, ITfComposition>,
    ) -> Result<()> {
        com_guard("OnCompositionTerminated", || {
            // weasel WeaselTSF::OnCompositionTerminated: ignore our own EndComposition.
            let ours = self.ui.state.borrow().as_ref().is_some_and(|active| {
                composition
                    .as_ref()
                    .is_some_and(|ended| ended == &active.composition)
            });
            if !ours {
                return Ok(());
            }
            log("组句被应用终止，清本地状态");
            self.ui.state.borrow_mut().take();
            self.ui.logical.borrow_mut().clear();
            self.ui.end_ui();
            self.ui.destroy_window();
            Ok(())
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionOutcome {
    Pending,
    Succeeded,
    Failed,
}

struct Composition {
    context: ITfContext,
    composition: ITfComposition,
    code: String,
}

#[implement(ITfCandidateListUIElement)]
struct CandidateElement {
    state: Rc<RefCell<Option<Composition>>>,
    shown: Rc<Cell<bool>>,
    window: Rc<Cell<HWND>>,
    view: Rc<RefCell<CandidateView>>,
}
impl ITfUIElement_Impl for CandidateElement_Impl {
    fn GetDescription(&self) -> Result<BSTR> {
        com_guard("GetDescription", || Ok(BSTR::from("YiIME 候选")))
    }
    fn GetGUID(&self) -> Result<GUID> {
        com_guard("GetGUID", || Ok(CANDIDATE_GUID))
    }
    fn Show(&self, show: BOOL) -> Result<()> {
        com_guard("Show", || {
            let visible = show.as_bool();
            self.shown.set(visible);
            let window = self.window.get();
            if !window.is_null() && unsafe { IsWindow(window) } != 0 {
                unsafe {
                    ShowWindow(window, if visible { SW_SHOWNA } else { SW_HIDE });
                }
            }
            Ok(())
        })
    }
    fn IsShown(&self) -> Result<BOOL> {
        com_guard("IsShown", || Ok(self.shown.get().into()))
    }
}
impl ITfCandidateListUIElement_Impl for CandidateElement_Impl {
    fn GetUpdatedFlags(&self) -> Result<u32> {
        com_guard("GetUpdatedFlags", || {
            Ok(TF_CLUIE_DOCUMENTMGR
                | TF_CLUIE_COUNT
                | TF_CLUIE_CURRENTPAGE
                | TF_CLUIE_SELECTION
                | TF_CLUIE_STRING
                | TF_CLUIE_PAGEINDEX)
        })
    }
    fn GetDocumentMgr(&self) -> Result<ITfDocumentMgr> {
        com_guard("GetDocumentMgr", || {
            let state = self.state.borrow();
            unsafe { state.as_ref().ok_or(E_FAIL)?.context.GetDocumentMgr() }
        })
    }
    fn GetCount(&self) -> Result<u32> {
        com_guard("GetCount", || Ok(self.view.borrow().rows.len() as u32))
    }
    fn GetSelection(&self) -> Result<u32> {
        com_guard("GetSelection", || {
            Ok(self.view.borrow().global_selection() as u32)
        })
    }
    fn GetString(&self, index: u32) -> Result<BSTR> {
        com_guard("GetString", || {
            self.view
                .borrow()
                .rows
                .get(index as usize)
                .map(|candidate| BSTR::from(candidate.text.as_str()))
                .ok_or(E_FAIL.into())
        })
    }
    fn GetPageIndex(&self, index: *mut u32, size: u32, count: *mut u32) -> Result<()> {
        com_guard("GetPageIndex", || {
            if count.is_null() || (size > 0 && index.is_null()) {
                return Err(E_FAIL.into());
            }
            let view = self.view.borrow();
            let pages = view.page_starts.len() as u32;
            unsafe {
                *count = pages;
                let n = size.min(pages) as usize;
                for (i, &start) in view.page_starts.iter().take(n).enumerate() {
                    *index.add(i) = start as u32;
                }
            }
            Ok(())
        })
    }
    fn SetPageIndex(&self, index: *const u32, count: u32) -> Result<()> {
        com_guard("SetPageIndex", || {
            if count == 0 || index.is_null() {
                return Err(windows::Win32::Foundation::E_INVALIDARG.into());
            }
            let slice = unsafe { std::slice::from_raw_parts(index, count as usize) };
            if !self.view.borrow_mut().set_page_starts(slice) {
                return Err(windows::Win32::Foundation::E_INVALIDARG.into());
            }
            Ok(())
        })
    }
    fn GetCurrentPage(&self) -> Result<u32> {
        com_guard("GetCurrentPage", || Ok(self.view.borrow().page as u32))
    }
}

enum Action {
    Start(String),
    Update(String),
    Finish(String),
    PickPartial { committed: String, rest: String },
}

/// Shared pieces the async edit session needs after OnKeyDown returns (qingjian
/// apps/windows/tsf/src/com/edit/update.rs: the callback may run later).
#[derive(Clone)]
struct CandidateUi {
    state: Rc<RefCell<Option<Composition>>>,
    logical: Rc<RefCell<LogicalInline<ITfContext>>>,
    window: Rc<Cell<HWND>>,
    shown: Rc<Cell<bool>>,
    manager: Rc<RefCell<Option<ITfUIElementMgr>>>,
    element: Rc<Cell<Option<u32>>>,
    layout: Rc<RefCell<Option<(ITfContext, u32)>>>,
    view: Rc<RefCell<CandidateView>>,
    last_caret: Rc<Cell<Option<(i32, i32, i32)>>>,
    /// Last GetTextExt on the composition range succeeded. Grok Bot / Firefox often fail, and
    /// a different selection GetTextExt can return a misleading rectangle.
    last_ext_ok: Rc<Cell<bool>>,
    /// Password, PIN, or IS_PRIVATE (a browser private window). Learning stays off.
    private_field: Rc<Cell<bool>>,
}

#[implement(ITfEditSession)]
struct ComposeEdit {
    context: ITfContext,
    action: Action,
    ui: CandidateUi,
    client_id: u32,
    outcome: Rc<Cell<SessionOutcome>>,
}
impl ITfEditSession_Impl for ComposeEdit_Impl {
    fn DoEditSession(&self, cookie: u32) -> Result<()> {
        com_guard("ComposeEdit", || {
            if let Err(error) = self.apply(cookie) {
                self.outcome.set(SessionOutcome::Failed);
                if self.ui.state.borrow().is_none() {
                    self.ui.logical.borrow_mut().clear();
                }
                log_hresult("组字更新失败", &error);
                return Err(error);
            }
            self.outcome.set(SessionOutcome::Succeeded);
            Ok(())
        })
    }
}
impl ComposeEdit_Impl {
    fn apply(&self, cookie: u32) -> Result<()> {
        let range = match &self.action {
            Action::Start(code) => {
                // SampleIME StartComposition.cpp CStartCompositionEditSession::DoEditSession:
                // InsertTextAtSelection(TF_IAS_QUERYONLY, empty) then StartComposition with a
                // real ITfCompositionSink. Preedit is written on the composition range (qingjian
                // update_preedit / SampleIME _AddComposingAndChar).
                trace("组字开始");
                let insert: ITfInsertAtSelection = self.context.cast().inspect_err(|error| {
                    log_hresult("ITfInsertAtSelection 接口", error);
                })?;
                let _range = unsafe { insert.InsertTextAtSelection(cookie, TF_IAS_QUERYONLY, &[]) }
                    .inspect_err(|error| {
                        log_hresult("InsertTextAtSelection(QUERYONLY)", error);
                    })?;
                let context: ITfContextComposition = self.context.cast().inspect_err(|error| {
                    log_hresult("ITfContextComposition 接口", error);
                })?;
                let sink: ITfCompositionSink = CompositionSink {
                    ui: self.ui.clone(),
                }
                .into();
                let composition = unsafe { context.StartComposition(cookie, &_range, &sink) }
                    .inspect_err(|error| {
                        log_hresult("StartComposition", error);
                    })?;
                let range = match unsafe { composition.GetRange() } {
                    Ok(range) => range,
                    Err(error) => {
                        log_hresult("GetRange", &error);
                        let _ = unsafe { composition.EndComposition(cookie) };
                        return Err(error);
                    }
                };
                if let Err(error) =
                    unsafe { range.SetText(cookie, 0, &code.encode_utf16().collect::<Vec<_>>()) }
                {
                    log_hresult("SetText", &error);
                    let _ = unsafe { composition.EndComposition(cookie) };
                    return Err(error);
                }
                *self.ui.state.borrow_mut() = Some(Composition {
                    context: self.context.clone(),
                    composition,
                    code: code.clone(),
                });
                range
            }
            Action::Update(code) | Action::Finish(code) => {
                trace(if matches!(self.action, Action::Finish(_)) {
                    "组字上屏"
                } else {
                    "组字更新"
                });
                // Drop the state borrow before EndComposition: OnCompositionTerminated may run
                // synchronously (weasel notes this) and also borrows state.
                let finishing = matches!(self.action, Action::Finish(_));
                let (range, ended) = {
                    let mut state = self.ui.state.borrow_mut();
                    let active = state
                        .as_mut()
                        .filter(|active| active.context == self.context)
                        .ok_or(E_FAIL)?;
                    let range = unsafe { active.composition.GetRange()? };
                    unsafe { range.SetText(cookie, 0, &code.encode_utf16().collect::<Vec<_>>())? };
                    if finishing {
                        let composition = state.take().map(|active| active.composition);
                        (range, composition)
                    } else {
                        active.code = code.clone();
                        (range, None)
                    }
                };
                if let Some(composition) = ended {
                    unsafe { composition.EndComposition(cookie)? };
                }
                range
            }
            Action::PickPartial { committed, rest } => {
                trace("组字部分上屏");
                let (tail, ended) = {
                    let mut state = self.ui.state.borrow_mut();
                    let active = state
                        .as_mut()
                        .filter(|active| active.context == self.context)
                        .ok_or(E_FAIL)?;
                    let range = unsafe { active.composition.GetRange()? };
                    unsafe {
                        range.SetText(cookie, 0, &committed.encode_utf16().collect::<Vec<_>>())?
                    };
                    let tail = unsafe { range.Clone()? };
                    unsafe { tail.Collapse(cookie, TF_ANCHOR_END)? };
                    let composition = state.take().map(|active| active.composition);
                    (tail, composition)
                };
                if let Some(composition) = ended {
                    unsafe { composition.EndComposition(cookie)? };
                }
                let context: ITfContextComposition = self.context.cast()?;
                let sink: ITfCompositionSink = CompositionSink {
                    ui: self.ui.clone(),
                }
                .into();
                let composition = unsafe { context.StartComposition(cookie, &tail, &sink)? };
                let range = unsafe { composition.GetRange()? };
                unsafe { range.SetText(cookie, 0, &rest.encode_utf16().collect::<Vec<_>>())? };
                *self.ui.state.borrow_mut() = Some(Composition {
                    context: self.context.clone(),
                    composition,
                    code: rest.clone(),
                });
                // Partial pick starts a fresh candidate bar for `rest` on page 0.
                self.ui.view.borrow_mut().reset();
                range
            }
        };
        let caret = unsafe { range.Clone()? };
        unsafe { caret.Collapse(cookie, TF_ANCHOR_END)? };
        let selection = TF_SELECTION {
            range: ManuallyDrop::new(Some(caret.clone())),
            style: TF_SELECTIONSTYLE {
                ase: TF_AE_END,
                fInterimChar: false.into(),
            },
        };
        let _ = unsafe {
            self.context
                .SetSelection(cookie, std::slice::from_ref(&selection))
        };
        drop(ManuallyDrop::into_inner(selection.range));
        let position = if let Ok(view) = unsafe { self.context.GetActiveView() } {
            position_of(cookie, &view, &caret)
        } else {
            None
        };
        let code = self
            .ui
            .state
            .borrow()
            .as_ref()
            .map(|state| state.code.clone());
        if let Some(code) = code {
            self.ui.advise_layout(&self.context, self.client_id);
            self.ui.show(&self.context, position, &code, self.client_id);
        } else {
            self.ui.end_ui();
        }
        Ok(())
    }
}

fn position_of(
    cookie: u32,
    view: &ITfContextView,
    range: &windows::Win32::UI::TextServices::ITfRange,
) -> Option<(i32, i32, i32)> {
    let mut rect = RECT::default();
    let mut clipped = BOOL(0);
    unsafe { view.GetTextExt(cookie, range, &mut rect, &mut clipped) }.ok()?;
    (rect.left != 0 || rect.top != 0 || rect.right != 0 || rect.bottom != 0).then_some((
        rect.left,
        rect.top,
        rect.bottom,
    ))
}

#[implement(ITfEditSession)]
struct PositionEdit {
    context: ITfContext,
    ui: CandidateUi,
}
impl ITfEditSession_Impl for PositionEdit_Impl {
    fn DoEditSession(&self, cookie: u32) -> Result<()> {
        com_guard("PositionEdit", || {
            let state = self.ui.state.borrow();
            let Some(active) = state
                .as_ref()
                .filter(|active| active.context == self.context)
            else {
                return Ok(());
            };
            let window = self.ui.window.get();
            if window.is_null() || !self.ui.shown.get() {
                return Ok(());
            }
            let range = unsafe { active.composition.GetRange()? };
            let caret = unsafe { range.Clone()? };
            unsafe { caret.Collapse(cookie, TF_ANCHOR_END)? };
            if let Ok(view) = unsafe { self.context.GetActiveView() } {
                if let Some(position) = position_of(cookie, &view, &caret) {
                    self.ui.last_caret.set(Some(position));
                    self.ui.last_ext_ok.set(true);
                    place(window, position);
                } else {
                    self.ui.last_ext_ok.set(false);
                    if let Some(position) = self.ui.last_caret.get() {
                        place(window, position);
                    }
                }
            }
            Ok(())
        })
    }
}

#[implement(ITfTextLayoutSink)]
struct LayoutSink {
    ui: CandidateUi,
    client_id: u32,
}
impl ITfTextLayoutSink_Impl for LayoutSink_Impl {
    fn OnLayoutChange(
        &self,
        context: Ref<ITfContext>,
        _code: windows::Win32::UI::TextServices::TfLayoutCode,
        _view: Ref<ITfContextView>,
    ) -> Result<()> {
        com_guard("OnLayoutChange", || {
            let Some(context) = context.as_ref() else {
                return Ok(());
            };
            if !self
                .ui
                .state
                .borrow()
                .as_ref()
                .is_some_and(|state| state.context == *context)
            {
                return Ok(());
            }
            let session: ITfEditSession = PositionEdit {
                context: context.clone(),
                ui: self.ui.clone(),
            }
            .into();
            let _ = unsafe {
                context.RequestEditSession(self.client_id, &session, TF_ES_ASYNC | TF_ES_READ)
            };
            Ok(())
        })
    }
}

fn place(window: HWND, (mut x, top, bottom): (i32, i32, i32)) {
    unsafe {
        let mut rect = windows_sys::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        GetWindowRect(window, &mut rect);
        let width = (rect.right - rect.left).max(1);
        let height = (rect.bottom - rect.top).max(1);
        let monitor = MonitorFromPoint(POINT { x, y: bottom }, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        // Draft box candidate.rs place: below the caret, or above if it does not fit.
        let mut y = bottom + 4;
        if GetMonitorInfoW(monitor, &mut info) != 0 {
            x = x.clamp(
                info.rcWork.left,
                (info.rcWork.right - width).max(info.rcWork.left),
            );
            if y + height > info.rcWork.bottom {
                y = top - height - 4;
            }
            y = y.clamp(
                info.rcWork.top,
                (info.rcWork.bottom - height).max(info.rcWork.top),
            );
        }
        SetWindowPos(
            window,
            HWND_TOPMOST,
            x,
            y,
            width,
            height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

fn mouse_caret() -> Option<(i32, i32, i32)> {
    let mut point = POINT { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut point) } != 0 {
        Some((point.x, point.y, point.y + 20))
    } else {
        None
    }
}

fn register_candidate_class() -> bool {
    let instance = MODULE.load(Ordering::SeqCst) as _;
    let class = wide(CANDIDATE_CLASS);
    let wc = WNDCLASSW {
        // CS_DROPSHADOW matches the draft box (windows_gui/app.rs).
        style: CS_HREDRAW | CS_VREDRAW | CS_DROPSHADOW,
        lpfnWndProc: Some(candidate_proc),
        hInstance: instance,
        hbrBackground: unsafe { GetStockObject(WHITE_BRUSH) } as _,
        lpszClassName: class.as_ptr(),
        ..unsafe { std::mem::zeroed() }
    };
    let registered = unsafe { RegisterClassW(&wc) };
    registered != 0 || unsafe { GetLastError() } == ERROR_CLASS_ALREADY_EXISTS
}

unsafe extern "system" fn candidate_proc(
    hwnd: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
    match std::panic::catch_unwind(|| unsafe { candidate_proc_impl(hwnd, message, w, l) }) {
        Ok(result) => result,
        Err(_) => {
            let _ = std::panic::catch_unwind(|| log("panic in candidate_proc"));
            0
        }
    }
}

struct CandidateWindowData {
    view: Rc<RefCell<CandidateView>>,
    ui: CandidateUi,
    client_id: u32,
}

unsafe fn candidate_proc_impl(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // qingjian apps/windows/server/src/ui/candidates/click.rs: mouse_activate returns
    // MA_NOACTIVATE so a click does not take the host's focus.
    if message == WM_MOUSEACTIVATE {
        return MA_NOACTIVATE as LRESULT;
    }
    if message == WM_LBUTTONDOWN {
        let data = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const CandidateWindowData;
        if !data.is_null() {
            let data = unsafe { &*data };
            let x = (l & 0xffff) as i16 as i32;
            let y = ((l >> 16) & 0xffff) as i16 as i32;
            let hit = data.view.borrow().hit_test(x, y);
            match hit {
                Some(HitTarget::Candidate(idx)) => data.ui.pick_clicked(idx, data.client_id),
                Some(HitTarget::PrevPage) => {
                    data.ui.turn_page(false);
                }
                Some(HitTarget::NextPage) => {
                    data.ui.turn_page(true);
                }
                Some(HitTarget::Menu) => {
                    // The menu runs its own message loop, during which the composition may end
                    // and free `data`: keep only a clone.
                    let ui = data.ui.clone();
                    ui.open_menu(hwnd);
                }
                None => {}
            }
        }
        return 0;
    }
    if message == WM_NCDESTROY {
        let data = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut CandidateWindowData;
        if !data.is_null() {
            unsafe {
                (*data).ui.window.set(std::ptr::null_mut());
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            drop(unsafe { Box::from_raw(data) });
        }
        return 0;
    }
    if message == WM_PAINT {
        paint_candidates(hwnd);
        return 0;
    }
    unsafe { DefWindowProcW(hwnd, message, w, l) }
}

fn paint_candidates(hwnd: HWND) {
    let mut paint = unsafe { std::mem::zeroed::<PAINTSTRUCT>() };
    let hdc = unsafe { BeginPaint(hwnd, &mut paint) };
    if hdc.is_null() {
        return;
    }
    let data = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const CandidateWindowData;
    let mut client = windows_sys::Win32::Foundation::RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    unsafe { GetClientRect(hwnd, &mut client) };
    let background = unsafe { CreateSolidBrush(BACKGROUND) };
    unsafe { FillRect(hdc, &client, background) };
    unsafe { DeleteObject(background as _) };
    unsafe { SetBkMode(hdc, TRANSPARENT as i32) };
    if data.is_null() {
        unsafe { EndPaint(hwnd, &paint) };
        return;
    }
    let data = unsafe { &*data };
    let dpi = box_dpi(hwnd);
    let font = unsafe { create_font(scale_px(FONT_PX, dpi)) };
    let small = unsafe { create_font(scale_px(SMALL_FONT_PX, dpi)) };
    let layout = {
        let view = data.view.borrow();
        layout_bar(hdc, font, small, &view, dpi, monitor_work_width(hwnd))
    };
    store_hit_spans(&mut data.view.borrow_mut(), &layout, dpi);
    let view = data.view.borrow();
    let old = unsafe { SelectObject(hdc, font as _) };
    let items = view.page_items();
    let num_gap = scale_px(NUM_GAP, dpi);
    let hint_gap = scale_px(HINT_GAP, dpi);
    let pill = scale_px(PILL_PAD_X, dpi);
    let accent_w = scale_px(2, dpi).max(2);
    let accent_inset = scale_px(3, dpi);
    for (index, row) in items.iter().enumerate() {
        let Some(&(x, y, w)) = layout.items.get(index) else {
            break;
        };
        if index == view.selected_index() {
            fill_round(
                hdc,
                windows_sys::Win32::Foundation::RECT {
                    left: x - pill,
                    top: y + layout.pill_top,
                    right: x + w + pill,
                    bottom: y + layout.pill_bottom,
                },
                HIGHLIGHT,
                scale_px(4, dpi),
            );
            let accent = unsafe { CreateSolidBrush(ACCENT) };
            let bar = windows_sys::Win32::Foundation::RECT {
                left: x - pill,
                top: y + layout.pill_top + accent_inset,
                right: x - pill + accent_w,
                bottom: y + layout.pill_bottom - accent_inset,
            };
            unsafe {
                FillRect(hdc, &bar, accent);
                DeleteObject(accent as _);
            }
        }
        let number = format!("{}", index + 1);
        unsafe { SelectObject(hdc, font as _) };
        let num_w = unsafe { text_width(hdc, &number) };
        unsafe { draw_text(hdc, x, y + layout.text_y, MUTED, &number) };
        let text_x = x + num_w + num_gap;
        let color = if row.complete { INK } else { GRAY };
        unsafe { draw_text(hdc, text_x, y + layout.text_y, color, &row.text) };
        if !row.hint.is_empty() {
            let hx = text_x + unsafe { text_width(hdc, &row.text) } + hint_gap;
            unsafe {
                let previous = SelectObject(hdc, small as _);
                draw_text(hdc, hx, y + layout.hint_y, GRAY, &row.hint);
                SelectObject(hdc, previous);
            }
        }
    }
    let divider = unsafe { CreateSolidBrush(DIVIDER) };
    let mid = windows_sys::Win32::Foundation::RECT {
        left: layout.divider_x,
        top: layout.prev.1 + layout.pill_top + scale_px(2, dpi),
        right: layout.divider_x + scale_px(1, dpi).max(1),
        bottom: layout.prev.1 + layout.pill_bottom - scale_px(2, dpi),
    };
    unsafe {
        FillRect(hdc, &mid, divider);
        DeleteObject(divider as _);
    }
    let pages = view.page_count();
    let prev_color = if view.page > 0 { MUTED } else { DISABLED };
    let next_color = if view.page + 1 < pages {
        MUTED
    } else {
        DISABLED
    };
    unsafe { SelectObject(hdc, small as _) };
    unsafe {
        draw_text(
            hdc,
            layout.prev.0,
            layout.prev.1 + layout.hint_y,
            prev_color,
            "◀",
        )
    };
    unsafe {
        draw_text(
            hdc,
            layout.next.0,
            layout.next.1 + layout.hint_y,
            next_color,
            "▶",
        )
    };
    // Menu button: a compact rounded chip with a down chevron, not a Microsoft logo.
    fill_round(
        hdc,
        windows_sys::Win32::Foundation::RECT {
            left: layout.icon.0,
            top: layout.icon.1 + layout.pill_top,
            right: layout.icon.0 + scale_px(TRAIL_SLOT, dpi) - scale_px(2, dpi),
            bottom: layout.icon.1 + layout.pill_bottom,
        },
        HIGHLIGHT,
        scale_px(4, dpi),
    );
    unsafe {
        draw_text(
            hdc,
            layout.icon.0 + scale_px(3, dpi),
            layout.icon.1 + layout.hint_y,
            MUTED,
            "▾",
        )
    };
    stroke_border(hdc, client, BORDER, layout.radius);
    unsafe {
        SelectObject(hdc, old);
        if !font.is_null() {
            DeleteObject(font as _);
        }
        if !small.is_null() {
            DeleteObject(small as _);
        }
        EndPaint(hwnd, &paint);
    }
}

#[implement(ITfEditSession)]
struct CancelEdit {
    composition: ITfComposition,
}
impl ITfEditSession_Impl for CancelEdit_Impl {
    fn DoEditSession(&self, cookie: u32) -> Result<()> {
        com_guard("CancelEdit", || {
            let range = unsafe { self.composition.GetRange()? };
            unsafe {
                range.SetText(cookie, 0, &[])?;
                self.composition.EndComposition(cookie)
            }
        })
    }
}

impl CandidateUi {
    fn refresh_element(&self) {
        let manager = self.manager.borrow();
        let Some(manager) = manager.as_ref() else {
            return;
        };
        if let Some(id) = self.element.get() {
            let _ = unsafe { manager.UpdateUIElement(id) };
            return;
        }
        let element: ITfCandidateListUIElement = CandidateElement {
            state: self.state.clone(),
            shown: self.shown.clone(),
            window: self.window.clone(),
            view: self.view.clone(),
        }
        .into();
        let mut show = BOOL(1);
        let mut id = 0;
        match unsafe { manager.BeginUIElement(&element, &mut show, &mut id) } {
            Ok(()) => {
                self.element.set(Some(id));
                self.shown.set(show.as_bool());
                if !show.as_bool() {
                    log("候选窗未显示：BeginUIElement 要求隐藏");
                }
            }
            Err(error) => log_hresult("候选窗 BeginUIElement 失败", &error),
        }
    }
    fn show(
        &self,
        context: &ITfContext,
        position: Option<(i32, i32, i32)>,
        code: &str,
        client_id: u32,
    ) {
        let rows = candidates(code);
        {
            let mut view = self.view.borrow_mut();
            let page = if view.code == code { view.page } else { 0 };
            *view = CandidateView::with_rows(code.to_owned(), rows, page_len(), page);
        }
        self.refresh_element();
        if !self.shown.get() {
            self.hide();
            return;
        }
        let mut window = self.window.get();
        if window.is_null() || unsafe { IsWindow(window) } == 0 {
            if !register_candidate_class() {
                log("候选窗未显示：窗口类注册失败");
                return;
            }
            let owner = unsafe { context.GetActiveView() }
                .ok()
                .and_then(|view| unsafe { view.GetWnd() }.ok())
                .filter(|hwnd| !hwnd.0.is_null())
                .map_or_else(|| unsafe { GetFocus() }, |hwnd| hwnd.0);
            window = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                    wide(CANDIDATE_CLASS).as_ptr(),
                    wide("").as_ptr(),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    owner,
                    null_mut(),
                    MODULE.load(Ordering::SeqCst) as _,
                    null_mut(),
                )
            };
            self.window.set(window);
            if !window.is_null() {
                let leaked = Box::into_raw(Box::new(CandidateWindowData {
                    view: self.view.clone(),
                    ui: self.clone(),
                    client_id,
                }));
                unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, leaked as _) };
            }
        } else {
            let data =
                unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *mut CandidateWindowData;
            if !data.is_null() {
                unsafe { (*data).client_id = client_id };
            }
        }
        if window.is_null() {
            log("候选窗未显示：CreateWindowEx 失败");
            return;
        }
        let (width, height) = measure_view(window, &mut self.view.borrow_mut());
        unsafe {
            SetWindowPos(
                window,
                HWND_TOPMOST,
                0,
                0,
                width,
                height,
                SWP_NOACTIVATE | windows_sys::Win32::UI::WindowsAndMessaging::SWP_NOMOVE,
            );
            apply_window_shape(window, width, height);
            InvalidateRect(window, std::ptr::null(), 1);
        }
        let position = if let Some(position) = position {
            self.last_caret.set(Some(position));
            self.last_ext_ok.set(true);
            Some(position)
        } else if let Some(position) = self.last_caret.get() {
            self.last_ext_ok.set(false);
            trace("候选窗：光标矩形为空，使用上次位置");
            Some(position)
        } else if let Some(position) = mouse_caret() {
            self.last_ext_ok.set(false);
            trace("候选窗：光标矩形为空，使用鼠标位置");
            Some(position)
        } else {
            self.last_ext_ok.set(false);
            None
        };
        if let Some(position) = position {
            place(window, position);
        } else {
            log("候选窗未显示：没有光标矩形");
            self.hide();
        }
    }
    fn hide(&self) {
        let window = self.window.get();
        if !window.is_null() {
            unsafe { ShowWindow(window, SW_HIDE) };
        }
    }
    fn turn_page(&self, forward: bool) -> bool {
        let changed = self.view.borrow_mut().turn_page(forward);
        if changed {
            self.relayout();
        }
        true
    }
    fn relayout(&self) {
        self.refresh_element();
        if !self.shown.get() {
            self.hide();
            return;
        }
        let window = self.window.get();
        if window.is_null() || unsafe { IsWindow(window) } == 0 {
            return;
        }
        let (width, height) = measure_view(window, &mut self.view.borrow_mut());
        unsafe {
            SetWindowPos(
                window,
                HWND_TOPMOST,
                0,
                0,
                width,
                height,
                SWP_NOACTIVATE | windows_sys::Win32::UI::WindowsAndMessaging::SWP_NOMOVE,
            );
            apply_window_shape(window, width, height);
            InvalidateRect(window, std::ptr::null(), 1);
        }
        if let Some(position) = self.last_caret.get() {
            place(window, position);
        }
    }
    /// The `▾` button: a switch changed there applies to the open composition at once.
    fn open_menu(&self, window: HWND) {
        let mut point = {
            let view = self.view.borrow();
            POINT {
                x: view.menu_rect.0,
                y: view.bar_height,
            }
        };
        unsafe { ClientToScreen(window, &mut point) };
        // A menu owner must belong to this thread.
        let root = unsafe { GetAncestor(window, GA_ROOTOWNER) };
        let ours = !root.is_null()
            && unsafe { GetWindowThreadProcessId(root, null_mut()) }
                == unsafe { GetCurrentThreadId() };
        let owner = if ours { root } else { window };
        if !lang_bar::show_candidate_menu(owner, point.x, point.y) {
            return;
        }
        let code = self
            .state
            .borrow()
            .as_ref()
            .map(|active| active.code.clone());
        if let Some(code) = code {
            let rows = candidates(&code);
            *self.view.borrow_mut() = CandidateView::with_rows(code, rows, page_len(), 0);
            self.relayout();
        }
    }
    fn repaint(&self) {
        self.refresh_element();
        let window = self.window.get();
        if window.is_null() || unsafe { IsWindow(window) } == 0 {
            return;
        }
        unsafe { InvalidateRect(window, std::ptr::null(), 1) };
    }
    fn page_choice(&self, index: usize) -> Option<(String, String)> {
        self.view.borrow().choice(index)
    }
    fn edit(&self, context: &ITfContext, client_id: u32, action: Action) -> bool {
        let name = match &action {
            Action::Start(_) => "组字开始",
            Action::Update(_) => "组字更新",
            Action::Finish(_) => "组字结束",
            Action::PickPartial { .. } => "组字部分上屏",
        };
        let outcome = Rc::new(Cell::new(SessionOutcome::Pending));
        let session: ITfEditSession = ComposeEdit {
            context: context.clone(),
            action,
            ui: self.clone(),
            client_id,
            outcome: outcome.clone(),
        }
        .into();
        let accepted = request_session(context, client_id, session, name);
        if accepted && outcome.get() == SessionOutcome::Failed {
            log("组字会话已跑完但失败，交回按键");
            false
        } else {
            accepted
        }
    }
    fn move_selection(&self, forward: bool) -> bool {
        let changed = self.view.borrow_mut().move_selection(forward);
        if changed {
            self.repaint();
        }
        true
    }
    fn dispatch_outcome(
        &self,
        context: &ITfContext,
        client_id: u32,
        outcome: InlineKeyOutcome,
    ) -> bool {
        match outcome {
            InlineKeyOutcome::Start(code) => {
                let ok = self.edit(context, client_id, Action::Start(code));
                if !ok {
                    self.logical.borrow_mut().clear();
                }
                ok
            }
            InlineKeyOutcome::Update(code) => self.edit(context, client_id, Action::Update(code)),
            InlineKeyOutcome::Finish { text, .. } => {
                self.edit(context, client_id, Action::Finish(text))
            }
            InlineKeyOutcome::PickPartial {
                committed, rest, ..
            } => self.edit(context, client_id, Action::PickPartial { committed, rest }),
            InlineKeyOutcome::Page(forward) => self.turn_page(forward),
            InlineKeyOutcome::MoveSelection(forward) => self.move_selection(forward),
            InlineKeyOutcome::Swallow => true,
            InlineKeyOutcome::NotHandled => false,
        }
    }
    fn pick_clicked(&self, index: usize, client_id: u32) {
        let context = self.state.borrow().as_ref().map(|s| s.context.clone());
        let Some(context) = context else {
            return;
        };
        let choice = self.page_choice(index);
        let outcome = self.logical.borrow_mut().pick_choice(&context, choice);
        if let Some(outcome) = outcome {
            self.record_outcome(&outcome);
            let _ = self.dispatch_outcome(&context, client_id, outcome);
        }
    }
    fn record_outcome(&self, outcome: &InlineKeyOutcome) {
        use yiime_core::inline_ui::{InlineLearn, inline_learn};
        // A private field (password, PIN, or a browser private window) is not learned, and it
        // must not join the words typed before and after it into one phrase.
        if self.private_field.get() {
            if matches!(
                outcome,
                InlineKeyOutcome::Finish { .. } | InlineKeyOutcome::PickPartial { .. }
            ) {
                break_inline_phrase();
            }
            return;
        }
        match inline_learn(outcome, option(Flag::Traditional)) {
            InlineLearn::Record { code, word } => remember_inline_pick(&code, &word),
            InlineLearn::Break => break_inline_phrase(),
            InlineLearn::Ignore => {}
        }
    }
    fn advise_layout(&self, context: &ITfContext, client_id: u32) {
        if self.layout.borrow().is_some() {
            return;
        }
        if let Ok(source) = context.cast::<ITfSource>() {
            let sink: ITfTextLayoutSink = LayoutSink {
                ui: self.clone(),
                client_id,
            }
            .into();
            if let Ok(cookie) = unsafe { source.AdviseSink(&ITfTextLayoutSink::IID, &sink) } {
                *self.layout.borrow_mut() = Some((context.clone(), cookie));
            }
        }
    }
    fn end_ui(&self) {
        if let Some((context, cookie)) = self.layout.borrow_mut().take()
            && let Ok(source) = context.cast::<ITfSource>()
        {
            let _ = unsafe { source.UnadviseSink(cookie) };
        }
        if let Some(id) = self.element.take()
            && let Some(manager) = self.manager.borrow().as_ref()
        {
            let _ = unsafe { manager.EndUIElement(id) };
        }
        self.view.borrow_mut().reset();
        self.last_caret.set(None);
        self.last_ext_ok.set(false);
        self.hide();
    }
    fn destroy_window(&self) {
        let window = self.window.replace(null_mut());
        if !window.is_null() {
            unsafe { DestroyWindow(window) };
        }
    }
}

pub(super) struct InlineInput {
    ui: CandidateUi,
}
impl InlineInput {
    pub(super) fn new() -> Self {
        Self {
            ui: CandidateUi {
                state: Rc::new(RefCell::new(None)),
                logical: Rc::new(RefCell::new(LogicalInline::default())),
                window: Rc::new(Cell::new(null_mut())),
                shown: Rc::new(Cell::new(true)),
                manager: Rc::new(RefCell::new(None)),
                element: Rc::new(Cell::new(None)),
                layout: Rc::new(RefCell::new(None)),
                view: Rc::new(RefCell::new(CandidateView::empty(page_len()))),
                last_caret: Rc::new(Cell::new(None)),
                last_ext_ok: Rc::new(Cell::new(false)),
                private_field: Rc::new(Cell::new(false)),
            },
        }
    }
    pub(super) fn activate(&self, manager: &ITfThreadMgr) {
        *self.ui.manager.borrow_mut() = manager.cast().ok();
    }
    pub(super) fn active(&self) -> bool {
        self.ui.logical.borrow().active() || self.ui.state.borrow().is_some()
    }
    pub(super) fn last_caret(&self) -> Option<(i32, i32, i32)> {
        self.ui.last_caret.get()
    }
    /// Whether the last composition-range GetTextExt succeeded (same source as the candidate bar).
    pub(super) fn last_ext_ok(&self) -> bool {
        self.ui.last_ext_ok.get()
    }
    pub(super) fn context(&self) -> Option<ITfContext> {
        self.ui.logical.borrow().context().cloned()
    }
    /// Password, PIN, or IS_PRIVATE. In-document learning does not record those fields.
    pub(super) fn note_privacy(&self, private: bool) {
        self.ui.private_field.set(private);
    }
    pub(super) fn same_context(&self, context: &ITfContext) -> bool {
        self.ui.logical.borrow().same_context(context)
            || self
                .ui
                .state
                .borrow()
                .as_ref()
                .is_some_and(|state| state.context == *context)
    }
    fn sync_logical_from_state(&self, context: &ITfContext) {
        if !self.ui.logical.borrow().same_context(context)
            && let Some(active) = self.ui.state.borrow().as_ref()
            && active.context == *context
        {
            self.ui
                .logical
                .borrow_mut()
                .sync_from_composition(context, &active.code);
        }
    }
    /// `types_text`: the key types a character when it is not a code key (see
    /// [`LogicalInline::wants_with`]).
    pub(super) fn wants(&self, context: &ITfContext, key: usize, types_text: bool) -> bool {
        self.sync_logical_from_state(context);
        let shift = unsafe { GetKeyState(VK_SHIFT as i32) } < 0;
        self.ui.logical.borrow().wants_with(
            context,
            key,
            shift,
            option(Flag::CommaPeriodPaging),
            shuangpin_scheme(),
            types_text,
        )
    }
    /// `typed`: what the key types after the composition is committed (punctuation, digits).
    pub(super) fn key(
        &self,
        context: &ITfContext,
        client_id: u32,
        key: usize,
        typed: Option<String>,
    ) -> bool {
        self.sync_logical_from_state(context);
        let shift = unsafe { GetKeyState(VK_SHIFT as i32) } < 0;
        let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) } < 0;
        let caps = unsafe { GetKeyState(VK_CAPITAL as i32) } & 1 != 0;
        let scheme = shuangpin_scheme();
        // Microsoft Wubi rules as in the draft box (Composer::type_letter): not with pinyin
        // first or Shuangpin.
        let rules = yiime_core::LetterRules {
            push_fifth: option(Flag::PushFifth),
            auto_commit4: option(Flag::AutoCommit4),
        };
        let wubi_rules = !option(Flag::PinyinFirst) && scheme.is_none();
        let first_for = |code: &str| {
            candidates(code)
                .into_iter()
                .next()
                .map(|row| (row.text, row.rest))
        };
        let (page_code, selected) = {
            let view = self.ui.view.borrow();
            (view.code.clone(), view.selected_index())
        };
        let outcome = self.ui.logical.borrow_mut().handle_key_with(
            context,
            InlineKey {
                key,
                shift,
                ctrl,
                caps_lock: caps,
                comma_period_paging: option(Flag::CommaPeriodPaging),
                shuangpin: scheme,
                wubi: wubi_rules.then(|| (dictionary(), rules)),
                typed,
                semicolon_select: option(Flag::SemicolonSelect),
                select_input: Some(dictionary()),
                bracket_char_pick: option(Flag::BracketCharPick),
                page_code: Some(page_code.as_str()),
                selected,
            },
            |idx| self.ui.page_choice(idx),
            &first_for,
        );
        self.ui.record_outcome(&outcome);
        self.ui.dispatch_outcome(context, client_id, outcome)
    }
    /// Shift tap while composing: commit the letters as typed (English), as Microsoft Pinyin and
    /// Sogou do, instead of discarding them. False leaves the composition in place so the tap can
    /// be retried; the caller must not switch the input mode in that case.
    pub(super) fn commit_letters(&self, client_id: u32) -> bool {
        let context = self.ui.logical.borrow().context().cloned().or_else(|| {
            self.ui
                .state
                .borrow()
                .as_ref()
                .map(|state| state.context.clone())
        });
        let Some(context) = context else {
            log("Shift 单击：没有组字上下文，保留组字");
            return false;
        };
        self.sync_logical_from_state(&context);
        let code = self
            .ui
            .logical
            .borrow()
            .code(&context)
            .unwrap_or("")
            .to_owned();
        let text = yiime_core::shift_commit_text(&code);
        let committed = self.ui.edit(&context, client_id, Action::Finish(text));
        if committed {
            break_inline_phrase();
            let _ = self.ui.logical.borrow_mut().commit_raw(&context);
            log("Shift 单击：编码按英文上屏");
        } else {
            log("Shift 单击：字母未能上屏，保留组字");
        }
        committed
    }
    /// Commits the letters typed so far as they are (not a candidate) and ends the composition:
    /// used when the field turns out to be a password field after the first key.
    pub(super) fn commit_raw(&self, context: &ITfContext, client_id: u32) -> bool {
        self.sync_logical_from_state(context);
        let code = self.ui.logical.borrow_mut().commit_raw(context);
        match code {
            Some(code) => self.ui.edit(context, client_id, Action::Finish(code)),
            None => false,
        }
    }
    pub(super) fn cancel(&self, client_id: u32) {
        break_inline_phrase();
        self.ui.logical.borrow_mut().clear();
        let Some(state) = self.ui.state.borrow_mut().take() else {
            self.ui.end_ui();
            self.ui.destroy_window();
            return;
        };
        log("组字取消");
        let session: ITfEditSession = CancelEdit {
            composition: state.composition,
        }
        .into();
        let _ = request_session(&state.context, client_id, session, "组字取消");
        self.ui.end_ui();
        self.ui.destroy_window();
    }
    pub(super) fn deactivate(&self, client_id: u32) {
        self.cancel(client_id);
        self.ui.manager.borrow_mut().take();
    }
}

#[cfg(test)]
mod paging_tests {
    use super::*;

    #[test]
    fn host_reads_the_highlighted_candidate() {
        let rows: Vec<_> = (0..12)
            .map(|n| DisplayCandidate {
                text: n.to_string(),
                hint: String::new(),
                complete: true,
                rest: String::new(),
            })
            .collect();
        let mut view = CandidateView::with_rows("x".into(), rows, 5, 1);
        view.move_selection(true);
        view.move_selection(true);
        let element: ITfCandidateListUIElement = CandidateElement {
            state: Rc::new(RefCell::new(None)),
            shown: Rc::new(Cell::new(false)),
            window: Rc::new(Cell::new(null_mut())),
            view: Rc::new(RefCell::new(view)),
        }
        .into();
        unsafe { assert_eq!(element.GetSelection().unwrap(), 7) };
    }

    #[test]
    fn host_reads_the_last_page_using_global_indices() {
        let rows: Vec<_> = (0..12)
            .map(|n| DisplayCandidate {
                text: n.to_string(),
                hint: String::new(),
                complete: true,
                rest: String::new(),
            })
            .collect();
        let view = CandidateView::with_rows("x".into(), rows, 5, 2);
        let element: ITfCandidateListUIElement = CandidateElement {
            state: Rc::new(RefCell::new(None)),
            shown: Rc::new(Cell::new(false)),
            window: Rc::new(Cell::new(null_mut())),
            view: Rc::new(RefCell::new(view)),
        }
        .into();
        unsafe {
            assert_eq!(element.GetCount().unwrap(), 12);
            assert_eq!(element.GetCurrentPage().unwrap(), 2);
            assert_eq!(element.GetSelection().unwrap(), 10);
            assert_eq!(element.GetString(11).unwrap().to_string(), "11");
            assert!(element.GetString(12).is_err());
            let starts = [0u32, 3, 8];
            assert!(element.SetPageIndex(&starts).is_ok());
            assert_eq!(element.GetCurrentPage().unwrap(), 2);
            assert_eq!(element.GetSelection().unwrap(), 8);
        }
    }
}
