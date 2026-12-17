// SPDX-License-Identifier: GPL-3.0-or-later
//! Arabic text for the overlay (0.24.0): joining (each letter's isolated, initial, medial or final
//! form, from Unicode's Arabic Presentation Forms-B), the lam-alef ligatures, and the order of a
//! mixed Arabic and Latin line on screen (a simplified Unicode bidi: Arabic runs right to left,
//! Latin words and numbers left to right inside them, brackets mirrored).
//!
//! The font atlas bakes the presentation forms, so after [`visual`] each character is one glyph
//! drawn left to right. Text with no Arabic letter comes back unchanged and costs one scan.
//!
//! shortcut: this covers the basic Arabic letters (U+0621..U+064A), harakat and Arabic digits;
//! Persian/Urdu letters (U+067E, U+0686, U+06AF, ...) are drawn isolated. Upgrade to a full
//! shaper (rustybuzz) with the Cairo font, which needs its file.

use std::borrow::Cow;

/// How a letter joins its neighbours.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Join {
    /// Joins nothing (hamza, Latin, spaces).
    None,
    /// Joins only the letter before it (alef, dal, ra, waw, ...): isolated and final forms.
    Right,
    /// Joins both sides: all four forms.
    Dual,
    /// Tatweel: joins both sides, has no forms of its own.
    Causing,
    /// Harakat: skipped when deciding joins.
    Transparent,
}

/// `(letter, isolated, final, initial, medial)`; 0 = no such form.
const FORMS: &[(u32, u32, u32, u32, u32)] = &[
    (0x0621, 0xFE80, 0, 0, 0),
    (0x0622, 0xFE81, 0xFE82, 0, 0),
    (0x0623, 0xFE83, 0xFE84, 0, 0),
    (0x0624, 0xFE85, 0xFE86, 0, 0),
    (0x0625, 0xFE87, 0xFE88, 0, 0),
    (0x0626, 0xFE89, 0xFE8A, 0xFE8B, 0xFE8C),
    (0x0627, 0xFE8D, 0xFE8E, 0, 0),
    (0x0628, 0xFE8F, 0xFE90, 0xFE91, 0xFE92),
    (0x0629, 0xFE93, 0xFE94, 0, 0),
    (0x062A, 0xFE95, 0xFE96, 0xFE97, 0xFE98),
    (0x062B, 0xFE99, 0xFE9A, 0xFE9B, 0xFE9C),
    (0x062C, 0xFE9D, 0xFE9E, 0xFE9F, 0xFEA0),
    (0x062D, 0xFEA1, 0xFEA2, 0xFEA3, 0xFEA4),
    (0x062E, 0xFEA5, 0xFEA6, 0xFEA7, 0xFEA8),
    (0x062F, 0xFEA9, 0xFEAA, 0, 0),
    (0x0630, 0xFEAB, 0xFEAC, 0, 0),
    (0x0631, 0xFEAD, 0xFEAE, 0, 0),
    (0x0632, 0xFEAF, 0xFEB0, 0, 0),
    (0x0633, 0xFEB1, 0xFEB2, 0xFEB3, 0xFEB4),
    (0x0634, 0xFEB5, 0xFEB6, 0xFEB7, 0xFEB8),
    (0x0635, 0xFEB9, 0xFEBA, 0xFEBB, 0xFEBC),
    (0x0636, 0xFEBD, 0xFEBE, 0xFEBF, 0xFEC0),
    (0x0637, 0xFEC1, 0xFEC2, 0xFEC3, 0xFEC4),
    (0x0638, 0xFEC5, 0xFEC6, 0xFEC7, 0xFEC8),
    (0x0639, 0xFEC9, 0xFECA, 0xFECB, 0xFECC),
    (0x063A, 0xFECD, 0xFECE, 0xFECF, 0xFED0),
    (0x0641, 0xFED1, 0xFED2, 0xFED3, 0xFED4),
    (0x0642, 0xFED5, 0xFED6, 0xFED7, 0xFED8),
    (0x0643, 0xFED9, 0xFEDA, 0xFEDB, 0xFEDC),
    (0x0644, 0xFEDD, 0xFEDE, 0xFEDF, 0xFEE0),
    (0x0645, 0xFEE1, 0xFEE2, 0xFEE3, 0xFEE4),
    (0x0646, 0xFEE5, 0xFEE6, 0xFEE7, 0xFEE8),
    (0x0647, 0xFEE9, 0xFEEA, 0xFEEB, 0xFEEC),
    (0x0648, 0xFEED, 0xFEEE, 0, 0),
    (0x0649, 0xFEEF, 0xFEF0, 0, 0),
    (0x064A, 0xFEF1, 0xFEF2, 0xFEF3, 0xFEF4),
];

