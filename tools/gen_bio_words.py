#!/usr/bin/env python3
"""生成生物科研专用词库（参考搜狗生物细胞词库 + 现代生物科研扩充词表）。

输出文件（均写入 dist/，不修改公开仓库中的 data/ 词库）：
1. dist/YiIME-bio-words.txt
   独立生物专用词库，采用 YiIME 原生大词库格式：
   词<TAB>拼音（空格分隔）<TAB>词频<TAB>五笔86词码
2. dist/YiIME-words-with-bio.txt
   在 data/frost/YiIME-words.txt 基础上合入缺失的生物词条（低词频 5~25，不抢日常词首位），
   可直接复制改名为 YiIME-words.txt 替换本机运行时词库。
3. dist/YiIME-bio-curated-import.txt
   现代生物科研高频扩充词表（词<TAB>拼音），可通过 YiIME 设置「导入搜狗/QQ 词库…」
   或 `yiime import` 导入 user_words.txt。

用法：
  python3 tools/gen_bio_words.py
  python3 tools/gen_bio_words.py --offline            # 仅使用已缓存的 dist/bio_sources/
  python3 tools/gen_bio_words.py --audit-polyphones   # 打印含多音字的自动注音词条供校对
"""
from __future__ import annotations

import argparse
import math
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DIST = ROOT / "dist"
CACHE_DIR = DIST / "bio_sources"
CURATED_PATH = ROOT / "tools/bio_curated_terms.txt"

# 来自 zispace/ciku-ime-sogou 的生物/基础医学细胞词库（仅供个人本地使用）
SOURCE_BASE = "https://raw.githubusercontent.com/zispace/ciku-ime-sogou/main/"
SOURCE_FILES = [
    "自然科学/生物/生物词汇大全【官方推荐】.txt",
    "自然科学/生物/细胞生物学词库.txt",
    "自然科学/生物/生物化学常用词汇.txt",
    "自然科学/生物/生物信息学常用词汇.txt",
    "自然科学/生物/遗传学专有名词.txt",
    "自然科学/生物/微生物学常用词汇.txt",
    "自然科学/生物/生物学分类词库.txt",
    "医学医药/解剖学/人体解剖学名词【官方推荐】.txt",
    "医学医药/基础医学/基因.txt",
    "医学医药/基础医学/生理考试神经系统.txt",
]

