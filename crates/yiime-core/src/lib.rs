//! Platform-independent core of YiIME.
//!
//! Dictionaries and indexes, the candidate engine, input state and settings live here without OS
//! dependencies; the Windows TSF DLL and input-box EXE only handle system interfaces (registry,
//! DPAPI, windows, key injection).
//!
//! Storage goes through traits: [`OptionStore`] for switches (HKCU registry on Windows) and
//! [`Sealer`] for encrypting keys and history (DPAPI on Windows).
//!
//! Features: `engine` (input engine and Simplified→Traditional tables), `bundled` (built-in
//! dictionaries), `translate` (translation client), all on by default. The TSF DLL uses only the
//! settings model, shortcuts and punctuation mapping, with every feature off to stay small.

#[cfg(feature = "engine")]
mod dict;
#[cfg(feature = "engine")]
mod draft;
#[cfg(feature = "engine")]
mod engine;
mod storage;
pub use storage::write_atomically;
pub const MAX_CODE_LEN: usize = 32;
mod history;
mod hotkey;
mod import;
pub use import::import_into;
mod inline;
#[cfg(feature = "engine")]
mod keys;
#[cfg(feature = "engine")]
mod learn;
mod reload;
mod request;
mod selection;
mod service;
mod settings;
mod shuangpin;
#[cfg(feature = "engine")]
mod special;
mod style;
#[cfg(feature = "engine")]
mod table;
mod text;
#[cfg(feature = "translate")]
mod translate;

#[cfg(feature = "engine")]
pub use dict::{
    COMMON_FREQUENCY_FLOOR, Candidate, MixedInput, Source, append_extra_word_dirs, is_common_text,
    is_gb2312_hanzi,
};
#[cfg(feature = "engine")]
pub use draft::Draft;
#[cfg(feature = "engine")]
pub use engine::{
    CANDIDATE_PAGES, CodeEdit, ComposeOptions, Composer, Flushed, LetterAction, LetterRules, Pick,
    auto_commits_four, char_of_word, classify_letter, edit_code, paging_direction,
    paging_direction_vk, pop_syllable, pushes_fifth, selection_index, shown_candidate,
    shuangpin_complete_and_pending,
};
pub use history::{HISTORY_CAP, HISTORY_FILE, History, HistoryEntry, history_label};
pub use hotkey::{DEFAULT_PLAIN_TOGGLE, Hotkey, conflicts_with_builtin, parse_hotkey};
pub use import::{
    ImportResult, ImportedWord, decode_text, import_words, merge_user_words, parse_scel,
    parse_text_export, parse_text_export_report,
};
#[cfg(feature = "engine")]
pub use inline::ui as inline_ui;
pub use inline::{
    SHIFT_TAP_MAX, ShiftTap, is_literal_in_english, is_numpad_digit, is_shift_key, literal_code,
    shift_commit_text,
};
#[cfg(feature = "engine")]
pub use keys::{
    KeyAction, KeyContext, classify_char, semicolon_is_code, shuangpin_selection, with_separator,
};
#[cfg(feature = "engine")]
pub use learn::{
    ForgetResult, HALF_LIFE_DAYS, LEARNED_FILE, LEGACY_LEARNED_FILE, Learned, MAX_ENTRIES,
    PROMOTE_SCORE,
};
pub use reload::{FileStamp, SettingsStamp, UserWordsReloader};
pub use request::RequestGate;
pub use selection::{clean_pdf_text, detect_direction, normalize_ligatures};
pub use service::{
    APP_WINDOW_CLASS, Activation, BACKOFF_RESET, BoxView, CommitIdentity, CommitReply,
    CommitTarget, DUPLICATE_COMMIT_MS, EMPTY_BOX_GRACE_MS, FIRST_BACKOFF, FieldScope,
    FieldSwitches, HIGH_INTEGRITY, HostOwner, KeyRoute, LandedRequests, LeftField, MAX_BACKOFF,
    MEDIUM_INTEGRITY, Outstanding, PRIVATE_SCOPES, PassReason, ProcessSecurity,
    RECEIPT_GIVEUP_SECS, RECEIPT_WARN_SECS, REQUEST_TIMEOUT_MS, Restore, Resubmit, SegmentAnchor,
    ServiceHealth, ShiftTapAction, Startup, TRAY_WINDOW_TITLE, TSF_PROTOCOL, TSF_RECEIVER_CLASS,
    UnconfirmedCommit, WATCHDOG_GRACE, WATCHDOG_LIMIT, Watchdog, WatchedHosts, can_auto_restore,
    caret_anchor, close_empty_box_on_clear, commit_digest, commit_request_state, commit_targets,
    duplicate_commit, english_ends_session, field_scope, focused_first, handle_from_wire,
    hide_empty_box, key_route, keys_to_give_back, late_commit_landed, left_field,
    may_share_service, needs_private_editor, next_held_id, pass_reason, private_scope,
    redirect_to_focused, restore_left_draft, resubmit, retain_receipt, service_window_title,
    shift_keeps_mode, shift_tap_action, startup_state,
};
pub use settings::{
    AZURE_KEY_FILE, ApiSettings, DEFAULT_HISTORY_KEY, DEFAULT_SELECT_TRANSLATE_KEY, DEFAULT_URL,
    Engine, Flag, GOOGLE_KEY_FILE, KEY_FILE, LEGACY_MIGRATION_MARKER, LLM_PROFILE_COUNT,
    LlmProfile, MemoryStore, OptionStore, Options, PAGE_SIZE, PAGE_SIZE_RANGE, PlainSealer,
    SETTINGS_BROKEN, SETTINGS_FILE, Sealer, UI_SCALE, UI_SCALES, UNKNOWN_ENGINE, USER_WORDS_FILE,
    default_disable_thinking, llm_backup_hint, llm_url_allowed, parse_page_size, plain_cell,
    scaled_dpi, ui_scale_to_write,
};
pub use shuangpin::Shuangpin;
#[cfg(feature = "engine")]
pub use special::{LocalDateTime, local_now, special_candidates, special_candidates_at};
pub use style::{TranslateDirection, TranslationStyle, system_prompt, system_prompt_for};
#[cfg(feature = "engine")]
pub use text::to_traditional;
pub use text::{
    Quotes, closing_pair, full_shape, full_shape_text, full_width, is_closing, is_empty_pair,
    key_char, single_line, typed_from_layout, us_key_char,
};
#[cfg(feature = "translate")]
pub use translate::{
    Attempt, Outcome, prewarm, translate, translate_directed, translate_openai,
    translate_openai_with,
};
