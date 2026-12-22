//! Imports user dictionaries exported from other input methods into YiIME's user words
//! (`word code` per line, see [`crate::USER_WORDS_FILE`]); the code is the full pinyin without
//! separators, so the words come first under that pinyin.
//!
//! Supported: Sogou Pinyin text exports (`'ni'hao 你好`), QQ Pinyin text exports
//! (`ni'hao 你好 1`), Rime-style tables (`你好\tni hao\t1`), and Sogou cell dictionaries (.scel).

/// One imported word: the surface form, the pinyin code (no separators), and space-separated
/// syllables when the source spelled them out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportedWord {
    pub word: String,
    pub code: String,
    pub syllables: String,
}

fn imported(
    word: impl Into<String>,
    code: impl Into<String>,
    syllables: impl Into<String>,
) -> ImportedWord {
    ImportedWord {
        word: word.into(),
        code: code.into(),
        syllables: syllables.into(),
    }
}

/// Words parsed from a text export, plus how many non-empty, non-comment lines did not yield a word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportResult {
    pub words: Vec<ImportedWord>,
    pub skipped: usize,
}

fn is_han(ch: char) -> bool {
    matches!(ch as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x3FFFF)
        || ch == '〇'
}

/// Pinyin code from an exported spelling (`'ni'hao`, `ni hao`, `lü`): letters only, ü as v.
fn pinyin_code(spelling: &str) -> Option<String> {
    let code: String = spelling
        .chars()
        .filter(|ch| !matches!(ch, '\'' | ' ' | '-'))
        .map(|ch| match ch {
            'ü' | 'Ü' => 'v',
            ch => ch.to_ascii_lowercase(),
        })
        .collect();
    (!code.is_empty()
        && code.len() <= crate::MAX_CODE_LEN
        && code.bytes().all(|b| b.is_ascii_lowercase()))
    .then_some(code)
}

