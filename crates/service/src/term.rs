//! Output cleaning: what a container prints, made harmless for the person's terminal. It is an
//! allow list. What it does not know, it drops.
//!
//! - [`Clean::Text`], for `exec` on a terminal: text, colours, tab, newline and carriage return.
//! - [`Clean::Screen`], for `shell`: also what full-screen programs need (cursor, erasing, scrolling,
//!   the usual modes, the questions whose answers have a fixed form).
//!
//! Never passed on: every string sequence (OSC, DCS, APC, PM, SOS: the clipboard, the window's
//! title, links, notifications, images and files), window operations and printing, 8-bit controls,
//! bidirectional overrides, bytes that are not UTF-8. The output is always whole UTF-8 characters.

use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clean {
    Text,
    Screen,
}

/// The longest CSI sequence passed on.
const CSI_MAX: usize = 64;

/// DEC private modes a program may set. Not here, for one: 3 (resizes the window).
const MODES: [u16; 33] = [
    1, 5, 6, 7, 8, 9, 12, 25, 45, 47, 66, 69, 1000, 1001, 1002, 1003, 1004, 1005, 1006, 1007, 1015,
    1016, 1035, 1036, 1039, 1047, 1048, 1049, 2004, 2026, 2027, 2031, 2048,
];
/// The modes that are on in a terminal at rest.
const ON_AT_REST: [u16; 5] = [7, 8, 25, 1035, 1036];

/// Soft reset (margins, insert mode, origin, colours), newline mode, keypad, ASCII letters in both
/// character sets, the usual cursor.
pub const AT_REST: &str = "\x1b[!p\x1b[4l\x1b[20l\x1b>\x1b)B\x1b(B\x0f\x1b[0 q";
/// How keys are reported: kitty's stack and flags, xterm's modifyCursorKeys, -FunctionKeys, -OtherKeys.
pub const KEYS_AT_REST: &str = "\x1b[<99u\x1b[=0u\x1b[>1m\x1b[>2m\x1b[>4m";
/// A tab stop every 8 columns.
pub const TABS_AT_REST: &str = "\x1b[?5W";

enum State {
    Ground,
    Esc,
    /// ESC and an intermediate byte: `(` and `)` choose a character set, the others are dropped.
    EscInter(u8),
    Csi(Vec<u8>),
    /// A CSI sequence that will be dropped.
    CsiDrop,
    /// In a string sequence; whether its last byte was ESC.
    Str(bool),
}

pub struct Cleaner {
    kind: Clean,
    state: State,
    /// The first bytes of a character whose rest has not come yet.
    utf8: Vec<u8>,
    /// Modes the output left in another state than at rest.
    modes: BTreeSet<u16>,
    keyboard: bool,
    tabs: bool,
    colour: bool,
}

/// The length of the UTF-8 character that starts with `b`; 0 when none does.
fn utf8_len(b: u8) -> usize {
    match b {
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => 0,
    }
}

fn hidden(c: char) -> bool {
    matches!(c,
        // C1 controls, which some terminals obey also as UTF-8
        '\u{80}'..='\u{9f}'
        // text that shows in another order than it has
        | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        // tags: invisible text
        | '\u{e0000}'..='\u{e007f}')
}

impl Cleaner {
    pub fn new(kind: Clean) -> Self {
        Cleaner {
            kind,
            state: State::Ground,
            utf8: Vec::new(),
            modes: BTreeSet::new(),
            keyboard: false,
            tabs: false,
            colour: false,
        }
    }

    pub fn clean(&mut self, input: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(input.len());
        for &b in input {
            self.byte(b, &mut out);
        }
        out
    }