/// Lam followed by these alefs makes one ligature: `(alef, isolated, final)`.
const LAM_ALEF: &[(u32, u32, u32)] = &[(0x0622, 0xFEF5, 0xFEF6), (0x0623, 0xFEF7, 0xFEF8), (0x0625, 0xFEF9, 0xFEFA), (0x0627, 0xFEFB, 0xFEFC)];

const LAM: char = '\u{0644}';

fn forms(c: char) -> Option<(u32, u32, u32, u32)> {
    let u = c as u32;
    FORMS.binary_search_by_key(&u, |f| f.0).ok().map(|i| (FORMS[i].1, FORMS[i].2, FORMS[i].3, FORMS[i].4))
}

fn join(c: char) -> Join {
    match c {
        '\u{0640}' => Join::Causing,
        '\u{064B}'..='\u{0652}' | '\u{0670}' => Join::Transparent,
        _ => match forms(c) {
            Some((_, _, 0, _)) => Join::Right,
            Some(_) => Join::Dual,
            None => Join::None,
        },
    }
}

fn joins_after(j: Join) -> bool {
    matches!(j, Join::Dual | Join::Causing)
}

fn joins_before(j: Join) -> bool {
    matches!(j, Join::Dual | Join::Right | Join::Causing)
}

/// Is `c` written right to left (an Arabic letter or one of its forms)?
pub fn is_rtl(c: char) -> bool {
    matches!(c, '\u{0600}'..='\u{065F}' | '\u{066A}'..='\u{06EF}' | '\u{06FA}'..='\u{06FF}' | '\u{0750}'..='\u{077F}' | '\u{FB50}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFF}')
}

/// Does `text` hold any Arabic letter (so it needs [`visual`])?
pub fn has_rtl(text: &str) -> bool {
    text.chars().any(is_rtl)
}

/// Each letter in the form its neighbours ask for, lam-alef joined; logical order kept.
pub fn shape(text: &str) -> String {
    let cs: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() * 2);
    // The nearest non-transparent neighbour on each side.
    let prev_of = |i: usize| cs[..i].iter().rev().copied().find(|&c| join(c) != Join::Transparent);
    let next_of = |i: usize| cs[i + 1..].iter().copied().find(|&c| join(c) != Join::Transparent);
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        let j = join(c);
        if j == Join::None || j == Join::Transparent || j == Join::Causing {
            out.push(c);
            i += 1;
            continue;
        }
        let after_joiner = prev_of(i).is_some_and(|p| joins_after(join(p)));
        // Lam + alef: one ligature (it joins only what comes before).
        if c == LAM
            && let Some(k) = cs[i + 1..].iter().position(|&n| join(n) != Join::Transparent).map(|k| i + 1 + k)
            && let Some(&(_, iso, fin)) = LAM_ALEF.iter().find(|l| l.0 == cs[k] as u32)
        {
            out.push(char::from_u32(if after_joiner { fin } else { iso }).unwrap_or(c));
            // Harakat between them stay after the ligature.
            out.extend(cs[i + 1..k].iter());
            i = k + 1;
            continue;
        }
        let before = after_joiner && joins_before(j);
        let after = joins_after(j) && next_of(i).is_some_and(|n| joins_before(join(n)));
        let Some((iso, fin, ini, med)) = forms(c) else {
            out.push(c);
            i += 1;
            continue;
        };
        let f = match (before, after) {
            (true, true) if med != 0 => med,
            (true, _) if fin != 0 => fin,
            (false, true) if ini != 0 => ini,
            _ => iso,
        };
        out.push(char::from_u32(f).unwrap_or(c));
        i += 1;
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    L,
    R,
    /// Digits (ASCII or Arabic-Indic): always drawn left to right.
    Num,
    N,
}

