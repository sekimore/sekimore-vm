//! The project's `trusted.Dockerfile`, beside its `config.yml`: what the trusted container is built
//! from. What runs in the sandbox can write it, as it can write the rules, so it is a request too:
//! it is read once, checked here, shown to the person, and only the bytes that were shown are kept
//! with the approval ([`crate::store`]). `build trusted` builds from that copy, never from the file.
//!
//! The check is structural and refuses what it cannot read: every image a build pulls must be
//! named by its digest, and nothing is taken from the host's folder (the build has the Dockerfile
//! alone). It does not judge what `RUN` does: that is for the person, who reads the file.

use std::io;
use std::path::{Path, PathBuf};

use crate::review::safe;
use crate::store::read_plain;

/// Its name, in the folder of the project's `config.yml`.
pub const FILE: &str = "trusted.Dockerfile";

/// What a build takes (as `build sandbox` and the zone VM's `ct-build.sh`).
pub const MAX: usize = 1024 * 1024;

/// Where the trusted Dockerfile of a project's `config.yml` is.
pub fn beside(config: &Path) -> PathBuf {
    config.with_file_name(FILE)
}

/// The bytes of the file beside `config`, read once; `None` when there is none. Only a plain file
/// is read, and neither it nor its `.sekimore` folder may be a link: anything else is an error,
/// never "no file".
pub fn read(config: &Path) -> io::Result<Option<Vec<u8>>> {
    let f = beside(config);
    match std::fs::symlink_metadata(&f) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
        Ok(_) => {}
    }
    let b = read_plain(&f, MAX)?;
    if b.is_empty() {
        return Err(io::Error::other("empty"));
    }
    Ok(Some(b))
}

/// The instructions a build may have. `ONBUILD` hides instructions for a later build; anything
/// this list does not know is refused rather than guessed.
const INSTRUCTIONS: [&str; 17] = [
    "FROM",
    "RUN",
    "CMD",
    "LABEL",
    "EXPOSE",
    "ENV",
    "ADD",
    "COPY",
    "ENTRYPOINT",
    "VOLUME",
    "USER",
    "WORKDIR",
    "ARG",
    "STOPSIGNAL",
    "HEALTHCHECK",
    "SHELL",
    "MAINTAINER",
];

/// Characters that make a text read otherwise than it runs: the direction marks and the ones of no
/// width.
fn hides(c: char) -> bool {
    matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}' | '\u{061c}')
}

