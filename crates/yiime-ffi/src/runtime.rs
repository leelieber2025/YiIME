//! Dictionary, user-word and learning state shared by every macOS input session.
//!
//! The frost lexicon is read from the app bundle (or discovered next to the binary / in the
//! source tree). User words and learning live in a writable per-user directory because
//! `/Library/Input Methods/YiIME.app` is read-only.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use yiime_core::{
    LEARNED_FILE, Learned, MixedInput, PlainSealer, USER_WORDS_FILE, UserWordsReloader,
    append_extra_word_dirs,
};

const WORDS_FILE: &str = "YiIME-words.txt";
const LEGACY_WORDS_FILE: &str = "InputTranslation-words.txt";

/// Paths supplied by the host before the first load. Empty / unset fields fall back to discovery.
#[derive(Default)]
struct InitPaths {
    resources_dir: Option<PathBuf>,
    user_dir: Option<PathBuf>,
}

static INIT: Mutex<InitPaths> = Mutex::new(InitPaths {
    resources_dir: None,
    user_dir: None,
});

/// Process-wide dictionaries. Built once, then user words may be swapped in place.
/// Learning stays thread-local so two input threads do not share one in-memory table
/// (they would race on `learned.dat`). [`Learned`] itself is `Send`.
pub(crate) struct Runtime {
    pub input: MixedInput,
    user_words: Mutex<UserWordsReloader>,
    user_dir: Option<PathBuf>,
}

thread_local! {
    static LEARNED: std::cell::RefCell<Option<Learned>> = const { std::cell::RefCell::new(None) };
}

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

fn lock_init() -> std::sync::MutexGuard<'static, InitPaths> {
    INIT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Records host paths. Ignored after the dictionaries have already been loaded.
pub(crate) fn set_init_paths(resources_dir: Option<PathBuf>, user_dir: Option<PathBuf>) {
    if RUNTIME.get().is_some() {
        return;
    }
    let mut init = lock_init();
    if resources_dir.is_some() {
        init.resources_dir = resources_dir;
    }
    if user_dir.is_some() {
        init.user_dir = user_dir;
    }
}

pub(crate) fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(Runtime::load)
}

impl Runtime {
    fn load() -> Self {
        let paths = resolve_paths();
        if let Some(dir) = &paths.user_dir {
            let _ = std::fs::create_dir_all(dir);
        }
        let input = load_dictionary(&paths);
        input.warm_up();
        let user_words_path = paths.user_dir.as_ref().map(|dir| dir.join(USER_WORDS_FILE));
        let (reloader, contents) = UserWordsReloader::load(user_words_path);
        if let Some(contents) = contents {
            input.set_user_words(&contents);
        }
        Self {
            input,
            user_words: Mutex::new(reloader),
            user_dir: paths.user_dir,
        }
    }

    pub(crate) fn user_dir(&self) -> Option<&Path> {
        self.user_dir.as_deref()
    }

    /// Reloads `user_words.txt` when it changed since the last check (missing file is fine).
    pub(crate) fn refresh_user_words(&self) {
        let path = self.user_dir.as_ref().map(|dir| dir.join(USER_WORDS_FILE));
        let mut reloader = self
            .user_words
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(contents) = reloader.check_path(path) {
            self.input.set_user_words(&contents);
        }
    }
}

/// Resolved locations used to build [`MixedInput`].
#[derive(Debug, Clone, Default)]
pub(crate) struct LoadPaths {
    pub words: Option<PathBuf>,
    pub extra_dirs: Vec<PathBuf>,
    pub user_dir: Option<PathBuf>,
}