/// Space-separated syllables from an exported spelling (`ni'hao`, `ni hao`).
fn pinyin_syllables(spelling: &str) -> String {
    spelling
        .split(['\'', ' ', '-'])
        .map(|part| {
            part.chars()
                .map(|ch| match ch {
                    'ü' | 'Ü' => 'v',
                    ch => ch.to_ascii_lowercase(),
                })
                .collect::<String>()
        })
        .filter(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_lowercase()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A `#` starts a comment only at the beginning of a line or after ASCII whitespace.
/// `C#` keeps the hash; `中国 zhongguo # imported` still sees the comment.
pub(crate) fn split_hash_comment(line: &str) -> (&str, Option<&str>) {
    let bytes = line.as_bytes();
    for (i, &byte) in bytes.iter().enumerate() {
        if byte == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return (&line[..i], Some(&line[i + 1..]));
        }
    }
    (line, None)
}

/// Words from a text export: per line, one Chinese word and its pinyin (in either order,
/// separated by spaces, tabs or `,`); counts and comments are ignored, lines without both are
/// skipped. A UTF-16 export (as Sogou writes) must be decoded first, see [`decode_text`].
pub fn parse_text_export(text: &str) -> Vec<ImportedWord> {
    parse_text_export_report(text).words
}

/// Like [`parse_text_export`], and counts skipped entry lines.
pub fn parse_text_export_report(text: &str) -> ImportResult {
    let mut words = Vec::new();
    let mut skipped = 0;
    for line in text.lines() {
        let line = line.trim_start_matches('\u{feff}');
        let (body, _) = split_hash_comment(line);
        let line = body.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(word) = parse_export_line(line) {
            words.push(word);
        } else {
            skipped += 1;
        }
    }
    ImportResult { words, skipped }
}

fn parse_export_line(line: &str) -> Option<ImportedWord> {
    // Tab-separated tables (Rime): first column is the word, including mixed Chinese-Latin
    // entries such as 维生素C, second column is the pinyin.
    if line.contains('\t') {
        let mut cols = line.split('\t');
        let first = cols.next()?.trim();
        let second = cols.next().unwrap_or("").trim();
        let (word, spelling) = if first.chars().any(is_han) {
            (first, second)
        } else if second.chars().any(is_han) {
            (second, first)
        } else {
            return None;
        };
        if word.is_empty() || word.chars().any(char::is_whitespace) {
            return None;
        }
        let code = pinyin_code(spelling)?;
        return Some(imported(word, code, pinyin_syllables(spelling)));
    }
    let fields: Vec<&str> = line
        .split([',', '，'])
        .flat_map(|field| {
            // Space separates word from pinyin in Sogou/QQ exports, but also syllables in
            // Rime tables: keep a run of pinyin syllables together.
            let field = field.trim();
            if field.chars().any(is_han) {
                field.split(' ').collect::<Vec<_>>()
            } else {
                vec![field]
            }
        })
        .filter(|field| !field.is_empty())
        .collect();
    let word = fields
        .iter()
        .find(|field| field.chars().all(is_han))
        .map(|word| word.to_string())?;
    let spelling = fields
        .iter()
        .filter(|field| field.chars().any(|ch| ch.is_ascii_alphabetic()))
        .copied()
        .collect::<Vec<_>>()
        .join(" ");
    let code = pinyin_code(&spelling)?;
    Some(imported(word, code, pinyin_syllables(&spelling)))
}

/// Decodes an exported text file: UTF-16 (LE/BE with BOM, as Sogou exports), UTF-8 or GB18030
/// is not supported (re-save it as UTF-8). None if it is not valid text.
pub fn decode_text(bytes: &[u8]) -> Option<String> {
    let utf16 = |little: bool, data: &[u8]| {
        if data.len() % 2 != 0 {
            return None;
        }
        let units: Vec<u16> = data
            .chunks_exact(2)
            .map(|pair| {
                if little {
                    u16::from_le_bytes([pair[0], pair[1]])
                } else {
                    u16::from_be_bytes([pair[0], pair[1]])
                }
            })
            .collect();
        String::from_utf16(&units).ok()
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => utf16(true, rest),
        [0xFE, 0xFF, rest @ ..] => utf16(false, rest),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8(rest.to_vec()).ok(),
        _ => String::from_utf8(bytes.to_vec()).ok(),
    }
}

const SCEL_PINYIN_TABLE: usize = 0x1540;
const SCEL_WORDS: usize = 0x2628;
const SCEL_DELTBL_UTF16: &[u8] = b"D\0E\0L\0T\0B\0L\0";
const SCEL_DELTBL_ASCII: &[u8] = b"DELTBL";

fn is_scel_header(bytes: &[u8]) -> bool {
    bytes.len() >= 8
        && (bytes[4..8] == [0x44, 0x43, 0x53, 0x01] || bytes[4..8] == [0x45, 0x43, 0x53, 0x01])
}

/// Words from a Sogou cell dictionary (.scel). Errors describe a malformed file.
pub fn parse_scel(bytes: &[u8]) -> Result<Vec<ImportedWord>, &'static str> {
    if bytes.len() < SCEL_WORDS || !is_scel_header(bytes) {
        return Err("不是搜狗细胞词库（.scel）文件");
    }
    let mut at = SCEL_PINYIN_TABLE + 4;
    let u16_at = |at: usize| -> Result<usize, &'static str> {
        bytes
            .get(at..at + 2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]) as usize)
            .ok_or("词库文件不完整")
    };
    let text_at = |at: usize, len: usize| -> Result<String, &'static str> {
        if len % 2 != 0 {
            return Err("词库文件不完整");
        }
        let end = at.checked_add(len).ok_or("词库文件不完整")?;
        let data = bytes.get(at..end).ok_or("词库文件不完整")?;
        let units: Vec<u16> = data
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        String::from_utf16(&units).map_err(|_| "词库文件编码错误")
    };
    let mut syllables: Vec<Option<String>> = Vec::new();
    while at + 4 <= SCEL_WORDS {
        let index = u16_at(at)?;
        let len = u16_at(at + 2)?;
        if len == 0 {
            break;
        }
        if at + 4 + len > SCEL_WORDS {
            return Err("词库文件不完整");
        }
        let syllable = text_at(at + 4, len)?;
        if syllables.len() <= index {
            syllables.resize(index + 1, None);
        }
        syllables[index] = Some(syllable);
        at += 4 + len;
    }
    let mut words = Vec::new();
    let mut at = SCEL_WORDS;
    let mut stopped_at_trailer = false;
    while at + 4 <= bytes.len() {
        let rest = &bytes[at..];
        if rest.starts_with(SCEL_DELTBL_UTF16)
            || rest.starts_with(SCEL_DELTBL_ASCII)
            || rest.iter().all(|&b| b == 0)
        {
            stopped_at_trailer = true;
            break;
        }
        let same = u16_at(at)?;
        let pinyin_len = u16_at(at + 2)?;
        if (same == 0 || pinyin_len == 0) && !words.is_empty() {
            stopped_at_trailer = true;
            break;
        }
        if pinyin_len % 2 != 0 {
            return Err("词库文件不完整");
        }
        at += 4;
        bytes.get(at..at + pinyin_len).ok_or("词库文件不完整")?;
        let mut spelling = String::new();
        for slot in 0..pinyin_len / 2 {
            let index = u16_at(at + slot * 2)?;
            let syl = syllables
                .get(index)
                .and_then(|s| s.as_deref())
                .ok_or("拼音索引越界")?;
            if !spelling.is_empty() {
                spelling.push(' ');
            }
            spelling.push_str(syl);
            if spelling.len() > crate::MAX_CODE_LEN * 4 {
                return Err("词库文件不完整");
            }
        }
        at += pinyin_len;
        let parsed = pinyin_code(&spelling).map(|code| (code, pinyin_syllables(&spelling)));
        for _ in 0..same {
            let word_len = u16_at(at)?;
            let word = text_at(at + 2, word_len)?;
            at += 2 + word_len;
            let extra = u16_at(at)?;
            bytes.get(at + 2..at + 2 + extra).ok_or("词库文件不完整")?;
            at += 2 + extra;
            // Same rule as text exports: only Chinese words, so a word with spaces or line breaks
            // cannot break the `word code` lines of the user words file.
            if word.is_empty() || !word.chars().all(is_han) {
                continue;
            }
            if let Some((code, syllables)) = parsed.clone() {
                words.push(imported(word, code, syllables));
            }
        }
    }
    if !stopped_at_trailer && at != bytes.len() && !bytes[at..].iter().all(|&b| b == 0) {
        return Err("词库文件不完整");
    }
    Ok(words)
}