/// Why the file cannot be approved, a line each (`line <n>: ...`); empty: it can be.
pub fn check(b: &[u8]) -> Vec<String> {
    let Ok(text) = std::str::from_utf8(b) else {
        return vec!["not UTF-8 text".into()];
    };
    let mut out = Vec::new();
    let lines: Vec<&str> = text.split('\n').collect();
    for (i, l) in lines.iter().enumerate() {
        let l = l.strip_suffix('\r').unwrap_or(l);
        if let Some(c) = l
            .chars()
            .find(|c| (c.is_control() && *c != '\t') || hides(*c))
        {
            out.push(format!(
                "line {}: a character that is not shown as it is (\\u{{{:x}}})",
                i + 1,
                c as u32
            ));
        }
    }
    if !out.is_empty() {
        return out;
    }
    let mut stages: Vec<String> = Vec::new();
    for (n, logical) in logical_lines(&lines, &mut out) {
        let mut say = |why: String| out.push(format!("line {n}: {why}"));
        let s = logical.trim();
        let (word, rest) = s.split_once(char::is_whitespace).unwrap_or((s, ""));
        let kw = word.to_ascii_uppercase();
        let rest = rest.trim();
        if kw == "ONBUILD" {
            say("ONBUILD hides instructions that run in a later build".into());
            continue;
        }
        if !INSTRUCTIONS.contains(&kw.as_str()) {
            say(format!(
                "{} is no instruction this program knows",
                shown(word)
            ));
            continue;
        }
        if stages.is_empty() && kw != "FROM" && kw != "ARG" {
            say(format!("{kw} before the first FROM"));
            continue;
        }
        if matches!(kw.as_str(), "RUN" | "COPY" | "ADD") && heredoc(rest) {
            say(format!(
                "more than one < in a {kw}: BuildKit may read a here-document. Put such commands, an arithmetic << too, in a shell script (e.g. ADD with --checksum)"
            ));
            continue;
        }
        // a parser takes quotes and escapes out of a flag, this check would not: none there
        let (flags, _) = split_flags(rest);
        let odd = |s: &String| s.contains(['"', '\'', '\\']);
        if let Some((k, v)) = flags.iter().find(|(k, v)| odd(k) || odd(v)) {
            say(format!(
                "{kw} --{}: a quote or a backslash in a flag",
                shown(&format!("{k}={v}"))
            ));
            continue;
        }
        match kw.as_str() {
            "FROM" => {
                let (flags, body) = split_flags(rest);
                for (k, _) in &flags {
                    if k != "platform" {
                        say(format!(
                            "FROM --{}: not a flag this program knows",
                            shown(k)
                        ));
                    }
                }
                let t: Vec<&str> = body.split_whitespace().collect();
                let name = match t.as_slice() {
                    [image] => {
                        image_ok(image, &stages, "FROM").map_err(&mut say).ok();
                        None
                    }
                    [image, r#as, name] if r#as.eq_ignore_ascii_case("AS") => {
                        image_ok(image, &stages, "FROM").map_err(&mut say).ok();
                        Some(name.to_ascii_lowercase())
                    }
                    _ => {
                        say("FROM takes an image and, after AS, a name".into());
                        None
                    }
                };
                // a stage's number counts as its name
                stages.push(name.unwrap_or_else(|| format!("#{}", stages.len())));
            }
            "COPY" | "ADD" => {
                let (flags, body) = split_flags(rest);
                let mut from = false;
                let mut pinned = false;
                for (k, v) in &flags {
                    match k.as_str() {
                        "from" => {
                            from = true;
                            image_ok(v, &stages, &format!("{kw} --from"))
                                .map_err(&mut say)
                                .ok();
                        }
                        "chown" | "chmod" | "link" | "exclude" | "parents" => {}
                        "checksum" if kw == "ADD" => {
                            pinned = checksum_ok(v);
                            if !pinned {
                                say(format!(
                                    "ADD --checksum={}: sha256:<64 hex> for a download, the commit's <40 hex> for git",
                                    shown(v)
                                ));
                            }
                        }
                        "keep-git-dir" | "unpack" if kw == "ADD" => {}
                        _ => say(format!(
                            "{kw} --{}: not a flag this program knows",
                            shown(k)
                        )),
                    }
                }
                let srcs = match json_array(body) {
                    Some(a) => a,
                    None => body.split_whitespace().map(String::from).collect(),
                };
                if srcs.len() < 2 {
                    say(format!("{kw} takes a source and a destination"));
                    continue;
                }
                if from {
                    continue;
                }
                for src in &srcs[..srcs.len() - 1] {
                    if kw == "ADD" && remote(src) {
                        // what is fetched is fixed by the approval as an image's digest is
                        if !pinned && !flags.iter().any(|(k, _)| k == "checksum") {
                            say(format!(
                                "ADD {}: a download without --checksum (git: the commit) can change after it is approved",
                                shown(src)
                            ));
                        }
                        continue;
                    }
                    say(format!(
                        "{kw} {}: a file of the project's folder, and a build has the Dockerfile alone",
                        shown(src)
                    ));
                }
            }
            "RUN" => {
                let (flags, _) = split_flags(rest);
                for (k, v) in &flags {
                    match k.as_str() {
                        "network" => {}
                        "mount" => {
                            for kv in v.split(',') {
                                let (k, f) = kv.split_once('=').unwrap_or((kv, ""));
                                if k.trim().eq_ignore_ascii_case("from") {
                                    image_ok(f, &stages, "RUN --mount from")
                                        .map_err(&mut say)
                                        .ok();
                                }
                            }
                        }
                        _ => say(format!("RUN --{}: not a flag this program knows", shown(k))),
                    }
                }
            }
            _ => {}
        }
    }
    if stages.is_empty() && out.is_empty() {
        out.push("no FROM".into());
    }
    out
}

