//! The variables that the zone's gateway wants in every process there: one file for each zone,
//! outside the containers, `NAME=value` on each line. It is looked at and never run: what comes out
//! are arguments of `incus exec`.

use std::io::{self, Read};
use std::path::Path;

pub type Vars = Vec<(String, String)>;

const VARS_MAX: usize = 32;
const VALUE_MAX: usize = 4 * 1024;
const FILE_MAX: usize = 16 * 1024;

/// What a session sets itself, and what would change how each program starts. The gateway may name
/// other programs to git; this keeps a mistake there from making a zone unusable.
const REFUSED: &[&str] = &[
    "BASHOPTS",
    "BASH_ENV",
    "ENV",
    "HOME",
    "IFS",
    "LANG",
    "LOGNAME",
    "PATH",
    "PWD",
    "SHELL",
    "SHELLOPTS",
    "TERM",
    "USER",
];

/// Settings for git, as `git -c` hands them to its own children: `'name=value'`, separated by spaces.
/// All of them hold, and the last one wins.
pub const GIT: &str = "GIT_CONFIG_PARAMETERS";

/// All of the file or, when anything in it is wrong, nothing. No file: no variables.
pub fn read(file: &Path) -> Result<Vars, String> {
    let f = match std::fs::File::open(file) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let mut b = Vec::new();
    f.take(FILE_MAX as u64 + 1)
        .read_to_end(&mut b)
        .map_err(|e| e.to_string())?;
    if b.len() > FILE_MAX {
        return Err(format!("more than {FILE_MAX} bytes"));
    }
    parse(std::str::from_utf8(&b).map_err(|_| "not UTF-8")?)
}

fn is_name(n: &str) -> bool {
    !n.is_empty()
        && !n.starts_with(|c: char| c.is_ascii_digit())
        && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The text of an error names no value.
fn parse(text: &str) -> Result<Vars, String> {
    let mut vars = Vars::new();
    for (i, line) in text.split_terminator('\n').enumerate() {
        let bad = |what: &str| Err(format!("line {}: {what}", i + 1));
        let Some((name, value)) = line.split_once('=') else {
            return bad("no NAME=value");
        };
        if !is_name(name) {
            return bad("not a name");
        }
        if REFUSED.contains(&name) || name.starts_with("LD_") {
            return bad(&format!("{name} is not the gateway's to set"));
        }
        if vars.iter().any(|(n, _)| n == name) {
            return bad(&format!("{name} a second time"));
        }
        if value.len() > VALUE_MAX || value.contains(|c: char| c.is_control()) {
            return bad(&format!("the value of {name}"));
        }
        vars.push((name.into(), value.into()));
        if vars.len() > VARS_MAX {
            return Err(format!("more than {VARS_MAX} variables"));
        }
    }
    Ok(vars)
}

/// `have` is what the container's configuration sets for [`GIT`]: the gateway's come after it.
pub fn join(vars: &mut Vars, have: &str) {
    if have.is_empty() || have.len() > VALUE_MAX || have.contains(|c: char| c.is_control()) {
        return;
    }
    for (_, v) in vars.iter_mut().filter(|(n, _)| n == GIT) {
        *v = format!("{have} {v}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn joined(v: Vars) -> Vec<String> {
        v.into_iter().map(|(n, v)| format!("{n}={v}")).collect()
    }

    #[test]
    fn lines_are_taken_as_they_are() {
        let v = parse("A=\nB_2=$(id) `id` \"' \\n = #\n").unwrap();
        assert_eq!(joined(v), ["A=", "B_2=$(id) `id` \"' \\n = #"]);
        assert!(parse("").unwrap().is_empty());
        assert_eq!(parse("A=1").unwrap().len(), 1);
    }

    #[test]
    fn one_wrong_line_refuses_all_and_no_value_is_told() {
        let long = format!("A={}", "s".repeat(VALUE_MAX + 1));
        for bad in [
            "OK=1\nsecret",
            "=secret",
            "1A=secret",
            "A B=secret",
            "A-B=secret",
            "\u{e4}=secret",
            "A=secret\r",
            "A=secret\0",
            "A=secret\x1b[2J",
            "A=1\nA=secret",
            "A=1\n\nB=secret",
            "PATH=secret",
            "BASH_ENV=secret",
            "LD_PRELOAD=secret",
            &long,
        ] {
            let e = parse(bad).expect_err(bad);
            assert!(!e.contains("secret") && e.len() < 100, "{e}");
        }
        let many = |n: usize| (0..n).map(|i| format!("A{i}=1\n")).collect::<String>();
        assert_eq!(parse(&many(VARS_MAX)).unwrap().len(), VARS_MAX);
        assert!(parse(&many(VARS_MAX + 1)).is_err());
    }

    #[test]
    fn a_file_is_read_up_to_its_bound() {
        let f = std::env::temp_dir().join(format!("svm-env-{}", std::process::id()));
        assert_eq!(read(&f), Ok(vec![]));
        std::fs::write(&f, "A=1\nB=2\n").unwrap();
        assert_eq!(read(&f).unwrap().len(), 2);
        for bad in [vec![b'A'; FILE_MAX + 1], b"A=\xff".to_vec()] {
            std::fs::write(&f, bad).unwrap();
            assert!(read(&f).is_err());
        }
        std::fs::remove_file(&f).unwrap();
        assert!(read(&std::env::temp_dir()).is_err());
    }

    #[test]
    fn settings_for_git_come_after_those_that_are_there() {
        let of = |have: &str| {
            let mut v = parse("A=1\nGIT_CONFIG_PARAMETERS='x.y=/a b'\n").unwrap();
            join(&mut v, have);
            joined(v)
        };
        let alone = ["A=1", "GIT_CONFIG_PARAMETERS='x.y=/a b'"];
        let both = ["A=1", "GIT_CONFIG_PARAMETERS='c.d=e' 'x.y=/a b'"];
        assert_eq!(of("'c.d=e'"), both);
        assert_eq!(of(""), alone);
        assert_eq!(of("two\nlines"), alone);
    }
}