fn resolve_paths() -> LoadPaths {
    let init = lock_init();
    let resources = init.resources_dir.clone();
    let user_dir = env_path("YIIME_USER_DIR")
        .or_else(|| init.user_dir.clone())
        .or_else(default_user_dir);
    drop(init);

    let words = env_path("YIIME_WORDS")
        .filter(|path| path.is_file())
        .or_else(|| resources.as_deref().and_then(words_in_resources))
        .or_else(discover_words);

    let mut extra_dirs = Vec::new();
    if let Some(parent) = words.as_deref().and_then(Path::parent) {
        extra_dirs.push(parent.join("dicts"));
    }
    if let Some(resources) = &resources {
        extra_dirs.push(resources.join("dicts"));
        extra_dirs.push(resources.join("data").join("frost").join("dicts"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            extra_dirs.push(dir.join("dicts"));
            extra_dirs.push(dir.join("data").join("frost").join("dicts"));
            if let Some(bundle_resources) = dir.parent().map(|contents| contents.join("Resources"))
            {
                extra_dirs.push(bundle_resources.join("dicts"));
            }
        }
    }
    if let Some(user_dir) = &user_dir {
        extra_dirs.push(user_dir.join("dicts"));
    }

    LoadPaths {
        words,
        extra_dirs,
        user_dir,
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn default_user_dir() -> Option<PathBuf> {
    // Unit tests must not read or write the developer's Application Support folder.
    if cfg!(test) {
        return None;
    }
    let home = std::env::var_os("HOME").filter(|value| !value.is_empty())?;
    Some(
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("YiIME"),
    )
}

fn words_in_resources(resources: &Path) -> Option<PathBuf> {
    [
        resources.join("data").join("frost").join(WORDS_FILE),
        resources.join(WORDS_FILE),
        resources.join("data").join("frost").join(LEGACY_WORDS_FILE),
        resources.join(LEGACY_WORDS_FILE),
    ]
    .into_iter()
    .find(|path| path.is_file())
}

fn discover_words() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if let Some(found) = words_near(dir) {
                return Some(found);
            }
            // YiIME.app/Contents/MacOS/YiIME → Contents/Resources/data/frost/YiIME-words.txt
            if let Some(resources) = dir.parent().map(|contents| contents.join("Resources")) {
                if let Some(found) = words_in_resources(&resources) {
                    return Some(found);
                }
            }
        }
        if let Some(found) = exe.ancestors().skip(1).find_map(words_near) {
            return Some(found);
        }
    }
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../data/frost")
        .join(WORDS_FILE);
    repo.is_file().then_some(repo)
}

fn words_near(dir: &Path) -> Option<PathBuf> {
    [WORDS_FILE, LEGACY_WORDS_FILE]
        .into_iter()
        .find_map(|name| {
            [
                dir.join(name),
                dir.join("data").join("frost").join(name),
                dir.join("share").join("yiime").join(name),
            ]
            .into_iter()
            .find(|path| path.is_file())
        })
}

/// Builds dictionaries from `paths`. Missing frost / user / extra files fall back to the
/// bundled tables; unreadable optional paths are skipped.
pub(crate) fn load_dictionary(paths: &LoadPaths) -> MixedInput {
    let bundled = MixedInput::bundled();
    let mut words = paths
        .words
        .as_deref()
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default();
    let dir_refs: Vec<&Path> = paths.extra_dirs.iter().map(PathBuf::as_path).collect();
    append_extra_word_dirs(&mut words, &dir_refs);
    let input = if words.is_empty() {
        bundled
    } else {
        bundled.with_frequency_words(words)
    };
    if let Some(dir) = &paths.user_dir {
        let user_path = dir.join(USER_WORDS_FILE);
        if let Ok(contents) = std::fs::read_to_string(&user_path) {
            return input.with_user_words(&contents);
        }
    }
    input
}

/// Whether learning reorders candidates and records picks. Off in unit tests so existing
/// session tests stay independent of pick history; on in the macOS input method.
pub(crate) fn learn_enabled() -> bool {
    !cfg!(test)
}

fn load_learned() -> Learned {
    let path = runtime().user_dir().map(|dir| dir.join(LEARNED_FILE));
    Learned::load(path, Box::new(PlainSealer))
}

pub(crate) fn with_learned<T>(body: impl FnOnce(&Learned) -> T) -> T {
    LEARNED.with(|slot| {
        let mut learned = slot.borrow_mut();
        body(learned.get_or_insert_with(load_learned))
    })
}

