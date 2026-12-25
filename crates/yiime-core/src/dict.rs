use crate::table::{RawTable, Side, Table, encode, merge_extra, parse_dictionary};
pub(crate) use crate::table::{folded_initials, normalize_frequency_pinyin};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet};
use std::sync::{Arc, OnceLock, PoisonError, RwLock, RwLockReadGuard};

/// One user word under a code; `syllables` is space-separated pinyin when known (from import).
#[derive(Clone, Debug)]
struct UserWord {
    text: Arc<str>,
    syllables: String,
    /// Batch-imported from an external dictionary (ranked after exact built-in matches, unlike
    /// manually added user words which are pinned first).
    imported: bool,
}

/// User words by code, most recent first.
type UserWords = BTreeMap<String, Vec<UserWord>>;

/// User words store: explicit entries from `user_words.txt` plus automatically derived Wubi-86
/// 4-letter codes for multi-character user words, so imported pinyin lexicons also work in Wubi.
#[derive(Default)]
struct UserStore {
    explicit: UserWords,
    derived_wubi: BTreeMap<String, Vec<Arc<str>>>,
}

/// Standard Wubi-86 4-letter code for a multi-character word, derived from per-character full
/// codes (2 chars: 2+2; 3 chars: 1+1+2; 4+ chars: 1+1+1+last1). Returns None for single characters
/// or if any character lacks a Wubi full code.
fn derive_wubi_code(table: &Table, text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let full = |ch: &char| table.codes_of(*ch).map(|codes| codes.1);
    let take = |ch: &char, n: usize| {
        let code = full(ch)?;
        let part: String = code.chars().take(n).collect();
        (part.len() == n).then_some(part)
    };
    match chars.len() {
        0 | 1 => None,
        2 => Some(take(&chars[0], 2)? + &take(&chars[1], 2)?),
        3 => Some(take(&chars[0], 1)? + &take(&chars[1], 1)? + &take(&chars[2], 2)?),
        _ => Some(
            take(&chars[0], 1)?
                + &take(&chars[1], 1)?
                + &take(&chars[2], 1)?
                + &take(chars.last()?, 1)?,
        ),
    }
}

fn rebuild_derived_wubi(table: &Table, explicit: &UserWords) -> BTreeMap<String, Vec<Arc<str>>> {
    let mut derived: BTreeMap<String, Vec<Arc<str>>> = BTreeMap::new();
    for (code, words) in explicit {
        for word in words {
            let Some(wb) = derive_wubi_code(table, &word.text) else {
                continue;
            };
            if wb == *code {
                continue;
            }
            if explicit
                .get(&wb)
                .is_some_and(|list| list.iter().any(|w| w.text == word.text))
            {
                continue;
            }
            let slot = derived.entry(wb).or_default();
            if !slot.iter().any(|existing| existing == &word.text) {
                slot.push(word.text.clone());
            }
        }
    }
    derived
}

/// Bundled dictionaries precompiled by `build.rs` (see `table.rs`).
#[cfg(feature = "bundled")]
static BUNDLED_INDEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/bundled.idx"));
/// Index of the rime-frost lexicon shipped in data/frost, precompiled by `build.rs`; used only when
/// the loaded file is byte-identical, otherwise the index is built at load time.
#[cfg(feature = "bundled")]
static FROST_INDEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/frost.idx"));
#[cfg(not(feature = "bundled"))]
static FROST_INDEX: &[u8] = &[];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Wubi,
    Pinyin,
    /// Wubi code with the wildcard `z`, which stands for any letter (as in Microsoft Wubi).
    Wildcard,
    /// Pinyin initials (`yxyy` → 一心一意, `zgr` → 中国人), or initials mixed with full syllables
    /// (`zhongg` → 中国).
    Abbreviation,
    /// Pinyin with a typo corrected (`zhonggou` → 中国); ranked after exact matches.
    Corrected,
    /// The whole code is not a word: the leading syllables form one, and [`Candidate::rest`] keeps
    /// the rest of the code for the next pick.
    Partial,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub text: String,
    pub source: Source,
    pub complete: bool,
    /// Code left after picking this candidate; non-empty only for [`Source::Partial`].
    pub rest: String,
    /// Typed or imported by the user. Stays ahead of learned dictionary words.
    pub user: bool,
}

pub struct MixedInput {
    /// Wubi and pinyin tables, initials order and per-character Wubi codes (used to annotate
    /// pinyin candidates; word codes are derived from character full codes by the standard rules
    /// and checked against the Wubi table). Precompiled at build time for the bundled
    /// dictionaries.
    table: Table,
    /// User words by code, ranked first under their code. Behind a lock so a running service can
    /// swap them in place ([`Self::set_user_words`]) without rebuilding the large lexicon.
    user: RwLock<UserStore>,
    frequency: Option<FrequencyWords>,
    /// Large-lexicon initials index, built on first use so startup stays fast.
    abbreviations: OnceLock<Abbreviations>,
    /// Single characters by frequency (built on first use).
    char_frequencies: OnceLock<HashMap<char, u64>>,
    /// Valid syllables, built on first use.
    syllable_table: OnceLock<spell::SyllableTable>,
}

#[path = "spell.rs"]
mod spell;

/// Large-lexicon pinyin-initials index. Keys are the first letter of each syllable (zh/ch/sh
/// folded to z/c/s), sorted bytewise so a prefix query is a binary-searched range; retroflex
/// initials are re-checked from the syllables to filter queries that spell out zh/ch/sh. The Rime
/// words have the same index precompiled in the table.
struct Abbreviations {
    /// Large-lexicon line numbers sorted by folded key, most frequent first within a key.
    frost: Vec<u32>,
}

/// First index in `0..count` for which `before` is false (`before` must be monotonic).
fn partition(count: usize, before: impl Fn(usize) -> bool) -> usize {
    let (mut low, mut high) = (0, count);
    while low < high {
        let mid = (low + high) / 2;
        if before(mid) {
            low = mid + 1;
        } else {
            high = mid;
        }
    }
    low
}

/// Pinyin spelling of a code for lookups: `lve`/`nve` → `lue`/`nue` (Wubi lookups keep the code as
/// typed).
fn pinyin_spelling(code: &str) -> std::borrow::Cow<'_, str> {
    if code.contains("ve") {
        std::borrow::Cow::Owned(code.replace("lve", "lue").replace("nve", "nue"))
    } else {
        std::borrow::Cow::Borrowed(code)
    }
}

/// Normalizes `lve`/`nve` per `'`-separated syllable segment before stripping separators, so `lve`
/// maps to `lue` while `lv'e` remains `lve` (separate syllables `lv` and `e`).
fn normalize_raw_pinyin(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase().replace(' ', "");
    if !lower.contains("ve") {
        return lower;
    }
    lower
        .split('\'')
        .map(|seg| pinyin_spelling(seg).into_owned())
        .collect::<Vec<_>>()
        .join("'")
}

/// Words below this frequency are left out of initials (`bjdx`) matches and single-character
/// pinyin homophones when only common characters are shown: they are mostly classical idioms and
/// variant characters (伯喈倒屣, 鞎).
pub const COMMON_FREQUENCY_FLOOR: u64 = 10;

/// Whether every character of `text` is commonly displayable: no characters outside the Basic
/// Multilingual Plane (CJK extensions B+, often shown as boxes), CJK Extension A, compatibility
/// ideographs or private-use characters.
pub fn is_common_text(text: &str) -> bool {
    text.chars().all(|ch| {
        let code = ch as u32;
        code <= 0xFFFF
            && !(0x3400..=0x4DBF).contains(&code)
            && !(0xE000..=0xF8FF).contains(&code)
            && !(0xF900..=0xFAFF).contains(&code)
    })
}

/// The 6763 Hanzi of GB 2312, sorted by code point (`data/gb2312/hanzi.txt`).
static GB2312_HANZI: &str = include_str!("../../../data/gb2312/hanzi.txt");

/// Whether `ch` is one of the 6763 GB 2312 Hanzi: the everyday Simplified set. Characters outside
/// it are mostly Traditional or variant forms (說, 對, 這) or rare characters.
pub fn is_gb2312_hanzi(ch: char) -> bool {
    static SET: std::sync::OnceLock<Vec<char>> = std::sync::OnceLock::new();
    SET.get_or_init(|| {
        GB2312_HANZI
            .lines()
            .filter(|line| !line.starts_with('#'))
            .flat_map(str::chars)
            .collect()
    })
    .binary_search(&ch)
    .is_ok()
}

/// A single character outside GB 2312 (see [`is_gb2312_hanzi`]).
fn is_non_gb2312_char(text: &str) -> bool {
    let mut chars = text.chars();
    matches!((chars.next(), chars.next()), (Some(ch), None) if !is_gb2312_hanzi(ch))
}

/// First letter of each syllable; zh/ch/sh become Z/C/S.
fn syllable_initials(syllables: &str) -> String {
    syllables
        .split(' ')
        .filter(|syllable| !syllable.is_empty())
        .filter_map(|syllable| {
            let mut bytes = syllable.bytes();
            let first = bytes.next()?;
            Some(
                if matches!(first, b'z' | b'c' | b's') && bytes.next() == Some(b'h') {
                    first.to_ascii_uppercase() as char
                } else {
                    first as char
                },
            )
        })
        .collect()
}

/// Parses initials input. zh/ch/sh may be one initial or two letters (`zh` → 字号), so a code has
/// several parses: (folded key, per-letter requirement), where 0 accepts any initial and Z/C/S
/// requires zh/ch/sh.
fn abbreviation_parses(code: &str) -> Vec<(String, Vec<u8>)> {
    fn walk(rest: &[u8], key: &mut String, need: &mut Vec<u8>, out: &mut Vec<(String, Vec<u8>)>) {
        let Some(&first) = rest.first() else {
            out.push((key.clone(), need.clone()));
            return;
        };
        if out.len() >= 16 {
            return;
        }
        key.push(first as char);
        need.push(0);
        walk(&rest[1..], key, need, out);
        need.pop();
        if matches!(first, b'z' | b'c' | b's') && rest.get(1) == Some(&b'h') {
            need.push(first.to_ascii_uppercase());
            walk(&rest[2..], key, need, out);
            need.pop();
        }
        key.pop();
    }
    let mut out = Vec::new();
    walk(
        code.as_bytes(),
        &mut String::new(),
        &mut Vec::new(),
        &mut out,
    );
    out.retain(|(key, _)| key.len() >= 2);
    out
}

fn initials_match(initials: &str, need: &[u8]) -> bool {
    initials.len() == need.len()
        && initials
            .bytes()
            .zip(need)
            .all(|(have, want)| *want == 0 || have == *want)
}

