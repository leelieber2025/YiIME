use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;
use yiime_core::MixedInput;

/// The large lexicon next to the EXE (installed) or in data\frost (portable).
pub(super) fn frequency_words_path() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    // YiIME-words.txt since 0.2; the old name is still accepted.
    ["YiIME-words.txt", "InputTranslation-words.txt"]
        .into_iter()
        .flat_map(|name| [dir.join(name), dir.join("data").join("frost").join(name)])
        .find(|path| path.is_file())
}

/// Directories scanned for extra `*.txt` domain lexicons (e.g. `YiIME-bio-words.txt`), merged
/// into the large lexicon at startup without overwriting `YiIME-words.txt` on upgrades.
fn extra_word_dirs(words_path: &std::path::Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(parent) = words_path.parent() {
        dirs.push(parent.join("dicts"));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        dirs.push(dir.join("dicts"));
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        dirs.push(PathBuf::from(appdata).join("YiIME").join("dicts"));
    }
    dirs
}

/// Builds the bundled dictionaries plus the large lexicon off the UI thread, publishes the
/// complete snapshot in `ready` (queries never see a partial index), then posts `message` to
/// `hwnd` so the window can switch to it. `warm` also builds the initials index first.
pub(super) fn load_full_in_background(
    path: PathBuf,
    user_words: Option<String>,
    warm: bool,
    ready: Arc<OnceLock<Arc<MixedInput>>>,
    hwnd: usize,
    message: u32,
    error_message: u32,
) {
    std::thread::spawn(move || {
        let mut words = match std::fs::read_to_string(&path) {
            Ok(words) => words,
            Err(err) => {
                let permanent = usize::from(err.kind() == std::io::ErrorKind::NotFound);
                unsafe { PostMessageW(hwnd as _, error_message, permanent, 0) };
                return;
            }
        };
        let extra_dirs = extra_word_dirs(&path);
        let dir_refs: Vec<&std::path::Path> = extra_dirs.iter().map(PathBuf::as_path).collect();
        yiime_core::append_extra_word_dirs(&mut words, &dir_refs);
        let mut full = MixedInput::bundled().with_frequency_words(words);
        if let Some(user_words) = &user_words {
            full = full.with_user_words(user_words);
        }
        if warm {
            full.warm_up();
        }
        if ready.set(Arc::new(full)).is_ok() {
            unsafe { PostMessageW(hwnd as _, message, 0, 0) };
        }
    });
}