pub(crate) fn with_learned_mut<T>(body: impl FnOnce(&mut Learned) -> T) -> T {
    LEARNED.with(|slot| {
        let mut learned = slot.borrow_mut();
        body(learned.get_or_insert_with(load_learned))
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use yiime_core::Composer;

    fn frost_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data/frost/YiIME-words.txt")
    }

    fn texts(input: &MixedInput, code: &str) -> Vec<String> {
        input
            .candidates_filtered(code, 90, 9, false, false, true, true)
            .into_iter()
            .map(|candidate| candidate.text)
            .collect()
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "yiime-ffi-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn frost_lexicon_surfaces_frost_only_words() {
        let bundled = MixedInput::bundled();
        assert!(
            !texts(&bundled, "shizong").iter().any(|text| text == "示踪"),
            "示踪 is frost-only"
        );
        assert!(
            !texts(&bundled, "fikh").iter().any(|text| text == "示踪"),
            "示踪 is frost-only"
        );

        let input = load_dictionary(&LoadPaths {
            words: Some(frost_path()),
            extra_dirs: Vec::new(),
            user_dir: None,
        });
        assert!(
            texts(&input, "shizong").iter().any(|text| text == "示踪"),
            "pinyin shizong should offer 示踪"
        );
        assert!(
            texts(&input, "fikh").iter().any(|text| text == "示踪"),
            "Wubi fikh should offer 示踪"
        );
        assert!(
            texts(&input, "deshihou")
                .iter()
                .any(|text| text == "的时候"),
            "pinyin deshihou should offer 的时候"
        );
        assert!(
            texts(&input, "wojuede").iter().any(|text| text == "我觉得"),
            "pinyin wojuede should offer 我觉得"
        );
        assert!(
            texts(&input, "tizhu").iter().any(|text| text == "题主"),
            "pinyin tizhu should offer 题主"
        );
    }

    #[test]
    fn missing_optional_paths_do_not_crash() {
        let missing = temp_dir("missing");
        let input = load_dictionary(&LoadPaths {
            words: Some(missing.join("no-such-YiIME-words.txt")),
            extra_dirs: vec![missing.join("dicts"), missing.join("also-missing")],
            user_dir: Some(missing.join("no-such-user-dir")),
        });
        let mut composer = Composer::default();
        composer.set_code(
            &input,
            "zhongguo".into(),
            &yiime_core::ComposeOptions {
                page_size: 9,
                traditional: false,
                learn: false,
                fuzzy: false,
                pinyin_first: false,
                common_only: true,
                shuangpin: None,
            },
            &Learned::default(),
        );
        assert!(
            composer
                .candidates
                .iter()
                .any(|candidate| candidate.text == "中国"),
            "bundled dictionaries still work without optional files"
        );
        let _ = std::fs::remove_dir_all(&missing);
    }

    #[test]
    fn user_words_and_extra_dicts_load_when_present() {
        let dir = temp_dir("user");
        std::fs::write(dir.join(USER_WORDS_FILE), "钇测词 yiceci\n").unwrap();
        let dicts = dir.join("dicts");
        std::fs::create_dir_all(&dicts).unwrap();
        std::fs::write(dicts.join("extra.txt"), "钇测扩\tyi ce kuo\t999999\tabcd\n").unwrap();

        let input = load_dictionary(&LoadPaths {
            words: Some(frost_path()),
            extra_dirs: vec![dicts],
            user_dir: Some(dir.clone()),
        });
        assert!(
            texts(&input, "yiceci").iter().any(|text| text == "钇测词"),
            "user words should rank in"
        );
        assert!(
            texts(&input, "yicekuo").iter().any(|text| text == "钇测扩"),
            "extra dicts/*.txt should merge into the lexicon"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn learning_persists_in_user_dir() {
        let dir = temp_dir("learn");
        let path = dir.join(LEARNED_FILE);
        let mut learned = Learned::load(Some(path.clone()), Box::new(PlainSealer));
        assert!(learned.record("deshihou", "的时候"));
        assert!(learned.record("deshihou", "的时候"));
        assert!(learned.flush());
        let reloaded = Learned::load(Some(path), Box::new(PlainSealer));
        assert!(
            reloaded.score("deshihou", "的时候") >= yiime_core::PROMOTE_SCORE,
            "two picks should persist and promote"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
