//! Cleanup and direction detection for selected text (including text copied from PDFs).
//!
//! PDF text cleanup follows the approach used in ReadOut (`clean_text_for_speech`), adapted for
//! translation: ligatures, soft hyphens, hyphenated English line breaks, stray line breaks,
//! standalone page numbers, and spurious spaces between CJK characters are normalized while
//! preserving paragraph boundaries and content (such as URLs and citations).

use crate::style::TranslateDirection;

/// True for CJK Unified Ideographs (Han characters).
fn is_han(ch: char) -> bool {
    matches!(
        ch,
        '\u{3400}'..='\u{4DBF}'
            | '\u{4E00}'..='\u{9FFF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{20000}'..='\u{2A6DF}'
            | '\u{2A700}'..='\u{2B73F}'
            | '\u{2B740}'..='\u{2B81F}'
            | '\u{2B820}'..='\u{2CEAF}'
    )
}

/// True for CJK characters or CJK/full-width punctuation where a PDF-inserted space between
/// adjacent characters should be removed.
fn is_cjk_or_punct(ch: char) -> bool {
    is_han(ch)
        || matches!(
            ch,
            '\u{3000}'..='\u{303F}' // CJK Symbols and Punctuation (。、「」《》…)
                | '\u{3040}'..='\u{30FF}' // Hiragana & Katakana
                | '\u{FF01}'..='\u{FF0F}' // Fullwidth punctuation ！＂＃…
                | '\u{FF1A}'..='\u{FF20}' // ：；＜＝＞？＠
                | '\u{FF3B}'..='\u{FF40}' // ［＼］＾＿｀
                | '\u{FF5B}'..='\u{FF65}' // ｛｜｝～
                | '“' | '”' | '‘' | '’' | '—' | '…' | '·'
        )
}

/// Detects whether selected text should be translated Chinese → English or English/foreign → Chinese.
pub fn detect_direction(text: &str) -> TranslateDirection {
    let mut han = 0usize;
    let mut latin = 0usize;
    for ch in text.chars() {
        if is_han(ch) {
            han += 1;
        } else if ch.is_ascii_alphabetic() {
            latin += 1;
        }
    }
    if han > 0 && (latin == 0 || (han >= 2 && han * 4 >= latin)) {
        TranslateDirection::ZhToEn
    } else {
        TranslateDirection::EnToZh
    }
}

/// Expands ligatures and non-breaking spaces, keeping soft hyphens and `\x02` break markers.
fn expand_ligatures(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\u{fb00}' => out.push_str("ff"),
            '\u{fb01}' => out.push_str("fi"),
            '\u{fb02}' => out.push_str("fl"),
            '\u{fb03}' => out.push_str("ffi"),
            '\u{fb04}' => out.push_str("ffl"),
            '\u{00a0}' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

/// Normalizes ligatures and invisible characters without rejoining lines.
pub fn normalize_ligatures(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\u{fb00}' => out.push_str("ff"),
            '\u{fb01}' => out.push_str("fi"),
            '\u{fb02}' => out.push_str("fl"),
            '\u{fb03}' => out.push_str("ffi"),
            '\u{fb04}' => out.push_str("ffl"),
            '\u{00a0}' => out.push(' '),
            '\u{200b}' | '\u{00ad}' | '\x02' => {}
            other => out.push(other),
        }
    }
    out
}