# 生物科研语境下常见多音字默认读音（单字最高频可能与科研常用读音不同）
BIO_CHAR_PINYIN_OVERRIDE: dict[str, str] = {
    "重": "chong",
    "长": "chang",
    "干": "gan",
    "血": "xue",
    "间": "jian",
    "传": "chuan",
    "转": "zhuan",
    "调": "tiao",
    "核": "he",
    "数": "shu",
    "相": "xiang",
    "行": "xing",
    "黏": "nian",
    "降": "jiang",
    "量": "liang",
    "菌": "jun",
    "率": "lv",
    "绿": "lv",
    "滤": "lv",
    "氯": "lv",
    "落": "luo",
    "系": "xi",
    "纤": "xian",
    "显": "xian",
    "旋": "xuan",
    "选": "xuan",
    "载": "zai",
    "着": "zhuo",
    "折": "zhe",
    "参": "can",
    "差": "cha",
    "度": "du",
    "发": "fa",
    "分": "fen",
    "结": "jie",
    "解": "jie",
    "切": "qie",
    "曲": "qu",
    "散": "san",
    "色": "se",
    "识": "shi",
    "提": "ti",
    "挑": "tiao",
    "吐": "tu",
    "中": "zhong",
    "种": "zhong",
    "轴": "zhou",
    "卡": "ka",
    "模": "mo",
    "磨": "mo",
    "泡": "pao",
    "片": "pian",
    "漂": "piao",
    "屏": "ping",
    "迫": "po",
    "奇": "qi",
    "秘": "mi",
    "埋": "mai",
    "脉": "mai",
    "露": "lu",
    "藏": "zang",
    "单": "dan",
    "强": "qiang",
    "应": "ying",
    "与": "yu",
    "为": "wei",
    "乐": "le",
    "累": "lei",
    "宁": "ning",
    "缩": "suo",
    "弹": "tan",
    "通": "tong",
    "塞": "sai",
    "盛": "sheng",
    "省": "sheng",
    "似": "si",
    "宿": "su",
    "咽": "yan",
    "要": "yao",
    "叶": "ye",
    "扎": "zha",
    "粘": "nian",
    "正": "zheng",
    "只": "zhi",
    "主": "zhu",
    "著": "zhu",
    "作": "zuo",
    "壳": "ke",
    "圈": "quan",
    "角": "jiao",
    "校": "jiao",
    "泊": "bo",
    "薄": "bao",
    "剥": "bo",
    "处": "chu",
    "创": "chuang",
    "倒": "dao",
    "得": "de",
    "地": "di",
    "钉": "ding",
    "都": "dou",
    "恶": "e",
    "缝": "feng",
    "服": "fu",
    "杆": "gan",
    "供": "gong",
    "骨": "gu",
    "冠": "guan",
    "观": "guan",
    "过": "guo",
    "好": "hao",
    "合": "he",
    "和": "he",
    "划": "hua",
    "还": "huan",
    "会": "hui",
    "混": "hun",
    "奇": "qi",
    "辑": "ji",
    "假": "jia",
    "将": "jiang",
    "教": "jiao",
    "禁": "jin",
    "尽": "jin",
    "劲": "jin",
    "卷": "juan",
    "觉": "jue",
    "看": "kan",
    "空": "kong",
    "拉": "la",
    "落": "luo",
    "蒙": "meng",
    "难": "nan",
    "尿": "niao",
    "胖": "pang",
    "铺": "pu",
    "齐": "qi",
    "亲": "qin",
    "任": "ren",
    "撒": "sa",
    "扫": "sao",
    "舍": "she",
    "说": "shuo",
    "率": "lv",
    "拓": "tuo",
    "瓦": "wa",
    "鲜": "xian",
    "削": "xue",
    "压": "ya",
    "燕": "yan",
    "晕": "yun",
    "择": "ze",
    "爪": "zhua",
    "综": "zong",
    "尾": "wei",
}


def is_han(text: str) -> bool:
    return all("\u3400" <= ch <= "\u9fff" or "\U00020000" <= ch <= "\U0002ffff" for ch in text)


def load_wubi_full() -> dict[str, str]:
    full: dict[str, tuple[str, float]] = {}
    body = False
    path = ROOT / "data/wubi/wubi86.dict.yaml"
    for line in path.read_text(encoding="utf-8").splitlines():
        if line == "...":
            body = True
            continue
        if not body or line.startswith("#"):
            continue
        fields = line.split("\t")
        if len(fields) < 2:
            continue
        text, code = fields[0], fields[1]
        if len(text) != 1:
            continue
        try:
            weight = float(fields[2]) if len(fields) > 2 and fields[2] else 0.0
        except ValueError:
            weight = 0.0
        best = full.get(text)
        if best is None or (len(code), weight) > (len(best[0]), best[1]):
            full[text] = (code, weight)
    return {text: code for text, (code, _) in full.items()}


def load_char_pinyin() -> tuple[dict[str, str], dict[str, set[str]]]:
    """从 data/pinyin/pinyin_simp.dict.yaml 构建单字最高频拼音及多音字集合。"""
    best: dict[str, tuple[str, float]] = {}
    all_readings: dict[str, set[str]] = {}
    body = False
    path = ROOT / "data/pinyin/pinyin_simp.dict.yaml"
    for line in path.read_text(encoding="utf-8").splitlines():
        if line == "...":
            body = True
            continue
        if not body or line.startswith("#"):
            continue
        fields = line.split("\t")
        if len(fields) < 2:
            continue
        text, py = fields[0], fields[1].strip().lower().replace("ü", "v")
        if len(text) != 1 or not (py.isascii() and py.isalpha()):
            continue
        try:
            weight = float(fields[2]) if len(fields) > 2 and fields[2] else 0.0
        except ValueError:
            weight = 0.0
        all_readings.setdefault(text, set()).add(py)
        cur = best.get(text)
        if cur is None or weight > cur[1]:
            best[text] = (py, weight)
    char_py = {ch: py for ch, (py, _) in best.items()}
    char_py.update(BIO_CHAR_PINYIN_OVERRIDE)
    return char_py, all_readings


