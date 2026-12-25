#![allow(clippy::unwrap_used)] // Tests may unwrap.
#![cfg(feature = "bundled")]
//! Continuous Wubi typing with the shipped dictionaries: the fifth letter, the unique-four rule,
//! the order of candidates sharing a code, and the wildcard key.

use std::sync::OnceLock;
use yiime_core::*;

const WORDS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../data/frost/YiIME-words.txt"
);

fn load() -> MixedInput {
    MixedInput::bundled().with_frequency_words(std::fs::read_to_string(WORDS).expect("大词库"))
}

fn input() -> &'static MixedInput {
    static INPUT: OnceLock<MixedInput> = OnceLock::new();
    INPUT.get_or_init(load)
}

fn options() -> ComposeOptions {
    ComposeOptions {
        page_size: 9,
        traditional: false,
        learn: false,
        fuzzy: false,
        pinyin_first: false,
        common_only: true,
        shuangpin: None,
    }
}

const RULES: LetterRules = LetterRules {
    push_fifth: true,
    auto_commit4: true,
};

fn list(code: &str) -> Vec<String> {
    let mut composer = Composer::default();
    composer.set_code(input(), code.into(), &options(), &Learned::default());
    composer.candidates.into_iter().map(|c| c.text).collect()
}

/// Types the letters without looking, then Space; returns everything committed.
fn type_through(letters: &str) -> String {
    let mut composer = Composer::default();
    let mut text = String::new();
    for letter in letters.chars() {
        for pick in composer.type_letter(input(), letter, RULES, &options(), &Learned::default()) {
            text.push_str(&pick.text);
        }
    }
    if composer.is_composing() {
        text.push_str(&composer.first_or_raw().0);
    }
    text
}

#[test]
fn fifth_letter_commits_words_whose_code_splits_into_syllables() {
    for (letters, want) in [
        ("saaatrwu", "模式我们"),
        ("redeaawt", "拥有工作"),
        ("bidejfuj", "也没有时间"),
        ("wagewwna", "代表人民"),
        ("khlgwwna", "中国人民"),
    ] {
        assert_eq!(type_through(letters), want, "{letters}");
    }
}

#[test]
fn common_pinyin_words_are_not_cut_after_four_letters() {
    for (code, word) in [
        ("women", "我们"),
        ("nihao", "你好"),
        ("zhongguo", "中国"),
        ("shijian", "时间"),
        ("xianzai", "现在"),
        ("gongzuo", "工作"),
    ] {
        assert_eq!(type_through(code), word, "{code}");
    }
    // Four letters that are no Wubi code still wait for any possible pinyin.
    let pinyin = MixedInput::from_rime("", "...\n他\tta\t9\n去\tqu\t9\n吧\tba\t8\n");
    assert!(!pushes_fifth(&pinyin, "taqu", 'b'));
}

#[test]
fn a_user_pinyin_word_keeps_the_code_open() {
    assert!(pushes_fifth(input(), "saaa", 'w'));
    let with_user = load().with_user_words("某词 saaawu\n");
    assert!(!pushes_fifth(&with_user, "saaa", 'w'));
}

#[test]
fn candidates_sharing_a_code_rank_by_frequency() {
    for (code, first) in [
        ("titj", "我觉得"),
        ("deww", "有人"),
        ("tdtu", "知乎"),
        ("ypgg", "这一"),
        ("rujg", "的问题"),
        // Standard characters keep their full codes.
        ("trnt", "我"),
        ("wgkq", "使"),
        ("yygy", "文"),
        // Short codes keep the standard order.
        ("g", "一"),
        ("gg", "五"),
    ] {
        assert_eq!(list(code)[0], first, "{code}");
    }
    // Nothing is dropped by the new order.
    assert!(list("titj").iter().any(|text| text == "利滚利"));
}

#[test]
fn unique_four_ignores_rare_leftovers_only() {
    // 覴 (a rare character) and 使唤 share the code: 使唤 is a normal word, so the list stays.
    assert!(!auto_commits_four(input(), "wgkq"));
    // The curated science terms stay reachable by Wubi.
    assert!(list("fikh").iter().any(|text| text == "示踪"));
    assert!(!auto_commits_four(input(), "fikh"));
    // A user word is never skipped.
    let words = std::fs::read_to_string(WORDS).unwrap();
    let code = words
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split('\t').nth(3))
        .find(|code| {
            code.len() == 4 && input().wubi_count(code) > 1 && auto_commits_four(input(), code)
        })
        .expect("some code settles on its first candidate");
    let with_user = load().with_user_words(&format!("甲乙丙丁戊 {code}\n"));
    assert!(!auto_commits_four(&with_user, code), "{code}");
}

#[test]
fn wildcard_candidates_reach_the_first_page() {
    assert_eq!(list("gzzz")[0], "一");
    assert_eq!(list("gzry")[0], "工作人员");
    let composer = {
        let mut composer = Composer::default();
        composer.set_code(input(), "gzry".into(), &options(), &Learned::default());
        composer
    };
    assert_eq!(composer.page_items()[2].source, Source::Wildcard);
    assert_eq!(list("zgr")[..3], ["中国人", "这个人", "整个人"]);
    assert_eq!(list("gz")[0], "工作");
}

#[test]
fn rare_wubi_characters_do_not_rank_ahead_of_pinyin() {
    let list_with = |code: &str, common_only: bool| -> Vec<String> {
        let mut opts = options();
        opts.common_only = common_only;
        let mut composer = Composer::default();
        composer.set_code(input(), code.into(), &opts, &Learned::default());
        composer.candidates.into_iter().map(|c| c.text).collect()
    };
    // Even with --all-chars (common_only = false), Ext-B / rare Wubi chars go after pinyin.
    for (code, first, rare) in [
        ("hou", "后", "𥄧"),
        ("dui", "对", "𡗜"),
        ("jiu", "就", "𣌢"),
        ("men", "们", "屷"),
        ("tou", "头", "夈"),
        ("liu", "刘", "眔"),
        ("shan", "山", "櫖"),
    ] {
        let all = list_with(code, false);
        assert_eq!(
            all[0],
            first,
            "{code} (all): {:?}",
            &all[..5.min(all.len())]
        );
        assert!(all.iter().any(|text| text == rare), "{code} keeps {rare}");
        let common = list_with(code, true);
        assert_eq!(
            common[0],
            first,
            "{code} (common): {:?}",
            &common[..5.min(common.len())]
        );
    }
    // Simplified common_only also demotes non-GB2312 Wubi chars like 佢 on wang.
    assert_eq!(list_with("wang", true)[0], "网");
}