/// The text of a line as it is shown: `safe`, with a tab as spaces.
pub fn shown(s: &str) -> String {
    safe(&s.replace('\t', "    "))
}

/// Whether an image of `FROM`, `--from` or a mount is one the build may take: `scratch`, a stage
/// before it, or a name with its digest.
fn image_ok(image: &str, stages: &[String], what: &str) -> Result<(), String> {
    let lower = image.to_ascii_lowercase();
    if image.contains('$') {
        return Err(format!(
            "{what} {}: a variable, so the image is decided at the build",
            shown(image)
        ));
    }
    if lower == "scratch" || stages.contains(&lower) {
        return Ok(());
    }
    if let Ok(i) = image.parse::<usize>() {
        if i < stages.len() {
            return Ok(());
        }
    }
    let pinned = image.rsplit_once("@sha256:").is_some_and(|(name, d)| {
        !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"./:_-".contains(&b))
            && d.len() == 64
            && d.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    });
    if pinned {
        Ok(())
    } else {
        Err(format!(
            "{what} {}: name the image by its digest, as <name>@sha256:<64 hex digits>",
            shown(image)
        ))
    }
}

/// `sha256:<64 hex>` (a download) or a commit's 40 or 64 hex (git): what BuildKit checks.
fn checksum_ok(v: &str) -> bool {
    let hex = |h: &str, n: &[usize]| {
        n.contains(&h.len())
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    v.strip_prefix("sha256:").is_some_and(|h| hex(h, &[64])) || hex(v, &[40, 64])
}

fn remote(src: &str) -> bool {
    let scheme = src.split_once("://").is_some_and(|(s, _)| {
        s.starts_with(|c: char| c.is_ascii_alphabetic())
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
    });
    scheme || src.starts_with("git@")
}

/// Whether a here-document may begin. BuildKit takes every word that matches `^\d*<<-?[^<]*$`
/// once its quotes, escapes and variables are worked out, so `<<#`, `2<<x`, `<\<x`, `<"<"x` and
/// `<${A:+ }<x` all begin one. No exception, not even in quotes or a shell's arithmetic: more than
/// one `<` in the instruction is refused.
fn heredoc(s: &str) -> bool {
    s.matches('<').count() > 1
}

/// `--a=b --c rest` as [(a, b), (c, "")] and `rest`: Docker's flags are `--name=value`.
fn split_flags(s: &str) -> (Vec<(String, String)>, &str) {
    let mut flags = Vec::new();
    let mut rest = s.trim_start();
    while let Some(f) = rest.strip_prefix("--") {
        let (tok, r) = f.split_once(char::is_whitespace).unwrap_or((f, ""));
        let (k, v) = tok.split_once('=').unwrap_or((tok, ""));
        flags.push((k.to_ascii_lowercase(), v.to_string()));
        rest = r.trim_start();
    }
    (flags, rest)
}

fn json_array(s: &str) -> Option<Vec<String>> {
    let s = s.trim();
    if !s.starts_with('[') {
        return None;
    }
    serde_json::from_str(s).ok()
}

/// The instructions, each with the number of its first line. A line that ends in a backslash goes
/// on in the next, past empty lines and comments, as Docker reads it. A parser directive is refused
/// (into `out`) wherever it stands: `syntax` fetches and runs a frontend image, `escape` changes how
/// lines join.
fn logical_lines(lines: &[&str], out: &mut Vec<String>) -> Vec<(usize, String)> {
    let mut v = Vec::new();
    let mut i = 0;
    let comment = |l: &str| {
        let t = l.trim();
        t.is_empty() || t.starts_with('#')
    };
    while i < lines.len() {
        let l = lines[i].strip_suffix('\r').unwrap_or(lines[i]);
        if comment(l) {
            if let Some((k, _)) = l.trim().trim_start_matches('#').split_once('=') {
                let k = k.trim().to_ascii_lowercase();
                if matches!(k.as_str(), "syntax" | "escape" | "check") {
                    out.push(format!(
                        "line {}: the parser directive {k}=: it fetches a frontend image or changes how the file is read",
                        i + 1
                    ));
                }
            }
            i += 1;
            continue;
        }
        let first = i + 1;
        let mut buf = String::new();
        loop {
            let cur = lines[i].strip_suffix('\r').unwrap_or(lines[i]);
            i += 1;
            let t = cur.trim_end_matches([' ', '\t']);
            // whether a parser takes it for an escaped backslash or a continued line is not certain
            if t.ends_with("\\\\") {
                out.push(format!(
                    "line {i}: ends in two backslashes, which can be read two ways"
                ));
            }
            match t.strip_suffix('\\') {
                Some(part) => {
                    buf.push_str(part);
                    while i < lines.len() && comment(lines[i]) {
                        i += 1;
                    }
                    if i >= lines.len() {
                        break;
                    }
                }
                None => {
                    buf.push_str(cur);
                    break;
                }
            }
        }
        v.push((first, buf));
    }
    v
}

/// The lines of `new` against `old` as they are shown, each with its number: those between the
/// lines both have at the start and at the end, removed (`-`, numbered as in `old`) and added
/// (`+`, as in `new`). Empty: the same.
pub fn changes(old: &[u8], new: &[u8]) -> Vec<String> {
    let (o, n) = (String::from_utf8_lossy(old), String::from_utf8_lossy(new));
    let (o, n): (Vec<&str>, Vec<&str>) = (o.lines().collect(), n.lines().collect());
    let start = o.iter().zip(&n).take_while(|(a, b)| a == b).count();
    let end = o[start..]
        .iter()
        .rev()
        .zip(n[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let mut v = Vec::new();
    for (i, l) in o[start..o.len() - end].iter().enumerate() {
        v.push(format!("- {:>4} {}", start + i + 1, shown(l)));
    }
    for (i, l) in n[start..n.len() - end].iter().enumerate() {
        v.push(format!("+ {:>4} {}", start + i + 1, shown(l)));
    }
    v
}

/// All of the file as it is shown, each line with its number.
pub fn lines(b: &[u8]) -> Vec<String> {
    let t = String::from_utf8_lossy(b);
    t.lines()
        .enumerate()
        .map(|(i, l)| format!("  {:>4} {}", i + 1, shown(l)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const C: &str = "0123456789abcdef0123456789abcdef01234567";

    fn refused(t: &str) -> Vec<String> {
        check(t.as_bytes())
    }

    #[test]
    fn a_pinned_file_passes() {
        let t = format!(
            "# tools for trusted\nARG V=1\nFROM --platform=linux/arm64 debian@sha256:{D} AS base\nRUN apt-get update && \\\n    # a comment in between\n    apt-get install -y git\nFROM base\nCOPY --from=base /etc/os-release /x\nCOPY --from=0 /a /b\nCOPY --from=ghcr.io/o/tool:1@sha256:{D} /bin/t /usr/local/bin/\nADD --checksum=sha256:{D} https://example.com/a.tgz /opt/\nADD --checksum={C} git@example.com:o/r.git /src\nRUN --mount=type=cache,target=/var/cache/apt true\nFROM scratch\nUSER 1000\n"
        );
        assert_eq!(refused(&t), Vec::<String>::new());
    }

    #[test]
    fn every_image_is_named_by_its_digest() {
        let r = refused("FROM debian:trixie\nRUN true\n");
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(r[0].starts_with("line 1: FROM debian:trixie: name the image by its digest"));
        let r = refused(&format!(
            "FROM a@sha256:{D}\nCOPY --from=alpine /x /y\nRUN --mount=type=bind,from=busybox,target=/b true\nFROM ${{BASE}}\nFROM a@sha256:{}\nFROM A@sha256:{D}\n",
            &D[1..]
        ));
        assert_eq!(r.len(), 5, "{r:?}");
        assert!(r[0].starts_with("line 2: COPY --from alpine"), "{r:?}");
        assert!(
            r[1].starts_with("line 3: RUN --mount from busybox"),
            "{r:?}"
        );
        assert!(r[2].contains("a variable"), "{r:?}");
        assert!(r[3].starts_with("line 5:"), "{r:?}");
        assert!(r[4].starts_with("line 6:"), "{r:?}");
        // a stage's number only once it is there
        let r = refused(&format!("FROM a@sha256:{D}\nCOPY --from=1 /x /y\n"));
        assert_eq!(r.len(), 1, "{r:?}");
    }

    #[test]
    fn nothing_comes_from_the_folder() {
        let r = refused(&format!(
            "FROM a@sha256:{D}\nCOPY . /src\nADD tool.tgz /opt/\nADD [\"a b\", \"/c\"]\nCOPY x\n"
        ));
        assert_eq!(r.len(), 4, "{r:?}");
        assert!(r[0].contains("COPY .: a file of the project's folder"));
        assert!(r[1].contains("ADD tool.tgz"));
        assert!(r[2].contains("ADD a b"));
        assert!(r[3].contains("takes a source and a destination"));
    }

    #[test]
    fn what_cannot_be_read_as_it_runs_is_refused() {
        for (t, want) in [
            (
                "# syntax=docker/dockerfile:1\nFROM x\n",
                "line 1: the parser directive syntax=",
            ),
            (
                "#escape=`\nFROM x\n",
                "line 1: the parser directive escape=",
            ),
            ("ONBUILD RUN x\n", "line 1: ONBUILD"),
            ("FETCH x\n", "line 1: FETCH is no instruction"),
            ("RUN true\n", "line 1: RUN before the first FROM"),
            ("\n", "no FROM"),
            ("FROM a b c d\n", "line 1: FROM takes an image"),
            ("FROM --network=host x\n", "line 1: FROM --network"),
        ] {
            let r = refused(t);
            assert!(r.iter().any(|l| l.starts_with(want)), "{t:?}: {r:?}");
        }
        let r = refused(&format!("FROM a@sha256:{D}\nRUN <<EOF\nFROM evil\nEOF\n"));
        assert!(r[0].starts_with("line 2: more than one <"), "{r:?}");
        let r = refused(&format!(
            "FROM a@sha256:{D}\nRUN --security=insecure true\n"
        ));
        assert!(r[0].starts_with("line 2: RUN --security"), "{r:?}");
        // what BuildKit may read otherwise than a plain reading
        for t in [
            "RUN true \\\\\nFROM evil:latest\n",
            "RUN --mount=type=bind,\"from=alpine\",target=/m true\n",
            "RUN --mount=type=bind,From=alpine,target=/m true\n",
            "RUN --mount=\"type=bind,from=alpine\" true\n",
            "COPY --from=\\alpine /a /b\n",
        ] {
            let t = format!("FROM a@sha256:{D}\n{t}");
            assert!(!refused(&t).is_empty(), "{t:?}");
        }
        let r = refused(&format!("FROM a@sha256:{D}\nRUN true \\\\\nUSER 1\n"));
        assert!(r[0].starts_with("line 2: ends in two backslashes"), "{r:?}");
        let r = refused(&format!("FROM a@sha256:{D}\nRUN echo \u{202e}x\n"));
        assert_eq!(
            r,
            ["line 2: a character that is not shown as it is (\\u{202e})"]
        );
        assert_eq!(check(b"FROM \xff\n"), ["not UTF-8 text"]);
        // one < is a redirection
        assert!(refused(&format!("FROM a@sha256:{D}\nRUN wc -l < /etc/passwd\n")).is_empty());
        // every way BuildKit begins one, whatever the word after the <<
        for w in [
            "cat <<-# >/f",
            "cat <<# >/f",
            "cat <<.E",
            "cat <<1",
            "cat 2<<x",
            "cat $A<<x",
            "cat \\<<x",
            "cat \"<<\"x",
            "echo $((1))<<x",
            "echo $((1<<x",
            "echo $((1<<2))",
            "echo '$((' <<# '))'",
            "echo \"$((\" <<# \"))\"",
            "cat <\\<#",
            "cat <\"<\"#",
            "cat <'<'#",
            "cat <$A<#",
            "cat <${A:+ x}<#",
            "cat < <(true) <#",
            "[\"sh\", \"-c\", \"cat <<#\"]",
        ] {
            let r = refused(&format!(
                "FROM a@sha256:{D}\nRUN {w}\nRUN x\n\t#\nFROM evil:latest\n"
            ));
            assert!(
                r[0].starts_with("line 2: more than one < in a RUN"),
                "{w}: {r:?}"
            );
        }
        // a download is fixed by its checksum, git by its commit
        for (add, want) in [
            (
                "ADD https://example.com/a /a",
                "line 2: ADD https://example.com/a: a download without --checksum",
            ),
            (
                "ADD git@example.com:o/r.git /r",
                "line 2: ADD git@example.com:o/r.git: a download without --checksum",
            ),
            (
                "ADD --checksum=md5:00 https://example.com/a /a",
                "line 2: ADD --checksum=md5:00: sha256:<64 hex>",
            ),
            (
                "ADD --checksum=main git@example.com:o/r.git /r",
                "line 2: ADD --checksum=main: sha256:<64 hex>",
            ),
        ] {
            let r = refused(&format!("FROM a@sha256:{D}\n{add}\n"));
            assert_eq!(r.len(), 1, "{add}: {r:?}");
            assert!(r[0].starts_with(want), "{add}: {r:?}");
        }
        // the case that was read through: the << in quotes after an arithmetic's start
        let r = refused(&format!(
            "FROM a@sha256:{D}\nRUN echo '$((' <<# '))'\nRUN x \\\n#\nCOPY --from=a@sha256:{D} /a /b\n"
        ));
        assert_eq!(r.len(), 1, "{r:?}");
        assert!(
            r[0].starts_with("line 2: more than one < in a RUN"),
            "{r:?}"
        );
        for w in [
            "COPY <<# /f",
            "COPY --from=scratch <\"<\"# /f",
            "ADD [\"<<#\", \"/f\"]",
        ] {
            let r = refused(&format!("FROM a@sha256:{D}\n{w}\nx\n#\n"));
            assert!(r[0].starts_with("line 2: more than one <"), "{w}: {r:?}");
        }
        let r = refused(&format!("FROM a@sha256:{D}\nCOPY <<# /f\nx\n#\n"));
        assert!(r[0].starts_with("line 2: more than one <"), "{r:?}");
    }

    #[test]
    fn a_continued_line_keeps_the_number_of_its_first() {
        let r = refused("FROM x@sha256:00\n\nRUN a \\\n  b\nCOPY \\\n . /x\n");
        assert!(r[0].starts_with("line 1:"), "{r:?}");
        assert!(r[1].starts_with("line 5: COPY ."), "{r:?}");
    }

    #[test]
    fn the_changes_are_the_lines_between_what_both_have() {
        let old = b"FROM a\nRUN x\nRUN y\nUSER 1\n";
        let new = b"FROM a\nRUN z\nUSER 1\n";
        assert_eq!(
            changes(old, new),
            ["-    2 RUN x", "-    3 RUN y", "+    2 RUN z"]
        );
        assert!(changes(old, old).is_empty());
        assert_eq!(changes(b"A\n", b"A\nB\n"), ["+    2 B"]);
        assert_eq!(lines(b"A\n\tB\n"), ["     1 A", "     2     B"]);
    }
}
