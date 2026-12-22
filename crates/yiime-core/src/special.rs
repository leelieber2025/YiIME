//! Quick date/time (`rq`/`sj`/`vrq`/`vsj`) and scientific/Greek symbol candidates (`vxl`, `vfh`,
//! `vjt`, `vsb`, `va`..`vo`). Appended after dictionary candidates so normal Wubi/Pinyin words
//! always stay first.

#[cfg(not(windows))]
use std::time::{SystemTime, UNIX_EPOCH};

/// Local calendar date and clock time for quick date/time candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalDateTime {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
}

/// Returns the current local date and time using OS primitives (zero external crate dependencies).
pub fn local_now() -> LocalDateTime {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct SystemTimeWin {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }
        unsafe extern "system" {
            fn GetLocalTime(lp_system_time: *mut SystemTimeWin);
        }
        let mut st = SystemTimeWin {
            year: 1970,
            month: 1,
            day_of_week: 0,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0,
            milliseconds: 0,
        };
        unsafe { GetLocalTime(&mut st) };
        LocalDateTime {
            year: st.year as i32,
            month: st.month as u8,
            day: st.day as u8,
            hour: st.hour as u8,
            minute: st.minute as u8,
        }
    }
    #[cfg(unix)]
    {
        #[repr(C)]
        struct Tm {
            tm_sec: i32,
            tm_min: i32,
            tm_hour: i32,
            tm_mday: i32,
            tm_mon: i32,
            tm_year: i32,
            tm_wday: i32,
            tm_yday: i32,
            tm_isdst: i32,
            tm_gmtoff: isize,
            tm_zone: *const i8,
        }
        unsafe extern "C" {
            fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
        }
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let mut tm = Tm {
            tm_sec: 0,
            tm_min: 0,
            tm_hour: 0,
            tm_mday: 1,
            tm_mon: 0,
            tm_year: 70,
            tm_wday: 0,
            tm_yday: 0,
            tm_isdst: 0,
            tm_gmtoff: 0,
            tm_zone: std::ptr::null(),
        };
        let ptr = unsafe { localtime_r(&secs, &mut tm) };
        if ptr.is_null() {
            return LocalDateTime {
                year: 1970,
                month: 1,
                day: 1,
                hour: 0,
                minute: 0,
            };
        }
        LocalDateTime {
            year: tm.tm_year + 1900,
            month: (tm.tm_mon + 1) as u8,
            day: tm.tm_mday as u8,
            hour: tm.tm_hour as u8,
            minute: tm.tm_min as u8,
        }
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = (SystemTime::now(), UNIX_EPOCH);
        LocalDateTime {
            year: 1970,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
        }
    }
}

use crate::shuangpin::Shuangpin;

/// Whether `code` is a dynamic date/time trigger (`rq`, `sj`, `riqi`, `shijian`, `vrq`, `vsj`).
pub fn is_datetime_code(code: &str) -> bool {
    matches!(code, "rq" | "riqi" | "vrq" | "sj" | "shijian" | "vsj")
}

/// Whether `(code, word)` is a dynamically generated date/time candidate (which must not be
/// recorded by auto-learning, or yesterday's date would stick at #1).
pub fn is_datetime_candidate(code: &str, word: &str) -> bool {
    is_datetime_code(code) && word.bytes().any(|b| b.is_ascii_digit())
}

/// Quick date/time and scientific/Greek symbol candidates for `code` at `dt`.
pub fn special_candidates_at(code: &str, dt: LocalDateTime) -> Vec<String> {
    special_candidates_at_mode(code, dt, None)
}