/// Rejoins words split across PDF line breaks:
/// - `([A-Za-z]{2,})\x02[ \t]*\n?[ \t]*([a-z]{2,})` -> `\1\2`
/// - `([A-Za-z]{2,})[-\u{2010}\u{00ad}][ \t]*\n[ \t]*([a-z]{2,})` -> `\1\2`
fn rejoin_pdf_hyphen_breaks(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let len = chars.len();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < len {
        let ch = chars[i];
        let is_stx = ch == '\x02';
        let is_hyphen = matches!(ch, '-' | '\u{2010}' | '\u{00ad}');
        if is_stx || is_hyphen {
            // Count preceding ASCII letters in `out` (at least 2).
            let prev_letters = out
                .chars()
                .rev()
                .take_while(char::is_ascii_alphabetic)
                .count();
            if prev_letters >= 2 {
                let mut j = i + 1;
                while j < len && matches!(chars[j], ' ' | '\t') {
                    j += 1;
                }
                let saw_newline = j < len && chars[j] == '\n';
                if saw_newline {
                    j += 1;
                    while j < len && matches!(chars[j], ' ' | '\t') {
                        j += 1;
                    }
                }
                if is_stx || saw_newline {
                    let next_lower = chars[j..]
                        .iter()
                        .take_while(|c| c.is_ascii_lowercase())
                        .count();
                    if next_lower >= 2 {
                        i = j;
                        continue;
                    }
                }
            }
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn is_standalone_page_number(line: &str) -> bool {
    if line.is_empty() || line.len() > 4 || !line.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(value) = line.parse::<u32>() else {
        return false;
    };
    !(1900..=2099).contains(&value)
}

fn is_list_item(line: &str) -> bool {
    let mut chars = line.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if matches!(first, '-' | '*' | '•' | '◦' | '▪' | '‣') {
        return chars.next().is_some_and(char::is_whitespace);
    }
    if first.is_ascii_digit() {
        let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
        if let Some(after) = rest.strip_prefix('.').or_else(|| rest.strip_prefix(')')) {
            return after.chars().next().is_some_and(char::is_whitespace);
        }
        return false;
    }
    if first.is_ascii_alphabetic() {
        return matches!(chars.next(), Some('.' | ')'))
            && chars.next().is_some_and(char::is_whitespace);
    }
    false
}

/// Collapses runs of whitespace to single spaces and removes stray spaces between adjacent
/// CJK characters / CJK punctuation.
fn collapse_spaces_and_cjk(text: &str) -> String {
    let mut collapsed = String::with_capacity(text.len());
    let mut in_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !collapsed.is_empty() {
                in_space = true;
            }
        } else {
            if in_space {
                let prev_cjk = collapsed.chars().next_back().is_some_and(is_cjk_or_punct);
                if !(prev_cjk && is_cjk_or_punct(ch)) {
                    collapsed.push(' ');
                }
                in_space = false;
            }
            collapsed.push(ch);
        }
    }
    collapsed
}

/// Words / markers after which a standalone number is a reference ("Fig. 2", "表 3"), not a page number.
const NUMBER_REFERENCE_MARKERS: [&str; 11] = [
    "fig.", "fig", "figure", "table", "tab.", "eq.", "sec.", "no.", "p.", "pp.", "第",
];

/// True when the previous non-empty line suggests the following standalone number belongs to the
/// text: it ends with a figure/table/section marker or a colon, or does not end a sentence.
fn number_belongs_to_previous_line(previous: &str) -> bool {
    let previous = previous.trim_end();
    if previous.ends_with(':')
        || previous.ends_with('：')
        || previous.ends_with('图')
        || previous.ends_with('表')
    {
        return true;
    }
    let lower = previous.to_lowercase();
    for marker in NUMBER_REFERENCE_MARKERS {
        if let Some(before) = lower.strip_suffix(marker) {
            let boundary = before
                .chars()
                .next_back()
                .is_none_or(|ch| !ch.is_alphanumeric());
            if boundary {
                return true;
            }
        }
    }
    let end = previous.trim_end_matches(['"', '\'', '”', '’', ')', '）', ']', '】', '」', '』']);
    !end.ends_with(['.', '!', '?', '。', '！', '？'])
}

/// True when the standalone number on `lines[index]` looks like a page number: it is at the very
/// start or end of the selection or next to a blank line, and the previous text line does not
/// introduce it as a reference or continue into it.
fn is_page_number_line(lines: &[&str], index: usize) -> bool {
    let is_blank = |i: usize| lines[i].trim().is_empty();
    let first = (0..index).all(is_blank);
    let last = (index + 1..lines.len()).all(is_blank);
    let near_blank =
        (index > 0 && is_blank(index - 1)) || (index + 1 < lines.len() && is_blank(index + 1));
    if !(first || last || near_blank) {
        return false;
    }
    match (0..index).rev().find(|&i| !is_blank(i)) {
        Some(prev) => !number_belongs_to_previous_line(lines[prev]),
        None => true,
    }
}

/// Cleans selected text copied from PDFs or other documents:
/// - Normalizes line endings, ligatures, and invisible characters.
/// - Rejoins English words split by end-of-line hyphens (`-`, `‐`, soft hyphen, pdfium `\x02`).
/// - Unwraps intra-paragraph line breaks while keeping blank-line paragraph breaks and list items.
/// - Drops standalone page numbers when multi-line prose is present (preserving 1900–2099 years).
/// - Collapses extra spaces and removes PDF-inserted spaces between CJK characters.
pub fn clean_pdf_text(text: &str) -> String {
    let normalized = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\x0c', "\n\n");
    // Expand ligatures first so a ligature right before a line-break hyphen still counts as
    // letters; invisible break markers are removed after rejoining.
    let expanded = expand_ligatures(&normalized);
    let rejoined = rejoin_pdf_hyphen_breaks(&expanded);
    let cleaned = normalize_ligatures(&rejoined);
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        return String::new();
    }

    let raw_lines: Vec<&str> = cleaned.split('\n').collect();
    let has_prose_lines = raw_lines.len() > 1
        && raw_lines.iter().any(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty() && !is_standalone_page_number(trimmed)
        });

    let mut paragraphs: Vec<String> = Vec::new();
    let mut current: Vec<&str> = Vec::new();

    let flush = |current: &mut Vec<&str>, paragraphs: &mut Vec<String>| {
        if current.is_empty() {
            return;
        }
        let joined = current.join(" ");
        let paragraph = collapse_spaces_and_cjk(&joined);
        if !paragraph.is_empty() {
            paragraphs.push(paragraph);
        }
        current.clear();
    };

    for (index, raw_line) in raw_lines.iter().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            flush(&mut current, &mut paragraphs);
            continue;
        }
        if has_prose_lines
            && is_standalone_page_number(line)
            && is_page_number_line(&raw_lines, index)
        {
            continue;
        }
        if is_list_item(line) {
            flush(&mut current, &mut paragraphs);
            current.push(line);
            continue;
        }
        current.push(line);
    }
    flush(&mut current, &mut paragraphs);
    paragraphs.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_english_pdf_hyphens_ligatures_and_wraps() {
        let raw = "The ef\u{fb01}cient trans-\nformer archi\u{2010}\ntecture uses\u{00a0}multi\x02\nhead\nattention.\n\n42\n\nSecond   line\nof paragraph.";
        assert_eq!(
            clean_pdf_text(raw),
            "The efficient transformer architecture uses multihead attention.\nSecond line of paragraph."
        );
    }

    #[test]
    fn preserves_years_and_list_items() {
        let raw = "Published in\n2024\n- First item\nwrapped line\n- Second item";
        assert_eq!(
            clean_pdf_text(raw),
            "Published in 2024\n- First item wrapped line\n- Second item"
        );
    }

    #[test]
    fn removes_stray_cjk_pdf_spaces_while_keeping_latin_spaces() {
        let raw = "人 工 智 能 ， 在\n自 然 语 言 处 理 中 使用 Rust 语言 很 快 。";
        assert_eq!(
            clean_pdf_text(raw),
            "人工智能，在自然语言处理中使用 Rust 语言很快。"
        );
    }

    #[test]
    fn detects_direction_for_english_chinese_and_mixed() {
        assert_eq!(detect_direction("Hello world"), TranslateDirection::EnToZh);
        assert_eq!(
            detect_direction("This paper discusses 翻译 models."),
            TranslateDirection::EnToZh
        );
        assert_eq!(detect_direction("你好世界"), TranslateDirection::ZhToEn);
        assert_eq!(
            detect_direction("Transformer 模型原理"),
            TranslateDirection::ZhToEn
        );
        assert_eq!(detect_direction("中"), TranslateDirection::ZhToEn);
    }

    #[test]
    fn keeps_standalone_numbers_that_belong_to_the_text() {
        assert_eq!(
            clean_pdf_text("See Fig.\n2\nfor details of the method."),
            "See Fig. 2 for details of the method."
        );
        assert_eq!(
            clean_pdf_text("The results are shown in\nTable\n3\nand discussed below."),
            "The results are shown in Table 3 and discussed below."
        );
        assert_eq!(
            clean_pdf_text("Question 1\nAnswer:\n42\nQuestion 2"),
            "Question 1 Answer: 42 Question 2"
        );
        assert_eq!(
            clean_pdf_text("In 2024 the total was\n1500\nunits."),
            "In 2024 the total was 1500 units."
        );
        assert_eq!(clean_pdf_text("见图\n3\n所示。"), "见图 3 所示。");
    }

    #[test]
    fn drops_genuine_page_numbers() {
        assert_eq!(
            clean_pdf_text("12\nFirst line of the page\ncontinues here."),
            "First line of the page continues here."
        );
        assert_eq!(
            clean_pdf_text("The paragraph ends here.\nAnother line follows.\n37"),
            "The paragraph ends here. Another line follows."
        );
        assert_eq!(
            clean_pdf_text("End of first paragraph.\n\n42\n\nSecond paragraph starts."),
            "End of first paragraph.\nSecond paragraph starts."
        );
        assert_eq!(
            clean_pdf_text("End of page one.\n\x0c15\n\x0cStart of page two."),
            "End of page one.\nStart of page two."
        );
    }

    #[test]
    fn rejoins_hyphen_breaks_after_ligatures() {
        assert_eq!(
            clean_pdf_text("The ef\u{fb01}-\ncient method"),
            "The efficient method"
        );
        assert_eq!(
            clean_pdf_text("multi\u{00ad}\nhead attention and \u{fb02}ow"),
            "multihead attention and flow"
        );
    }
}