    /// At the end of the output: what puts the terminal back.
    pub fn finish(&mut self) -> Vec<u8> {
        let mut out = String::new();
        if !std::mem::take(&mut self.utf8).is_empty() {
            out.push('\u{fffd}');
        }
        self.state = State::Ground;
        if self.kind == Clean::Screen {
            for m in std::mem::take(&mut self.modes) {
                let on = if ON_AT_REST.contains(&m) { 'h' } else { 'l' };
                out.push_str(&format!("\x1b[?{m}{on}"));
            }
            if std::mem::take(&mut self.keyboard) {
                out.push_str(KEYS_AT_REST);
            }
            if std::mem::take(&mut self.tabs) {
                out.push_str(TABS_AT_REST);
            }
            out.push_str(AT_REST);
            self.colour = true;
        }
        if std::mem::take(&mut self.colour) {
            out.push_str("\x1b[0m");
        }
        out.into_bytes()
    }

    fn byte(&mut self, b: u8, out: &mut Vec<u8>) {
        match &mut self.state {
            State::Ground => self.ground(b, out),
            State::Str(esc) => {
                let was = std::mem::replace(esc, b == 0x1b);
                // the end: ST, BEL, CAN or SUB. In text a newline too, so that a stray start in
                // binary output does not swallow the rest
                if b == 0x07 || b == 0x18 || b == 0x1a || (b == b'\n' && self.kind == Clean::Text) {
                    self.state = State::Ground;
                    if b == b'\n' {
                        out.push(b);
                    }
                } else if was && b != 0x1b {
                    // ST, or another sequence that begins here
                    self.state = State::Esc;
                    self.byte(b, out);
                }
            }
            State::Esc => self.esc(b, out),
            State::EscInter(set) => {
                let set = *set;
                self.state = State::Ground;
                if matches!((set, b), (b'(' | b')', b'0' | b'A' | b'B'))
                    && self.kind == Clean::Screen
                {
                    out.extend_from_slice(&[0x1b, set, b]);
                } else if b < 0x20 {
                    self.byte(b, out);
                }
            }
            State::Csi(seq) => match b {
                0x20..=0x3f if seq.len() < CSI_MAX => seq.push(b),
                0x20..=0x3f => self.state = State::CsiDrop,
                0x40..=0x7e => {
                    let seq = std::mem::take(seq);
                    self.state = State::Ground;
                    self.csi(&seq, b, out);
                }
                _ => self.broken(b, out),
            },
            State::CsiDrop => match b {
                0x20..=0x3f => {}
                0x40..=0x7e => self.state = State::Ground,
                _ => self.broken(b, out),
            },
        }
    }

    /// A byte that has no place in a sequence ends it.
    fn broken(&mut self, b: u8, out: &mut Vec<u8>) {
        self.state = State::Ground;
        self.byte(b, out);
    }

    fn ground(&mut self, b: u8, out: &mut Vec<u8>) {
        if !self.utf8.is_empty() {
            if (0x80..=0xbf).contains(&b) {
                self.utf8.push(b);
                if self.utf8.len() == utf8_len(self.utf8[0]) {
                    let c = std::mem::take(&mut self.utf8);
                    match std::str::from_utf8(&c) {
                        Ok(s) if s.chars().any(hidden) => {}
                        Ok(_) => out.extend_from_slice(&c),
                        Err(_) => out.extend_from_slice("\u{fffd}".as_bytes()),
                    }
                }
                return;
            }
            self.utf8.clear();
            out.extend_from_slice("\u{fffd}".as_bytes());
        }
        match b {
            0x1b => self.state = State::Esc,
            b'\t' | b'\n' | b'\r' | 0x20..=0x7e => out.push(b),
            // BEL, BS, VT, FF, and the two character sets
            0x07 | 0x08 | 0x0b | 0x0c | 0x0e | 0x0f if self.kind == Clean::Screen => out.push(b),
            0x80.. if utf8_len(b) > 0 => self.utf8.push(b),
            0x80.. => out.extend_from_slice("\u{fffd}".as_bytes()),
            _ => {}
        }
    }