/// Large-lexicon index: line ranges plus line numbers sorted by pinyin key (without spaces) and by
/// Wubi code, most frequent first within a key.
/// One candidate of a full Wubi code, see [`MixedInput::wubi_ranked`].
struct WubiEntry {
    text: Arc<str>,
    score: u64,
    /// Frequency on the scale of the large lexicon; None when it has no pinyin entry.
    frequency: Option<u64>,
    user: bool,
}

/// A single Wubi character that is outside the common Unicode planes or outside GB 2312 with
/// very low/unknown pinyin frequency (e.g. `𥄧` on `hou`, `屷` on `men`, `㠭` on `aaaa`).
/// Demoted after normal Wubi entries and exact pinyin matches so rare characters never sit at
/// the front even when `common_only` is off.
fn is_rare_wubi_char(entry: &WubiEntry) -> bool {
    if entry.user {
        return false;
    }
    let mut chars = entry.text.chars();
    let Some(ch) = chars.next().filter(|_| chars.next().is_none()) else {
        return false;
    };
    !is_common_text(&entry.text)
        || (!is_gb2312_hanzi(ch)
            && entry.frequency.unwrap_or(0)
                < COMMON_FREQUENCY_FLOOR.saturating_mul(PINYIN_TABLE_SCALE))
}

/// Initials matches kept before the wildcard matches of a code with a single `z`.
const INITIALS_BEFORE_WILDCARD: usize = 2;
/// The large lexicon counts about three times as high as the Rime pinyin table.
const PINYIN_TABLE_SCALE: u64 = 3;
/// How much more common a large-lexicon word must be to rank before a GB 2312 character or a word
/// of the Wubi table under the same code.
const CHAR_HEAD_START: u64 = 10;
const TABLE_WORD_HEAD_START: u64 = 3;
/// Imported words without a known frequency rank as fairly common ones.
const IMPORTED_WORD_FREQUENCY: u64 = 1000;
/// Words up to this frequency (about 60% of the large lexicon) do not hold up the unique-four rule
/// when the first candidate scores [`SETTLED_RATIO`] times higher.
const RARE_WORD_FREQUENCY: u64 = 125;
const SETTLED_RATIO: u64 = 20;
/// Frequency that `tools/gen_bio_words.py --merge-curated` gives the curated science terms.
const CURATED_WORD_FREQUENCY: u64 = 25;
/// A pinyin word this many times rarer than the Wubi candidate does not stop the fifth letter.
const PINYIN_PREFIX_RATIO: u64 = 20;

struct FrequencyWords {
    text: String,
    lines: Vec<(u32, u32)>,
    by_pinyin: Vec<u32>,
    by_code: Vec<u32>,
    /// Precompiled initials order (when the file is the one shipped with this build).
    abbreviations: Option<Vec<u32>>,
}

struct FrequencyLine<'a> {
    text: &'a str,
    pinyin: &'a str,
    weight: u64,
    code: &'a str,
}

impl FrequencyWords {
    fn new(raw: String) -> Self {
        let precompiled = crate::table::decode_frost(FROST_INDEX, raw.as_bytes());
        let text = normalize_frequency_pinyin(raw);
        let index = precompiled.unwrap_or_else(|| crate::table::frost_index(&text, false));
        Self {
            text,
            lines: index.lines,
            by_pinyin: index.by_pinyin,
            by_code: index.by_code,
            abbreviations: index.abbreviations,
        }
    }

    fn line(&self, index: u32) -> FrequencyLine<'_> {
        let (start, end) = self.lines[index as usize];
        let (text, pinyin, weight, code) =
            crate::table::frost_fields(&self.text[start as usize..end as usize]);
        FrequencyLine {
            text,
            pinyin,
            weight,
            code,
        }
    }

    fn pinyin(&self, key: &str) -> impl Iterator<Item = FrequencyLine<'_>> {
        let from = self
            .by_pinyin
            .partition_point(|i| pinyin_key(self.line(*i).pinyin).lt(key.bytes()));
        self.by_pinyin[from..]
            .iter()
            .map(|i| self.line(*i))
            .take_while(move |line| pinyin_key(line.pinyin).eq(key.bytes()))
    }

    fn has_pinyin_prefix(&self, prefix: &str) -> bool {
        let from = self
            .by_pinyin
            .partition_point(|i| pinyin_key(self.line(*i).pinyin).lt(prefix.bytes()));
        self.by_pinyin.get(from).is_some_and(|i| {
            let key: Vec<u8> = pinyin_key(self.line(*i).pinyin).collect();
            key.starts_with(prefix.as_bytes())
        })
    }

    /// Highest frequency among words whose pinyin starts with `prefix`.
    fn pinyin_prefix_weight(&self, prefix: &str) -> Option<u64> {
        let from = self
            .by_pinyin
            .partition_point(|i| pinyin_key(self.line(*i).pinyin).lt(prefix.bytes()));
        self.by_pinyin[from..]
            .iter()
            .map(|i| self.line(*i))
            .take_while(|line| {
                pinyin_key(line.pinyin)
                    .take(prefix.len())
                    .eq(prefix.bytes())
            })
            .map(|line| line.weight)
            .max()
    }

    fn code(&self, code: &str) -> impl Iterator<Item = FrequencyLine<'_>> {
        let from = self.by_code.partition_point(|i| self.line(*i).code < code);
        self.by_code[from..]
            .iter()
            .map(|i| self.line(*i))
            .take_while(move |line| line.code == code)
    }
}

/// Appends every UTF-8 `*.txt` lexicon file (same 4-column TSV format as `YiIME-words.txt`) found
/// in `dirs` (sorted by file name within each directory) onto `base`. Returns the number of extra
/// files appended. Missing or unreadable directories/files are skipped silently.
pub fn append_extra_word_dirs(base: &mut String, dirs: &[&std::path::Path]) -> usize {
    let mut loaded = 0usize;
    let mut seen_dirs = std::collections::HashSet::new();
    for dir in dirs {
        let Ok(canonical) = std::fs::canonicalize(dir) else {
            continue;
        };
        if !seen_dirs.insert(canonical) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<std::path::PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|s| s.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
            })
            .collect();
        files.sort();
        for file in files {
            if let Ok(extra) = std::fs::read_to_string(&file) {
                let extra = extra.trim_start_matches('\u{feff}');
                if !extra.is_empty() {
                    if !base.is_empty() && !base.ends_with('\n') {
                        base.push('\n');
                    }
                    base.push_str(extra);
                    if !base.ends_with('\n') {
                        base.push('\n');
                    }
                    loaded += 1;
                }
            }
        }
    }
    loaded
}

/// Pinyin key: the syllables without spaces.
fn pinyin_key(pinyin: &str) -> std::iter::Filter<std::str::Bytes<'_>, fn(&u8) -> bool> {
    pinyin.bytes().filter(|b| *b != b' ')
}

/// Remaining Wubi keys after `typed`, using a `wubi_hint` value (`tfqb` or `r/rqyy`).
fn remaining_wubi_keys<'a>(typed: &str, hint: &'a str) -> Option<&'a str> {
    let full = hint.rsplit('/').next().unwrap_or(hint);
    if !typed.is_empty() && full.starts_with(typed) && full.len() > typed.len() {
        Some(&full[typed.len()..])
    } else {
        None
    }
}

impl MixedInput {
    /// Rime Wubi and pinyin dictionaries, one `word<TAB>code<TAB>frequency` per line.
    pub fn from_rime(wubi: &str, pinyin: &str) -> Self {
        Self::from_tables(
            &parse_dictionary(wubi, false),
            &parse_dictionary(pinyin, true),
        )
    }

    fn from_tables(wubi: &RawTable, pinyin: &RawTable) -> Self {
        Self::with_table(Table::from_owned(encode(wubi, pinyin)))
    }

    fn with_table(table: Table) -> Self {
        Self {
            table,
            user: RwLock::default(),
            frequency: None,
            abbreviations: OnceLock::new(),
            char_frequencies: OnceLock::new(),
            syllable_table: OnceLock::new(),
        }
    }

    /// Dictionaries compiled into the binary: Wubi 86, pinyin and supplementary words. The large
    /// lexicon and user words are loaded at runtime.
    #[cfg(feature = "bundled")]
    ///
    /// Nothing is parsed here: `build.rs` precompiled them into an index that is used in place.
    pub fn bundled() -> Self {
        Self::with_table(Table::from_static(BUNDLED_INDEX))
    }

    fn abbreviation_index(&self) -> &Abbreviations {
        self.abbreviations.get_or_init(|| {
            let frost = self
                .frequency
                .as_ref()
                .map(|words| {
                    words.abbreviations.clone().unwrap_or_else(|| {
                        crate::table::frost_abbreviations(&words.text, &words.lines)
                    })
                })
                .unwrap_or_default();
            Abbreviations { frost }
        })
    }

    /// Builds the initials index and syllable table ahead of time (from a background thread, so the
    /// first keystroke does not stall).
    pub fn warm_up(&self) {
        let _ = self.abbreviation_index();
        let _ = self.syllables();
        let _ = self.char_frequency('的');
    }

    fn syllables(&self) -> &spell::SyllableTable {
        self.syllable_table.get_or_init(|| {
            spell::SyllableTable::new(
                self.table
                    .all(Side::Pinyin)
                    .flat_map(|entry| entry.syllables.split(' ')),
            )
        })
    }

    /// Words for a pinyin key from the Rime dictionary and the large lexicon, sorted by frequency.
    fn homophones(&self, key: &str) -> Vec<(Arc<str>, u64, Box<str>)> {
        let mut homophones: Vec<(Arc<str>, u64, Box<str>)> = self
            .table
            .get(Side::Pinyin, key)
            .map(|entry| {
                (
                    Arc::from(entry.text),
                    entry.weight,
                    Box::from(entry.syllables),
                )
            })
            .collect();
        if let Some(words) = &self.frequency {
            homophones.extend(
                words
                    .pinyin(key)
                    .map(|line| (Arc::from(line.text), line.weight, Box::from(line.pinyin))),
            );
        }
        homophones.sort_by_key(|item| std::cmp::Reverse(item.1));
        homophones
    }

    /// Like [`Self::homophones`], keeping only words whose syllable boundaries include every
    /// explicit `'` in this span, and optionally only common text.
    fn homophones_for_span(
        &self,
        key: &str,
        _code: &str,
        start: usize,
        end: usize,
        forced: &[usize],
        common_only: bool,
    ) -> Vec<(Arc<str>, u64, Box<str>)> {
        self.homophones(key)
            .into_iter()
            .filter(|(text, _, syllables)| {
                if common_only && !is_common_text(text) {
                    return false;
                }
                let inside: Vec<usize> = forced
                    .iter()
                    .copied()
                    .filter(|offset| *offset > start && *offset < end)
                    .map(|offset| offset - start)
                    .collect();
                if inside.is_empty() {
                    return true;
                }
                let own = boundaries(syllables, ' ');
                inside.iter().all(|offset| own.contains(offset))
            })
            .collect()
    }

