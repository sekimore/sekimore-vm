//! Which names may land on a host, and when two names are one file there.
//!
//! One rule for every host, whatever it runs on: a folder that is fine on one is fine on all.

use std::collections::HashMap;

use unicode_normalization::UnicodeNormalization;

/// The longest relative path that is synced, in bytes.
pub const PATH_MAX: usize = 1000;
/// Our own files while they are being written or replaced. Never synced, on either side.
pub const TMP_PREFIX: &str = ".sekimore-sync-";
/// Never synced, on either side, at any depth, however it is spelled: repositories of the kinds
/// whose settings and hooks make the host's own tools run commands, and what tools make and make
/// again. A Subversion working copy has neither and is synced. Not here: names that people give
/// their own folders as well (`build`, `out`, `bin`, `vendor`, `coverage`).
pub const DEFAULT_EXCLUDE: [&str; 21] = [
    ".git",
    ".hg",
    ".jj",
    "node_modules",
    "target",
    "dist",
    ".venv",
    "__pycache__",
    ".cache",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
    ".nox",
    ".gradle",
    ".next",
    ".nuxt",
    ".turbo",
    ".parcel-cache",
    ".terraform",
    ".DS_Store",
];

const WINDOWS_BAD: &str = "<>:\"\\|?*";

/// Why a path component cannot land on a host, or None.
pub fn name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
        return Some("invalid-name");
    }
    if name.len() > 255 {
        return Some("name-too-long");
    }
    if name.chars().any(char::is_control) {
        return Some("control-char");
    }
    if name.chars().any(bidi) {
        return Some("bidi-char");
    }
    if name.contains(|c| WINDOWS_BAD.contains(c)) || name.ends_with(['.', ' ']) || device(name) {
        return Some("windows-name");
    }
    if short_name(name) {
        return Some("windows-short-name");
    }
    None
}

/// Changes the direction of what follows: a name that ends in `exe` can look like one in `pdf`.
fn bidi(c: char) -> bool {
    matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// `NUL`, `com1.txt`, `CONIN$`: devices on Windows, whatever follows the first dot.
fn device(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let rest = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    let mut rest = rest.unwrap_or("").chars();
    // the superscripts count as digits there
    matches!(
        (rest.next(), rest.next()),
        (Some('1'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}'), None)
    )
}

/// The form of the second, 8.3 name NTFS gives a file: `GIT~1` opens `.git`.
fn short_name(name: &str) -> bool {
    let (stem, ext) = name.split_once('.').unwrap_or((name, ""));
    let Some((base, n)) = stem.rsplit_once('~') else {
        return false;
    };
    !base.is_empty()
        && stem.chars().count() <= 8
        && ext.chars().count() <= 3
        && !ext.contains('.')
        && !n.is_empty()
        && n.bytes().all(|b| b.is_ascii_digit())
}

/// Why a relative path (`a/b/c`) cannot land on a host, or None.
pub fn path_problem(path: &str) -> Option<&'static str> {
    if path.is_empty() || path.starts_with('/') {
        return Some("invalid-path");
    }
    if path.len() > PATH_MAX {
        return Some("path-too-long");
    }
    path.split('/').find_map(name_problem)
}

/// Code points HFS+ leaves out when it compares names (`.g\u{200c}it` is `.git` there).
fn ignorable(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}'
        | '\u{206a}'..='\u{206f}' | '\u{feff}')
}

/// The key under which some host sees two names as one file: letter case and Unicode composition
/// do not count. It joins at least what NTFS and APFS join; a few names more (`ı` and `i`).
pub fn fold(name: &str) -> String {
    if name.is_ascii() {
        return name.to_ascii_lowercase();
    }
    // char by char: str::to_lowercase looks at the neighbours of a sigma
    let once = |s: &str| -> String {
        s.nfd()
            .filter(|c| !ignorable(*c))
            .flat_map(char::to_uppercase)
            .flat_map(char::to_lowercase)
            .collect()
    };
    once(&once(name)).nfc().collect()
}

/// The groups of paths that some host cannot tell from each other.
pub fn collisions<'a>(paths: impl Iterator<Item = &'a str>) -> Vec<Vec<&'a str>> {
    let mut groups: HashMap<String, Vec<&str>> = HashMap::new();
    for p in paths {
        groups.entry(fold(p)).or_default().push(p);
    }
    groups.into_values().filter(|g| g.len() > 1).collect()
}

/// What the names of such a group differ in.
pub fn collision_kind(group: &[&str]) -> &'static str {
    let same = group.windows(2).all(|w| w[0].nfc().eq(w[1].nfc()));
    if same {
        "collision-unicode"
    } else {
        "collision-case"
    }
}

/// The names a folder leaves out, compared folded: `.GIT/hooks` is `.git/hooks` on many hosts.
#[derive(Debug, Clone)]
pub struct Exclude(Vec<String>);

impl Exclude {
    pub fn new<S: AsRef<str>>(names: &[S]) -> Self {
        Exclude(names.iter().map(|n| fold(n.as_ref())).collect())
    }