    fn esc(&mut self, b: u8, out: &mut Vec<u8>) {
        self.state = State::Ground;
        match b {
            b'[' => self.state = State::Csi(Vec::new()),
            b']' | b'P' | b'X' | b'^' | b'_' => self.state = State::Str(false),
            // the end of a string sequence
            b'\\' => {}
            // save and restore the cursor, keypad, line movements, tab stop, reset
            b'7' | b'8' | b'=' | b'>' | b'D' | b'E' | b'H' | b'M' | b'c'
                if self.kind == Clean::Screen =>
            {
                self.tabs |= matches!(b, b'H' | b'c');
                out.extend_from_slice(&[0x1b, b])
            }
            0x20..=0x2f => self.state = State::EscInter(b),
            0x30..=0x7e => {}
            _ => self.byte(b, out),
        }
    }

    fn csi(&mut self, seq: &[u8], end: u8, out: &mut Vec<u8>) {
        let prefix = match seq.first() {
            Some(&p @ b'<'..=b'?') => Some(p),
            _ => None,
        };
        let rest = &seq[prefix.is_some() as usize..];
        let n = rest
            .iter()
            .position(|b| !matches!(b, b'0'..=b';'))
            .unwrap_or(rest.len());
        let (params, inter) = rest.split_at(n);
        // no count above what a screen needs; for "repeat the last character", a screen's width
        let digits = if end == b'b' { 3 } else { 5 };
        if params
            .split(|b| !b.is_ascii_digit())
            .any(|p| p.len() > digits)
        {
            return;
        }
        let pass = |out: &mut Vec<u8>| {
            out.extend_from_slice(b"\x1b[");
            out.extend_from_slice(seq);
            out.push(end);
        };
        if (prefix, inter, end) == (None, b"", b'm') {
            self.colour = true;
            return pass(out);
        }
        if self.kind == Clean::Text {
            return;
        }
        match (prefix, inter, end) {
            (None, b"", b'h' | b'l') if matches!(params, b"4" | b"20") => pass(out),
            (None, b"", b'@'..=b'M' | b'P' | b'S' | b'T' | b'X' | b'Z') => pass(out),
            (None, b"", b'g') => {
                self.tabs = true;
                pass(out)
            }
            (None, b"", b'`' | b'a' | b'b' | b'c' | b'd' | b'e' | b'f') => pass(out),
            (None, b"", b'n' | b'r' | b's' | b'u') => pass(out),
            (Some(b'?'), b"", b'h' | b'l') => self.set_modes(params, end, out),
            (Some(b'?'), b"", b'J' | b'K' | b'n' | b'm' | b'u') => pass(out),
            // questions about the terminal; the answers go to the container
            (Some(b'>' | b'='), b"", b'c') | (Some(b'>'), b"", b'q') => pass(out),
            // how keys are reported
            (Some(b'>'), b"", b'm' | b'n' | b'u') | (Some(b'='), b"", b'u') => {
                self.keyboard = true;
                pass(out)
            }
            (Some(b'<'), b"", b'u') => pass(out),
            // the cursor's shape, soft reset, "is this mode set?"
            (None, b" ", b'q') | (None, b"!", b'p') | (None | Some(b'?'), b"$", b'p') => pass(out),
            _ => {}
        }
    }

    fn set_modes(&mut self, params: &[u8], end: u8, out: &mut Vec<u8>) {
        let on = end == b'h';
        let known: Vec<u16> = std::str::from_utf8(params)
            .unwrap_or_default()
            .split(';')
            .filter_map(|p| p.parse().ok())
            .filter(|m| MODES.contains(m))
            .collect();
        if known.is_empty() {
            return;
        }
        for &m in &known {
            if on == ON_AT_REST.contains(&m) {
                self.modes.remove(&m);
            } else {
                self.modes.insert(m);
            }
        }
        let list: Vec<String> = known.iter().map(u16::to_string).collect();
        out.extend_from_slice(format!("\x1b[?{}{}", list.join(";"), end as char).as_bytes());
    }
}