/// Quick date/time and scientific/Greek symbol candidates for `code` at `dt`, skipping codes that
/// conflict with valid Shuangpin syllables when `shuangpin` is active (e.g. Xiaohe `vs` = zhong,
/// `sj` = san; non-conflicting `vrq`, `vsj`, `vxl`, `vfh`, `vjt`, `vsb` remain available).
pub fn special_candidates_at_mode(
    code: &str,
    dt: LocalDateTime,
    shuangpin: Option<Shuangpin>,
) -> Vec<String> {
    if shuangpin.is_some() && code.len() < 3 {
        return Vec::new();
    }
    let static_list: &[&str] = match code {
        "rq" | "riqi" | "vrq" => {
            return vec![
                format!("{:04}-{:02}-{:02}", dt.year, dt.month, dt.day),
                format!("{}年{}月{}日", dt.year, dt.month, dt.day),
                format!("{:04}/{:02}/{:02}", dt.year, dt.month, dt.day),
            ];
        }
        "sj" | "shijian" | "vsj" => {
            return vec![
                format!("{:02}:{:02}", dt.hour, dt.minute),
                format!(
                    "{:04}-{:02}-{:02} {:02}:{:02}",
                    dt.year, dt.month, dt.day, dt.hour, dt.minute
                ),
            ];
        }
        "vxl" | "xila" => &[
            "α", "β", "γ", "δ", "ε", "ζ", "η", "θ", "κ", "λ", "μ", "ν", "π", "ρ", "σ", "τ", "φ",
            "ω", "Δ", "Σ", "Ω",
        ],
        "vfh" | "fuhao" => &[
            "±", "×", "÷", "≥", "≤", "≈", "≠", "°", "℃", "‰", "²", "³", "↑", "↓", "→", "←", "↔",
            "∞", "√",
        ],
        "vjt" | "jiantou" => &["→", "←", "↑", "↓", "↔", "⇒", "⇐", "⇔", "↗", "↘"],
        "vsb" | "shangbiao" => &[
            "²", "³", "¹", "⁰", "⁺", "⁻", "₀", "₁", "₂", "₃", "₄", "₅", "₆", "₇", "₈", "₉",
        ],
        "va" => &["α", "Α"],
        "vb" => &["β", "Β"],
        "vg" => &["γ", "Γ"],
        "vd" => &["δ", "Δ", "°"],
        "ve" => &["ε", "Ε"],
        "vz" => &["ζ", "Ζ"],
        "vt" => &["θ", "τ", "Θ"],
        "vk" => &["κ", "Κ"],
        "vl" => &["λ", "Λ"],
        "vm" => &["μ", "Μ"],
        "vp" => &["π", "φ", "Π", "Φ", "±"],
        "vr" => &["ρ", "Ρ"],
        "vs" => &["σ", "Σ"],
        "vo" => &["ω", "Ω"],
        "vc" => &["℃", "°"],
        "vf" => &["±", "×", "÷", "≥", "≤", "≈", "≠"],
        _ => return Vec::new(),
    };
    static_list.iter().map(|s| (*s).to_owned()).collect()
}

/// Quick date/time and scientific/Greek symbol candidates using the current local clock.
pub fn special_candidates(code: &str) -> Vec<String> {
    special_candidates_at_mode(code, local_now(), None)
}

/// Quick date/time and scientific/Greek symbol candidates for the active input mode.
pub fn special_candidates_for_mode(code: &str, shuangpin: Option<Shuangpin>) -> Vec<String> {
    special_candidates_at_mode(code, local_now(), shuangpin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn date_time_and_scientific_symbols() {
        let dt = LocalDateTime {
            year: 2026,
            month: 12,
            day: 8,
            hour: 10,
            minute: 5,
        };
        assert_eq!(
            special_candidates_at("rq", dt),
            vec!["2026-12-08", "2026年12月8日", "2026/12/08"]
        );
        assert_eq!(
            special_candidates_at("vsj", dt),
            vec!["10:05", "2026-12-08 10:05"]
        );
        assert!(special_candidates_at("vxl", dt).contains(&"α".to_owned()));
        assert!(special_candidates_at("vm", dt).contains(&"μ".to_owned()));
        assert!(special_candidates_at("vc", dt).contains(&"℃".to_owned()));
        assert!(special_candidates_at("vfh", dt).contains(&"±".to_owned()));
        assert!(special_candidates_at("hello", dt).is_empty());
        // Shuangpin skips conflicting 2-letter codes (`vs`, `sj`, `rq`) while keeping `vrq`/`vsj`/`vxl`.
        assert!(special_candidates_at_mode("vs", dt, Some(Shuangpin::Xiaohe)).is_empty());
        assert!(special_candidates_at_mode("sj", dt, Some(Shuangpin::Xiaohe)).is_empty());
        assert!(special_candidates_at_mode("rq", dt, Some(Shuangpin::Xiaohe)).is_empty());
        assert!(!special_candidates_at_mode("vrq", dt, Some(Shuangpin::Xiaohe)).is_empty());
        assert!(!special_candidates_at_mode("vsj", dt, Some(Shuangpin::Xiaohe)).is_empty());
        assert!(!special_candidates_at_mode("vxl", dt, Some(Shuangpin::Xiaohe)).is_empty());
    }
}