/// Imports a file's bytes (.scel by its header, otherwise a text export).
pub fn import_words(bytes: &[u8]) -> Result<ImportResult, &'static str> {
    if is_scel_header(bytes) {
        let words = parse_scel(bytes)?;
        return Ok(ImportResult { words, skipped: 0 });
    }
    let text = decode_text(bytes).ok_or("无法识别文件编码（请另存为 UTF-8 或 UTF-16）")?;
    let result = parse_text_export_report(&text);
    if result.words.is_empty() {
        return Err("文件里没有找到「词 拼音」格式的词条");
    }
    Ok(result)
}

/// Appends imported words to the user words file contents, skipping pairs already there.
/// Returns the new contents and how many words were added.
pub fn merge_user_words(existing: &str, words: &[ImportedWord]) -> (String, usize) {
    let existing = existing.strip_prefix('\u{feff}').unwrap_or(existing);
    let mut seen: std::collections::HashSet<(String, String)> = existing
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((
                fields.next()?.to_owned(),
                fields.next()?.to_ascii_lowercase(),
            ))
        })
        .collect();
    let mut contents = existing.to_owned();
    if !contents.is_empty() && !contents.ends_with('\n') {
        contents.push_str("\r\n");
    }
    let mut added = 0;
    for word in words {
        if seen.insert((word.word.clone(), word.code.clone())) {
            if word.syllables.is_empty() {
                contents.push_str(&format!("{} {} # imported\r\n", word.word, word.code));
            } else {
                contents.push_str(&format!(
                    "{} {} {} # imported\r\n",
                    word.word, word.code, word.syllables
                ));
            }
            added += 1;
        }
    }
    (contents, added)
}