    /// Words for pinyin initials (at least two), with exactly that many syllables, sorted by
    /// frequency.
    fn abbreviation(&self, code: &str, limit: usize, min_weight: u64) -> Vec<Arc<str>> {
        if code.len() < 2 || code.len() > 12 || !code.bytes().all(|b| b.is_ascii_lowercase()) {
            return Vec::new();
        }
        let index = self.abbreviation_index();
        let mut found: Vec<(Arc<str>, u64)> = Vec::new();
        let table = &self.table;
        let count = table.abbreviation_count();
        for (key, need) in abbreviation_parses(code) {
            let start = partition(count, |i| {
                folded_initials(table.abbreviation(i).syllables).lt(key.bytes())
            });
            for i in start..count {
                let entry = table.abbreviation(i);
                if !folded_initials(entry.syllables).eq(key.bytes()) {
                    break;
                }
                if initials_match(&syllable_initials(entry.syllables), &need) {
                    found.push((Arc::from(entry.text), entry.weight));
                }
            }
            if let Some(words) = &self.frequency {
                let start = index
                    .frost
                    .partition_point(|i| folded_initials(words.line(*i).pinyin).lt(key.bytes()));
                for i in &index.frost[start..] {
                    let line = words.line(*i);
                    if !folded_initials(line.pinyin).eq(key.bytes()) {
                        break;
                    }
                    if initials_match(&syllable_initials(line.pinyin), &need) {
                        found.push((Arc::from(line.text), line.weight));
                    }
                }
            }
        }
        found.retain(|(_, weight)| *weight >= min_weight);
        found.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let mut seen = HashSet::new();
        found
            .into_iter()
            .filter(|(text, _)| seen.insert(text.clone()))
            .take(limit)
            .map(|(text, _)| text)
            .collect()
    }

    /// Merges supplementary Wubi words (skipping words already under the same code), then re-sorts
    /// by frequency; the original dictionary has higher frequencies and stays first.
    pub fn with_extra_wubi(mut self, extra: &str) -> Self {
        let mut wubi = self.table.decode(Side::Wubi);
        merge_extra(&mut wubi, parse_dictionary(extra, false));
        let pinyin = self.table.decode(Side::Pinyin);
        let table = Table::from_owned(encode(&wubi, &pinyin));
        {
            let store = self.user.get_mut().unwrap_or_else(PoisonError::into_inner);
            store.derived_wubi = rebuild_derived_wubi(&table, &store.explicit);
        }
        Self {
            table,
            user: self.user,
            frequency: self.frequency,
            abbreviations: OnceLock::new(),
            char_frequencies: OnceLock::new(),
            syllable_table: OnceLock::new(),
        }
    }

    /// Candidates under one full Wubi code: explicit user words first, then built-in dictionary by
    /// frequency, then Wubi codes auto-derived from imported pinyin user words.
    fn wubi_slot(&self, code: &str) -> Vec<(Arc<str>, u64)> {
        let store = self.user_words();
        self.wubi_slot_in(&store, code)
    }

    fn wubi_slot_in(&self, store: &UserStore, code: &str) -> Vec<(Arc<str>, u64)> {
        let explicit = store.explicit.get(code);
        let mut slot: Vec<(Arc<str>, u64)> = explicit
            .into_iter()
            .flatten()
            .filter(|word| !word.imported)
            .map(|word| (word.text.clone(), u64::MAX))
            .collect();
        slot.extend(
            self.table
                .get(Side::Wubi, code)
                .filter(|entry| {
                    explicit.is_none_or(|words| {
                        !words
                            .iter()
                            .any(|word| !word.imported && &*word.text == entry.text)
                    })
                })
                .map(|entry| (Arc::from(entry.text), entry.weight)),
        );
        if let Some(words) = explicit {
            if !self.is_pinyin_code(code) {
                for word in words.iter().filter(|w| w.imported) {
                    if !slot.iter().any(|(existing, _)| existing == &word.text) {
                        slot.push((word.text.clone(), 1));
                    }
                }
            }
        }
        if let Some(derived) = store.derived_wubi.get(code) {
            for text in derived {
                if !slot.iter().any(|(existing, _)| existing == text) {
                    slot.push((text.clone(), 1));
                }
            }
        }
        slot
    }

    /// Wubi entries of every code that starts with `prefix` and passes `keep`, in code order.
    fn wubi_with_prefix(&self, prefix: &str, keep: impl Fn(&str) -> bool) -> Vec<(Arc<str>, u64)> {
        let mut codes: BTreeSet<&str> = BTreeSet::new();
        let table = &self.table;
        for i in table.lower_bound(Side::Wubi, prefix)..table.key_count(Side::Wubi) {
            let key = table.key(Side::Wubi, i);
            if !key.starts_with(prefix) {
                break;
            }
            if keep(key) {
                codes.insert(key);
            }
        }
        let store = self.user_words();
        for key in store
            .explicit
            .range::<str, _>((
                std::ops::Bound::Included(prefix),
                std::ops::Bound::Unbounded,
            ))
            .map(|(key, _)| key.as_str())
            .take_while(|key| key.starts_with(prefix))
        {
            if keep(key) {
                codes.insert(key);
            }
        }
        for key in store
            .derived_wubi
            .range::<str, _>((
                std::ops::Bound::Included(prefix),
                std::ops::Bound::Unbounded,
            ))
            .map(|(key, _)| key.as_str())
            .take_while(|key| key.starts_with(prefix))
        {
            if keep(key) {
                codes.insert(key);
            }
        }
        codes
            .into_iter()
            .flat_map(|code| self.wubi_slot_in(&store, code))
            .collect()
    }

    /// Attaches the large lexicon (from rime-frost, `word<TAB>pinyin<TAB>frequency<TAB>Wubi code`
    /// per line). The text is kept as one block with two line-number indexes (about 10 MB + 2.4 MB)
    /// instead of expanded tables, to save memory and start fast. Pinyin words are ranked together
    /// with the Rime homophones by frequency; Wubi words go after the original words.
    pub fn with_frequency_words(mut self, contents: String) -> Self {
        self.frequency = Some(FrequencyWords::new(contents));
        self
    }