def word_code(word: str, full: dict[str, str]) -> str | None:
    codes = [full.get(ch) for ch in word]
    if len(word) < 2 or any(c is None for c in codes):
        return None
    if len(word) == 2:
        code = codes[0][:2] + codes[1][:2]  # type: ignore[index]
    elif len(word) == 3:
        code = codes[0][:1] + codes[1][:1] + codes[2][:2]  # type: ignore[index]
    else:
        code = codes[0][:1] + codes[1][:1] + codes[2][:1] + codes[-1][:1]  # type: ignore[index]
    return code if len(code) == 4 else None


def normalize_syllables(pinyin: str, word_len: int) -> str | None:
    cleaned = pinyin.strip().lower().replace("ü", "v").replace("'", " ")
    syllables = cleaned.split()
    if len(syllables) != word_len:
        return None
    if not all(s.isascii() and s.isalpha() for s in syllables):
        return None
    return " ".join(syllables)


def fetch_source(rel_path: str, offline: bool) -> Path | None:
    local = CACHE_DIR / rel_path
    if local.is_file():
        return local
    if offline:
        print(f"  [skip offline] {rel_path}")
        return None
    url = SOURCE_BASE + urllib.parse.quote(rel_path)
    req = urllib.request.Request(url, headers={"User-Agent": "yiime-bio-dict"})
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            data = resp.read()
        local.parent.mkdir(parents=True, exist_ok=True)
        local.write_bytes(data)
        print(f"  [downloaded] {rel_path} ({len(data)} bytes)")
        return local
    except Exception as exc:
        print(f"  [warn] failed to download {rel_path}: {exc}")
        return None


def load_curated_terms() -> list[tuple[str, str | None]]:
    terms: list[tuple[str, str | None]] = []
    seen: set[str] = set()
    for raw in CURATED_PATH.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split("\t")
        word = parts[0].strip()
        py = parts[1].strip() if len(parts) >= 2 and parts[1].strip() else None
        if not word or word in seen:
            continue
        seen.add(word)
        terms.append((word, py))
    return terms


CURATED_MARKER = "# --- 以下为现代生物科研补充词条（tools/bio_curated_terms.txt） ---"


def merge_curated_into_frost() -> None:
    """将原创整理的 tools/bio_curated_terms.txt 中缺失词条合入 data/frost/YiIME-words.txt（幂等）。"""
    full = load_wubi_full()
    char_py, _ = load_char_pinyin()
    frost_path = ROOT / "data/frost/YiIME-words.txt"
    raw_lines = frost_path.read_text(encoding="utf-8").splitlines()
    base_lines: list[str] = []
    for line in raw_lines:
        if line == CURATED_MARKER:
            break
        base_lines.append(line)

    existing: set[str] = set()
    for line in base_lines:
        if line and not line.startswith("#"):
            existing.add(line.split("\t", 1)[0])

    added: list[tuple[str, str, int, str]] = []
    seen_new: set[str] = set()
    for word, explicit_py in load_curated_terms():
        if word in existing or word in seen_new:
            continue
        if len(word) < 2 or len(word) > 12 or not is_han(word):
            continue
        if explicit_py:
            py = explicit_py
        else:
            syls = [char_py.get(ch) for ch in word]
            if any(s is None for s in syls):
                continue
            py = " ".join(syls)  # type: ignore[arg-type]
        norm_py = normalize_syllables(py, len(word))
        code = word_code(word, full)
        if not norm_py or not code:
            continue
        seen_new.add(word)
        added.append((word, norm_py, 25, code))

    added.sort(key=lambda item: item[0])
    with frost_path.open("w", encoding="utf-8", newline="\n") as fh:
        for line in base_lines:
            fh.write(line + "\n")
        fh.write(CURATED_MARKER + "\n")
        for word, norm_py, weight, code in added:
            fh.write(f"{word}\t{norm_py}\t{weight}\t{code}\n")
    print(f"已合入 {len(added)} 条现代生物科研词条到 {frost_path.relative_to(ROOT)}。")


