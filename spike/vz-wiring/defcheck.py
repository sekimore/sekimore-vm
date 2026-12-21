#!/usr/bin/env python3
"""The mechanical rules for an environment definition (Issue #9, step 2), run on the host.

  defcheck.py DIR [--rules human-rules.json] [--json]

DIR is the definition: a Dockerfile at its top and the files it copies (the whole build
context). Prints one line per hit, "path:line: REFUSE|WARN rule: reason", and exits 1 when any
hit is REFUSE, 0 otherwise (2 on a usage error). REFUSE cannot be approved; WARN is shown to the
person, who decides. Python 3.9, standard library only (the Mac's python3).

The checker is default-deny where it can be: unknown instructions, flags and shell constructs
it does not model are refused rather than guessed. It is still a pattern check over a
Turing-complete language: see "The rules" in README.md for what it cannot prove.
"""

import argparse
import json
import os
import posixpath
import re
import stat
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
DEFAULT_RULES = os.path.join(HERE, "human-rules.json")

MAX_FILES = 200
MAX_BYTES = 1 << 20  # the whole definition
REFUSE, WARN = "REFUSE", "WARN"

# ---- the rules' vocabulary -------------------------------------------------------------------

INSTRUCTIONS = {"FROM", "RUN", "CMD", "LABEL", "EXPOSE", "ENV", "ADD", "COPY", "ENTRYPOINT",
                "VOLUME", "USER", "WORKDIR", "ARG", "STOPSIGNAL", "HEALTHCHECK"}
# refused instructions and why
REFUSED_INSTRUCTIONS = {
    "SHELL": "SHELL changes the interpreter every later RUN goes through; the checker reads RUN as sh",
    "ONBUILD": "ONBUILD hides instructions that run in a later build",
    "MAINTAINER": "MAINTAINER is deprecated; use LABEL",
}
DOWNLOADERS = {"curl", "wget", "aria2c", "axel", "fetch", "http", "https", "httpie", "xh",
               "lwp-download", "lwp-request", "GET", "HEAD", "POST", "nc", "ncat", "netcat",
               "socat", "ftp", "tftp", "scp", "sftp", "rsync", "ssh", "svn", "hg", "bzr",
               "docker", "podman", "skopeo", "crane", "oras", "regctl", "gh", "s3cmd", "aws",
               "gsutil", "rclone", "transmission-cli"}
GIT_FETCH = {"clone", "fetch", "pull", "archive", "submodule", "ls-remote", "remote"}
SHELLS = {"sh", "bash", "dash", "zsh", "ksh", "mksh", "ash", "fish", "csh", "tcsh", "yash",
          "posh", "rbash"}
OTHER_INTERP = {"perl", "ruby", "node", "nodejs", "deno", "bun", "php", "lua", "luajit",
                "tclsh", "wish", "Rscript", "R", "pwsh", "powershell", "osascript", "jshell",
                "groovy", "julia", "expect", "irb", "pypy", "pypy3", "guile", "sbcl", "racket",
                "elixir", "erl", "escript", "java", "kotlin", "scala", "swift", "dotnet",
                "awk", "gawk", "mawk", "nawk", "busybox", "jq", "gdb", "vim", "vi", "ex",
                "emacs", "nvim"}
PY_RE = re.compile(r"^python[0-9.]*$")
# commands that run the rest of their words as a command
WRAPPERS = {"sudo", "doas", "env", "nice", "nohup", "timeout", "stdbuf", "setsid", "command",
            "builtin", "exec", "time", "ionice", "chrt", "taskset", "unshare", "nsenter",
            "chroot", "runuser", "su", "xargs", "flock", "watch", "parallel", "script",
            "faketime", "proot", "fakeroot", "strace", "ltrace", "catchsegv", "valgrind",
            "eatmydata", "tini", "dumb-init", "gosu", "su-exec", "setpriv", "capsh", "find",
            "systemd-run", "dbus-run-session", "start-stop-daemon", "daemonize", "entr"}
OPAQUE_BUILTINS = {"eval": "eval runs text built at run time",
                   "alias": "alias renames commands, so names no longer say what runs",
                   "unalias": "alias handling is not modelled",
                   "trap": "trap runs a command later, on a signal",
                   "enable": "enable swaps builtins",
                   "hash": "hash -p maps a name to another program",
                   "shopt": "shopt changes how the shell reads commands (expand_aliases)",
                   "mapfile": "mapfile -C runs a callback", "readarray": "readarray -C runs a callback",
                   "case": "case ... esac is not modelled", "select": "select is not modelled",
                   "function": "shell functions rename commands, so names no longer say what runs",
                   "coproc": "coproc is not modelled", "fc": "fc re-runs history",
                   "bind": "bind is not modelled", "complete": "complete -C runs a command",
                   "compgen": "compgen -C runs a command", "let": "let evaluates text"}
DECODE_FLAGS = {"base64": {"-d", "--decode", "-D"}, "base32": {"-d", "--decode"},
                "basenc": {"-d", "--decode"}, "xxd": {"-r", "-revert"},
                "uudecode": None, "openssl": None, "rev": None, "gpg": {"-d", "--decrypt"}}
SKIP_KEYWORDS = {"if", "then", "else", "elif", "fi", "do", "done", "while", "until", "!",
                 "{", "}", "[[", "]]"}
