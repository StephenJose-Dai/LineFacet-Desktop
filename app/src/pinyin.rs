//! Find contacts from the digits of the keypad, like the phone: 97 and 94264726 both find 张三 (the same
//! pinyin table as Android, assets/pinyin.bin). Numbers match too.

use std::sync::OnceLock;

const FIRST: u32 = 0x4e00;
const LAST: u32 = 0x9fa5;
const KEYS: &[u8] = b"22233344455566677778889999";
static TABLE: &[u8] = include_bytes!("../assets/pinyin.bin");

struct Pinyin {
    syllables: Vec<String>,
    offset: usize,
}

fn digits(latin: &str) -> String {
    latin
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() {
                KEYS[(c as u8 - b'a') as usize] as char
            } else {
                c
            }
        })
        .collect()
}

fn table() -> &'static Pinyin {
    static P: OnceLock<Pinyin> = OnceLock::new();
    P.get_or_init(|| {
        let line = TABLE.iter().position(|b| *b == b'\n').unwrap_or(0);
        let syllables = String::from_utf8_lossy(&TABLE[..line])
            .split(' ')
            .map(digits)
            .collect();
        Pinyin {
            syllables,
            offset: line + 1,
        }
    })
}

/// One entry per Chinese character or Latin word, with all its readings as keypad digits.
fn parts(name: &str) -> Vec<Vec<String>> {
    let p = table();
    let mut out = Vec::new();
    let mut word = String::new();
    for c in name.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_alphanumeric() {
            word.push(c);
            continue;
        }
        if !word.is_empty() {
            out.push(vec![digits(&word)]);
            word.clear();
        }
        let u = c as u32;
        if !(FIRST..=LAST).contains(&u) {
            continue;
        }
        let mut r: Vec<String> = Vec::new();
        for i in 0..3 {
            let at = p.offset + (((u - FIRST) as usize) * 3 + i) * 2;
            let v = match TABLE.get(at..at + 2) {
                Some(b) => ((b[0] as usize) << 8) | b[1] as usize,
                None => 0,
            };
            if v > 0 {
                if let Some(s) = p.syllables.get(v - 1) {
                    if !r.contains(s) {
                        r.push(s.clone());
                    }
                }
            }
        }
        if !r.is_empty() {
            out.push(r);
        }
    }
    out
}

fn follow(p: &[Vec<String>], at: usize, typed: &str) -> usize {
    if at == p.len() {
        return 0;
    }
    let mut best = 0;
    for r in &p[at] {
        if r.starts_with(typed) {
            best = best.max(at + 1);
        }
        if typed.starts_with(r.as_str()) && typed.len() > r.len() {
            best = best.max(follow(p, at + 1, &typed[r.len()..]));
        }
        if r.len() > 1 && typed.len() > 1 && typed.as_bytes()[0] == r.as_bytes()[0] {
            best = best.max(follow(p, at + 1, &typed[1..]));
        }
    }
    best
}

/// 0 = no match; higher is better (from the start of the name, the whole name).
pub fn score(name: &str, typed: &str) -> u32 {
    if typed.is_empty() || !typed.bytes().all(|b| (b'2'..=b'9').contains(&b)) {
        return 0;
    }
    let p = parts(name);
    for from in 0..p.len() {
        let end = follow(&p, from, typed);
        if end > 0 {
            return if from == 0 {
                if end == p.len() {
                    3
                } else {
                    2
                }
            } else {
                1
            };
        }
    }
    0
}

/// Best contacts for what is typed: (name, number), at most 20 (Android's DialSearch).
pub fn find(contacts: &[crate::records::Contact], typed: &str) -> Vec<(String, String)> {
    let key = linefacet_engine::block::key(typed);
    if key.is_empty() {
        return Vec::new();
    }
    let mut hits: Vec<(u32, String, String)> = Vec::new();
    for c in contacts {
        let by_name = score(&c.name, typed) * 2;
        for n in &c.numbers {
            let k = linefacet_engine::block::key(n);
            let s = if k == key {
                10
            } else if k.starts_with(&key) {
                4
            } else if key.len() > 1 && k.contains(&key) {
                1
            } else {
                0
            };
            let s = s.max(by_name);
            if s > 0 {
                hits.push((s, c.name.clone(), n.clone()));
            }
        }
    }
    hits.sort_by(|a, b| b.0.cmp(&a.0));
    hits.into_iter().take(20).map(|(_, a, b)| (a, b)).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn keypad_finds_names() {
        assert_eq!(super::score("张三", "97"), 3);
        assert_eq!(super::score("张三", "94264726"), 3);
        assert_eq!(super::score("张三", "9426"), 2);
        assert_eq!(super::score("张三", "72"), 1);
        assert_eq!(super::score("张三", "55"), 0);
        assert_eq!(super::score("Tom Li", "866"), 2);
    }
}