    pub fn name(&self, name: &str) -> bool {
        let f = fold(name);
        f.starts_with(TMP_PREFIX) || f.starts_with("._") || self.0.contains(&f)
    }

    pub fn path(&self, path: &str) -> bool {
        path.split('/').any(|c| self.name(c))
    }
}

impl Default for Exclude {
    fn default() -> Self {
        Exclude::new(&DEFAULT_EXCLUDE)
    }
}

/// `s` as it may be printed on a terminal: no control, format or bidi character survives.
pub fn printable(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_control()
            || ignorable(c)
            || matches!(
                c,
                '\u{2028}' | '\u{2029}' | '\u{2066}'..='\u{2069}' | '\u{61c}'
            )
        {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

/// The directory a path is in (`""` for the top), and its last component.
pub fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_no_host_may_get() {
        for (n, why) in [
            ("", "invalid-name"),
            (".", "invalid-name"),
            ("..", "invalid-name"),
            ("a/b", "invalid-name"),
            ("a\0", "invalid-name"),
            ("a\x1b[2J", "control-char"),
            ("a\u{85}", "control-char"),
            ("invoice\u{202e}fdp.exe", "bidi-char"),
            ("a\u{2066}b", "bidi-char"),
            ("a\u{200f}", "bidi-char"),
            ("a:b", "windows-name"),
            ("a\\b", "windows-name"),
            ("a.", "windows-name"),
            ("a ", "windows-name"),
            ("NUL", "windows-name"),
            ("nul.txt", "windows-name"),
            ("Com1", "windows-name"),
            ("com\u{b9}.x", "windows-name"),
            ("aux .c", "windows-name"),
            ("conin$", "windows-name"),
            ("GIT~1", "windows-short-name"),
            ("GI7D29~1", "windows-short-name"),
            ("prog~12.txt", "windows-short-name"),
        ] {
            assert_eq!(name_problem(n), Some(why), "{n:?}");
        }
        assert_eq!(name_problem(&"a".repeat(256)), Some("name-too-long"));
        for n in [
            "a",
            ".envrc",
            "com",
            "com10",
            "console",
            "lpt0",
            "file~",
            "a.~1~",
            "notes~1.markdown",
            "ü",
            "a b",
            "nul_",
            // right to left by itself, and the joiners some scripts and emoji need
            "\u{5e9}\u{5dc}\u{5d5}\u{5dd}.txt",
            "\u{646}\u{645}\u{6cc}\u{200c}\u{62e}",
        ] {
            assert_eq!(name_problem(n), None, "{n:?}");
        }
    }

    #[test]
    fn paths() {
        assert_eq!(path_problem("/etc/passwd"), Some("invalid-path"));
        assert_eq!(path_problem("a//b"), Some("invalid-name"));
        assert_eq!(path_problem("a/../../b"), Some("invalid-name"));
        assert_eq!(path_problem("C:/x"), Some("windows-name"));
        assert_eq!(path_problem(&"a/".repeat(501)), Some("path-too-long"));
        assert_eq!(path_problem("a/b.c/d"), None);
    }

    #[test]
    fn fold_joins_what_hosts_join() {
        for (a, b) in [
            ("A.txt", "a.TXT"),
            ("\u{e9}", "e\u{301}"),
            ("\u{c9}", "e\u{301}"),
            ("stra\u{df}e", "STRASSE"),
            ("\u{3c3}", "\u{3c2}"),
            ("\u{3a3}", "\u{3c2}"),
            ("\u{212a}", "k"),
            ("\u{17f}", "S"),
            ("\u{fb01}", "FI"),
            ("\u{1fb3}", "\u{1fbc}"),
            ("\u{13a0}", "\u{ab70}"),
            ("\u{130}", "i\u{307}"),
        ] {
            assert_eq!(fold(a), fold(b), "{a:?} {b:?}");
        }
        assert_ne!(fold("a"), fold("\u{e4}"));
    }

    #[test]
    fn excluded_however_it_is_spelled() {
        let e = Exclude::default();
        for n in [
            ".git",
            ".GIT",
            ".g\u{200c}it",
            "Node_Modules",
            "._x",
            ".sekimore-sync-tmp-1",
            ".DS_store",
            ".HG",
            "Target",
        ] {
            assert!(e.name(n), "{n:?}");
        }
        assert!(e.path("a/.Git/hooks/pre-commit"));
        assert!(!e.path(".github/x"));
        assert!(!e.name(".gitignore"));
    }

    #[test]
    fn collisions_say_which_kind() {
        let paths = ["A", "a", "\u{e9}", "e\u{301}", "b", "d/X", "D/x"];
        let mut c: Vec<_> = collisions(paths.into_iter())
            .into_iter()
            .map(|g| (g[0], collision_kind(&g)))
            .collect();
        c.sort();
        assert_eq!(
            c,
            [
                ("A", "collision-case"),
                ("d/X", "collision-case"),
                ("\u{e9}", "collision-unicode")
            ]
        );
    }

    #[test]
    fn nothing_printed_moves_the_cursor() {
        assert_eq!(
            printable("a\x1b]0;x\x07\u{202e}b"),
            "a\\u{1b}]0;x\\u{7}\\u{202e}b"
        );
    }
}