fn class(c: char) -> Class {
    if c.is_ascii_digit() || matches!(c, '\u{0660}'..='\u{0669}' | '\u{06F0}'..='\u{06F9}') {
        Class::Num
    } else if is_rtl(c) {
        Class::R
    } else if c.is_alphabetic() {
        Class::L
    } else {
        Class::N
    }
}

fn mirror(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        _ => c,
    }
}

/// The line as drawn left to right: shaped, then reordered (a simplified Unicode bidi).
/// `rtl`: the paragraph's direction (`None`: from its first letter). Unchanged without Arabic.
pub fn visual(text: &str, rtl: Option<bool>) -> Cow<'_, str> {
    if !has_rtl(text) {
        return Cow::Borrowed(text);
    }
    let shaped: Vec<char> = shape(text).chars().collect();
    let cls: Vec<Class> = shaped.iter().map(|&c| class(c)).collect();
    let para_rtl = rtl.unwrap_or_else(|| cls.iter().find(|c| matches!(c, Class::L | Class::R)).is_none_or(|c| *c == Class::R));
    let base: u8 = u8::from(para_rtl);
    // Strong direction of each character: numbers count as right to left for their neighbours
    // (Unicode's N1), neutrals take their neighbours' direction when both agree.
    let strong = |c: Class| match c {
        Class::L => Some(false),
        Class::R | Class::Num => Some(true),
        Class::N => None,
    };
    let n = shaped.len();
    let mut levels = vec![base; n];
    for i in 0..n {
        levels[i] = match cls[i] {
            Class::L => {
                if para_rtl {
                    2
                } else {
                    0
                }
            }
            Class::R => 1,
            Class::Num => {
                // Left to right inside an Arabic run; plain in a Latin one.
                let after_r = cls[..i].iter().rev().find_map(|&c| match c {
                    Class::L => Some(false),
                    Class::R => Some(true),
                    _ => None,
                });
                if para_rtl || after_r == Some(true) { 2 } else { 0 }
            }
            Class::N => {
                let before = cls[..i].iter().rev().find_map(|&c| strong(c)).unwrap_or(para_rtl);
                let after = cls[i + 1..].iter().find_map(|&c| strong(c)).unwrap_or(para_rtl);
                let r = if before == after { before } else { para_rtl };
                match (r, para_rtl) {
                    (true, _) => 1,
                    (false, true) => 2,
                    (false, false) => 0,
                }
            }
        };
    }
    // Separators inside a number ("1,250.5", "12:30") and signs on it ("$12", "50%") stay with it
    // (Unicode's W4/W5), so "$1,250,000" never breaks into reversed pieces.
    for i in 0..n {
        if cls[i] != Class::N {
            continue;
        }
        let num = |j: Option<usize>| j.filter(|&j| j < n && cls[j] == Class::Num);
        let (prev, next) = (num(i.checked_sub(1)), num(Some(i + 1)));
        let c = shaped[i];
        let joins = match c {
            ',' | '.' | ':' | '/' => prev.and(next),
            '$' | '%' | '+' | '-' | '#' | '€' | '£' => next.or(prev),
            _ => None,
        };
        if let Some(j) = joins {
            levels[i] = levels[j];
        }
    }
    // Spaces at the end of the line keep the paragraph's level (Unicode's L1).
    for i in (0..n).rev() {
        if shaped[i].is_whitespace() {
            levels[i] = base;
        } else {
            break;
        }
    }
    // Unicode's L2: from the highest level down to 1, reverse every run at that level or above.
    let mut order: Vec<usize> = (0..n).collect();
    let top = levels.iter().copied().max().unwrap_or(0);
    for lvl in (1..=top).rev() {
        let mut i = 0;
        while i < n {
            if levels[order[i]] >= lvl {
                let start = i;
                while i < n && levels[order[i]] >= lvl {
                    i += 1;
                }
                order[start..i].reverse();
            } else {
                i += 1;
            }
        }
    }
    Cow::Owned(order.iter().map(|&k| if levels[k] % 2 == 1 { mirror(shaped[k]) } else { shaped[k] }).collect())
}