    /// Wildcard `z` matches any letter; only Wubi codes of the same length, sorted by frequency.
    /// Uses a bounded top-K heap directly over the flat table to avoid allocating across all keys
    /// (crucial for `zzzz`, which matches every 4-letter Wubi code).
    fn wildcard(&self, code: &str, limit: usize) -> Vec<Arc<str>> {
        if limit == 0 {
            return Vec::new();
        }
        #[derive(Eq, PartialEq)]
        struct TopEntry<'a> {
            weight: u64,
            text: &'a str,
        }
        impl Ord for TopEntry<'_> {
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                // Max-heap pops the worst item (smallest weight, or lexicographically largest text).
                other
                    .weight
                    .cmp(&self.weight)
                    .then_with(|| self.text.cmp(other.text))
            }
        }
        impl PartialOrd for TopEntry<'_> {
            fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }
        let prefix: String = code.chars().take_while(|ch| *ch != 'z').collect();
        let code_bytes = code.as_bytes();
        let matches_code = |key: &str| {
            key.len() == code_bytes.len()
                && key
                    .bytes()
                    .zip(code_bytes.iter().copied())
                    .all(|(have, want)| want == b'z' || have == want)
        };
        fn push_top<'a>(
            heap: &mut BinaryHeap<TopEntry<'a>>,
            limit: usize,
            weight: u64,
            text: &'a str,
        ) {
            if heap.len() >= limit {
                if let Some(worst) = heap.peek() {
                    if weight < worst.weight || (weight == worst.weight && text >= worst.text) {
                        return;
                    }
                }
            }
            heap.push(TopEntry { weight, text });
            if heap.len() > limit {
                heap.pop();
            }
        }
        let mut heap: BinaryHeap<TopEntry<'_>> = BinaryHeap::with_capacity(limit + 1);
        let store = self.user_words();
        let has_explicit = !store.explicit.is_empty();
        let table = &self.table;
        for i in table.lower_bound(Side::Wubi, &prefix)..table.key_count(Side::Wubi) {
            let key = table.key(Side::Wubi, i);
            if !key.starts_with(&prefix) {
                break;
            }
            if !matches_code(key) {
                continue;
            }
            let explicit = has_explicit.then(|| store.explicit.get(key)).flatten();
            for entry in table.get(Side::Wubi, key) {
                if explicit.is_some_and(|words| {
                    words
                        .iter()
                        .any(|w| !w.imported && w.text.as_ref() == entry.text)
                }) {
                    continue;
                }
                push_top(&mut heap, limit, entry.weight, entry.text);
            }
        }
        if has_explicit {
            for (key, words) in store
                .explicit
                .range::<str, _>((
                    std::ops::Bound::Included(prefix.as_str()),
                    std::ops::Bound::Unbounded,
                ))
                .take_while(|(key, _)| key.starts_with(&prefix))
            {
                if !matches_code(key) {
                    continue;
                }
                for word in words {
                    let weight = if word.imported { 1 } else { u64::MAX };
                    push_top(&mut heap, limit, weight, word.text.as_ref());
                }
            }
        }
        if !store.derived_wubi.is_empty() {
            for (key, words) in store
                .derived_wubi
                .range::<str, _>((
                    std::ops::Bound::Included(prefix.as_str()),
                    std::ops::Bound::Unbounded,
                ))
                .take_while(|(key, _)| key.starts_with(&prefix))
            {
                if !matches_code(key) {
                    continue;
                }
                for text in words {
                    push_top(&mut heap, limit, 1, text.as_ref());
                }
            }
        }
        let mut found: Vec<TopEntry<'_>> = heap.into_vec();
        found.sort_by(|a, b| b.weight.cmp(&a.weight).then_with(|| a.text.cmp(b.text)));
        found.into_iter().map(|e| Arc::from(e.text)).collect()
    }

    /// Merges user words (`word code` per line, whitespace-separated). A `#` after whitespace
    /// starts a comment. Hand-written words rank first under their code. `# imported` words, and
    /// lines whose syllable columns spell the code (`拟好 nihao ni hao`), follow exact built-in
    /// matches. The file is not rewritten.
    pub fn with_user_words(mut self, contents: &str) -> Self {
        let store = self.user.get_mut().unwrap_or_else(PoisonError::into_inner);
        parse_user_words(&mut store.explicit, contents);
        store.derived_wubi = rebuild_derived_wubi(&self.table, &store.explicit);
        self
    }

    /// Replaces all user words with `contents` (same format as [`Self::with_user_words`]), in
    /// place: a running service picks up an import or an edited user_words.txt without
    /// restarting, and every holder of this dictionary sees the new words.
    pub fn set_user_words(&self, contents: &str) {
        let mut explicit = UserWords::new();
        parse_user_words(&mut explicit, contents);
        let derived_wubi = rebuild_derived_wubi(&self.table, &explicit);
        *self.user.write().unwrap_or_else(PoisonError::into_inner) = UserStore {
            explicit,
            derived_wubi,
        };
    }

    fn user_words(&self) -> RwLockReadGuard<'_, UserStore> {
        self.user.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `code` is a run of whole pinyin syllables (`nihao`, `shiyou`), so user words under
    /// it count as pinyin candidates; other codes are Wubi.
    fn is_pinyin_code(&self, code: &str) -> bool {
        self.syllables().spells(code)
    }

    /// Whether `syllable` is a single valid pinyin syllable (used by `Ctrl+Backspace` syllable pop).
    pub fn is_pinyin_syllable(&self, syllable: &str) -> bool {
        self.syllables().is_syllable(syllable)
    }

    /// Number of distinct candidates for a full Wubi code, including the large lexicon.
    pub fn wubi_count(&self, code: &str) -> usize {
        let slot = self.wubi_slot(code);
        let mut texts: HashSet<&str> = slot.iter().map(|(text, _)| &**text).collect();
        if let Some(words) = &self.frequency {
            texts.extend(words.code(code).map(|line| line.text));
        }
        texts.len()
    }

    /// Candidates of one full Wubi code in display order, with the scores behind that order.
    ///
    /// Codes shorter than four letters keep the table order: those are the standard short codes.
    /// Without the large lexicon there is no common frequency scale, so the table order stays too.
    /// Otherwise built-in entries and large-lexicon words are merged by frequency. Entries of the
    /// original Wubi table (and characters even more) keep a head start, so a large-lexicon word
    /// only overtakes one when it is clearly more common.
    fn wubi_ranked(&self, code: &str) -> Vec<WubiEntry> {
        let store = self.user_words();
        let slot = self.wubi_slot_in(&store, code);
        let explicit = store.explicit.get(code);
        let derived = store.derived_wubi.get(code);
        let is_user = |text: &Arc<str>| {
            explicit.is_some_and(|words| words.iter().any(|word| word.text == *text))
                || derived.is_some_and(|words| words.iter().any(|word| word == text))
        };
        let lines: Vec<FrequencyLine<'_>> = self
            .frequency
            .as_ref()
            .map(|words| words.code(code).collect())
            .unwrap_or_default();
        let mut entries: Vec<WubiEntry> = Vec::with_capacity(slot.len() + lines.len());
        for (text, weight) in slot {
            let mut chars = text.chars();
            let single = chars.next().filter(|_| chars.next().is_none());
            let frequency = match single {
                Some(ch) => self.char_frequency(ch),
                None => lines
                    .iter()
                    .filter(|line| *line.text == *text)
                    .map(|line| line.weight)
                    .max(),
            };
            let user = is_user(&text);
            let score = if weight == u64::MAX {
                u64::MAX
            } else if single.is_some_and(is_gb2312_hanzi) {
                // A standard character of unknown frequency keeps its place before the words.
                frequency.map_or(u64::MAX - 1, |frequency| {
                    frequency.saturating_mul(CHAR_HEAD_START)
                })
            } else if user {
                frequency.unwrap_or(0).max(IMPORTED_WORD_FREQUENCY)
            } else if single.is_some() {
                frequency.unwrap_or(0)
            } else {
                frequency.unwrap_or(0).saturating_mul(TABLE_WORD_HEAD_START)
            };
            entries.push(WubiEntry {
                text,
                score,
                frequency,
                user,
            });
        }
        for line in &lines {
            if !entries.iter().any(|entry| *entry.text == *line.text) {
                entries.push(WubiEntry {
                    text: Arc::from(line.text),
                    score: line.weight,
                    frequency: Some(line.weight),
                    user: false,
                });
            }
        }
        if code.len() == 4 && self.frequency.is_some() {
            // Stable: rare single characters follow normal entries; equal scores keep table order.
            entries.sort_by_key(|entry| (is_rare_wubi_char(entry), std::cmp::Reverse(entry.score)));
        } else {
            // Keep the standard short-code table order, but move rare single characters to the end.
            entries.sort_by_key(is_rare_wubi_char);
        }
        entries
    }

    /// Frequency of a single character on the scale of the large lexicon.
    fn char_frequency(&self, ch: char) -> Option<u64> {
        self.char_frequencies
            .get_or_init(|| {
                let mut map: HashMap<char, u64> = HashMap::new();
                for entry in self.table.all(Side::Pinyin) {
                    let mut chars = entry.text.chars();
                    if let (Some(ch), None) = (chars.next(), chars.next()) {
                        let slot = map.entry(ch).or_default();
                        *slot = (*slot).max(entry.weight.saturating_mul(PINYIN_TABLE_SCALE));
                    }
                }
                map
            })
            .get(&ch)
            .copied()
    }

    /// Unique-four-letter rule: whether `code` has one candidate worth waiting for.
    ///
    /// Besides a truly unique code, this ignores leftovers of the large lexicon when the first
    /// candidate is far more common: rare words that full pinyin still finds, and characters that
    /// are hidden or only a Traditional form. User words, GB 2312 characters, the curated
    /// science terms and words without pinyin always keep the list open.
    pub fn wubi_settled(&self, code: &str) -> bool {
        let entries = self.wubi_ranked(code);
        let Some((first, others)) = entries.split_first() else {
            return false;
        };
        others.iter().all(|other| {
            if other.user {
                return false;
            }
            let mut chars = other.text.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                return !is_gb2312_hanzi(ch)
                    && (!is_common_text(&other.text)
                        || crate::text::has_traditional_only_char(&other.text));
            }
            other.frequency.is_some_and(|frequency| {
                frequency <= RARE_WORD_FREQUENCY
                    && frequency != CURATED_WORD_FREQUENCY
                    && first.score >= frequency.max(1).saturating_mul(SETTLED_RATIO)
            })
        })
    }

    /// Fifth-letter rule for a code that is also a Wubi code: whether `next` (the code plus the
    /// fifth letter) is more likely the start of a pinyin word than a new Wubi code.
    ///
    /// [`Self::pinyin_continues`] also accepts any split into syllables (`sa`+`a`+`a`+`w`), which
    /// kept words such as 模式 (`saaa`) from ever being committed. Here only a real dictionary
    /// word counts, and only when it is not far rarer than the Wubi candidate.
    pub fn pinyin_outweighs_wubi(&self, code: &str, next: &str) -> bool {
        if self
            .user_words()
            .explicit
            .range::<str, _>((std::ops::Bound::Included(next), std::ops::Bound::Unbounded))
            .next()
            .is_some_and(|(key, _)| key.starts_with(next))
        {
            return true;
        }
        let spelling = &*pinyin_spelling(next);
        let mut pinyin: Option<u64> = None;
        for i in self.table.lower_bound(Side::Pinyin, spelling)..self.table.key_count(Side::Pinyin)
        {
            let key = self.table.key(Side::Pinyin, i);
            if !key.starts_with(spelling) {
                break;
            }
            for entry in self.table.entries_at(Side::Pinyin, i) {
                pinyin = pinyin.max(Some(entry.weight.saturating_mul(PINYIN_TABLE_SCALE)));
            }
        }
        if let Some(words) = &self.frequency {
            pinyin = pinyin.max(words.pinyin_prefix_weight(spelling));
        }
        let Some(pinyin) = pinyin else {
            return false;
        };
        let wubi = self
            .wubi_ranked(code)
            .first()
            .map_or(0, |entry| entry.frequency.unwrap_or(0));
        pinyin.saturating_mul(PINYIN_PREFIX_RATIO) >= wubi
    }

    /// Whether some pinyin starts with `code`, i.e. typing on may still give pinyin.
    pub fn pinyin_continues(&self, code: &str) -> bool {
        let code = &*pinyin_spelling(code);
        let next = self.table.lower_bound(Side::Pinyin, code);
        if next < self.table.key_count(Side::Pinyin)
            && self.table.key(Side::Pinyin, next).starts_with(code)
        {
            return true;
        }
        if self
            .frequency
            .as_ref()
            .is_some_and(|words| words.has_pinyin_prefix(code))
        {
            return true;
        }
        // Multi-syllable input (`taqu`, `taqub`) is not a single dictionary prefix, but typing on
        // can still be pinyin. Short codes are left to the single-key prefix checks above so a
        // three-letter Wubi code such as `aaz` is not treated as `a`+`a` plus a stray initial.
        if code.len() < 4 || !code.bytes().all(|b| b.is_ascii_lowercase()) {
            return false;
        }
        (0..=code.len()).rev().any(|end| {
            !self.segmentations(&code[..end], &[]).is_empty()
                && (end == code.len() || self.syllables().is_prefix(&code[end..]))
        })
    }

    /// Whether swapping two adjacent letters could still give pinyin (typo correction).
    pub fn pinyin_continues_after_swap(&self, code: &str) -> bool {
        let bytes = code.as_bytes();
        (0..bytes.len().saturating_sub(1)).any(|i| {
            bytes[i] != bytes[i + 1] && {
                let mut swapped = bytes.to_vec();
                swapped.swap(i, i + 1);
                String::from_utf8(swapped).is_ok_and(|text| self.pinyin_continues(&text))
            }
        })
    }

    /// Standard Wubi-86 4-letter code for a multi-character word, derived from per-character full
    /// codes (2 chars: 2+2; 3 chars: 1+1+2; 4+ chars: 1+1+1+last1).
    pub fn wubi_code(&self, text: &str) -> Option<String> {
        derive_wubi_code(&self.table, text)
    }

    /// Wubi code hint for a character or word: the full code (`toln`), or `shortest/full` when a
    /// short code exists (`r/rqyy`). None if not in the dictionary.
    pub fn wubi_hint(&self, text: &str) -> Option<String> {
        let chars: Vec<char> = text.chars().collect();
        if let [single] = chars[..] {
            let (short, full) = self.table.codes_of(single)?;
            return Some(if short == full {
                full.to_string()
            } else {
                format!("{short}/{full}")
            });
        }
        let code = derive_wubi_code(&self.table, text)?;
        let known = self
            .wubi_slot(&code)
            .iter()
            .any(|(word, _)| &**word == text)
            || self
                .frequency
                .as_ref()
                .is_some_and(|words| words.code(&code).any(|line| line.text == text));
        known.then_some(code)
    }

    /// Hint drawn after a candidate. Wubi matches show the remaining keys to type; pinyin and
    /// other sources show the full Wubi code (`(toln)` or `(r/rqyy)`), wildcard a short form,
    /// corrections a 纠错 label.
    pub fn candidate_hint(&self, typed: &str, candidate: &Candidate) -> String {
        if candidate.source == Source::Wubi {
            return self
                .wubi_hint(&candidate.text)
                .and_then(|hint| remaining_wubi_keys(typed, &hint).map(str::to_owned))
                .unwrap_or_default();
        }
        let Some(hint) = self.wubi_hint(&candidate.text) else {
            return if candidate.source == Source::Corrected {
                "(纠错)".to_owned()
            } else {
                String::new()
            };
        };
        let hint = if candidate.source == Source::Wildcard {
            hint.rsplit('/').next().unwrap_or(&hint).to_owned()
        } else {
            hint
        };
        if candidate.source == Source::Corrected {
            format!("(纠错 {hint})")
        } else {
            format!("({hint})")
        }
    }

    /// Full Wubi codes first, then pinyin, then Wubi-prefix candidates.
    pub fn candidates(&self, raw: &str, limit: usize) -> Vec<Candidate> {
        self.candidates_with_page(raw, limit, 9)
    }

    /// Like [`Self::candidates`] with `page_size` candidates per page; short codes get at most two
    /// pages of initials matches (at least 4).
    pub fn candidates_with_page(
        &self,
        raw: &str,
        limit: usize,
        page_size: usize,
    ) -> Vec<Candidate> {
        self.candidates_with_options(raw, limit, page_size, false, false)
    }

    /// Like [`Self::candidates_with_page`]; `fuzzy` enables fuzzy pinyin (z/zh, n/l, an/ang…).
    /// `pinyin_first` ranks exact pinyin before full Wubi codes.
    ///
    /// Order: full Wubi code → exact pinyin → fuzzy pinyin → typo correction → initials → mixed
    /// full/initials → whole sentence → leading syllables → wildcard → Wubi prefix. Typo
    /// correction, mixed input, whole sentence and leading syllables run only when the code is
    /// neither a Wubi code nor a pinyin word, so codes that type directly are unaffected.
    pub fn candidates_with_options(
        &self,
        raw: &str,
        limit: usize,
        page_size: usize,
        fuzzy: bool,
        pinyin_first: bool,
    ) -> Vec<Candidate> {
        self.candidates_filtered(raw, limit, page_size, fuzzy, pinyin_first, false, false)
    }

    /// Like [`Self::candidates_with_options`]; `common_only` leaves out rare characters (see
    /// [`is_common_text`]) and initials or single-character pinyin matches below
    /// [`COMMON_FREQUENCY_FLOOR`]. `prefer_gb2312` (for Simplified output) ranks single pinyin
    /// characters outside GB 2312 after the others, keeping their relative order: `shuo` gives
    /// 说 before 說. They are demoted, not removed.
    #[allow(clippy::too_many_arguments)]
    pub fn candidates_filtered(
        &self,
        raw: &str,
        limit: usize,
        page_size: usize,
        fuzzy: bool,
        pinyin_first: bool,
        common_only: bool,
        prefer_gb2312: bool,
    ) -> Vec<Candidate> {
        let normalized_raw = normalize_raw_pinyin(raw);
        let code = raw.to_ascii_lowercase().replace([' ', '\''], "");
        if code.is_empty() {
            return Vec::new();
        }
        // Pinyin lookups read lve/nve per syllable as lue/nue; Wubi lookups keep the code as typed.
        let spelling = normalized_raw.replace('\'', "");
        let py = spelling.as_str();
        // A `'` separator only exists in pinyin, so such a code never matches Wubi.
        let pinyin_only = raw.contains('\'');
        let mut homophones = self.homophones(py);
        if common_only {
            homophones.retain(|(text, weight, _)| {
                is_common_text(text)
                    && (*weight >= COMMON_FREQUENCY_FLOOR || text.chars().nth(1).is_some())
            });
        }
        if prefer_gb2312 {
            // Stable: everything else keeps its order.
            homophones.sort_by_key(|(text, _, _)| is_non_gb2312_char(text));
        }
        let wanted = if raw.contains('\'') {
            boundaries(&normalized_raw, '\'')
        } else {
            Vec::new()
        };
        // Manually added user words come first under their exact code in every order;
        // batch-imported words (`# imported`) follow exact built-in matches so importing a cell
        // dictionary does not displace common words like 你好.
        let mut user: Vec<Arc<str>> = Vec::new();
        let mut imported_user: Vec<Arc<str>> = Vec::new();
        if let Some(words) = self.user_words().explicit.get(&code) {
            for word in words {
                if !wanted.is_empty() && !user_word_matches_separators(word, &wanted) {
                    continue;
                }
                if word.imported {
                    imported_user.push(word.text.clone());
                } else {
                    user.push(word.text.clone());
                }
            }
        }
        let user_source = if self.is_pinyin_code(py) {
            Source::Pinyin
        } else {
            Source::Wubi
        };
        let user_set: HashSet<Arc<str>> = user.iter().cloned().collect();
        if raw.contains('\'') {
            let mut seen = HashSet::new();
            let mut separated = user
                .iter()
                .cloned()
                .chain(
                    homophones
                        .iter()
                        .filter(|(_, _, syllables)| {
                            let own = boundaries(syllables, ' ');
                            wanted.iter().all(|offset| own.contains(offset))
                        })
                        .map(|(text, _, _)| text.clone()),
                )
                .chain(imported_user.iter().cloned())
                .filter(|text| (!common_only || is_common_text(text)) && seen.insert(text.clone()))
                .map(|text| Candidate {
                    user: user_set.contains(text.as_ref()),
                    text: text.to_string(),
                    source: Source::Pinyin,
                    complete: true,
                    rest: String::new(),
                })
                .take(limit)
                .collect::<Vec<_>>();
            homophones.retain(|(_, _, syllables)| {
                let own = boundaries(syllables, ' ');
                wanted.iter().all(|offset| own.contains(offset))
            });
            if !separated.is_empty() {
                if fuzzy && separated.len() < limit {
                    for text in self.fuzzy(py, &wanted, limit) {
                        if common_only && !is_common_text(&text) {
                            continue;
                        }
                        if separated.len() >= limit {
                            break;
                        }
                        if seen.insert(text.clone()) {
                            separated.push(Candidate {
                                user: user_set.contains(text.as_ref()),
                                text: text.to_string(),
                                source: Source::Pinyin,
                                complete: true,
                                rest: String::new(),
                            });
                        }
                    }
                }
                return separated;
            }
        }
        let mut wubi: Vec<Arc<str>> = Vec::new();
        let mut rare_wubi: Vec<Arc<str>> = Vec::new();
        if !pinyin_only {
            for entry in self.wubi_ranked(&code) {
                let demote = is_rare_wubi_char(&entry)
                    || (prefer_gb2312 && !entry.user && is_non_gb2312_char(&entry.text));
                if demote {
                    rare_wubi.push(entry.text);
                } else {
                    wubi.push(entry.text);
                }
            }
        }
        let exact = !user.is_empty()
            || !imported_user.is_empty()
            || !wubi.is_empty()
            || !rare_wubi.is_empty()
            || !homophones.is_empty();
        // Only when the code is neither a Wubi code nor a pinyin word.
        let multi_syllable = !wanted.is_empty()
            || self
                .segmentations(py, &wanted)
                .iter()
                .any(|ends| ends.len() >= 2);
        let spelled = !exact
            && (code.len() >= 4 || (multi_syllable && code.len() >= 2))
            && code.bytes().all(|b| b.is_ascii_lowercase());
        let (sentence, partial) = if spelled {
            self.segment_fallback(py, &wanted, page_size.max(1) * 2, common_only)
        } else {
            (None, Vec::new())
        };
        let mut rests: HashMap<Arc<str>, String> = HashMap::new();
        for (text, rest) in &partial {
            rests.entry(text.clone()).or_insert_with(|| rest.clone());
        }
        let partial: Vec<Arc<str>> = partial.into_iter().map(|(text, _)| text).collect();
        let mut result = Vec::new();
        let mut seen = HashSet::new();
        let mut push = |texts: Vec<Arc<str>>, source, complete| {
            for text in texts {
                if common_only && !is_common_text(&text) {
                    continue;
                }
                if result.len() < limit && seen.insert(text.clone()) {
                    result.push(Candidate {
                        user: user_set.contains(text.as_ref()),
                        text: text.to_string(),
                        source,
                        complete,
                        rest: if source == Source::Partial {
                            rests.get(&text).cloned().unwrap_or_default()
                        } else {
                            String::new()
                        },
                    });
                }
            }
        };
        let pinyin: Vec<_> = homophones.into_iter().map(|(text, _, _)| text).collect();
        push(user, user_source, true);
        if pinyin_first {
            if !imported_user.is_empty() && user_source == Source::Pinyin {
                let head = pinyin.len().min(3);
                push(pinyin[..head].to_vec(), Source::Pinyin, true);
                push(imported_user, Source::Pinyin, true);
                push(pinyin[head..].to_vec(), Source::Pinyin, true);
                push(wubi, Source::Wubi, true);
                push(rare_wubi, Source::Wubi, true);
            } else {
                push(pinyin, Source::Pinyin, true);
                push(wubi, Source::Wubi, true);
                push(rare_wubi, Source::Wubi, true);
                push(imported_user, user_source, true);
            }
        } else if !imported_user.is_empty() && user_source == Source::Pinyin {
            push(wubi, Source::Wubi, true);
            let head = pinyin.len().min(3);
            push(pinyin[..head].to_vec(), Source::Pinyin, true);
            push(imported_user, Source::Pinyin, true);
            push(pinyin[head..].to_vec(), Source::Pinyin, true);
            push(rare_wubi, Source::Wubi, true);
        } else {
            push(wubi, Source::Wubi, true);
            push(pinyin, Source::Pinyin, true);
            push(rare_wubi, Source::Wubi, true);
            push(imported_user, user_source, true);
        }
        if fuzzy {
            push(self.fuzzy(py, &wanted, limit), Source::Pinyin, true);
        }
        // Typo correction first (`zhonggou` → 中国).
        if spelled {
            push(
                self.corrections(py, &wanted, limit),
                Source::Corrected,
                true,
            );
        }
        // Initials go after full pinyin and before wildcard and Wubi prefix. Short codes (< 4
        // letters) get at most two pages (at least 4), then Wubi-prefix candidates.
        let abbreviation_limit = if code.len() < 4 {
            limit.min((page_size * 2).max(4))
        } else {
            limit
        };
        // `z` as the wildcard key. Two-letter codes and codes starting with `z` stay initials
        // first (`gz` → 工作, `zgr` → 中国人). Otherwise two or more `z` (`gzzz`) can only mean
        // the wildcard, and with a single `z` the best initials match stays first (`gzry` →
        // 工作人员) with the wildcard matches following on the same page.
        let wildcards = code.bytes().filter(|b| *b == b'z').count();
        let wildcard_code = !pinyin_only
            && (3..=4).contains(&code.len())
            && wildcards > 0
            && !code.starts_with('z');
        let wildcard_only = wildcard_code && wildcards >= 2;
        if wildcard_only {
            push(self.wildcard(&code, limit), Source::Wildcard, true);
        }
        if wanted.is_empty() {
            let mut initials = self.abbreviation(
                &code,
                abbreviation_limit,
                if common_only {
                    COMMON_FREQUENCY_FLOOR
                } else {
                    0
                },
            );
            if wildcard_code && !wildcard_only {
                let rest = initials.split_off(initials.len().min(INITIALS_BEFORE_WILDCARD));
                push(initials, Source::Abbreviation, true);
                push(self.wildcard(&code, page_size), Source::Wildcard, true);
                initials = rest;
            }
            push(initials, Source::Abbreviation, true);
        }
        if spelled && wanted.is_empty() {
            push(
                self.mixed_abbreviation(
                    py,
                    limit,
                    if common_only {
                        COMMON_FREQUENCY_FLOOR
                    } else {
                        0
                    },
                ),
                Source::Abbreviation,
                true,
            );
        }
        push(sentence.into_iter().collect(), Source::Pinyin, true);
        push(partial, Source::Partial, true);
        if !pinyin_only && code.contains('z') && code.len() <= 4 {
            push(self.wildcard(&code, limit), Source::Wildcard, true);
        }
        if !pinyin_only && code.len() < 4 && !self.table.contains_key(Side::Pinyin, py) {
            let mut prefixes = self.wubi_with_prefix(&code, |key| key != code);
            prefixes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            push(
                prefixes.into_iter().map(|(text, _)| text).collect(),
                Source::Wubi,
                false,
            );
        }
        result
    }
}