/// Serialize the full read/merge/replace transaction across CLI and GUI processes.
pub fn import_into(path: &std::path::Path, words: &[ImportedWord]) -> std::io::Result<usize> {
    let _lock = crate::storage::lock(path)?;
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let (contents, added) = merge_user_words(&existing, words);
    if !crate::write_atomically(path, contents.as_bytes()) {
        return Err(std::io::Error::other("词库替换失败"));
    }
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(words: &[(&str, &str)]) -> Vec<ImportedWord> {
        words
            .iter()
            .map(|(word, code)| imported(*word, *code, ""))
            .collect()
    }

    fn codes(words: &[ImportedWord]) -> Vec<(String, String)> {
        words
            .iter()
            .map(|word| (word.word.clone(), word.code.clone()))
            .collect()
    }

    #[test]
    fn trailing_comment_and_truncated_utf16() {
        assert_eq!(
            codes(&parse_text_export("你好\tni hao\t12 # imported")),
            codes(&pairs(&[("你好", "nihao")]))
        );
        assert!(decode_text(&[0xff, 0xfe, 0x41]).is_none());
    }

    #[test]
    fn sogou_qq_and_rime_text_exports() {
        assert_eq!(
            codes(&parse_text_export("ni hao 你好")),
            codes(&pairs(&[("你好", "nihao")]))
        );
        assert!(pinyin_code(&"a".repeat(crate::MAX_CODE_LEN + 1)).is_none());
        let sogou = "'ni'hao 你好\r\n'lü'xing 旅行\r\n";
        assert_eq!(
            codes(&parse_text_export(sogou)),
            codes(&pairs(&[("你好", "nihao"), ("旅行", "lvxing")]))
        );
        let qq = "# QQ\nzhong'guo 中国 12\nbad line\n";
        assert_eq!(
            codes(&parse_text_export(qq)),
            codes(&pairs(&[("中国", "zhongguo")]))
        );
        let rime = "输入法\tshu ru fa\t100\n";
        assert_eq!(
            codes(&parse_text_export(rime)),
            codes(&pairs(&[("输入法", "shurufa")]))
        );
        let mixed =
            parse_text_export_report("你好\tni hao\n维生素C\twei sheng su c\nC++\tc plus plus\n");
        assert_eq!(
            codes(&mixed.words),
            codes(&pairs(&[("你好", "nihao"), ("维生素C", "weishengsuc")]))
        );
        assert_eq!(mixed.skipped, 1);
        assert_eq!(
            parse_text_export_report("你好\tni hao\nbad line\n").skipped,
            1
        );
        let swapped = parse_text_export_report("nihao\t你好\n");
        assert_eq!(codes(&swapped.words), codes(&pairs(&[("你好", "nihao")])));
        let spaced = parse_text_export_report("维生素 C\twei sheng su c\n你好\tni hao\n");
        assert_eq!(codes(&spaced.words), codes(&pairs(&[("你好", "nihao")])));
        assert_eq!(spaced.skipped, 1);
    }

    #[test]
    fn utf16_exports_decode() {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "'ni'hao 你好".encode_utf16() {
            bytes.extend(unit.to_le_bytes());
        }
        assert_eq!(
            codes(&import_words(&bytes).unwrap().words),
            codes(&pairs(&[("你好", "nihao")]))
        );
        assert!(import_words(b"hello world").is_err());
    }

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn scel_cell_dictionary() {
        let mut bytes = vec![0u8; SCEL_PINYIN_TABLE];
        bytes[..12].copy_from_slice(&[0x40, 0x15, 0, 0, 0x44, 0x43, 0x53, 0x01, 1, 0, 0, 0]);
        bytes.extend([3, 0, 0, 0]);
        for (index, syllable) in ["ni", "hao", "lv"].iter().enumerate() {
            let text = utf16(syllable);
            bytes.extend((index as u16).to_le_bytes());
            bytes.extend((text.len() as u16).to_le_bytes());
            bytes.extend(text);
        }
        bytes.resize(SCEL_WORDS, 0);
        // Three words under ni'hao (one not Chinese, skipped), one word under lv.
        bytes.extend([3, 0, 4, 0, 0, 0, 1, 0]);
        for word in ["你好", "坏 词\n", "拟好"] {
            let text = utf16(word);
            bytes.extend((text.len() as u16).to_le_bytes());
            bytes.extend(text);
            bytes.extend([10, 0]);
            bytes.extend([0; 10]);
        }
        bytes.extend([1, 0, 2, 0, 2, 0]);
        let text = utf16("绿");
        bytes.extend((text.len() as u16).to_le_bytes());
        bytes.extend(text);
        bytes.extend([10, 0]);
        bytes.extend([0; 10]);
        assert_eq!(
            codes(&import_words(&bytes).unwrap().words),
            codes(&pairs(&[
                ("你好", "nihao"),
                ("拟好", "nihao"),
                ("绿", "lv")
            ]))
        );
        assert!(parse_scel(&bytes[..bytes.len() - 1]).is_err());
        assert!(parse_scel(&bytes[..SCEL_WORDS + 6]).is_err());
    }

    #[test]
    fn import_preserves_unreadable_encoding() {
        let dir = std::env::temp_dir().join(format!("yiime-import-invalid-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("user_words.txt");
        let old = [0xff, 0xfe, 0x41, 0x00];
        std::fs::write(&path, old).unwrap();
        assert!(import_into(&path, &pairs(&[("你好", "nihao")])).is_err());
        assert_eq!(std::fs::read(path).unwrap(), old);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn simultaneous_imports_preserve_every_word() {
        let dir =
            std::env::temp_dir().join(format!("yiime-import-concurrent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("user_words.txt");
        let words = [
            "词一", "词二", "词三", "词四", "词五", "词六", "词七", "词八",
        ];
        let handles: Vec<_> = words
            .iter()
            .map(|word| {
                let path = path.clone();
                let word = word.to_string();
                std::thread::spawn(move || import_into(&path, &[imported(word, "ci", "")]).unwrap())
            })
            .collect();
        for handle in handles {
            assert_eq!(handle.join().unwrap(), 1);
        }
        let contents = std::fs::read_to_string(&path).unwrap();
        for word in words {
            assert!(contents.contains(&format!("{word} ci # imported\r\n")));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn merging_skips_existing_pairs() {
        let (contents, added) = merge_user_words(
            "# header\n你好 nihao\n",
            &pairs(&[("你好", "nihao"), ("中国", "zhongguo")]),
        );
        assert_eq!(added, 1);
        assert_eq!(
            contents,
            "# header\n你好 nihao\n中国 zhongguo # imported\r\n"
        );
        let input = crate::MixedInput::bundled().with_user_words(&contents);
        assert!(
            input
                .candidates("zhongguo", 10)
                .iter()
                .any(|c| c.text == "中国")
        );
    }

    #[test]
    fn bom_user_words_dedup_on_reimport() {
        let (contents, added) =
            merge_user_words("\u{feff}你好 nihao\n", &pairs(&[("你好", "nihao")]));
        assert_eq!(added, 0);
        assert_eq!(contents, "你好 nihao\n");
    }

    #[test]
    fn scel_rejects_odd_lengths_and_sparse_pinyin_table() {
        let mut buf = vec![0u8; SCEL_WORDS + 20];
        buf[4..8].copy_from_slice(&[0x44, 0x43, 0x53, 0x01]);
        // Entry at index 2 (leaving 0 and 1 missing), len = 4 ("ni")
        let p = SCEL_PINYIN_TABLE + 4;
        buf[p..p + 2].copy_from_slice(&2u16.to_le_bytes());
        buf[p + 2..p + 4].copy_from_slice(&4u16.to_le_bytes());
        buf[p + 4..p + 8].copy_from_slice(&[b'n', 0, b'i', 0]);
        // Word record referencing missing syllable index 1
        let w = SCEL_WORDS;
        buf[w..w + 2].copy_from_slice(&1u16.to_le_bytes());
        buf[w + 2..w + 4].copy_from_slice(&2u16.to_le_bytes());
        buf[w + 4..w + 6].copy_from_slice(&1u16.to_le_bytes());
        assert_eq!(parse_scel(&buf), Err("拼音索引越界"));

        // Odd pinyin_len
        buf[w + 2..w + 4].copy_from_slice(&3u16.to_le_bytes());
        assert_eq!(parse_scel(&buf), Err("词库文件不完整"));

        // Odd syllable len
        buf[p + 2..p + 4].copy_from_slice(&3u16.to_le_bytes());
        assert_eq!(parse_scel(&buf), Err("词库文件不完整"));
    }

    #[test]
    fn scel_accepts_0x45_header_and_deltbl_trailer() {
        let mut bytes = vec![0u8; SCEL_PINYIN_TABLE];
        // 0x45 header variant
        bytes[..12].copy_from_slice(&[0x40, 0x15, 0, 0, 0x45, 0x43, 0x53, 0x01, 1, 0, 0, 0]);
        bytes.extend([1, 0, 0, 0]);
        let syl = utf16("ni");
        bytes.extend(0u16.to_le_bytes());
        bytes.extend((syl.len() as u16).to_le_bytes());
        bytes.extend(syl);
        bytes.resize(SCEL_WORDS, 0);
        // One word: 你
        bytes.extend([1, 0, 2, 0, 0, 0]);
        let word = utf16("你");
        bytes.extend((word.len() as u16).to_le_bytes());
        bytes.extend(word);
        bytes.extend([4, 0, 0, 0, 0, 0]);

        // UTF-16LE DELTBL trailer
        let mut with_utf16_deltbl = bytes.clone();
        with_utf16_deltbl.extend(SCEL_DELTBL_UTF16);
        with_utf16_deltbl.extend([1, 0, 2, 0, 0x41, 0x00]);
        assert_eq!(
            codes(&import_words(&with_utf16_deltbl).unwrap().words),
            codes(&pairs(&[("你", "ni")]))
        );

        // ASCII DELTBL trailer
        let mut with_ascii_deltbl = bytes.clone();
        with_ascii_deltbl.extend(SCEL_DELTBL_ASCII);
        with_ascii_deltbl.extend([0xFF, 0x01, 0x02]);
        assert_eq!(
            codes(&import_words(&with_ascii_deltbl).unwrap().words),
            codes(&pairs(&[("你", "ni")]))
        );
    }
}