/// `s` as one line of plain text, for a message.
pub fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !c.is_control() && !hidden(*c))
        .take(300)
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(kind: Clean, s: &[u8]) -> String {
        let whole = Cleaner::new(kind).clean(s);
        // the same however the bytes are cut
        let mut c = Cleaner::new(kind);
        let cut: Vec<u8> = s.iter().flat_map(|b| c.clean(&[*b])).collect();
        assert_eq!(whole, cut);
        String::from_utf8(whole).unwrap()
    }
    fn screen(s: &str) -> String {
        run(Clean::Screen, s.as_bytes())
    }
    fn text(s: &str) -> String {
        run(Clean::Text, s.as_bytes())
    }

    #[test]
    fn text_and_colours_pass() {
        for s in [
            "plain\ttext\r\n",
            "\x1b[1;38;5;196mred\x1b[0m\x1b[m",
            "\x1b[38:2::255:0:0mx",
            "\u{65e5}\u{672c}\u{8a9e} \u{1f468}\u{200d}\u{1f469} \u{e9}",
        ] {
            assert_eq!(text(s), s);
            assert_eq!(screen(s), s);
        }
    }

    #[test]
    fn a_full_screen_program_works() {
        for s in [
            "\x1b[?1049h",
            "\x1b[H\x1b[2J\x1b[10;20H\x1b[K\x1b[3A\x1b[1;24r\x1b[4h\x1b[4l",
            "\x1b[?1000;1006h\x1b[?2004h\x1b[?25l\x1b[?2026h",
            "\x1b[6n\x1b[c\x1b[>c\x1b[>q\x1b[?u\x1b[?2026$p",
            "\x1b[>1u\x1b[<u\x1b[>4;2m\x1b[2 q\x1b[!p",
            "\x1b7\x1b8\x1b=\x1b>\x1bM\x1bc\x1b(0lqk\x1b(B\x0e\x0f\x07\x08",
        ] {
            assert_eq!(screen(s), s, "{s:?}");
        }
    }

    #[test]
    fn what_reaches_out_of_the_terminal_is_dropped() {
        for s in [
            // clipboard, title, link, folder, notification, a file (iTerm2), colours of the palette
            "\x1b]52;c;aGk=\x07",
            "\x1b]52;c;aGk=\x1b\\",
            "\x1b]0;trusted\x07",
            "\x1b]8;;file:///etc/passwd\x1b\\",
            "\x1b]7;file://h/\x07",
            "\x1b]9;hi\x07",
            "\x1b]1337;File=inline=0:aGk=\x07",
            "\x1b]4;1;?\x07",
            // device control, tmux passthrough, kitty graphics, privacy message, SOS
            "\x1bP$q\"p\x1b\\",
            "\x1bPtmux;\x1b\x1b]52;c;aGk=\x07\x1b\\",
            "\x1b_Gf=100,t=f;L2V0Yw==\x1b\\",
            "\x1b^x\x1b\\",
            "\x1bXx\x1b\\",
            // report the title, resize, iconify, print the screen, 132 columns, lock the keyboard
            "\x1b[21t",
            "\x1b[8;1;1t",
            "\x1b[2t",
            "\x1b[5i",
            "\x1b[?5i",
            "\x1b[?3h",
            "\x1b[2h",
            // leave UTF-8, 8-bit controls, double height, unknown finals
            "\x1b%@",
            "\x1b F",
            "\x1b#3",
            "\x1b[1y",
            "\x1b[1;1$x",
            // ENQ (the answerback), NUL, DEL
            "\x05\0\x7f",
            // C1 as UTF-8: CSI, OSC; bidi override and isolate; tags
            "\u{9b}",
            "\u{9d}",
            "\u{202e}\u{2066}\u{e0041}",
            // a count that keeps a terminal busy
            "\x1b[999999999b",
            "\x1b[9999b",
            "\x1b%0",
        ] {
            let got = screen(&format!("a{s}b"));
            // the tmux case ends at its inner BEL: what is left has no control in it
            let plain = got.chars().all(|c| !c.is_control());
            assert!(
                plain && got.starts_with('a') && got.ends_with('b'),
                "{s:?}: {got:?}"
            );
            if !s.contains("tmux") {
                assert_eq!(got, "ab", "{s:?}");
            }
            assert!(!text(&format!("a{s}b")).contains('\x1b'), "{s:?}");
        }
    }

    #[test]
    fn text_has_no_cursor_movement() {
        assert_eq!(
            text("a\x1b[2Ab\x1b[2Jc\x08\x07\x1b7d\x1b[?1049he\x1b(0f"),
            "abcdef"
        );
        assert_eq!(text("a\x1b]0;never ends\nb"), "a\nb");
    }

    #[test]
    fn bytes_that_are_not_utf8_do_not_pass() {
        let r = '\u{fffd}';
        // C1 as single bytes; a character cut by another; an overlong slash; a surrogate
        assert_eq!(run(Clean::Screen, b"a\x9b31mb"), format!("a{r}31mb"));
        assert_eq!(run(Clean::Screen, b"\xe6\x97a"), format!("{r}a"));
        assert_eq!(run(Clean::Screen, b"\xe6\x1b[21tb"), format!("{r}b"));
        assert!(!run(Clean::Screen, b"\xc0\xaf\xed\xa0\x80").contains('/'));
        // a character's bytes in two pieces come out as one
        let mut c = Cleaner::new(Clean::Text);
        assert_eq!(c.clean(b"\xe6\x97"), b"");
        assert_eq!(c.clean(b"\xa5"), "\u{65e5}".as_bytes());
        c.clean(b"\xe6");
        assert_eq!(c.finish(), "\u{fffd}".as_bytes());
    }

    #[test]
    fn a_sequence_in_a_sequence_does_not_slip_through() {
        assert_eq!(screen("a\x1b[1\x1b]52;c;x\x07b"), "ab");
        assert_eq!(screen("a\x1b]0;x\x1b[21tb"), "ab");
        assert_eq!(screen("a\x1b\x1b[21tb"), "ab");
        assert_eq!(screen("a\x1b]0;x\x1b\x1b\\b"), "ab");
        assert_eq!(screen("a\x1b[\u{9b}21tb"), "a21tb");
        // too long to keep: dropped, not cut
        assert_eq!(screen(&format!("a\x1b[{}mb", "1;".repeat(200))), "ab");
    }

    #[test]
    fn unknown_modes_go_the_others_stay() {
        assert_eq!(screen("\x1b[?3;25;9999l"), "\x1b[?25l");
    }

    #[test]
    fn the_end_puts_back_what_was_left_on() {
        let mut c = Cleaner::new(Clean::Screen);
        c.clean(b"\x1b[?1049h\x1b[?1003h\x1b[?25l\x1b[?2004h\x1b[?2004l\x1b[>1u");
        let end = String::from_utf8(c.finish()).unwrap();
        for s in [
            "\x1b[?1049l",
            "\x1b[?1003l",
            "\x1b[?25h",
            "\x1b[<99u",
            "\x1b[0m",
        ] {
            assert!(end.contains(s), "{s:?} in {end:?}");
        }
        assert!(!end.contains("2004"));
        // newline mode, keypad, a line-drawing G1, tab stops, how keys are reported
        let mut c = Cleaner::new(Clean::Screen);
        c.clean(b"\x1b[20h\x1b=\x1b)0\x1b[3g\x1b[>2;1m\x1b[=1u");
        let end = String::from_utf8(c.finish()).unwrap();
        for s in [
            "\x1b[20l", "\x1b>", "\x1b)B", "\x1b[?5W", "\x1b[>2m", "\x1b[=0u",
        ] {
            assert!(end.contains(s), "{s:?} in {end:?}");
        }
        // the person's own tab stops stay when the zone set none
        let mut c = Cleaner::new(Clean::Screen);
        c.clean(b"a\tb");
        assert!(!String::from_utf8(c.finish()).unwrap().contains("?5W"));
        // text that had no colour gets nothing appended
        let mut c = Cleaner::new(Clean::Text);
        c.clean(b"plain\n");
        assert_eq!(c.finish(), b"");
        c.clean(b"\x1b[31mred");
        assert_eq!(c.finish(), b"\x1b[0m");
    }

    #[test]
    fn a_message_is_one_plain_line() {
        assert_eq!(one_line(" a\x1b[2J\nb\u{202e}c\u{9b} "), "a[2J bc");
        assert_eq!(one_line(&"x".repeat(1000)).len(), 300);
    }
}