/// Every character [`visual`] can produce for Arabic text, for the font atlas.
pub fn atlas_chars() -> Vec<char> {
    let mut v: Vec<char> = Vec::new();
    for f in FORMS {
        for u in [f.1, f.2, f.3, f.4] {
            if u != 0 {
                v.extend(char::from_u32(u));
            }
        }
    }
    for l in LAM_ALEF {
        v.extend(char::from_u32(l.1));
        v.extend(char::from_u32(l.2));
    }
    // Harakat, tatweel, Arabic digits and punctuation.
    v.extend(('\u{064B}'..='\u{0652}').chain('\u{0660}'..='\u{0669}'));
    v.extend(['\u{0640}', '\u{060C}', '\u{061B}', '\u{061F}', '\u{066A}', '\u{066B}', '\u{066C}']);
    v
}

#[cfg(test)]
mod tests {
    #[test]
    fn numbers_with_separators_stay_whole_in_arabic() {
        for (text, num) in [("البنك $1,250,000", "$1,250,000"), ("الوقت 12:30", "12:30"), ("خصم 50%", "50%"), ("المال $12,450 والبنك $20", "$12,450")] {
            let v = visual(text, Some(true));
            assert!(v.contains(num), "{text} -> {v}");
        }
    }

    use super::*;

    fn hex(s: &str) -> Vec<u32> {
        s.chars().map(|c| c as u32).collect()
    }

    #[test]
    fn letters_take_their_joined_forms() {
        // سلام: seen initial, lam-alef final (joined to seen), meem final... meem is final? no:
        // س(initial) لا(final ligature) م(isolated: alef joins nothing after it).
        assert_eq!(hex(&shape("سلام")), [0xFEB3, 0xFEFC, 0xFEE1]);
        // بيت: initial, medial, final.
        assert_eq!(hex(&shape("بيت")), [0xFE91, 0xFEF4, 0xFE96]);
        // دار: dal joins nothing after it, so alef is isolated; ra after alef is isolated too.
        assert_eq!(hex(&shape("دار")), [0xFEA9, 0xFE8D, 0xFEAD]);
        // Harakat do not break a join: بَت still joins.
        assert_eq!(hex(&shape("بَت")), [0xFE91, 0x064E, 0xFE96]);
        // A lone lam-alef is the isolated ligature.
        assert_eq!(hex(&shape("لا")), [0xFEFB]);
        // Latin is untouched.
        assert_eq!(shape("Vice Link"), "Vice Link");
    }

    #[test]
    fn mixed_lines_read_right_to_left_with_latin_and_numbers_left_to_right() {
        assert_eq!(visual("Server 1", None), "Server 1", "no Arabic: unchanged");
        // "بيت" alone: the shaped letters reversed.
        assert_eq!(hex(&visual("بيت", None)), [0xFE96, 0xFEF4, 0xFE91]);
        // Arabic, a Latin word, Arabic: the Latin word keeps its order in the middle.
        let v = visual("ب Vice ت", None);
        let s: String = v.chars().collect();
        assert!(s.contains("Vice"), "{s:?}");
        assert_eq!(s.chars().next(), Some('\u{FE95}'), "ta (last logically) is drawn first: {s:?}");
        assert_eq!(s.chars().last(), Some('\u{FE8F}'), "ba (first logically) is drawn last");
        // Numbers stay left to right inside Arabic.
        let s: String = visual("ب 123", None).chars().collect();
        assert!(s.starts_with("123"), "{s:?}");
        // Brackets are mirrored in Arabic.
        let s: String = visual("(ب)", Some(true)).chars().collect();
        assert_eq!(s, "(\u{FE8F})");
        // A Latin paragraph with one Arabic word: the Latin stays put.
        let s: String = visual("Host: بيت", Some(false)).chars().collect();
        assert!(s.starts_with("Host: "), "{s:?}");
    }

    #[test]
    fn atlas_has_every_form() {
        let chars = atlas_chars();
        for t in ["سلام عليكم", "مرحبا بك في فايس لينك", "لأن", "إلى", "آخر"] {
            for c in shape(t).chars() {
                assert!(c == ' ' || chars.contains(&c), "{c:?} of {t}");
            }
        }
    }
}