def main() -> None:
    parser = argparse.ArgumentParser(description="生成 YiIME 生物科研专用词库")
    parser.add_argument("--offline", action="store_true", help="仅使用本地缓存的源词库")
    parser.add_argument("--audit-polyphones", action="store_true", help="输出自动注音且含多音字的扩充词")
    parser.add_argument(
        "--merge-curated",
        action="store_true",
        help="将 tools/bio_curated_terms.txt 中缺失词条直接合入 data/frost/YiIME-words.txt",
    )
    args = parser.parse_args()
    if args.merge_curated:
        merge_curated_into_frost()
        return

    full = load_wubi_full()
    char_py, all_readings = load_char_pinyin()

    frost_path = ROOT / "data/frost/YiIME-words.txt"
    frost_lines = frost_path.read_text(encoding="utf-8").splitlines()
    frost_pinyin: dict[str, str] = {}
    for line in frost_lines:
        if not line or line.startswith("#"):
            continue
        parts = line.split("\t")
        if len(parts) >= 2:
            frost_pinyin[parts[0]] = parts[1]

    # 收集词条: word -> (pinyin, raw_weight, wubi_code, is_curated)
    entries: dict[str, tuple[str, int, str, bool]] = {}

    def add_entry(word: str, pinyin: str, raw_weight: int, is_curated: bool) -> None:
        if len(word) < 2 or len(word) > 12 or not is_han(word):
            return
        norm_py = normalize_syllables(pinyin, len(word))
        if not norm_py:
            return
        code = word_code(word, full)
        if not code:
            return
        old = entries.get(word)
        if old is None:
            entries[word] = (norm_py, raw_weight, code, is_curated)
        else:
            old_py, old_w, old_c, old_cur = old
            if is_curated and not old_cur:
                entries[word] = (norm_py, max(raw_weight, old_w), code, True)
            elif not old_cur and raw_weight > old_w:
                entries[word] = (norm_py, raw_weight, code, False)

    print("1. 读取参考生物细胞词库...")
    source_count = 0
    for rel in SOURCE_FILES:
        path = fetch_source(rel, args.offline)
        if not path:
            continue
        source_count += 1
        for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
            if not line or line.startswith("#"):
                continue
            parts = line.split("\t")
            if len(parts) < 2:
                continue
            word = parts[0].strip()
            pinyin = parts[1].strip()
            try:
                weight = int(float(parts[2])) if len(parts) >= 3 and parts[2].strip() else 1
            except ValueError:
                weight = 1
            add_entry(word, pinyin, weight, is_curated=False)

    print(f"   已加载 {source_count} 个参考词库，收集 {len(entries)} 条有效词条。")

    print("2. 合入现代生物科研扩充词表...")
    curated_terms = load_curated_terms()
    curated_resolved: list[tuple[str, str]] = []
    curated_added = 0
    unresolved: list[str] = []
    poly_audit: list[tuple[str, str, list[str]]] = []

    for word, explicit_py in curated_terms:
        if explicit_py:
            py = explicit_py
        elif word in frost_pinyin:
            py = frost_pinyin[word]
        elif word in entries:
            py = entries[word][0]
        else:
            syllables = [char_py.get(ch) for ch in word]
            if any(s is None for s in syllables):
                unresolved.append(word)
                continue
            py = " ".join(syllables)  # type: ignore[arg-type]
            polys = [ch for ch in word if len(all_readings.get(ch, set())) > 1]
            if polys:
                poly_audit.append((word, py, polys))

        norm_py = normalize_syllables(py, len(word))
        if not norm_py:
            unresolved.append(word)
            continue
        before = word in entries
        add_entry(word, norm_py, raw_weight=50000, is_curated=True)
        if word in entries:
            curated_resolved.append((word, norm_py))
            if not before:
                curated_added += 1

    print(
        f"   扩充词表共 {len(curated_terms)} 条，成功解析 {len(curated_resolved)} 条，"
        f"其中新增 {curated_added} 条（总计 {len(entries)} 条）。"
    )
    if unresolved:
        print(f"   [warn] 未能解析 {len(unresolved)} 条: {unresolved[:20]}")
    if args.audit_polyphones:
        print(f"   [audit] 自动注音且含多音字的扩充词共 {len(poly_audit)} 条：")
        for w, py, polys in poly_audit:
            print(f"     {w}\t{py}\t({','.join(polys)})")

    # 压缩词频到 5..25，确保严格低于原大词库日常非成语词下限（26）
    def scaled_weight(raw: int, is_curated: bool) -> int:
        if is_curated:
            return 25
        if raw <= 0:
            return 5
        return max(5, min(24, int(5 + math.log10(raw + 1) * 4)))

    DIST.mkdir(parents=True, exist_ok=True)

    # 输出 1: 独立生物专用词库（YiIME 原生格式）
    bio_out = DIST / "YiIME-bio-words.txt"
    ranked_bio = sorted(
        entries.items(),
        key=lambda kv: (-scaled_weight(kv[1][1], kv[1][3]), -kv[1][1], kv[0]),
    )
    with bio_out.open("w", encoding="utf-8", newline="\n") as fh:
        fh.write(
            "# YiIME 生物科研专用词库：词<TAB>拼音<TAB>词频<TAB>五笔86词码。\n"
            "# 参考 zispace/ciku-ime-sogou 生物/基础医学细胞词库 + 现代生物科研扩充词表，仅供个人本地使用。\n"
        )
        for word, (py, raw_w, code, is_cur) in ranked_bio:
            fh.write(f"{word}\t{py}\t{scaled_weight(raw_w, is_cur)}\t{code}\n")

    # 输出 2: 精简扩充词表（可直接用 GUI 导入搜狗/QQ 词库）
    import_out = DIST / "YiIME-bio-curated-import.txt"
    with import_out.open("w", encoding="utf-8", newline="\n") as fh:
        fh.write("# 现代生物科研高频词表（可通过 YiIME 设置「导入搜狗/QQ 词库…」导入）\n")
        for word, norm_py in curated_resolved:
            fh.write(f"{word}\t{norm_py}\n")

    # 输出 3: 与主大词库合并后的即用版本 dist/YiIME-words-with-bio.txt
    existing_words = set(frost_pinyin.keys())
    new_for_frost = [
        (word, py, scaled_weight(raw_w, is_cur), code)
        for word, (py, raw_w, code, is_cur) in ranked_bio
        if word not in existing_words
    ]

    merged_out = DIST / "YiIME-words-with-bio.txt"
    with merged_out.open("w", encoding="utf-8", newline="\n") as fh:
        for line in frost_lines:
            fh.write(line + "\n")
        fh.write("# --- 以下为生物科研专用补充词条 ---\n")
        for word, py, w, code in new_for_frost:
            fh.write(f"{word}\t{py}\t{w}\t{code}\n")

    print("3. 生成完成：")
    print(f"   - {bio_out.relative_to(ROOT)}: {len(ranked_bio)} 条 ({bio_out.stat().st_size:,} bytes)")
    print(f"   - {import_out.relative_to(ROOT)}: {len(curated_resolved)} 条 ({import_out.stat().st_size:,} bytes)")
    print(
        f"   - {merged_out.relative_to(ROOT)}: 原 {len(existing_words)} + 新增 {len(new_for_frost)} = "
        f"{len(existing_words) + len(new_for_frost)} 条 ({merged_out.stat().st_size:,} bytes)"
    )


if __name__ == "__main__":
    main()
