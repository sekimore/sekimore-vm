//! The variables that the zone's gateway wants in every process there: one file for each zone,
//! outside the containers, `NAME=value` on each line. It is looked at and never run: what comes out
//! are arguments of `incus exec`.

use std::io::{self, Read};
use std::path::Path;

use sekimore_vm_proto::enter::{GATEWAY_VARS, GIT_VAR};

pub type Vars = Vec<(String, String)>;

const VALUE_MAX: usize = 4 * 1024;
const FILE_MAX: usize = 16 * 1024;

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

/// The text of an error names no value.
fn parse(text: &str) -> Result<Vars, String> {
    let mut vars = Vars::new();
    for (i, line) in text.split_terminator('\n').enumerate() {
        let bad = |what: &str| Err(format!("line {}: {what}", i + 1));
        let Some((name, value)) = line.split_once('=') else {
            return bad("no NAME=value");
        };
        if !GATEWAY_VARS.contains(&name) {
            return bad("not a variable for the gateway to set");
        }
        if vars.iter().any(|(n, _)| n == name) {
            return bad(&format!("{name} a second time"));
        }
        if value.len() > VALUE_MAX || value.contains(|c: char| c.is_control()) {
            return bad(&format!("the value of {name}"));
        }
        vars.push((name.into(), value.into()));
    }
    Ok(vars)
}

/// `have` is what the container's configuration sets for [`GIT_VAR`]: the gateway's come after it.
pub fn join(vars: &mut Vars, have: &str) {
    if have.is_empty() || have.len() > VALUE_MAX || have.contains(|c: char| c.is_control()) {
        return;
    }
    for (_, v) in vars.iter_mut().filter(|(n, _)| n == GIT_VAR) {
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
    fn the_value_is_taken_as_it_is() {
        let line = "GIT_CONFIG_PARAMETERS=$(id) `id` \"' \\n = #";
        assert_eq!(joined(parse(&format!("{line}\n")).unwrap()), [line]);
        assert_eq!(joined(parse(line).unwrap()), [line]);
        assert_eq!(parse("GIT_CONFIG_PARAMETERS=").unwrap().len(), 1);
        assert!(parse("").unwrap().is_empty());
    }

    #[test]
    fn one_wrong_line_refuses_all_and_no_value_is_told() {
        let ok = "GIT_CONFIG_PARAMETERS=1\n";
        let long = "s".repeat(VALUE_MAX + 1);
        for bad in [
            &format!("{ok}secret"),
            "=secret",
            "\nGIT_CONFIG_PARAMETERS=secret",
            " GIT_CONFIG_PARAMETERS=secret",
            "GIT_CONFIG_PARAMETERS=secret\r",
            "GIT_CONFIG_PARAMETERS=secret\0",
            "GIT_CONFIG_PARAMETERS=secret\x1b[2J",
            &format!("{ok}GIT_CONFIG_PARAMETERS=secret"),
            &format!("{ok}PATH=secret"),
            &format!("{ok}TMOUT=secret"),
            &format!("{ok}SSH_AUTH_SOCK=secret"),
            &format!("GIT_CONFIG_PARAMETERS={long}"),
        ] {
            let e = parse(bad).expect_err(bad);
            assert!(!e.contains("secret") && e.len() < 100, "{e}");
        }
    }

    #[test]
    fn the_containers_services_get_the_same() {
        let provision = include_str!("../../../image/zone/provision.sh");
        let list = format!("names=\"{}\"\n", GATEWAY_VARS.join(" "));
        assert!(provision.contains(&list), "{list}");
        assert!(provision.contains(&format!("length(value) > {VALUE_MAX}")));
        assert!(provision.contains(&format!("-le {FILE_MAX}")));
    }

    #[test]
    fn a_file_is_read_up_to_its_bound() {
        let f = std::env::temp_dir().join(format!("svm-env-{}", std::process::id()));
        assert_eq!(read(&f), Ok(vec![]));
        std::fs::write(&f, "GIT_CONFIG_PARAMETERS=2\n").unwrap();
        assert_eq!(read(&f).unwrap().len(), 1);
        for bad in [
            vec![b'A'; FILE_MAX + 1],
            b"GIT_CONFIG_PARAMETERS=\xff".to_vec(),
        ] {
            std::fs::write(&f, bad).unwrap();
            assert!(read(&f).is_err());
        }
        std::fs::remove_file(&f).unwrap();
        assert!(read(&std::env::temp_dir()).is_err());
    }

    #[test]
    fn settings_for_git_come_after_those_that_are_there() {
        let of = |have: &str| {
            let mut v = parse("GIT_CONFIG_PARAMETERS='x.y=/a b'\n").unwrap();
            join(&mut v, have);
            joined(v)
        };
        let alone = ["GIT_CONFIG_PARAMETERS='x.y=/a b'"];
        assert_eq!(of("'c.d=e'"), ["GIT_CONFIG_PARAMETERS='c.d=e' 'x.y=/a b'"]);
        assert_eq!(of(""), alone);
        assert_eq!(of("two\nlines"), alone);
    }
}