# environment variables that make later commands run other code
HIDDEN_CODE_ENV = {"BASH_ENV", "ENV", "PROMPT_COMMAND", "LD_PRELOAD", "LD_AUDIT",
                   "PERL5OPT", "PERL5DB", "NODE_OPTIONS", "PYTHONSTARTUP", "PYTHONINSPECT",
                   "RUBYOPT", "GIT_SSH_COMMAND", "GIT_EXTERNAL_DIFF", "GIT_PAGER", "PAGER",
                   "EDITOR", "VISUAL", "SHELLOPTS", "BASHOPTS", "IFS", "PS4", "GIT_CONFIG_PARAMETERS",
                   "GIT_CONFIG_COUNT", "JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "DOTNET_STARTUP_HOOKS"}
CHANGES_PATH_ENV = {"PATH", "LD_LIBRARY_PATH", "PYTHONPATH", "NODE_PATH", "PERL5LIB", "RUBYLIB",
                    "GEM_HOME", "GOPATH", "CDPATH"}
SOURCE_ENV = {"PIP_INDEX_URL", "PIP_EXTRA_INDEX_URL", "PIP_FIND_LINKS", "PIP_TRUSTED_HOST",
              "UV_INDEX_URL", "UV_EXTRA_INDEX_URL", "UV_INDEX", "UV_FIND_LINKS",
              "NPM_CONFIG_REGISTRY", "npm_config_registry", "YARN_REGISTRY", "YARN_NPM_REGISTRY_SERVER",
              "BUN_CONFIG_REGISTRY", "GOPROXY", "GONOSUMDB", "GOFLAGS", "CARGO_REGISTRIES_CRATES_IO_PROTOCOL",
              "GEM_SOURCE", "CONDA_CHANNELS", "PIP_CONFIG_FILE", "NPM_CONFIG_USERCONFIG"}
# files that choose where packages come from (written by RUN, or a COPY destination)
SOURCE_FILES = re.compile(r"(sources\.list|/etc/apt/(preferences|apt\.conf|trusted\.gpg|keyrings)"
                          r"|/usr/share/keyrings|pip\.conf|pip\.ini|\.pypirc|\.npmrc|\.yarnrc|\.bunfig"
                          r"|bunfig\.toml|\.gemrc|\.condarc|cargo/config|/etc/apk/repositories"
                          r"|/etc/apk/keys|yum\.repos\.d|/etc/zypp|\.pydistutils\.cfg|uv\.toml)")
SECRET_NAME = re.compile(r"(TOKEN|SECRET|PASSW|PASSPHRASE|CREDENTIAL|API_?KEY|PRIVATE_?KEY|ACCESS_?KEY|AUTH|COOKIE|SESSION)", re.I)
SECRET_VALUE = re.compile(r"(gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|AKIA[0-9A-Z]{16}"
                          r"|xox[abposr]-[A-Za-z0-9-]{10,}|-----BEGIN [A-Z ]*PRIVATE KEY|sk-[A-Za-z0-9_-]{20,}"
                          r"|glpat-[A-Za-z0-9_-]{20,}|npm_[A-Za-z0-9]{30,}|AIza[0-9A-Za-z_-]{30,})")
URL_RE = re.compile(r"\b([a-zA-Z][a-zA-Z0-9+.-]*)://([^/\s'\"?#)`]*)")
BIDI = re.compile("[\u202a-\u202e\u2066-\u2069\u200e\u200f\u061c\u200b-\u200d\u2060\ufeff]")
CTRL = re.compile(r"[\x00-\x08\x0b-\x1f\x7f-\x9f]")


class Hits:
    def __init__(self):
        self.items = []

    def add(self, path, line, level, rule, reason):
        key = (path, line, level, rule, reason)
        if key not in self.items:
            self.items.append(key)

    def refused(self):
        return any(h[2] == REFUSE for h in self.items)


def load_rules(path):
    with open(path) as f:
        r = json.load(f)
    return {"base_images": list(r.get("base_images", [])),
            "package_sources": list(r.get("package_sources", []))}


def host_allowed(host, allowed):
    host = host.rsplit("@", 1)[-1]  # userinfo: https://allowed.example@evil.example/
    if host.startswith("["):
        host = host.split("]", 1)[0] + "]"
    else:
        host = host.split(":", 1)[0]
    host = host.lower().rstrip(".")
    for a in allowed:
        a = a.lower()
        if a.startswith("."):
            if host.endswith(a):
                return True
        elif host == a:
            return True
    return False


def url_hosts(text):
    return [(m.group(1).lower(), m.group(2)) for m in URL_RE.finditer(text)]


def normalize_image(ref):
    """'debian:trixie@sha256:...' -> ('docker.io/library/debian', 'trixie', 'sha256:...')"""
    digest = ""
    if "@" in ref:
        ref, digest = ref.split("@", 1)
    tag = ""
    last = ref.rsplit("/", 1)[-1]
    if ":" in last:
        ref, tag = ref.rsplit(":", 1)
    parts = ref.split("/")
    if len(parts) == 1:
        parts = ["docker.io", "library"] + parts
    elif not ("." in parts[0] or ":" in parts[0] or parts[0] == "localhost"):
        parts = ["docker.io"] + parts
    if parts[0] in ("index.docker.io", "registry-1.docker.io"):
        parts[0] = "docker.io"
    return "/".join(parts).lower(), tag, digest


# ---- shell lexer -----------------------------------------------------------------------------

class LexError(Exception):
    pass


class Word:
    def __init__(self, off):
        self.off = off
        self.text = ""      # after quote removal; substitutions kept as written
        self.quoted = False  # quotes or backslashes appeared
        self.expand = False  # $var, ${...}, $(...), `...`, <(...)
        self.subs = []       # [(kind, inner text, offset of inner)]
        self.ansi = False    # $'...' with backslash escapes
        self.params = []     # ${...} bodies
        self.glob = False

    @property
    def literal(self):
        return not (self.expand or self.ansi)

    def __repr__(self):
        return "W(%r)" % self.text


class Op:
    def __init__(self, op, off):
        self.op = op
        self.off = off

    def __repr__(self):
        return "Op(%r)" % self.op


OPS = ["<<<", "<<-", "&>>", "<<", ">>", "&&", "||", ";;", "|&", ">&", "<&", "<>", ">|", "&>",
       "|", ";", "&", "(", ")", "<", ">", "\n"]
REDIRECTS = {"<", ">", ">>", "<>", ">|", ">&", "<&", "&>", "&>>"}


def scan_close(s, i, close):
    """s[i:] after an opening ( or {; returns the index of the matching close. Quotes, escapes
    and nesting are followed."""
    opener = {")": "(", "}": "{"}[close]
    depth = 1
    n = len(s)
    while i < n:
        c = s[i]
        if c == "\\":
            i += 2
            continue
        if c == "'":
            j = s.find("'", i + 1)
            if j < 0:
                raise LexError("unterminated '")
            i = j + 1
            continue
        if c == '"':
            i = scan_dquote(s, i + 1)
            continue
        if c == "`":
            j = i + 1
            while j < n and s[j] != "`":
                j += 2 if s[j] == "\\" else 1
            if j >= n:
                raise LexError("unterminated `")
            i = j + 1
            continue
        if c == opener:
            depth += 1
        elif c == close:
            depth -= 1
            if depth == 0:
                return i
        i += 1
    raise LexError("unterminated %s" % opener)


def scan_dquote(s, i):
    """s[i:] after an opening "; returns the index after the closing one."""
    n = len(s)
    while i < n:
        c = s[i]
        if c == "\\":
            i += 2
            continue
        if c == '"':
            return i + 1
        if c == "$" and s[i + 1:i + 2] == "(":
            i = scan_close(s, i + 2, ")") + 1
            continue
        if c == "`":
            j = i + 1
            while j < n and s[j] != "`":
                j += 2 if s[j] == "\\" else 1
            i = j + 1
            continue
        i += 1
    raise LexError('unterminated "')


def lex(s):
    toks = []
    i, n = 0, len(s)
    while i < n:
        c = s[i]
        if c in " \t\r":
            i += 1
            continue
        if c == "\\" and s[i + 1:i + 2] == "\n":
            i += 2
            continue
        if c == "#":
            j = s.find("\n", i)
            i = n if j < 0 else j
            continue
        if c in "<>" and s[i + 1:i + 2] == "(":
            w = Word(i)
            end = scan_close(s, i + 2, ")")
            w.subs.append(("procsub", s[i + 2:end], i + 2))
            w.expand = True
            w.text = s[i:end + 1]
            toks.append(w)
            i = end + 1
            continue
        op = next((o for o in OPS if s.startswith(o, i)), None)
        if op:
            toks.append(Op(op, i))
            i += len(op)
            continue
        w = Word(i)
        buf = []
        while i < n:
            c = s[i]
            if c in " \t\r\n" or c in "|&;()<>":
                break
            if c == "\\":
                if s[i + 1:i + 2] == "\n":
                    i += 2
                    continue
                w.quoted = True
                buf.append(s[i + 1:i + 2])
                i += 2
                continue
            if c == "'":
                j = s.find("'", i + 1)
                if j < 0:
                    raise LexError("unterminated '")
                w.quoted = True
                buf.append(s[i + 1:j])
                i = j + 1
                continue
            if c == '"':
                j = scan_dquote(s, i + 1)
                inner = s[i + 1:j - 1]
                w.quoted = True
                k = 0
                while k < len(inner):
                    if inner[k] == "$" and inner[k + 1:k + 2] == "(":
                        e = scan_close(inner, k + 2, ")")
                        w.subs.append(("cmdsub", inner[k + 2:e], i + 1 + k + 2))
                        w.expand = True
                        k = e + 1
                        continue
                    if inner[k] == "$" and inner[k + 1:k + 2] == "{":
                        e = scan_close(inner, k + 2, "}")
                        w.params.append(inner[k + 2:e])
                        w.expand = True
                        k = e + 1
                        continue
                    if inner[k] == "$" and re.match(r"[A-Za-z0-9_@*#?$!-]", inner[k + 1:k + 2]):
                        w.expand = True
                    if inner[k] == "`":
                        e = inner.find("`", k + 1)
                        e = len(inner) if e < 0 else e
                        w.subs.append(("backtick", inner[k + 1:e], i + 1 + k + 1))
                        w.expand = True
                        k = e + 1
                        continue
                    k += 1
                buf.append(inner)
                i = j
                continue
            if c == "$":
                nx = s[i + 1:i + 2]
                if nx == "(":
                    e = scan_close(s, i + 2, ")")
                    if s[i + 2:i + 3] == "(":
                        w.params.append(s[i + 2:e])  # $(( arithmetic ))
                    else:
                        w.subs.append(("cmdsub", s[i + 2:e], i + 2))
                    w.expand = True
                    buf.append(s[i:e + 1])
                    i = e + 1
                    continue
                if nx == "{":
                    e = scan_close(s, i + 2, "}")
                    w.params.append(s[i + 2:e])
                    w.expand = True
                    buf.append(s[i:e + 1])
                    i = e + 1
                    continue
                if nx == "'":
                    j = i + 2
                    while j < n and s[j] != "'":
                        j += 2 if s[j] == "\\" else 1
                    if j >= n:
                        raise LexError("unterminated $'")
                    body = s[i + 2:j]
                    if "\\" in body:
                        w.ansi = True
                    w.quoted = True
                    buf.append(body)
                    i = j + 1
                    continue
                if nx == '"':  # $"..." locale string
                    w.quoted = True
                    i += 1
                    continue
                if re.match(r"[A-Za-z0-9_@*#?$!-]", nx):
                    w.expand = True
                    m = re.match(r"[A-Za-z_][A-Za-z0-9_]*|[0-9@*#?$!-]", s[i + 1:])
                    buf.append(s[i:i + 1 + m.end()])
                    i += 1 + m.end()
                    continue
                buf.append(c)
                i += 1
                continue
            if c == "`":
                j = i + 1
                while j < n and s[j] != "`":
                    j += 2 if s[j] == "\\" else 1
                if j >= n:
                    raise LexError("unterminated `")
                w.subs.append(("backtick", s[i + 1:j], i + 1))
                w.expand = True
                buf.append(s[i:j + 1])
                i = j + 1
                continue
            if c in "*?[":
                w.glob = True
            if c == "{" and re.match(r"\{[^{}\s]*,[^{}\s]*\}", s[i:]):
                w.glob = True  # brace expansion: c{u,}rl
            buf.append(c)
            i += 1
        w.text = "".join(buf)
        # "2>": a file descriptor number in front of a redirection belongs to it
        if re.fullmatch(r"[0-9]+", w.text) and not w.quoted and i < n and s[i] in "<>":
            continue
        toks.append(w)
    return toks


# ---- shell analysis --------------------------------------------------------------------------

class Cmd:
    def __init__(self):
        self.words = []
        self.redirs = []  # (op, Word)


class ShellState:
    """What one Dockerfile (or script) has done so far, across RUN instructions."""

    def __init__(self):
        self.downloads = set()  # basenames of files and directories written by downloaders
        self.tainted = False    # a download was unpacked
        self.written = set()    # basenames of files the build wrote with shell redirections, tee, sed -i


def basename(p):
    p = p.rstrip("/")
    return posixpath.basename(p) if p else p


def split_commands(toks, report):
    """tokens -> list of pipelines (lists of Cmd)"""
    pipelines = [[Cmd()]]
    i = 0
    while i < len(toks):
        t = toks[i]
        cur = pipelines[-1][-1]
        if isinstance(t, Op):
            if t.op in ("|", "|&"):
                pipelines[-1].append(Cmd())
            elif t.op in REDIRECTS:
                if i + 1 < len(toks) and isinstance(toks[i + 1], Word):
                    cur.redirs.append((t.op, toks[i + 1]))
                    i += 1
            elif t.op in ("<<", "<<-", "<<<"):
                report(t.off, REFUSE, "heredoc", "a here-document or here-string feeds text to a command's stdin")
                if i + 1 < len(toks) and isinstance(toks[i + 1], Word):
                    cur.redirs.append((t.op, toks[i + 1]))
                    i += 1
            elif t.op == "(" and cur.words and not cur.redirs and i + 1 < len(toks) \
                    and isinstance(toks[i + 1], Op) and toks[i + 1].op == ")":
                report(t.off, REFUSE, "opaque", "a shell function (%s) renames commands" % cur.words[-1].text)
                i += 1
            else:
                pipelines.append([Cmd()])
        else:
            cur.words.append(t)
        i += 1
    # empty places stay: in "(curl x) | sh" sh is still the second element of its pipeline
    return [p for p in pipelines if any(c.words or c.redirs for c in p)]


def is_interp(name):
    return name in SHELLS or name in OTHER_INTERP or bool(PY_RE.match(name))


def analyze_shell(text, report, rules, state, depth=0, in_subst=False):
    """report(offset, level, rule, reason); offsets are into text."""
    if depth > 8:
        report(0, REFUSE, "opaque", "commands nested deeper than 8 levels")
        return
    try:
        toks = lex(text)
    except LexError as e:
        report(0, REFUSE, "parse", "the shell text cannot be read: %s" % e)
        return
    for t in toks:
        if not isinstance(t, Word):
            continue
        for kind, inner, off in t.subs:
            sub_report = (lambda o, lv, r, why, _b=off: report(_b + o, lv, r, why))  # noqa: E731
            if kind == "procsub":
                if t.text.startswith(">("):
                    report(off, REFUSE, "opaque", "a process substitution >(...) runs a command on another command's output")
                analyze_shell(inner, sub_report, rules, state, depth + 1, in_subst=True)
            else:
                analyze_shell(inner, sub_report, rules, state, depth + 1, in_subst=True)
        if t.ansi:
            report(t.off, REFUSE, "decode", "$'...' with escapes builds text that cannot be read as written")
        for p in t.params:
            if p.startswith("!") or "IFS" in p:
                report(t.off, REFUSE, "opaque", "${%s}: indirect expansion or IFS" % p)
        if re.match(r"^\$IFS|.*\$IFS", t.text):
            report(t.off, REFUSE, "opaque", "$IFS used to build words")
        if "/dev/tcp/" in t.text or "/dev/udp/" in t.text:
            report(t.off, REFUSE, "fetch-exec", "bash network redirection (%s)" % t.text)
        for scheme, host in url_hosts(t.text):
            if not host_allowed(host, rules["package_sources"]):
                report(t.off, WARN, "url-host", "%s://%s is not a package source on the allow list" % (scheme, host))
    for pipe in split_commands(toks, report):
        down_at = None
        for idx, cmd in enumerate(pipe):
            kind = analyze_command(cmd, idx, pipe, down_at, report, rules, state, depth, in_subst)
            if kind == "download" and down_at is None:
                down_at = idx


STARTUP_FILES = re.compile(r"(\.bashrc|\.bash_profile|\.bash_login|\.profile|\.zshrc|\.zprofile|\.zshenv|"
                           r"/etc/profile|/etc/bash\.bashrc|/etc/environment|/etc/zsh/|\.config/fish|cron|"
                           r"/etc/systemd|/etc/init\.d|/etc/rc\.local|/etc/ld\.so\.preload|\.ssh/rc|/etc/sshrc|"
                           r"/etc/update-motd\.d|\.vscode|\.git/hooks|/etc/gitconfig|\.gitconfig|\.inputrc|/etc/sudoers)")


def written(w, state, report):
    if w.text.startswith("&") or re.fullmatch(r"[0-9]+", w.text):
        return
    state.written.add(basename(w.text))
    if STARTUP_FILES.search(w.text):
        report(w.off, WARN, "startup-file", "writes %s, which runs or configures commands in the human VM" % w.text)


# what may name a downloaded file (see analyze_command); cp/mv/ln/dd/rsync/install/chmod carry
# the tracking or have rules of their own
READ_ONLY = {"sha256sum", "sha512sum", "sha384sum", "sha224sum", "sha1sum", "md5sum", "b2sum", "cksum",
             "cat", "rm", "ls", "test", "[", "[[", "wc", "stat", "file", "head", "tail", "cmp", "diff",
             "du", "echo", "printf", "true", "chown", "touch", "mkdir", "rmdir", "cp", "mv", "ln",
             "dd", "rsync", "install", "chmod", "grep", "cut", "sort", "uniq", "tr", "comm", "join", "nl",
             "fold", "od", "hexdump"}
# commands that only read: find -exec may run them on what it finds, and they may take patterns
PURE_READ = {"sha256sum", "sha512sum", "sha384sum", "sha224sum", "sha1sum", "md5sum", "b2sum", "cksum",
             "cat", "ls", "test", "[", "[[", "wc", "stat", "file", "head", "tail", "cmp", "diff", "du",
             "echo", "printf", "true", "grep", "cut", "sort", "uniq", "comm", "nl", "od", "rm", "rmdir"}


def word_report(report, w):
    return lambda lv, r, why: report(w.off, lv, r, why)


def assignment(w):
    m = re.match(r"^([A-Za-z_][A-Za-z0-9_]*)(\+?=)", w.text)
    return m.group(1) if m and not w.text.startswith(("'", '"')) else None


def check_env_name(name, value, rep, rules):
    if name in HIDDEN_CODE_ENV:
        rep(REFUSE, "opaque", "%s makes later commands run other code" % name)
    elif name in SOURCE_ENV:
        hosts = [h for _, h in url_hosts(value)]
        if not hosts or any(not host_allowed(h, rules["package_sources"]) for h in hosts):
            rep(REFUSE, "package-source", "%s=%s: a package source not on the allow list" % (name, value))
    elif name in CHANGES_PATH_ENV:
        rep(WARN, "env-path", "%s changes which program or library a name finds" % name)


def analyze_command(cmd, idx, pipe, down_at, report, rules, state, depth, in_subst):
    words = list(cmd.words)
    for op, target in cmd.redirs:
        if SOURCE_FILES.search(target.text):
            report(target.off, REFUSE, "package-source", "writes %s, which chooses where packages come from" % target.text)
        if op in (">", ">>", ">|", "&>", "&>>") and target.text not in ("/dev/null", "/dev/stdout", "/dev/stderr"):
            written(target, state, report)
    # leading assignments
    while words and assignment(words[0]):
        a = words.pop(0)
        check_env_name(assignment(a), a.text.split("=", 1)[1], word_report(report, a), rules)
    if not words:
        return None
    # keywords and wrappers
    stdin_from_xargs = False
    while words:
        w0 = words[0]
        if w0.literal and not w0.quoted and w0.text in SKIP_KEYWORDS:
            words.pop(0)
            continue
        if w0.literal and not w0.quoted and w0.text in ("for",):
            return None  # the loop header; its words were checked above
        if w0.literal and not w0.quoted and w0.text == "in":
            return None
        name0 = basename(w0.text)
        if w0.literal and not w0.quoted and name0 in WRAPPERS:
            words.pop(0)
            if name0 == "xargs":
                stdin_from_xargs = True
            if name0 == "env" and any(x.text.startswith(("-S", "--split-string")) for x in words):
                report(w0.off, REFUSE, "opaque", "env -S splits a string into a command")
                return None
            if name0 in ("su", "runuser", "script") and any(x.text in ("-c", "--command") for x in words):
                k = next(j for j, x in enumerate(words) if x.text in ("-c", "--command"))
                if k + 1 < len(words):
                    code = words[k + 1]
                    if not code.literal:
                        report(code.off, REFUSE, "opaque", "%s -c with a computed command" % name0)
                    else:
                        analyze_shell(code.text, lambda o, lv, r, why: report(code.off, lv, r, why),
                                      rules, state, depth + 1)
                return None
            if name0 == "find":
                k = next((j for j, x in enumerate(words) if x.text in ("-exec", "-execdir", "-ok", "-okdir")), None)
                if k is None:
                    return None
                words = words[k + 1:]
                words = words[:next((j for j, x in enumerate(words) if x.text in (";", "+")), len(words))]
                if words and any("{}" in x.text for x in words) and \
                        (words[0].text == "{}" or basename(words[0].text) not in PURE_READ):
                    report(w0.off, REFUSE, "opaque", "find -exec runs the files it finds ({})")
                    return None
                continue
            # the wrapper's own options and arguments
            while words and (words[0].text.startswith("-") or assignment(words[0])
                             or (name0 in ("timeout", "nice", "chrt", "taskset", "ionice")
                                 and re.fullmatch(r"[0-9.]+[smhd]?", words[0].text))
                             or (name0 in ("sudo", "su", "runuser", "chroot", "gosu", "su-exec", "flock",
                                           "setpriv", "nsenter", "unshare") and words[0].text
                                 and not is_interp(basename(words[0].text))
                                 and basename(words[0].text) not in DOWNLOADERS
                                 and name0 in ("chroot", "gosu", "su-exec", "flock") and len(words) > 1)):
                a = words.pop(0)
                if assignment(a):
                    check_env_name(assignment(a), a.text.split("=", 1)[1], word_report(report, a), rules)
                elif a.text in ("-u", "-g", "-n", "-I", "-d", "-s", "-k", "-L", "-P", "-E", "-a", "-C",
                                "-p", "-r", "--user", "--group") and words and name0 in ("sudo", "xargs", "timeout", "doas"):
                    if name0 == "timeout" and a.text in ("-s", "-k"):
                        words.pop(0)
                    elif name0 != "timeout":
                        words.pop(0)
            continue
        break
    if not words:
        return None
    w0 = words[0]
    rep = word_report(report, w0)
    args = words[1:]
    if w0.literal and not w0.quoted and w0.text == "busybox" and args and args[0].literal and not args[0].quoted:
        w0, args = args[0], args[1:]  # busybox <applet>
    if not w0.literal or w0.quoted or (w0.glob and w0.text not in ("[", "[[")):
        rep(REFUSE, "opaque", "the command name %s is computed, quoted or a pattern, so the checker cannot tell what runs" % w0.text)
        return None
    name = basename(w0.text)
    path_exec = "/" in w0.text

    if name in OPAQUE_BUILTINS:
        if name == "hash" and not any(a.text.startswith("-p") for a in args):
            return None
        if name == "shopt" and not any("expand_aliases" in a.text for a in args):
            return None
        if name in ("mapfile", "readarray", "complete", "compgen") and not any(a.text.startswith("-C") for a in args):
            return None
        rep(REFUSE, "opaque", OPAQUE_BUILTINS[name])
        return None
    if name in ("source", "."):
        if [a.text for a in args] == ["/etc/os-release"]:
            return None
        rep(REFUSE, "opaque", "%s runs a file in this shell" % name)
        return None
    if name in ("declare", "typeset", "export", "readonly", "local"):
        if any(re.match(r"^-[a-zA-Z]*f", a.text) for a in args):
            rep(REFUSE, "opaque", "%s -f defines or exports a function" % name)
        for a in args:
            if assignment(a):
                check_env_name(assignment(a), a.text.split("=", 1)[1], word_report(report, a), rules)
        return None

    # decoders: they turn unreadable text into what runs
    if name in DECODE_FLAGS:
        flags = DECODE_FLAGS[name]
        if flags is None or any(a.text in flags or (a.text.startswith("-") and not a.text.startswith("--")
                                                    and any("-" + ch in flags for ch in a.text[1:]))
                                for a in args):
            rep(REFUSE, "decode", "%s decodes text, so what runs cannot be read in the definition" % name)
            return None
    if name in ("printf", "echo"):
        text = " ".join(a.text for a in args)
        if re.search(r"\\(x[0-9a-fA-F]|[0-7]{1,3}|u[0-9a-fA-F]|U[0-9a-fA-F]|c)", text) or \
                (name == "printf" and "%b" in text):
            rep(REFUSE, "decode", "%s with escape sequences builds text that cannot be read as written" % name)
            return None

    # a downloaded file is default-deny: only reading, checksumming, copying, moving or removing it
    # (copies stay tracked) is allowed; anything else that names it (make -f, awk -f, bash --rcfile,
    # node --require, tar -x, an interpreter) is refused
    if (state.downloads or state.written or state.tainted) and name not in PURE_READ:
        # a pattern cannot be matched against what was downloaded or written: /tmp/d* may be it
        for a in list(args) + [t for op, t in cmd.redirs if op in ("<", "<>")]:
            if a.glob and not a.quoted:
                rep(REFUSE, "opaque", "%s %s: a pattern after a download or a written file may name it" % (name, a.text))
                return None
    if name not in DOWNLOADERS and name != "git" and name not in READ_ONLY and state.downloads:
        for a in list(args) + [t for op, t in cmd.redirs if op in ("<", "<>")]:
            hit = next((part for part in re.split(r"[=,:]", a.text) if basename(part) in state.downloads), None)
            if hit:
                rep(REFUSE, "fetch-exec", "%s uses %s, which came from a download (only reading, checksumming, "
                                          "copying or removing a download is allowed)" % (name, a.text))
                return None

    # copying or linking a downloader or interpreter under another name
    if name in ("ln", "cp", "mv", "install", "update-alternatives", "rename", "link"):
        for a in args:
            b = basename(a.text)
            if b in DOWNLOADERS or b in SHELLS or PY_RE.match(b) or b in ("perl", "ruby", "node", "php"):
                if not a.text.startswith("-"):
                    rep(REFUSE, "opaque", "%s %s: a downloader or interpreter under another name hides what later commands do" % (name, a.text))
                    break
        for a in args:
            if SOURCE_FILES.search(a.text):
                rep(REFUSE, "package-source", "%s %s: changes where packages come from" % (name, a.text))
                break
    if name in ("tee", "dd", "truncate", "sed") or name == "cat":
        for a in args:
            if SOURCE_FILES.search(a.text) and not (name == "cat" and not cmd.redirs):
                rep(REFUSE, "package-source", "writes %s, which chooses where packages come from" % a.text)
                break
    if name == "tee":
        for a in args:
            if not a.text.startswith("-"):
                written(a, state, report)
                if idx > 0 and down_at is not None:
                    state.downloads.add(basename(a.text))
    if name == "sed" and any(a.text.startswith("-i") or a.text == "--in-place" for a in args):
        for a in args[1:]:
            if not a.text.startswith("-"):
                written(a, state, report)
    if name in ("echo", "printf") and any(op in (">", ">>", ">|") for op, _ in cmd.redirs):
        # text written to a file may be run later: read it as shell too
        text = " ".join(a.text for a in args if not a.text.startswith("-"))
        # (only what is clearly a fetch-and-exec or decoding: a file the build wrote is refused
        # when it is run anyway, and the text may be data)
        analyze_shell(text, lambda o, lv, r, why: report(w0.off, lv, r, "(text written to a file) " + why)
                      if r in ("fetch-exec", "decode") and lv == REFUSE else None,
                      rules, ShellState(), depth + 1)
    if name in ("cp", "mv", "install", "ln", "rsync", "dd") and args:
        srcs = [a for a in args[:-1] if not a.text.startswith("-")]
        dest = args[-1]
        if any(basename(a.text) in state.downloads for a in srcs):
            state.downloads.add(basename(dest.text))
        if any(basename(a.text) in state.written for a in srcs):
            written(dest, state, report)

    # downloaded files: running them, making them executable
    def tracked(w):
        b = basename(w.text)
        return bool(b) and (b in state.downloads or any(c in state.downloads for c in w.text.split("/") if c))

    def made(w):
        return basename(w.text) in state.written

    execbit = any("x" in a.text or re.fullmatch(r"[0-7]*[1357][0-7]*", a.text) for a in args)
    # by path or by a bare name found on PATH (curl -o /usr/local/bin/tool …; tool)
    if (path_exec and (tracked(w0) or state.tainted)) or (not path_exec and name in state.downloads):
        rep(REFUSE, "fetch-exec", "runs %s, which came from a download" % w0.text)
        return None
    if made(w0):
        rep(REFUSE, "opaque", "runs %s, which the build wrote: its content is not a file of the definition" % w0.text)
        return None
    # install sets mode 755 unless told otherwise
    if name == "install" and not any(a.text in ("-d", "--directory") for a in args):
        execbit = not any(re.fullmatch(r"(-m|--mode=?)?[0-7]*[0246][0246][0246]", a.text) for a in args) or execbit
    if name in ("chmod", "install") and execbit and any(tracked(a) for a in args):
        rep(REFUSE, "fetch-exec", "makes a downloaded file executable")
        return None
    if name in ("chmod", "install") and execbit and any(made(a) for a in args):
        rep(REFUSE, "opaque", "makes a file the build wrote executable: its content is not a file of the definition")
        return None
    if name == "cd" and any(tracked(a) for a in args):
        state.tainted = True
    if state.tainted and name in ("make", "cmake", "ninja", "meson", "configure", "install", "chmod"):
        rep(REFUSE, "fetch-exec", "%s after unpacking a download runs or installs files from it" % name)
        return None
    if name in ("tar", "bsdtar", "unzip", "7z", "7za", "gunzip", "unxz", "bunzip2", "zstd", "cpio", "busybox"):
        if any(tracked(a) for a in args) or (idx > 0 and down_at is not None):
            rep(REFUSE, "fetch-exec", "%s unpacks a download: the checker cannot follow what in it runs later" % name)
            state.tainted = True
        if any(a.text.startswith(("--to-command", "--checkpoint-action", "--use-compress-program", "-I", "--info-script", "--new-volume-script", "-F")) for a in args):
            rep(REFUSE, "opaque", "%s with an option that runs a command" % name)
    if name in ("rsync", "zip", "git", "ssh", "scp") and any(re.match(r"^(-e|--rsh|-TT|--unzip-command|-c|--config-env|--upload-pack|--receive-pack|-o\s*ProxyCommand|--exec)", a.text) for a in args):
        if name != "git" or any("!" in a.text or "alias." in a.text or "sshCommand" in a.text or "fsmonitor" in a.text or "hooksPath" in a.text
                                or "core.pager" in a.text or "credential.helper" in a.text or "upload-pack" in a.text for a in args):
            rep(REFUSE, "opaque", "%s with an option that runs a command" % name)
            return None

    stdin_piped = idx > 0
    if name == "git":
        sub = next((a.text for a in args if not a.text.startswith("-")), "")
        if sub == "config" and any("alias." in a.text or "!" in a.text or "sshCommand" in a.text or "fsmonitor" in a.text
                                   or "hooksPath" in a.text or "url." in a.text for a in args):
            rep(REFUSE, "opaque", "git config that runs commands or rewrites URLs")
            return None
        if sub in ("clone", "fetch", "pull", "archive", "submodule"):
            rep(REFUSE, "fetch-exec", "git %s fetches a tree of files at build time: the checker cannot follow what in it runs later" % sub)
        if sub in GIT_FETCH:
            pos = [a for a in args if not a.text.startswith("-") and a.text != sub]
            if sub == "clone" and pos:
                dest = pos[1].text if len(pos) > 1 else basename(pos[0].text)
                if dest.endswith(".git"):
                    dest = dest[:-4]
                state.downloads.add(basename(dest))
            if in_subst:
                rep(REFUSE, "fetch-exec", "the output of a download is used in a command line")
            return "download"
        return None

    if name in DOWNLOADERS:
        rep(WARN, "download", "%s fetches at build time; the contents are not reviewed (the gateway's rules still apply)" % name)
        if in_subst:
            rep(REFUSE, "fetch-exec", "the output of a download is used in a command line")
        out = None
        # the option that names the output file: curl -o FILE (-O: the URL's name), wget -O FILE
        oflag = "o" if name != "wget" else "O"
        k = 0
        while k < len(args):
            t = args[k].text
            if t in ("--output", "--output-document") and k + 1 < len(args):
                out = args[k + 1].text
                k += 2
                continue
            m = re.match(r"^--(output|output-document)=(.+)$", t)
            if m:
                out = m.group(2)
            elif re.match(r"^-[a-zA-Z]*$", t) and t.endswith(oflag) and k + 1 < len(args):
                out = args[k + 1].text
                k += 2
                continue
            elif re.match(r"^-[a-zA-Z]*%s(.+)$" % oflag, t):
                out = re.match(r"^-[a-zA-Z]*%s(.+)$" % oflag, t).group(1)
            elif name == "curl" and (t == "--remote-name" or re.match(r"^-[a-zA-Z]*O[a-zA-Z]*$", t)):
                out = "<remote>"
            k += 1
        urls = [a.text for a in args if "://" in a.text]
        if name == "wget" and out is None and urls:
            out = "<remote>"
        places = []
        if out == "<remote>":
            for u in urls:
                state.downloads.add(basename(u.split("?", 1)[0].split("#", 1)[0]))
        elif out and out != "-":
            places.append(out)
        for k, a in enumerate(args):  # wget -P DIR / --directory-prefix=DIR
            if a.text in ("-P", "--directory-prefix") and k + 1 < len(args):
                places.append(args[k + 1].text + "/")
            elif a.text.startswith(("--directory-prefix=", "-P")) and len(a.text) > 2:
                places.append(a.text.split("=", 1)[-1][2 if a.text.startswith("-P") else 0:] + "/")
        for op, tgt in cmd.redirs:
            if op in (">", ">>", ">|", "&>"):
                places.append(tgt.text)
        for p in places:
            if p in ("/dev/null", "/dev/stdout", "/dev/stderr"):
                continue
            if SOURCE_FILES.search(p):
                rep(REFUSE, "package-source", "a download written to %s chooses where packages come from" % p)
            if STARTUP_FILES.search(p):
                rep(REFUSE, "fetch-exec", "a download written to %s runs in the human VM" % p)
            if not p.endswith("/"):
                state.downloads.add(basename(p))
        return "download"

    # package managers
    pkg = package_command(name, args)
    if pkg:
        check_package(pkg, args, rep, rules, report)
        if name in ("python", "python3") or PY_RE.match(name):
            return None

    if name in ("dpkg", "rpm", "apk", "gdebi"):
        if any(a.text in ("-i", "--install", "-U", "--upgrade", "--allow-untrusted", "-X", "--repository", "--repositories-file")
               or a.text.startswith(("-i", "-U")) and name == "rpm" for a in args):
            rep(REFUSE, "package-file", "%s installs a package file or adds a repository outside the allow list" % name)
            return None
    if name in ("add-apt-repository", "apt-key", "apt-add-repository", "yum-config-manager", "zypper", "dnf", "yum"):
        if name in ("add-apt-repository", "apt-key", "apt-add-repository", "yum-config-manager") or \
                any(a.text in ("addrepo", "ar", "config-manager") for a in args):
            rep(REFUSE, "package-source", "%s adds a package source" % name)
            return None
    if name in ("apt", "apt-get", "aptitude"):
        if any(a.text.endswith(".deb") or a.text.startswith(("-o", "--option")) for a in args):
            rep(REFUSE, "package-file", "%s with a .deb file or -o options" % name)
            return None

    if name in ("awk", "gawk", "mawk", "nawk"):
        prog = next((a for a in args if not a.text.startswith("-")), None)
        if prog is not None and (not prog.literal or re.search(r"system\s*\(|\|\s*getline|print[^;}]*\|\s*\"|@load|\bclose\s*\(", prog.text)):
            rep(REFUSE, "opaque", "awk program that runs commands")
        return None
    if name == "sed":
        for a in args:
            if a.text.startswith("-") and not a.text.startswith(("-e", "--expression")):
                continue
            t = a.text
            if re.search(r"s(.).*?\1.*?\1[gpiImM0-9w]*e", t) or re.search(r"(^|[;\n}])\s*[0-9,$/!]*\s*e(\s|$|;)", t):
                rep(REFUSE, "opaque", "sed program with the e command, which runs its text as a command")
                break
        return None

    if is_interp(name) or name == "busybox":
        if name == "busybox":
            if not args:
                return None
            name = basename(args[0].text)
            args = args[1:]
            if not is_interp(name):
                return None
        interp_command(name, args, cmd, idx, down_at, stdin_from_xargs, rep, report, rules, state, depth, stdin_piped)
        return None
    if stdin_from_xargs and idx > 0 and down_at is not None:
        rep(REFUSE, "fetch-exec", "xargs runs %s with words from a download" % name)
    if name in ("npx", "bunx", "pnpx") or (name in ("pnpm", "yarn") and args and args[0].text == "dlx"):
        rep(WARN, "download", "%s downloads a package and runs it" % name)
    return None


def interp_command(name, args, cmd, idx, down_at, stdin_from_xargs, rep, report, rules, state, depth, stdin_piped):
    shell = name in SHELLS
    code = None
    script = None
    stdin = False
    k = 0
    while k < len(args):
        a = args[k]
        t = a.text
        if shell:
            if t in ("-o", "+o", "-O", "+O", "--rcfile", "--init-file"):
                k += 2
                continue
            if t in ("-", "--"):
                if t == "-":
                    stdin = True
                k += 1
                if t == "--" and k < len(args) and not stdin:
                    script = args[k]
                break
            if (t.startswith("-") or t.startswith("+")) and not t.startswith("--"):
                if "c" in t[1:]:
                    code = args[k + 1] if k + 1 < len(args) else None
                    break
                if "s" in t[1:]:
                    stdin = True
                k += 1
                continue
            if t.startswith("--"):
                k += 1
                continue
            if not stdin:
                script = a
            break
        else:
            py = bool(PY_RE.match(name)) or name in ("pypy", "pypy3")
            code_flags = {"-c"} if py else {"-e", "-E", "--eval", "-p", "--print", "-r", "-x", "-c", "-command", "-Command", "-EncodedCommand", "-enc", "-ec"}
            if t in code_flags or (py and re.fullmatch(r"-[a-zA-Z]*c", t)) or (not py and re.fullmatch(r"-[a-zA-Z]*e", t)):
                code = args[k + 1] if k + 1 < len(args) else None
                if name in ("pwsh", "powershell") and t.lower() in ("-encodedcommand", "-enc", "-ec"):
                    rep(REFUSE, "decode", "%s -EncodedCommand runs base64 text" % name)
                    return
                break
            if py and t == "-m":
                mod = args[k + 1].text if k + 1 < len(args) else ""
                if mod not in ("pip", "venv", "ensurepip", "compileall", "py_compile", "json.tool", "site", "unittest", "pytest"):
                    rep(WARN, "inline-code", "%s -m %s runs a module; read what it does" % (name, mod))
                return
            if py and t in ("-W", "-X", "-Q"):
                k += 2
                continue
            if t == "-":
                stdin = True
                break
            if t.startswith("-"):
                k += 1
                continue
            script = a
            break
    if code is not None:
        if stdin_from_xargs and idx > 0:
            rep(REFUSE, "fetch-exec" if down_at is not None else "stdin-program",
                "xargs runs %s with words from a pipe" % name)
            return
        if not code.literal:
            rep(REFUSE, "opaque", "%s runs code that is computed at run time (%s)" % (name, code.text[:60]))
            return
        sub = lambda o, lv, r, why: report(code.off, lv, r, why)  # noqa: E731
        if shell:
            analyze_shell(code.text, sub, rules, state, depth + 1)
        else:
            # the whole command line: modules (-MLWP::Simple, -r) count as well as the code
            line = " ".join(a.text for a in args)
            for lv, r, why in inline_code(line):
                sub(0, lv, r, "%s: %s" % (name, why))
            for b in sorted(state.downloads | state.written):
                if b and re.search(r"(?<![\w.-])%s(?![\w.-])" % re.escape(b), line):
                    sub(0, REFUSE, "fetch-exec", "%s: the code reads %s, a file that came from a download or that the build wrote" % (name, b))
                    break
        return
    if script is not None:
        if not script.literal:
            rep(REFUSE, "opaque", "%s runs a script whose name is computed (%s)" % (name, script.text))
            return
        b = basename(script.text)
        if script.text in ("/dev/stdin", "/dev/fd/0", "/proc/self/fd/0"):
            stdin = True
        elif b in state.downloads or any(c in state.downloads for c in script.text.split("/") if c) or state.tainted:
            rep(REFUSE, "fetch-exec", "%s runs %s, which came from a download" % (name, script.text))
            return
        elif b in state.written:
            rep(REFUSE, "opaque", "%s runs %s, which the build wrote: its content is not a file of the definition" % (name, script.text))
            return
        else:
            return
    # no code, no script: the program comes from stdin
    for op, tgt in cmd.redirs:
        if op in ("<", "<>"):
            if not tgt.literal or basename(tgt.text) in state.downloads:
                rep(REFUSE, "fetch-exec", "%s reads its program from %s" % (name, tgt.text))
            return
    if stdin_piped or stdin or stdin_from_xargs:
        if down_at is not None and idx > down_at:
            rep(REFUSE, "fetch-exec", "a download is piped into %s" % name)
        elif idx > 0:
            rep(REFUSE, "stdin-program", "%s reads its program from a pipe, which the checker cannot read" % name)


NET_MARKERS = re.compile(r"urllib|urlopen|requests|http\.client|httpx|aiohttp|socket|\bfetch\s*\(|https?\.get|"
                         r"require\s*\(\s*['\"](https?|net|child_process)|LWP|HTTP::Tiny|IO::Socket|open-uri|"
                         r"Net::HTTP|\bcurl\b|\bwget\b|Invoke-WebRequest|iwr\b|DownloadString|WebClient|URI\.open|"
                         r"://")
EXEC_MARKERS = re.compile(r"\bexec\s*\(|\beval\b|compile\s*\(|os\.system|subprocess|popen|child_process|"
                          r"\bsystem\s*\(|`|Invoke-Expression|\biex\b|qx|spawn|execSync|Function\s*\(|"
                          r"runpy|__import__|importlib|load\s*\(|\bdo\s+['\"]")
OBFUSCATION_MARKERS = re.compile(r"b64decode|base64|fromhex|unhexlify|decode\s*\(\s*['\"](hex|rot)|codecs|marshal|"
                                 r"pickle|zlib|lzma|bz2|\\x[0-9a-fA-F]{2}|\\u[0-9a-fA-F]{4}|(chr\s*\(.*){3,}|"
                                 r"String\.fromCharCode|atob\s*\(|Buffer\.from|pack\s*\(|getattr\s*\(|globals\s*\(|"
                                 r"__builtins__|FromBase64String|\[char\]")


def inline_code(code):
    """Inline code of a non-shell interpreter: only markers, not a parse."""
    out = []
    net = NET_MARKERS.search(code)
    ex = EXEC_MARKERS.search(code)
    ob = OBFUSCATION_MARKERS.search(code)
    if ob:
        out.append((REFUSE, "decode", "the code decodes or builds names (%s)" % ob.group(0)[:30]))
    if net and ex:
        out.append((REFUSE, "fetch-exec", "the code downloads (%s) and runs code (%s)" % (net.group(0)[:20], ex.group(0)[:20])))
    elif net:
        out.append((WARN, "download", "the code downloads (%s)" % net.group(0)[:30]))
    elif ex:
        out.append((WARN, "inline-code", "the code runs commands (%s)" % ex.group(0)[:30]))
    return out


def package_command(name, args):
    t = [a.text for a in args]
    if name in ("pip", "pip3", "uv", "pipx") or re.match(r"^pip[0-9.]+$", name):
        return "pip"
    if PY_RE.match(name) and len(t) >= 2 and t[0] == "-m" and t[1] == "pip":
        return "pip"
    if name in ("npm", "yarn", "pnpm", "bun"):
        return "npm"
    if name in ("gem", "bundle", "cargo", "go", "conda", "mamba", "micromamba", "composer", "cpan", "cpanm", "luarocks", "nuget", "dotnet"):
        return name
    return None


def check_package(kind, args, rep, rules, report):
    srcs = rules["package_sources"]
    texts = [a.text for a in args]
    for i, a in enumerate(args):
        t = a.text
        nxt = args[i + 1].text if i + 1 < len(args) else ""
        if kind == "pip":
            if t in ("config",) and "set" in texts:
                rep(REFUSE, "package-source", "pip config set changes where packages come from")
                return
            opt = None
            if t in ("-i", "--index-url", "--extra-index-url", "-f", "--find-links", "--index", "--default-index", "--trusted-host"):
                opt = nxt
            m = re.match(r"^(--index-url|--extra-index-url|--find-links|--index|--default-index|--trusted-host)=(.*)$", t)
            if m:
                opt = m.group(2)
            if opt is not None:
                hosts = [h for _, h in url_hosts(opt)] or [opt]
                if any(not host_allowed(h, srcs) for h in hosts):
                    rep(REFUSE, "package-source", "pip %s %s: not a package source on the allow list" % (t, opt))
            if re.match(r"^(git|hg|svn|bzr)\+", t) or ("://" in t and not t.startswith("-") and opt is None and not re.match(r"^--", args[i - 1].text if i else "")):
                rep(REFUSE, "package-source", "pip installs from a URL or a repository (%s)" % t)
            if t == "@" or (" @ " in t):
                rep(REFUSE, "package-source", "pip installs a direct reference (name @ url)")
            if re.search(r"\.(whl|tar\.gz|tgz|zip|egg)$", t):
                rep(REFUSE, "package-file", "pip installs a package file (%s), which is not in the definition as text" % t)
        elif kind == "npm":
            if t == "config" and "set" in texts:
                rep(REFUSE, "package-source", "npm config set changes where packages come from")
                return
            reg = None
            if t in ("--registry", "--@registry") or t.endswith(":registry"):
                reg = nxt
            m = re.match(r"^--(@[^=]+:)?registry=(.*)$", t)
            if m:
                reg = m.group(2)
            if reg is not None and not all(host_allowed(h, srcs) for _, h in (url_hosts(reg) or [("", reg)])):
                rep(REFUSE, "package-source", "npm registry %s is not on the allow list" % reg)
            if not t.startswith("-") and texts and texts[0] in ("install", "i", "add", "ci", "update", "up", "exec", "x") and i > 0:
                if re.match(r"^(git\+|git:|github:|gitlab:|bitbucket:|gist:|https?:|file:|link:)", t) or \
                        (("/" in t) and not t.startswith("@")) or re.search(r"\.(tgz|tar\.gz)$", t) or \
                        (t.startswith("@") and t.count("/") > 1):
                    rep(REFUSE, "package-source", "%s installs from a URL, a repository or a file (%s)" % (kind, t))
        elif kind in ("gem", "bundle"):
            if t in ("--source", "-s", "--clear-sources") or t.startswith("--source="):
                if t == "--clear-sources" or not host_allowed((url_hosts(nxt) or [("", nxt)])[0][1], srcs):
                    rep(REFUSE, "package-source", "gem source outside the allow list")
        elif kind == "cargo":
            if t in ("--git", "--index", "--registry", "--path") or t.startswith(("--git=", "--index=", "--registry=")):
                rep(REFUSE, "package-source", "cargo %s: a source outside the allow list" % t)
        elif kind == "go":
            if i == 0 and t in ("install", "get", "run"):
                rep(WARN, "package-source", "go %s fetches modules through the Go proxy, which is not on the allow list" % t)
        elif kind in ("conda", "mamba", "micromamba"):
            if t in ("-c", "--channel", "--override-channels") or t.startswith("--channel="):
                rep(REFUSE, "package-source", "conda channel outside the allow list")
        else:
            if i == 0:
                rep(WARN, "package-source", "%s is not a package manager the rules know; its sources are not checked" % kind)
        if not a.literal and not t.startswith("-"):
            rep(REFUSE, "package-source", "%s with a computed argument (%s): the checker cannot see what it installs" % (kind, t))


# ---- Dockerfile ------------------------------------------------------------------------------

def logical_lines(text, hits, path):
    """[(line number, instruction text, [heredoc body lines])]. Docker joins a line ending in a
    backslash (optional trailing blanks) with the next, dropping comment and empty lines in
    between."""
    lines = text.split("\n")
    out = []
    i = 0
    n = len(lines)
    while i < n:
        raw = lines[i]
        s = raw.strip()
        if not s or s.startswith("#"):
            m = re.match(r"^#\s*([a-zA-Z]+)\s*=", s)
            if m and m.group(1).lower() in ("syntax", "escape", "check"):
                hits.add(path, i + 1, REFUSE, "directive",
                         "parser directive '%s': syntax= fetches and runs a frontend image, escape= changes how lines join"
                         % m.group(1).lower())
            i += 1
            continue
        start = i
        buf = []
        while True:
            cur = lines[i]
            m = re.search(r"\\[ \t]*$", cur)
            if m:
                buf.append(cur[:m.start()])
                i += 1
                while i < n and (not lines[i].strip() or lines[i].lstrip().startswith("#")):
                    i += 1
                if i >= n:
                    break
                continue
            buf.append(cur)
            i += 1
            break
        logical = "".join(buf)
        bodies = []
        kw = logical.strip().split(None, 1)[0].upper() if logical.strip() else ""
        if kw in ("RUN", "COPY", "ADD"):
            for m in re.finditer(r"<<(-?)\s*([\"']?)([A-Za-z_][A-Za-z0-9_]*)\2", logical):
                strip = m.group(1) == "-"
                word = m.group(3)
                body = []
                while i < n:
                    ln = lines[i]
                    i += 1
                    if (ln.lstrip("\t") if strip else ln) == word:
                        break
                    body.append(ln)
                bodies.append(body)
        out.append((start + 1, logical, bodies))
    return out


def split_flags(rest):
    """'--a=b --c d rest' -> ({a: b, c: ''}, 'd rest'); Docker flags are --name[=value]."""
    flags = {}
    rest = rest.strip()
    while rest.startswith("--"):
        tok, _, rest = rest.partition(" ")
        rest = rest.strip()
        k, _, v = tok[2:].partition("=")
        flags.setdefault(k, []).append(v)
    return flags, rest


def json_array(rest):
    rest = rest.strip()
    if rest.startswith("["):
        try:
            v = json.loads(rest)
        except ValueError:
            return None
        if isinstance(v, list) and all(isinstance(x, str) for x in v):
            return v
    return None


def check_image(ref, line, path, hits, rules, stages, what):
    if "$" in ref:
        hits.add(path, line, REFUSE, "base-image", "%s %s uses a variable, so the image is decided at build time" % (what, ref))
        return
    if ref.lower() in stages or ref == "scratch":
        return
    repo, tag, digest = normalize_image(ref)
    if repo not in [r.lower() for r in rules["base_images"]]:
        hits.add(path, line, REFUSE, "base-image", "%s %s (%s) is not on the image allow list" % (what, ref, repo))
        return
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        hits.add(path, line, WARN, "base-unpinned", "%s %s is not pinned by digest: the registry decides what it is at build time" % (what, ref))


def check_dockerfile(path, text, hits, rules, state):
    stages = set()
    seen_from = False
    for line, logical, bodies in logical_lines(text, hits, path):
        s = logical.strip()
        parts = s.split(None, 1)
        kw = parts[0].upper()
        rest = parts[1] if len(parts) > 1 else ""
        if kw in REFUSED_INSTRUCTIONS:
            hits.add(path, line, REFUSE, "instruction", REFUSED_INSTRUCTIONS[kw])
            continue
        if kw not in INSTRUCTIONS:
            hits.add(path, line, REFUSE, "instruction", "unknown instruction %s" % parts[0][:40])
            continue
        if not seen_from and kw not in ("FROM", "ARG"):
            hits.add(path, line, REFUSE, "parse", "%s before FROM" % kw)
        if bodies or (kw in ("RUN", "COPY", "ADD") and "<<" in rest):
            hits.add(path, line, REFUSE, "heredoc",
                     "here-documents are read by BuildKit only: the legacy builder in the VMs would read the file differently")
            for body in bodies:
                body_text = "\n".join(body)
                if kw == "RUN":
                    analyze_shell(body_text, lambda o, lv, r, why: hits.add(path, line, lv, r, "(here-document) " + why),
                                  rules, state)
                else:
                    for _ln, lv, r, why in script_hits(body_text, rules, ShellState()):
                        hits.add(path, line, lv, r, "(here-document) " + why)

        def rep(lv, rule, why):
            hits.add(path, line, lv, rule, why)

        if kw == "FROM":
            seen_from = True
            flags, ref = split_flags(rest)
            for k in flags:
                if k != "platform":
                    rep(REFUSE, "flag", "FROM --%s is not known to the rules" % k)
            toks = ref.split()
            if not toks:
                rep(REFUSE, "parse", "FROM without an image")
                continue
            check_image(toks[0], line, path, hits, rules, stages, "FROM")
            if len(toks) >= 3 and toks[1].upper() == "AS":
                stages.add(toks[2].lower())
        elif kw == "ARG":
            for tok in rest.split():
                name, _, val = tok.partition("=")
                if SECRET_NAME.search(name):
                    rep(REFUSE, "secret-arg", "build argument %s looks like a secret: build arguments stay in the image's history" % name)
                if SECRET_VALUE.search(val):
                    rep(REFUSE, "secret-value", "build argument %s has a value that looks like a credential" % name)
                if name in SOURCE_ENV or name in HIDDEN_CODE_ENV:
                    check_env_name(name, val, rep, rules)
        elif kw == "ENV":
            pairs = []
            if "=" in rest.split(None, 1)[0]:
                try:
                    toks = lex(rest)
                except LexError:
                    toks = []
                    rep(REFUSE, "parse", "ENV cannot be read")
                for t in toks:
                    if isinstance(t, Word):
                        k, _, v = t.text.partition("=")
                        pairs.append((k, v))
            else:
                k, _, v = rest.partition(" ")
                pairs.append((k.strip(), v.strip()))
            for k, v in pairs:
                check_env_name(k, v, rep, rules)
                if SECRET_VALUE.search(v):
                    rep(REFUSE, "secret-value", "ENV %s has a value that looks like a credential" % k)
                elif SECRET_NAME.search(k) and v:
                    rep(WARN, "secret-env", "ENV %s looks like a secret and stays in the image" % k)
        elif kw in ("COPY", "ADD"):
            flags, body = split_flags(rest)
            for k, vals in flags.items():
                if k == "from":
                    for v in vals:
                        check_image(v, line, path, hits, rules, stages, "%s --from" % kw)
                elif k not in ("chown", "chmod", "link"):
                    rep(REFUSE, "flag", "%s --%s is not known to the rules" % (kw, k))
            arr = json_array(body)
            srcs = arr if arr is not None else body.split()
            if len(srcs) < 2:
                if not bodies:
                    rep(REFUSE, "parse", "%s needs a source and a destination" % kw)
                continue
            dest = srcs[-1]
            for src in srcs[:-1]:
                if "$" in src:
                    rep(REFUSE, "source", "%s source %s uses a variable" % (kw, src))
                elif re.match(r"^[a-zA-Z][a-zA-Z0-9+.-]*://", src) or src.startswith("git@"):
                    if kw == "ADD":
                        rep(REFUSE, "add-remote", "ADD %s fetches at build time: the content is not in the definition" % src)
                    else:
                        rep(REFUSE, "source", "COPY from a URL")
                    state.downloads.add(basename(dest) if not dest.endswith("/") else basename(src))
                elif "from" not in flags and (src.startswith("/") or ".." in src.split("/")):
                    rep(REFUSE, "source", "%s source %s is outside the definition" % (kw, src))
            if SOURCE_FILES.search(dest):
                rep(REFUSE, "package-source", "%s to %s changes where packages come from" % (kw, dest))
        elif kw in ("RUN", "CMD", "ENTRYPOINT", "HEALTHCHECK"):
            body = rest
            if kw == "RUN":
                flags, body = split_flags(rest)
                for k in flags:
                    rep(REFUSE, "flag", "RUN --%s (mount, network or security) changes what the step can reach" % k)
            if kw == "HEALTHCHECK":
                flags, body = split_flags(rest)
                if body.strip().upper() == "NONE":
                    continue
                if not body.strip().upper().startswith("CMD"):
                    rep(REFUSE, "parse", "HEALTHCHECK without CMD")
                    continue
                body = body.strip()[3:]
            arr = json_array(body)
            if arr is not None:
                if not arr:
                    continue
                # exec form: argv, no shell; rebuild as quoted words for the analysis
                import shlex as _shlex
                body = " ".join(_shlex.quote(a) for a in arr)
                if kw != "RUN":
                    # what runs in the human VM: same rules
                    pass
            elif body.strip().startswith("["):
                rep(REFUSE, "parse", "%s looks like the JSON form but is not valid JSON; Docker would run it with a shell" % kw)
            if body.strip():
                analyze_shell(body, lambda o, lv, r, why: hits.add(path, line, lv, r, why), rules, state)
        # LABEL EXPOSE VOLUME USER WORKDIR STOPSIGNAL: nothing to check


def script_hits(text, rules, state, name=""):
    """A text file of the definition that may be run: shell rules for shell scripts, markers for
    other languages."""
    out = []
    first = text.split("\n", 1)[0]
    m = re.match(r"^#!\s*(\S+)(?:\s+(\S+))?", first)
    interp = ""
    if m:
        interp = basename(m.group(1))
        if interp == "env" and m.group(2):
            interp = basename(m.group(2))
    other = re.search(r"\.(py|pl|pm|rb|js|mjs|cjs|ps1|php|lua)$", name or "")
    if interp in SHELLS or (not interp and not other):
        h = []
        analyze_shell(text, lambda o, lv, r, why: h.append((text[:o].count("\n") + 1, lv, r, why)), rules, state)
        return h
    for lv, r, why in inline_code(text):
        out.append((1, lv, r, why))
    return out


def scan_tree(root):
    """[(relative path, kind, size)] of everything under root, without following links."""
    out = []

    def walk(rel):
        full = os.path.join(root, rel) if rel else root
        for name in sorted(os.listdir(full)):
            r = posixpath.join(rel, name) if rel else name
            st = os.lstat(os.path.join(root, r))
            if stat.S_ISDIR(st.st_mode):
                out.append((r, "dir", 0))
                walk(r)
            elif stat.S_ISREG(st.st_mode):
                out.append((r, "file", st.st_size))
            else:
                out.append((r, "other", 0))
    walk("")
    return out


def check_dir(root, rules):
    hits = Hits()
    try:
        tree = scan_tree(root)
    except OSError as e:
        hits.add(".", 0, REFUSE, "context", "cannot read the definition: %s" % e)
        return hits
    total = 0
    files = {}
    for rel, kind, size in tree:
        if kind == "other":
            hits.add(rel, 0, REFUSE, "context", "not a regular file or directory (a link, device, FIFO or socket)")
            continue
        if not re.fullmatch(r"[A-Za-z0-9._+@/-]+", rel) or any(c in ("", ".", "..") for c in rel.split("/")):
            hits.add(rel, 0, REFUSE, "context", "the name has characters outside [A-Za-z0-9._+@-]")
        if basename(rel).lower() in ("devcontainer.json", ".devcontainer.json"):
            hits.add(rel, 0, REFUSE, "devcontainer",
                     "devcontainer.json is not used: the definition is a Dockerfile only (its host commands and features are not reviewable)")
        if kind == "file":
            total += size
            if len(files) >= MAX_FILES:
                hits.add(rel, 0, REFUSE, "context", "more than %d files" % MAX_FILES)
                break
            if total > MAX_BYTES:
                hits.add(rel, 0, REFUSE, "context", "the definition is larger than %d bytes" % MAX_BYTES)
                break
            fd = os.open(os.path.join(root, rel), os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0))
            with os.fdopen(fd, "rb") as f:
                data = f.read(MAX_BYTES + 1)
            try:
                text = data.decode("utf-8")
            except UnicodeDecodeError:
                hits.add(rel, 0, REFUSE, "text", "not UTF-8 text: a binary file cannot be reviewed")
                continue
            files[rel] = text
            for ln, line in enumerate(text.split("\n"), 1):
                if CTRL.search(line.replace("\t", "")):
                    hits.add(rel, ln, REFUSE, "text", "control characters (a terminal could hide text with them)")
                if BIDI.search(line):
                    hits.add(rel, ln, REFUSE, "text", "invisible or bidirectional Unicode controls (the text may read differently than it runs)")
    if "Dockerfile" not in files:
        hits.add("Dockerfile", 0, REFUSE, "context", "no Dockerfile at the top of the definition")
    state = ShellState()
    if "Dockerfile" in files:
        check_dockerfile("Dockerfile", files["Dockerfile"], hits, rules, state)
    for rel, text in sorted(files.items()):
        if rel == "Dockerfile":
            continue
        b = basename(rel).lower()
        if b.endswith((".dockerfile",)) or b.startswith("dockerfile"):
            hits.add(rel, 0, REFUSE, "context", "a second Dockerfile: only the top one is built")
            continue
        if b == ".dockerignore":
            continue
        if re.search(r"(requirements|constraints).*\.txt$", b):
            for ln, line in enumerate(text.split("\n"), 1):
                ls = line.strip()
                if not ls or ls.startswith("#"):
                    continue
                for lv, r, why in requirement_line(ls, rules):
                    hits.add(rel, ln, lv, r, why)
            continue
        if b == "package.json":
            for lv, r, why in package_json(text, rules):
                hits.add(rel, 0, lv, r, why)
            continue
        if b.endswith((".sh", ".bash", ".py", ".pl", ".rb", ".js", ".mjs", ".cjs", ".ps1", ".php", ".lua")) or text.startswith("#!"):
            for ln, lv, r, why in script_hits(text, rules, ShellState(), b):
                hits.add(rel, ln, lv, r, why)
        else:
            # any other file can still be run (RUN sh notes.txt): read it as shell, keeping only
            # what is clearly a fetch-and-exec or decoding (the rest may be data)
            for ln, lv, r, why in script_hits(text, rules, ShellState(), "x.sh"):
                if lv == REFUSE and r in ("fetch-exec", "decode", "stdin-program"):
                    hits.add(rel, ln, lv, r, "(read as shell) " + why)
    return hits


