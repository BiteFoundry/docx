//! Minimal Korean 2-beolsik Hangul Unicode (U+AC00) inline composer for live Sixel preedit.

const CHOSEONG: [char; 19] = [
    'ㄱ', 'ㄲ', 'ㄴ', 'ㄷ', 'ㄸ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅃ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅉ', 'ㅊ', 'ㅋ',
    'ㅌ', 'ㅍ', 'ㅎ',
];
const JUNGSEONG: [char; 21] = [
    'ㅏ', 'ㅐ', 'ㅑ', 'ㅒ', 'ㅓ', 'ㅔ', 'ㅕ', 'ㅖ', 'ㅗ', 'ㅘ', 'ㅙ', 'ㅚ', 'ㅛ', 'ㅜ', 'ㅝ', 'ㅞ',
    'ㅟ', 'ㅠ', 'ㅡ', 'ㅢ', 'ㅣ',
];
const JONGSEONG: [char; 28] = [
    '\0', 'ㄱ', 'ㄲ', 'ㄳ', 'ㄴ', 'ㄵ', 'ㄶ', 'ㄷ', 'ㄹ', 'ㄺ', 'ㄻ', 'ㄼ', 'ㄽ', 'ㄾ', 'ㄿ', 'ㅀ',
    'ㅁ', 'ㅂ', 'ㅄ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅊ', 'ㅋ', 'ㅌ', 'ㅍ', 'ㅎ',
];

#[derive(Debug, Default, Clone)]
pub struct HangulComposer {
    l: Option<usize>,
    v: Option<usize>,
    t: Option<usize>,
}

#[derive(Debug, Default)]
pub struct ComposeResult {
    pub committed: String,
    pub preedit: Option<char>,
}

impl HangulComposer {
    pub fn is_composing(&self) -> bool {
        self.l.is_some() || self.v.is_some()
    }

    pub fn current_char(&self) -> Option<char> {
        match (self.l, self.v, self.t) {
            (Some(l), Some(v), t) => {
                let code = 0xAC00 + (l * 21 + v) * 28 + t.unwrap_or(0);
                char::from_u32(code as u32)
            }
            (Some(l), None, _) => Some(CHOSEONG[l]),
            (None, Some(v), _) => Some(JUNGSEONG[v]),
            _ => None,
        }
    }

    pub fn flush(&mut self) -> Option<char> {
        let ch = self.current_char();
        self.l = None;
        self.v = None;
        self.t = None;
        ch
    }

    /// Removes one jamo from the active syllable. Returns `true` if handled (still or was composing).
    pub fn backspace(&mut self) -> bool {
        if !self.is_composing() {
            return false;
        }
        if let Some(t) = self.t {
            self.t = split_jong(t).map(|(a, _)| a);
        } else if let Some(v) = self.v {
            self.v = split_jung(v).map(|(a, _)| a);
        } else {
            self.l = None;
        }
        true
    }

    /// Feeds one ASCII QWERTY key into the 2-beolsik automaton. Returns `None` if `ch` is not a Hangul key.
    pub fn push_ascii(&mut self, ch: char) -> Option<ComposeResult> {
        let jamo = ascii_to_jamo(ch)?;
        let mut committed = String::new();
        if let Some(v_idx) = JUNGSEONG.iter().position(|&c| c == jamo) {
            match (self.l, self.v, self.t) {
                (None, None, _) => self.v = Some(v_idx),
                (None, Some(prev_v), _) => {
                    if let Some(comb) = combine_jung(prev_v, v_idx) {
                        self.v = Some(comb);
                    } else {
                        if let Some(c) = self.flush() {
                            committed.push(c);
                        }
                        self.v = Some(v_idx);
                    }
                }
                (Some(_), None, _) => self.v = Some(v_idx),
                (Some(_), Some(prev_v), None) => {
                    if let Some(comb) = combine_jung(prev_v, v_idx) {
                        self.v = Some(comb);
                    } else {
                        if let Some(c) = self.flush() {
                            committed.push(c);
                        }
                        self.v = Some(v_idx);
                    }
                }
                (Some(_), Some(_), Some(t_idx)) => {
                    if let Some((stay_t, move_l_jamo)) = split_jong_to_cho(t_idx) {
                        self.t = Some(stay_t);
                        if let Some(c) = self.flush() {
                            committed.push(c);
                        }
                        self.l = CHOSEONG.iter().position(|&c| c == move_l_jamo);
                        self.v = Some(v_idx);
                    } else {
                        let move_jamo = JONGSEONG[t_idx];
                        self.t = None;
                        if let Some(c) = self.flush() {
                            committed.push(c);
                        }
                        self.l = CHOSEONG.iter().position(|&c| c == move_jamo);
                        self.v = Some(v_idx);
                    }
                }
            }
        } else if let Some(l_idx) = CHOSEONG.iter().position(|&c| c == jamo) {
            match (self.l, self.v, self.t) {
                (None, None, _) => self.l = Some(l_idx),
                (Some(_), Some(_), None) => {
                    if let Some(t_idx) = JONGSEONG.iter().position(|&c| c == jamo) {
                        self.t = Some(t_idx);
                    } else {
                        if let Some(c) = self.flush() {
                            committed.push(c);
                        }
                        self.l = Some(l_idx);
                    }
                }
                (Some(_), Some(_), Some(prev_t)) => {
                    if let Some(comb) = combine_jong(prev_t, jamo) {
                        self.t = Some(comb);
                    } else {
                        if let Some(c) = self.flush() {
                            committed.push(c);
                        }
                        self.l = Some(l_idx);
                    }
                }
                _ => {
                    if let Some(c) = self.flush() {
                        committed.push(c);
                    }
                    self.l = Some(l_idx);
                }
            }
        }
        Some(ComposeResult {
            committed,
            preedit: self.current_char(),
        })
    }
}