/// Separator positions in the code with separators removed: `xi'an` → `[2]`.
pub(super) fn boundaries(code: &str, separator: char) -> Vec<usize> {
    let mut letters = 0;
    let mut result = Vec::new();
    for ch in code.chars() {
        if ch == separator {
            if letters > 0 && result.last() != Some(&letters) {
                result.push(letters);
            }
        } else {
            letters += 1;
        }
    }
    result.retain(|offset| *offset < letters);
    result
}

fn user_word_matches_separators(word: &UserWord, wanted: &[usize]) -> bool {
    if !word.syllables.is_empty() {
        let own = boundaries(&word.syllables, ' ');
        return wanted.iter().all(|offset| own.contains(offset));
    }
    // No stored syllables: only keep the word if its unit count matches the explicit split.
    let units = word.text.chars().filter(|ch| !ch.is_whitespace()).count();
    units == wanted.len() + 1
}

/// Whether the syllable columns of an imported line spell `code` (`ni hao` → `nihao`, `lv` → `lv`).
/// Hand-written lines have no syllable columns.
fn syllables_spell_code(syllables: &str, code: &str) -> bool {
    if syllables.is_empty() {
        return false;
    }
    let mut rest = code;
    for syllable in syllables.split(' ').filter(|part| !part.is_empty()) {
        match rest.strip_prefix(syllable) {
            Some(next) => rest = next,
            None => return false,
        }
    }
    rest.is_empty()
}