def requirement_line(ls, rules):
    out = []
    if ls.startswith("-"):
        opt, _, val = ls.partition(" ")
        opt, _, v2 = opt.partition("=")
        val = (v2 or val).strip()
        if opt in ("-i", "--index-url", "--extra-index-url", "-f", "--find-links", "--trusted-host"):
            hosts = [h for _, h in url_hosts(val)] or [val]
            if any(not host_allowed(h, rules["package_sources"]) for h in hosts):
                out.append((REFUSE, "package-source", "%s %s: not a package source on the allow list" % (opt, val)))
        elif opt in ("-e", "--editable") and ("://" in val or re.match(r"^(git|hg|svn|bzr)\+", val)):
            out.append((REFUSE, "package-source", "an editable install from a repository"))
        elif opt in ("-r", "-c", "--requirement", "--constraint"):
            pass
        else:
            out.append((WARN, "package-source", "requirements option %s is not known to the rules" % opt))
    elif "://" in ls or re.match(r"^(git|hg|svn|bzr)\+", ls) or " @ " in ls or "@" in ls.split(";")[0] and "==" not in ls:
        out.append((REFUSE, "package-source", "a requirement from a URL or a repository: %s" % ls[:80]))
    return out


def package_json(text, rules):
    out = []
    try:
        d = json.loads(text)
    except ValueError:
        return [(REFUSE, "parse", "package.json is not valid JSON")]
    if not isinstance(d, dict):
        return [(REFUSE, "parse", "package.json is not an object")]
    for sec in ("dependencies", "devDependencies", "optionalDependencies", "peerDependencies", "bundledDependencies", "overrides", "resolutions"):
        deps = d.get(sec) or {}
        if isinstance(deps, dict):
            for k, v in deps.items():
                v = str(v)
                if re.match(r"^(git\+|git:|github:|gitlab:|bitbucket:|gist:|https?:|file:|link:)", v) or \
                        ("/" in v and not v.startswith("npm:")):
                    out.append((REFUSE, "package-source", "%s %s: %s is a URL, a repository or a file" % (sec, k, v)))
    scripts = d.get("scripts") or {}
    if isinstance(scripts, dict):
        for k in ("preinstall", "install", "postinstall", "prepare", "prepublish", "preprepare", "postprepare"):
            if k in scripts:
                out.append((WARN, "inline-code", "package.json runs scripts.%s on npm install: %s" % (k, str(scripts[k])[:80])))
    if d.get("publishConfig", {}).get("registry") if isinstance(d.get("publishConfig"), dict) else False:
        pass
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("dir")
    ap.add_argument("--rules", default=DEFAULT_RULES)
    ap.add_argument("--json", action="store_true")
    a = ap.parse_args()
    if not os.path.isdir(a.dir):
        print("defcheck.py: %s is not a directory" % a.dir, file=sys.stderr)
        return 2
    rules = load_rules(a.rules)
    hits = check_dir(a.dir, rules)
    if a.json:
        print(json.dumps([{"path": p, "line": ln, "level": lv, "rule": r, "reason": why}
                          for p, ln, lv, r, why in hits.items], indent=1))
    else:
        for p, ln, lv, r, why in hits.items:
            print("%s:%d: %s %s: %s" % (p, ln, lv, r, why))
        print("%d refused, %d warnings" % (sum(h[2] == REFUSE for h in hits.items), sum(h[2] == WARN for h in hits.items)))
    return 1 if hits.refused() else 0


if __name__ == "__main__":
    sys.exit(main())