fn ascii_to_jamo(ch: char) -> Option<char> {
    Some(match ch {
        'q' => 'ㅂ',
        'Q' => 'ㅃ',
        'w' => 'ㅈ',
        'W' => 'ㅉ',
        'e' => 'ㄷ',
        'E' => 'ㄸ',
        'r' => 'ㄱ',
        'R' => 'ㄲ',
        't' => 'ㅅ',
        'T' => 'ㅆ',
        'y' | 'Y' => 'ㅛ',
        'u' | 'U' => 'ㅕ',
        'i' | 'I' => 'ㅑ',
        'o' => 'ㅐ',
        'O' => 'ㅒ',
        'p' => 'ㅔ',
        'P' => 'ㅖ',
        'a' | 'A' => 'ㅁ',
        's' | 'S' => 'ㄴ',
        'd' | 'D' => 'ㅇ',
        'f' | 'F' => 'ㄹ',
        'g' | 'G' => 'ㅎ',
        'h' | 'H' => 'ㅗ',
        'j' | 'J' => 'ㅓ',
        'k' | 'K' => 'ㅏ',
        'l' | 'L' => 'ㅣ',
        'z' | 'Z' => 'ㅋ',
        'x' | 'X' => 'ㅌ',
        'c' | 'C' => 'ㅊ',
        'v' | 'V' => 'ㅍ',
        'b' | 'B' => 'ㅠ',
        'n' | 'N' => 'ㅜ',
        'm' | 'M' => 'ㅡ',
        _ => return None,
    })
}

fn combine_jung(a: usize, b: usize) -> Option<usize> {
    Some(match (JUNGSEONG[a], JUNGSEONG[b]) {
        ('ㅗ', 'ㅏ') => 9,  // ㅘ
        ('ㅗ', 'ㅐ') => 10, // ㅙ
        ('ㅗ', 'ㅣ') => 11, // ㅚ
        ('ㅜ', 'ㅓ') => 14, // ㅝ
        ('ㅜ', 'ㅔ') => 15, // ㅞ
        ('ㅜ', 'ㅣ') => 16, // ㅟ
        ('ㅡ', 'ㅣ') => 19, // ㅢ
        _ => return None,
    })
}

fn split_jung(v: usize) -> Option<(usize, usize)> {
    Some(match v {
        9 => (8, 0),
        10 => (8, 1),
        11 => (8, 20),
        14 => (13, 4),
        15 => (13, 5),
        16 => (13, 20),
        19 => (18, 20),
        _ => return None,
    })
}

fn combine_jong(a: usize, b: char) -> Option<usize> {
    Some(match (JONGSEONG[a], b) {
        ('ㄱ', 'ㅅ') => 3,
        ('ㄴ', 'ㅈ') => 5,
        ('ㄴ', 'ㅎ') => 6,
        ('ㄹ', 'ㄱ') => 9,
        ('ㄹ', 'ㅁ') => 10,
        ('ㄹ', 'ㅂ') => 11,
        ('ㄹ', 'ㅅ') => 12,
        ('ㄹ', 'ㅌ') => 13,
        ('ㄹ', 'ㅍ') => 14,
        ('ㄹ', 'ㅎ') => 15,
        ('ㅂ', 'ㅅ') => 18,
        _ => return None,
    })
}

fn split_jong(t: usize) -> Option<(usize, usize)> {
    Some(match t {
        3 => (1, 19),
        5 => (4, 22),
        6 => (4, 27),
        9 => (8, 1),
        10 => (8, 16),
        11 => (8, 17),
        12 => (8, 19),
        13 => (8, 25),
        14 => (8, 26),
        15 => (8, 27),
        18 => (17, 19),
        _ => return None,
    })
}

fn split_jong_to_cho(t: usize) -> Option<(usize, char)> {
    let (stay, right_t) = split_jong(t)?;
    Some((stay, JONGSEONG[right_t]))
}