/// Parses user words (`word code` per line, whitespace-separated) into `user`; a later line for
/// the same word and code moves it to the front. A `#` starts a comment only at the beginning of
/// a line or after ASCII whitespace, so `C#` keeps the hash. A line is batch-imported when it
/// ends with `# imported`, or when the syllable columns (written since 0.2.8) spell the code.
/// Those words rank after exact built-in matches. Two-column lines stay hand-written and rank
/// first. The file is not rewritten.
fn parse_user_words(user: &mut UserWords, contents: &str) {
    for line in contents
        .strip_prefix('\u{feff}')
        .unwrap_or(contents)
        .lines()
    {
        let (body, comment) = crate::import::split_hash_comment(line);
        let marked = comment.is_some_and(|comment| comment.trim().eq_ignore_ascii_case("imported"));
        let mut fields = body.split_whitespace();
        let (Some(text), Some(code)) = (fields.next(), fields.next()) else {
            continue;
        };
        let code = code.to_ascii_lowercase();
        if !code.bytes().all(|b| b.is_ascii_lowercase()) {
            continue;
        }
        let syllables = fields
            .filter(|field| field.bytes().all(|b| b.is_ascii_lowercase()))
            .collect::<Vec<_>>()
            .join(" ");
        let imported = marked || syllables_spell_code(&syllables, &code);
        let slot = user.entry(code).or_default();
        slot.retain(|word| word.text.as_ref() != text);
        slot.insert(
            0,
            UserWord {
                text: text.into(),
                syllables,
                imported,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Draft, to_traditional};
    #[test]
    fn mixed_candidate_to_editable_draft_to_english_commit() {
        let wubi = "---\nname: wubi86\n...\n你好\twqvb\t100\n其他\twqva\t50\n";
        let pinyin = "---\nname: pinyin_simp\n...\n你好\tni hao\t100\n世界\tshi jie\t90\n";
        let input = MixedInput::from_rime(wubi, pinyin);
        let mut draft = Draft::default();
        draft.insert(&input.candidates("wqvb", 5)[0].text);
        draft.insert(&input.candidates("shijie", 5)[0].text);
        assert_eq!(draft.text(), "你好世界");
        draft.backspace();
        draft.insert("界");
        draft
            .translate_with(|text| {
                assert_eq!(text, "你好世界");
                Ok("Hello, world.".into())
            })
            .unwrap();
        assert_eq!(draft.take_english().as_deref(), Some("Hello, world."));
        assert_eq!(draft.text(), "");
    }

    #[test]
    fn dictionary_keeps_entries_without_integer_weight() {
        let source = "---\nname: test\n...\n𬳶\tcmkg\nχ\tzzxx\t450.5\n";
        let input = MixedInput::from_rime(source, "");
        assert_eq!(input.candidates("cmkg", 1)[0].text, "𬳶");
        assert_eq!(input.candidates("zzxx", 1)[0].text, "χ");
    }

    #[test]
    fn every_wubi_dictionary_entry_is_loaded() {
        let source = include_str!("../../../data/wubi/wubi86.dict.yaml");
        let valid_lines = source
            .split_once("\n...\n")
            .unwrap()
            .1
            .lines()
            .filter(|line| !line.starts_with('#') && line.split('\t').count() >= 2)
            .count();
        let input = MixedInput::from_rime(source, "");
        assert_eq!(input.table.all(Side::Wubi).count(), valid_lines);
    }

    #[test]
    fn bundled_index_matches_dictionary_sources() {
        // The index precompiled by build.rs is byte-identical to one built from the sources at
        // run time, and both answer like the parsed dictionaries did.
        let built = MixedInput::from_rime(
            include_str!("../../../data/wubi/wubi86.dict.yaml"),
            include_str!("../../../data/pinyin/pinyin_simp.dict.yaml"),
        )
        .with_extra_wubi(include_str!(
            "../../../data/wubi_extra/wubi86_extra.dict.yaml"
        ));
        let bundled = MixedInput::bundled();
        assert!(built.table.as_bytes() == bundled.table.as_bytes());
        for code in ["wqvb", "zhongguo", "bjdx", "aaz", "g", "fanyi"] {
            assert_eq!(
                built.candidates(code, 30),
                bundled.candidates(code, 30),
                "{code}"
            );
        }
        assert_eq!(bundled.wubi_hint("的").as_deref(), Some("r/rqyy"));
    }

    #[test]
    fn lve_nve_spell_lue_nue_and_apostrophe_is_pinyin_only() {
        let wubi = "...\n男女朋友\tlvel\t9\n恨\tnve\t9\n略\tlttm\t1\n";
        let pinyin = "...\n略\tlue\t100\n虐\tnue\t50\n绿\tlv\t80\n";
        let words = "略微\tlve wei\t3330\tlttm\n女儿\tnv er\t10\tvvqt\n";
        let input = MixedInput::from_rime(wubi, pinyin).with_frequency_words(words.to_owned());
        let texts = |code: &str| -> Vec<String> {
            input
                .candidates(code, 9)
                .into_iter()
                .map(|c| c.text)
                .collect()
        };
        // lve/lue and nve/nue give the same pinyin; the Wubi code `nve` still comes first.
        assert_eq!(texts("lve")[0], "略");
        assert_eq!(texts("lue")[0], "略");
        assert_eq!(texts("nve"), ["恨", "虐"]);
        assert_eq!(texts("lvewei")[0], "略微");
        assert_eq!(texts("luewei")[0], "略微");
        assert!(input.pinyin_continues("lve"));
        let boundary = MixedInput::from_rime("...\n", "...\n先\txian\t99\n");
        assert!(
            !boundary
                .candidates("x'ian", 9)
                .iter()
                .any(|c| c.text == "先")
        );
        // Trailing `'` keeps the single syllable while suppressing Wubi (no `男女朋友`, no `恨`),
        // whereas an interior `'` forces two syllables so `lv'e`/`nv'e`/`n've` do not match `略`/`虐`.
        assert_eq!(texts("lve'"), ["略"]);
        assert_eq!(texts("nve'"), ["虐"]);
        assert!(texts("lv'e").is_empty());
        assert!(texts("n've").is_empty());
        assert!(!texts("nv'e").contains(&"恨".to_owned()));
        assert!(!texts("nv'e").contains(&"虐".to_owned()));
        // The real dictionaries: lve/nve no longer fall through to Wubi words.
        let full = MixedInput::bundled();
        assert_eq!(full.candidates("lve", 9)[0].text, "略");
        assert!(
            full.candidates("lve", 9)
                .iter()
                .all(|c| c.text != "男女朋友")
        );
        assert_eq!(full.candidates("nve", 9)[0].text, "恨");
        assert!(full.candidates("nve", 9).iter().any(|c| c.text == "虐"));
        assert_eq!(
            normalize_frequency_pinyin("略\tlve\t1\tx\n".into()),
            "略\tlue\t1\tx\n"
        );
    }

    #[test]
    fn precompiled_frost_index_matches_runtime_build() {
        let raw = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../data/frost/YiIME-words.txt"
        ))
        .unwrap();
        let precompiled = crate::table::decode_frost(FROST_INDEX, raw.as_bytes()).unwrap();
        let built = crate::table::frost_index(&normalize_frequency_pinyin(raw.clone()), true);
        assert_eq!(precompiled.lines, built.lines);
        assert_eq!(precompiled.by_pinyin, built.by_pinyin);
        assert_eq!(precompiled.by_code, built.by_code);
        assert_eq!(precompiled.abbreviations, built.abbreviations);
        // Any other content falls back to building the index at load time.
        assert!(crate::table::decode_frost(FROST_INDEX, b"x\tx\t1\tx\n").is_none());
        // Curated scientific terms merged into YiIME-words.txt are reachable in both Wubi and pinyin.
        let full = MixedInput::bundled().with_frequency_words(raw);
        assert!(full.candidates("fikh", 9).iter().any(|c| c.text == "示踪"));
        assert!(
            full.candidates("shizong", 9)
                .iter()
                .any(|c| c.text == "示踪")
        );
    }

    #[test]
    fn common_only_hides_rare_characters_and_low_frequency_matches() {
        let wubi = "...\n𧦮\tyxyy\t9\n高级语言\tyxyy\t5\n㐂\tabcd\t9\n";
        let pinyin = "...\n很\then\t160208\n鞎\then\t3\n拫\then\t2\n";
        let words = "北京大学\tbei jing da xue\t2010\tuydi\n伯喈倒屣\tbo jie dao xi\t0\twkwn\n";
        let input = MixedInput::from_rime(wubi, pinyin).with_frequency_words(words.to_owned());
        let texts = |code: &str, common: bool| -> Vec<String> {
            input
                .candidates_filtered(code, 9, 9, false, false, common, false)
                .into_iter()
                .map(|c| c.text)
                .collect()
        };
        assert_eq!(texts("yxyy", false), ["高级语言", "𧦮"]);
        assert_eq!(texts("yxyy", true), ["高级语言"]);
        assert_eq!(texts("hen", false), ["很", "鞎", "拫"]);
        assert_eq!(texts("hen", true), ["很"]);
        assert_eq!(texts("bjdx", false), ["北京大学", "伯喈倒屣"]);
        assert_eq!(texts("bjdx", true), ["北京大学"]);
        assert!(texts("abcd", true).is_empty());
        assert!(is_common_text("中文，ok〇"));
        assert!(!is_common_text("𢝧") && !is_common_text("㐂"));
        // The real dictionaries: lve no longer offers the Ext-B 𨋨 prefix, bjdx only 北京大学.
        let full = MixedInput::bundled();
        let real = |code: &str| -> Vec<String> {
            full.candidates_filtered(code, 90, 9, false, false, true, false)
                .into_iter()
                .map(|c| c.text)
                .collect()
        };
        assert!(real("nve").iter().all(|text| is_common_text(text)));
        assert!(real("lve").iter().all(|text| is_common_text(text)));
    }

    #[test]
    fn edited_gui_draft_invalidates_translation() {
        let mut draft = Draft::default();
        draft.replace_text("你好");
        draft.accept_translation("你好", "Hello".into()).unwrap();
        draft.replace_text("你好世界");
        assert_eq!(draft.translation(), None);
        assert!(draft.accept_translation("你好", "Hello".into()).is_err());
    }

    #[test]
    fn wubi_stays_first_without_unrelated_prefixes_after_pinyin() {
        let wubi = "---\n...\n伙\two\t100\n别字\tlued\t50\n";
        let pinyin = "---\n...\n我\two\t100\n略\tlue\t100\n";
        let input = MixedInput::from_rime(wubi, pinyin);
        assert_eq!(input.candidates("wo", 3)[0].text, "伙");
        assert_eq!(
            input
                .candidates("lue", 9)
                .iter()
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>(),
            vec!["略"]
        );
    }

    #[test]
    fn apostrophe_keeps_pinyin_syllable_boundaries() {
        let pinyin = "---\n...\n先\txian\t1000\n西安\txi an\t10\n";
        let input = MixedInput::from_rime("", pinyin);
        assert_eq!(input.candidates("xian", 9)[0].text, "先");
        let separated = input.candidates("xi'an", 9);
        assert_eq!(separated.len(), 1);
        assert_eq!(separated[0].text, "西安");
        let full = MixedInput::from_rime(
            include_str!("../../../data/wubi/wubi86.dict.yaml"),
            include_str!("../../../data/pinyin/pinyin_simp.dict.yaml"),
        );
        assert_eq!(full.candidates("xi'an", 9)[0].text, "西安");
        assert_eq!(boundaries("'xi''an'", '\''), vec![2]);
    }

    #[test]
    fn segment_fallback_respects_explicit_separators_and_short_codes() {
        let pinyin = "---\n...\n你\tni\t100\n先\txian\t90\n西安\txi an\t80\n你西安\tni xi an\t70\n我\two\t60\n啊\ta\t50\n";
        let input = MixedInput::from_rime("", pinyin);
        let texts = |code: &str| -> Vec<String> {
            input
                .candidates(code, 9)
                .into_iter()
                .map(|c| c.text)
                .collect()
        };
        let split = texts("ni'xi'an");
        assert_eq!(
            split.first().map(String::as_str),
            Some("你西安"),
            "{split:?}"
        );
        assert!(
            split.iter().all(|text| text != "你先"),
            "ni'xi'an should not offer 你先, got {split:?}"
        );
        let short = texts("wo'a");
        assert!(
            short.iter().any(|text| text == "我"),
            "wo'a should offer a leading 我, got {short:?}"
        );
    }

    #[test]
    fn five_letter_pinyin_continues_after_a_syllable_split() {
        let pinyin = "---\n...\n他\tta\t100\n去\tqu\t90\n吧\tba\t80\n";
        let input = MixedInput::from_rime("", pinyin);
        assert!(input.pinyin_continues("taqu"));
        assert!(input.pinyin_continues("taqub"));
        assert!(!crate::pushes_fifth(&input, "taqu", 'b'));
    }

    #[test]
    fn imported_user_word_respects_explicit_pinyin_separators() {
        let pinyin = "---\n...\n西安\txi an\t10\n";
        // Only 先 is a user word; 西安 comes from the built-in table (the reported case).
        let input = MixedInput::from_rime("", pinyin).with_user_words("先 xian\n");
        assert_eq!(input.candidates("xian", 9)[0].text, "先");
        let separated = input.candidates("xi'an", 9);
        assert_eq!(separated[0].text, "西安");
        assert!(
            separated.iter().all(|candidate| candidate.text != "先"),
            "user word 先 was ranked above 西安 for xi'an"
        );
    }

    #[test]
    fn hash_inside_a_user_word_is_kept() {
        let table = "---\n...\n";
        let manual = MixedInput::from_rime(table, table).with_user_words("C# csharp\n");
        assert_eq!(manual.candidates("csharp", 3)[0].text, "C#");
        assert!(manual.candidates("csharp", 3)[0].user);
        let imported =
            MixedInput::from_rime(table, table).with_user_words("C# csharp # imported\n");
        let word = &imported.candidates("csharp", 3)[0];
        assert_eq!(word.text, "C#");
        assert!(!word.user);
        assert!(
            MixedInput::from_rime(table, table)
                .with_user_words("# C# csharp\n")
                .candidates("csharp", 3)
                .is_empty()
        );
    }

    #[test]
    fn syllable_column_is_imported_and_two_columns_stay_first() {
        let input = MixedInput::bundled();
        let mut handwritten = String::new();
        for index in 0..40 {
            let mut n = index + 1;
            let mut code = String::new();
            while n > 0 {
                n -= 1;
                code.insert(0, (b'a' + (n % 26) as u8) as char);
                n /= 26;
            }
            handwritten.push_str(&format!("词{index} {code}\n"));
        }
        handwritten.push_str("拟好 nihao\n");
        input.set_user_words(&handwritten);
        let nihao = input.candidates_filtered("nihao", 20, 9, false, true, true, true);
        assert_eq!(nihao[0].text, "拟好");
        assert!(nihao[0].user);

        input.set_user_words("拟好 nihao ni hao\n拟律 lv lv\n");
        let nihao = input.candidates_filtered("nihao", 20, 9, false, true, true, true);
        assert_ne!(nihao[0].text, "拟好");
        let imported = nihao
            .iter()
            .find(|candidate| candidate.text == "拟好")
            .unwrap();
        assert!(!imported.user);
        let lv = input.candidates_filtered("lv", 20, 9, false, true, true, true);
        assert_ne!(lv[0].text, "拟律");
        let single = lv
            .iter()
            .find(|candidate| candidate.text == "拟律")
            .unwrap();
        assert!(!single.user);

        // Syllables that do not spell the code stay hand-written.
        input.set_user_words("拟好 nihao ni haoo\n");
        let nihao = input.candidates_filtered("nihao", 9, 9, false, true, true, true);
        assert_eq!(nihao[0].text, "拟好");
        assert!(nihao[0].user);
    }

    #[test]
    fn wubi_matches_show_remaining_keys_and_pinyin_keeps_full_code() {
        let input = MixedInput::bundled();
        let list = input.candidates("tfq", 9);
        let xian = list
            .iter()
            .find(|candidate| candidate.text == "先")
            .expect("先");
        assert_eq!(xian.source, Source::Wubi);
        let hint = input.candidate_hint("tfq", xian);
        assert_eq!(hint, "b", "先 is tfqb, so tfq leaves b");
        // Complete four-letter Wubi matches have nothing left to type.
        let list = input.candidates("tfqb", 9);
        let xian = list
            .iter()
            .find(|candidate| candidate.text == "先")
            .expect("先");
        assert!(input.candidate_hint("tfqb", xian).is_empty());
        let list = input.candidates("wm", 9);
        let women = list
            .iter()
            .find(|candidate| candidate.text == "我们")
            .expect("我们");
        assert_ne!(women.source, Source::Wubi);
        assert_eq!(input.candidate_hint("wm", women), "(trwu)");
    }

    #[test]
    fn pinyin_candidates_get_wubi_hints_and_wubi_stays_first() {
        let wubi = "...\n的\tr\t9\n的\trqy\t9\n的\trqyy\t9\n翻\ttoln\t5\n译\tycfh\t5\n翻译\ttoyc\t5\n二\tfg\t5\n";
        let pinyin = "...\n翻\tfan\t9\n翻译\tfan yi\t9\n的\tde\t9\n得\tde\t5\n";
        let input = MixedInput::from_rime(wubi, pinyin);
        assert_eq!(input.wubi_hint("的").as_deref(), Some("r/rqyy"));
        assert_eq!(input.wubi_hint("翻").as_deref(), Some("toln"));
        assert_eq!(input.wubi_hint("翻译").as_deref(), Some("toyc"));
        assert_eq!(input.wubi_hint("得"), None);
        // Multi-syllable pinyin words get Wubi hints too.
        let words = input.candidates("fanyi", 9);
        assert_eq!(words[0].text, "翻译");
        assert_eq!(words[0].source, Source::Pinyin);
        // A full Wubi code still ranks before pinyin.
        let mixed = MixedInput::from_rime("...\n二\tfan\t1\n", pinyin);
        let list = mixed.candidates("fan", 9);
        assert_eq!(list[0].source, Source::Wubi);
        assert_eq!(list[1].text, "翻");
        assert_eq!(list[1].source, Source::Pinyin);
    }

    #[test]
    fn extra_wubi_words_follow_original_entries() {
        let wubi =
            "...\n一\tg\t9\n一\tggll\t9\n心\tny\t9\n心\tnyny\t9\n意\tujnu\t9\n吃\tgngu\t500\n";
        let extra = "# 补充\n---\nname: x\n...\n一心一意\tgngu\t1\n吃\tgngu\t1\n";
        let input = MixedInput::from_rime(wubi, "").with_extra_wubi(extra);
        let list = input.candidates("gngu", 9);
        let texts: Vec<_> = list.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["吃", "一心一意"]);
        assert_eq!(input.wubi_hint("一心一意").as_deref(), Some("gngu"));
    }

    #[test]
    fn bundled_extra_lexicon_has_idioms_with_standard_codes() {
        let input = MixedInput::from_rime(include_str!("../../../data/wubi/wubi86.dict.yaml"), "")
            .with_extra_wubi(include_str!(
                "../../../data/wubi_extra/wubi86_extra.dict.yaml"
            ));
        for (word, code) in [("一心一意", "gngu"), ("画蛇添足", "gjik"), ("翻译", "toyc")]
        {
            assert!(
                input.candidates(code, 90).iter().any(|c| c.text == word),
                "{word} 应可用 {code} 输入"
            );
        }
        // Idioms only in the supplementary words have the standard four-character code.
        assert!(input.wubi_hint("期期艾艾").is_some());
    }

    #[test]
    fn frequency_words_reorder_pinyin_and_append_after_wubi() {
        let wubi = "...\n一\tggll\t9\n心\tnyny\t9\n意\tujnu\t9\n吃\tgngu\t500\n";
        let pinyin = "...\n是\tshi\t100\n事\tshi\t50\n";
        let words = "# 注释\n一心一意\tyi xin yi yi\t618\tgngu\n事\tshi\t900\t\n吃\tchi\t1\tgngu\n";
        let input = MixedInput::from_rime(wubi, pinyin).with_frequency_words(words.to_owned());
        let wubi_list: Vec<_> = input
            .candidates("gngu", 9)
            .into_iter()
            .map(|c| c.text)
            .collect();
        assert_eq!(wubi_list, ["吃", "一心一意"]);
        let shi: Vec<_> = input
            .candidates("shi", 9)
            .into_iter()
            .map(|c| c.text)
            .collect();
        assert_eq!(shi, ["事", "是"]);
        let phrase = input.candidates("yixinyiyi", 9);
        assert_eq!(phrase[0].text, "一心一意");
        assert_eq!(input.wubi_hint("一心一意").as_deref(), Some("gngu"));
    }

    #[test]
    fn pinyin_initials_abbreviation() {
        let wubi =
            "...\n一\tggll\t9\n心\tnyny\t9\n意\tujnu\t9\n中\tkhk\t9\n国\tlgyi\t9\n人\twwww\t9\n";
        let pinyin = "...\n中国人\tzhong guo ren\t50\n字根\tzi gen\t5\n";
        let words = "一心一意\tyi xin yi yi\t618\tgngu\n中国\tzhong guo\t900\tkhlg\n总共\tzong gong\t10\tukaw\n字号\tzi hao\t3\tpbkg\n知乎\tzhi hu\t2\ttdtu\n";
        let input = MixedInput::from_rime(wubi, pinyin).with_frequency_words(words.to_owned());
        let texts = |code: &str| -> Vec<String> {
            input
                .candidates(code, 9)
                .into_iter()
                .map(|c| c.text)
                .collect()
        };
        let first = input.candidates("yxyy", 9);
        assert_eq!(first[0].text, "一心一意");
        assert_eq!(first[0].source, Source::Abbreviation);
        assert_eq!(input.wubi_hint("一心一意").as_deref(), Some("gngu"));
        assert_eq!(texts("zgr"), ["中国人"]);
        assert_eq!(texts("zhgr"), ["中国人"]);
        // `z` matches z and zh; `zh` matches only zh, or z + h.
        assert_eq!(texts("zg"), ["中国", "总共", "字根"]);
        assert_eq!(texts("zhg"), ["中国"]);
        assert_eq!(texts("zh"), ["字号", "知乎"]);
        // Full Wubi code first, full pinyin second, initials last.
        assert_eq!(texts("ggll")[0], "一");
        // One candidate per page still gives at least 4 initials matches; nine per page gives at
        // most 18.
        let abbreviations = |code: &str, page: usize| {
            input
                .candidates_with_page(code, 90, page)
                .into_iter()
                .filter(|c| c.source == Source::Abbreviation)
                .count()
        };
        assert_eq!(abbreviations("zg", 1), 3);
        assert_eq!(abbreviations("zg", 9), 3);
        assert!(texts("y").is_empty() || !texts("y").contains(&"一心一意".to_owned()));
    }

    #[test]
    fn wildcard_user_words_and_traditional() {
        let wubi = "...\n工\taaaa\t5\n式\taad\t9\n戒\taak\t3\n一\tggll\t9\n";
        let input = MixedInput::from_rime(wubi, "...\n").with_user_words("# 注释\n我们的\taak\n");
        let list: Vec<_> = input
            .candidates("aaz", 9)
            .into_iter()
            .map(|c| (c.text, c.source))
            .collect();
        assert_eq!(list[0], ("我们的".to_owned(), Source::Wildcard));
        assert!(list.iter().any(|(text, _)| text == "式"));
        assert_eq!(input.candidates("aak", 9)[0].text, "我们的");
        assert_eq!(input.wubi_count("aak"), 2);
        assert!(!input.pinyin_continues("aak"));
        assert_eq!(to_traditional("头发后来发展了"), "頭髮後來發展了");
    }

    #[test]
    fn invalid_weights_count_as_zero() {
        let wubi = "---\n...\n甲\taaaa\t-1\n乙\taaab\tnan\n丙\taaac\t1e400\n";
        let input = MixedInput::from_rime(wubi, "");
        for code in ["aaaa", "aaab", "aaac"] {
            assert_eq!(input.candidates(code, 1).len(), 1, "{code}");
        }
    }

    #[test]
    fn bom_user_words_and_common_only_on_separated_and_mixed_abbrev() {
        let pinyin = "...\n河\the\t50\n\u{20000}\the\t40\n伯喈倒屣\tbo jie dao xi\t0\n";
        let input = MixedInput::from_rime("...\n", pinyin)
            .with_user_words("\u{feff}\u{20001} he\n常用 he\n");
        let common = input.candidates_filtered("he'", 9, 9, false, true, true, false);
        assert!(
            common
                .iter()
                .all(|c| !c.text.starts_with('\u{feff}') && is_common_text(&c.text))
        );
        assert!(common.iter().any(|c| c.text == "常用"));
        assert!(!common.iter().any(|c| c.text == "\u{20001}"));

        // Mixed abbreviation respects COMMON_FREQUENCY_FLOOR when common_only is true.
        let mixed_common = input.candidates_filtered("bojiedx", 9, 9, false, true, true, false);
        assert!(!mixed_common.iter().any(|c| c.text == "伯喈倒屣"));
        let mixed_all = input.candidates_filtered("bojiedx", 9, 9, false, true, false, false);
        assert!(mixed_all.iter().any(|c| c.text == "伯喈倒屣"));
    }

    #[test]
    fn lve_nve_and_fuzzy_respect_apostrophe_boundaries() {
        let pinyin = "...\n略\tlue\t100\n虐\tnue\t100\n字\tzi\t100\n只\tzhi\t90\n西安\txi an\t100\n先\txian\t200\n";
        let input = MixedInput::from_rime("...\n", pinyin);
        assert!(input.candidates("lve", 9).iter().any(|c| c.text == "略"));
        assert!(!input.candidates("lv'e", 9).iter().any(|c| c.text == "略"));
        assert!(input.candidates("nve", 9).iter().any(|c| c.text == "虐"));
        assert!(!input.candidates("nv'e", 9).iter().any(|c| c.text == "虐"));

        // Shuangpin expands `zi` as `z'i` / contains `'`: fuzzy still keeps `只` after `字`.
        let fuzzy_on: Vec<_> = input
            .candidates_filtered("zi'", 9, 9, true, true, false, false)
            .into_iter()
            .map(|c| c.text)
            .collect();
        assert_eq!(fuzzy_on, vec!["字", "只"]);
        let fuzzy_off: Vec<_> = input
            .candidates_filtered("zi'", 9, 9, false, true, false, false)
            .into_iter()
            .map(|c| c.text)
            .collect();
        assert_eq!(fuzzy_off, vec!["字"]);

        // Corrections respect forced boundaries (`ix'an` -> 西安, never 先).
        let corr: Vec<_> = input
            .candidates_filtered("ix'an", 9, 9, false, true, false, false)
            .into_iter()
            .map(|c| c.text)
            .collect();
        assert!(corr.contains(&"西安".to_owned()), "{corr:?}");
        assert!(!corr.contains(&"先".to_owned()), "{corr:?}");
    }

    #[test]
    fn imported_pinyin_user_word_derives_wubi_code() {
        let wubi = "...\n示\tfi\t50\n示\tfiu\t89\n踪\tkhp\t19\n踪\tkhpi\t19\n过滤嘴\tfikh\t85900\n";
        let input = MixedInput::from_rime(wubi, "...\n").with_user_words("示踪 shizong shi zong\n");
        assert_eq!(input.wubi_code("示踪").as_deref(), Some("fikh"));
        assert_eq!(input.wubi_hint("示踪").as_deref(), Some("fikh"));
        let wubi_cands: Vec<_> = input
            .candidates("fikh", 9)
            .into_iter()
            .map(|c| (c.text, c.source))
            .collect();
        // Built-in high-frequency Wubi entry stays first; derived user word follows.
        assert_eq!(
            wubi_cands,
            vec![
                ("过滤嘴".to_owned(), Source::Wubi),
                ("示踪".to_owned(), Source::Wubi),
            ]
        );
        // Live reload via set_user_words updates derived Wubi codes too.
        input.set_user_words("");
        assert!(!input.candidates("fikh", 9).iter().any(|c| c.text == "示踪"));
    }
}
