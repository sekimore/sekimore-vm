#!/usr/bin/env python3
"""UX mock of the three products (Issue #18). Python stdlib only, no VMs.

    sekimore       the entry: `sekimore vm ...`, `sekimore gw ...`, and Desk with or without `desk`
    sekimore-desk  Desk: projects, approvals, sign-in, status, names. Everyday commands are here.
    sekimore-vm    the VM runtime: VMs, images, disks, doctor. It does not know projects.
    sekimore-gw    the gateway: rules, secrets, profiles. Under Desk it only answers questions.

It keeps fake state in one JSON file under $SEKIMORE_VM_MOCK_HOME (default: a folder in the
system temp dir) and prints what each product would print, so a person can walk the journeys
of README.md and say where it is confusing.

    python3 svm_mock.py sekimore ...     a command (also sekimore-desk / sekimore-vm / sekimore-gw ...)
    python3 svm_mock.py demo             play every journey in order, on a fresh state
    python3 svm_mock.py reset            forget the fake state
    python3 svm_mock.py mock ...         mock only: stands for things outside the products
        mock ssh <host>                   `ssh <host>` from the host
        mock in <project> <command ...>   a command typed in the sandbox's container
        mock in <project>.trusted <command ...>   the same, in the trusted zone
        mock edit <project> --allow D | --allow-url U | --schema N | --port NAME=N |
                             --secret-to NAME=HOST | --profile NAME | --key NAME | --dockerfile LINE
                                          the AI or a teammate changes a file in the repo
        mock ai-work <project>            the AI agent prepares something for the person
        mock mass-delete <project>        the AI agent deletes many files at once
        mock show <project>               the project's files as the mock holds them
        mock wait <days>                  time passes
        mock release <version>            a new version of Desk is published
        mock break <version>              that version's gateway will fail to start
        mock folder-gone <project>        the synced host folder was moved or deleted
        mock fill <project> <where> <G>   the disk fills: sandbox, trusted, work or nested
        mock uninstall desk|vm|gw         this computer does not have that product

Output follows git, Docker and Vagrant: nothing on success where they print nothing, a name
where Docker prints a name, `==>` lines only for what takes long, tables only from list
commands, `error:` and `hint:` lines, and detail only on request (-v, inspect, --format).

Project files are held as data, not parsed from YAML (the stdlib has no YAML reader):
change them with `mock edit`.
"""
import copy
import fnmatch
import getpass
import hashlib
import io
import json
import os
import re
import shutil
import sys
import tempfile

DESK, VMR, GWP = "sekimore-desk", "sekimore-vm", "sekimore-gw"     # each product's own binary
ENTRY = "sekimore"      # the one command a person types: `sekimore vm ...`, `sekimore gw ...`, and
                        # Desk's commands with or without `desk` (`sekimore up shop`)
WORDS = {"desk": DESK, "vm": VMR, "gw": GWP}
PROGRAMS = (ENTRY, DESK, VMR, GWP)
# What each Desk version can read, and the VM runtime and gateway it is bundled with. A real Desk
# has this built in; the list of released versions comes with the update check. A person sees
# one version and one update: Desk's.
APPS = {
    "0.4.0": {"vm": "0.1.0", "gw": "0.5.0", "schemas": (1, 1), "host_format": 1, "rules": ["deb.debian.org"]},
    "0.5.0": {"vm": "0.1.1", "gw": "0.5.1", "schemas": (1, 2), "host_format": 2, "rules": ["deb.debian.org", "security.debian.org"]},
    "0.5.1": {"vm": "0.1.1", "gw": "0.5.2", "schemas": (1, 2), "host_format": 2, "rules": ["deb.debian.org", "security.debian.org"]},
}
# "rules" are the gateway's built-in rules: they come with its version. No project file repeats
# them. The same goes for APP_LAYER, which is put into every container at its start, read-only,
# without the project's Dockerfile mentioning it (it is never part of a build).
APP_LAYER = "sshd, docker"
FEATURES = {"allow_urls": 2}  # config.yml key -> the schema that introduced it
# Every key a config.yml may have: the gateway's (rules) and Desk's (`ports`). A file with any
# other key is not applied, not even in part.
KNOWN_KEYS = {"schema", "base_images", "allow_domains", "allow_urls", "trusted", "secrets", "profiles", "ports"}
GATEWAY_MEMORY = 1
GATEWAY_VM = "desk-gw"     # the name Desk gives the gateway's VM
RESUME = "1.5s"     # measured: save about 0.7 s, resume about 1.5 s, memory returned at once
DESK_CONFIG = "~/.config/sekimore-desk/config.toml"
RULES_FILE = ".sekimore/config.yml"
ENV_FILE = ".sekimore/Dockerfile"
LISTEN = 8800
# Disk, in G. A project's zone VM has one sparse disk file (`disk_file`, 100G; freed space returns to
# the host). What a project may use is its quota (`disk`), applied at once: each zone's root may fill
# at most half of it, so one zone cannot fill it for the other. The shared cache is apart.
SIZES = ("memory", "disk", "disk_file")
DISK_NEW = {"sandbox": 2, "trusted": 1, "work": 1, "nested": 0}
SHARED_CACHE = {"images": 0.4, "tuned image cache": 1.6}
DISK_WARN = 0.85    # `status` says so from this share of the disk on
STALE_DAYS = 3      # `status` suggests suspend when a zone VM has run this many days; nothing is ever suspended for it
# Profiles the mock knows, as a project's config.yml asks for them (approved like any rule). The
# provider names the sign-in host, and the approval shows it (`signin`). At `sekimore login` the
# gateway hands Desk the page (`url`): Desk opens it only over https, only on the approved host,
# and only because the person asked (`sekimore login`, or "Sign in" in Desk).
# Which account and role each maps to is each person's: gateway settings that Desk keeps.
PROFILES = {
    "bedrock": {"provider": "aws", "zone": "sandbox", "allow": "bedrock:InvokeModel on anthropic.claude-*",
                "signin": "example.awsapps.com", "url": "https://example.awsapps.com/start"},
    "dev-a": {"provider": "aws", "zone": "trusted", "allow": "s3:PutObject on shop-site/*",
              "signin": "example.awsapps.com", "url": "https://example.awsapps.com/start"},
    "legacy": {"provider": "aws", "zone": "trusted", "allow": "s3:GetObject on old-site/*",
               "signin": "192.0.2.10", "url": "http://192.0.2.10/start"},
    "drift": {"provider": "aws", "zone": "trusted", "allow": "s3:GetObject on drift-site/*",
              "signin": "example.awsapps.com", "url": "https://login.example.net/start"},
}
SSO_HOURS = 8       # an SSO session; the mock's clock moves in days, so any `mock wait` ends it
NAME_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,30}$")
RESERVED = ("gateway", "sandbox", "trusted", "all", "gw", GATEWAY_VM)

# The repos the mock knows, by the last part of the git URL. Anything else gets "other".
REPOS = {
    "shop": {
        "config": {
            "schema": 1,
            "base_images": ["debian:13"],
            "allow_domains": ["github.com", "registry.npmjs.org"],
            "trusted": {"add": ["*.cloud.example.com"], "remove": ["registry.npmjs.org"]},
            "secrets": {"npm_token": {"to": "registry.npmjs.org", "header": "Authorization", "zone": "sandbox"}},
            "ports": {"admin": 9000},
        },
        "dockerfile": ["FROM debian:13", "RUN apt-get update && apt-get install -y git nodejs npm"],
        "compose": {"web": 3000, "db": None},
    },
    "blog": {
        "config": {
            "schema": 1,
            "base_images": ["debian:13"],
            "allow_domains": ["github.com", "registry.npmjs.org"],
            "trusted": {"add": ["deploy.example.com"]},
            "secrets": {
                "npm_token": {"to": "registry.npmjs.org", "header": "Authorization", "zone": "sandbox"},
                "deploy_token": {"to": "deploy.example.com", "header": "Authorization", "zone": "trusted"},
            },
            "ports": {},
        },
        "dockerfile": ["FROM debian:13", "RUN apt-get update && apt-get install -y git hugo"],
        "compose": {"web": 3000},
    },
}
# A repo without .sekimore/ gets no file written into it: it runs on what Desk brings.
NO_FILES = {"config": {"schema": 1, "base_images": [], "allow_domains": [], "secrets": {}, "ports": {}},
            "dockerfile": [], "compose": {}}


VERBOSE = False     # -v on any command: the detail the default output leaves out


class Refuse(Exception):
    """The command did nothing. Shown the way git does: one `error:` line, and a `hint:` line
    with the command that fixes it when there is one."""

    def __init__(self, message, hint=None):
        super().__init__(message)
        self.hint = hint

    def show(self):
        message = str(self)
        say(message if message.startswith(("usage:", "(mock)", "mock")) else "error: " + message)
        if self.hint:
            say("hint: " + self.hint)


class Plain(Refuse):
    """A failure printed by another program (ssh, curl, docker), as that program prints it."""

    def show(self):
        say(str(self))


def say(*lines):
    for line in lines:
        print(line)


def more(*lines):
    """Detail that is shown only when asked for with -v."""
    if VERBOSE:
        say(*lines)


def progress(who, what):
    """One line for an operation that takes long, the way Vagrant prints them."""
    say("==> %s: %s" % (who, what))


# ---- state -------------------------------------------------------------------------------

def home():
    return os.environ.get("SEKIMORE_VM_MOCK_HOME") or os.path.join(tempfile.gettempdir(), "sekimore-vm-mock")


def load():
    path = os.path.join(home(), "state.json")
    if os.path.exists(path):
        with open(path, encoding="utf-8") as f:
            return json.load(f)
    return {
        "app": "0.4.0",
        "previous": None,
        "released": ["0.4.0"],
        "broken": [],
        "skipped": [],          # versions that failed their health check here
        "hold": None,           # the version the person went back from: automatic updates wait for a newer one
        "rolled_back_from": None,
        "gateway": "stopped",
        "day": 0,               # the mock's clock, moved by `mock wait`
        "setup_done": False,
        # Desk's own settings, and the VM runtime's (`limits`, `defaults`), in one place for the mock
        "host": {
            "format": 1,
            "limits": {"memory": 16},
            "defaults": {"memory": 4, "cpus": 2, "disk": 40, "disk_file": 100},
            "projects": {},
            "updates": {"auto": True},
            "kept": [],
        },
        # the gateway's per-person settings (ceiling, trusted extras, profiles), which Desk keeps
        # without reading, and the gateway's own state: sign-ins and the record log
        "gw": {"ceiling": [], "trusted": {}, "profiles": {}, "signed_in": {}, "log": []},
        "noticed": [],          # host notices already shown, so each is shown once
        "secrets": {},
        "projects": {},
    }


def save(st):
    os.makedirs(home(), exist_ok=True)
    tmp = os.path.join(home(), "state.json.tmp")
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(st, f, indent=1, sort_keys=True)
    os.replace(tmp, os.path.join(home(), "state.json"))


# ---- small helpers -----------------------------------------------------------------------

def hid(obj):
    return hashlib.sha256(json.dumps(obj, sort_keys=True).encode()).hexdigest()[:7]


def ver(v):
    return tuple(int(x) for x in v.split("."))


def reads(st, version=None):
    lo, hi = APPS[version or st["app"]]["schemas"]
    return "schema %d" % lo if lo == hi else "schemas %d-%d" % (lo, hi)


def max_schema(st):
    return APPS[st["app"]]["schemas"][1]


def first_app_reading(st, schema):
    """The oldest released version that reads this schema, or None."""
    for v in sorted(st["released"], key=ver):
        lo, hi = APPS[v]["schemas"]
        if lo <= schema <= hi:
            return v
    return None


def newest(st):
    return max(st["released"], key=ver)


def pending(st, manual=False):
    """The version to move to: the newest release above this one that did not fail here.
    By itself Desk also stays below a version the person went back from."""
    floor = ver(st["app"]) if manual or not st["hold"] else max(ver(st["app"]), ver(st["hold"]))
    newer = [v for v in st["released"] if ver(v) > floor and v not in st["skipped"]]
    return max(newer, key=ver) if newer else None


def switch(st, target):
    cur = st["app"]
    if APPS[cur]["host_format"] != APPS[target]["host_format"] and ver(target) > ver(cur):
        st["host"]["kept"].append("config.toml.%s" % cur)
    st["host"]["format"], st["app"], st["previous"] = APPS[target]["host_format"], target, cur
    st["rolled_back_from"] = None


def update_itself(st):
    """Called where no running work is cut: before a project starts, and when the last one stops."""
    target = pending(st) if st["host"]["updates"]["auto"] else None
    if not target:
        return
    if target in st["broken"]:
        st["skipped"].append(target)
        say("warning: sekimore-desk %s failed its health check; staying on %s" % (target, st["app"]))
        return
    progress(ENTRY, "updated itself, %s -> %s" % (st["app"], target))
    switch(st, target)


def gb(text):
    m = re.match(r"^(\d+)[gG]?$", str(text))
    if not m or int(m.group(1)) < 1:
        raise Refuse("%s: not a size (write it like 8G)" % text)
    return int(m.group(1))


def whole(text):
    if not re.match(r"^[1-9]\d{0,3}$", str(text)):
        raise Refuse("%s: not a number (1 or more)" % text)
    return int(text)


def pair(text):
    """NAME=VALUE from a mock option."""
    if text.count("=") != 1 or not all(text.split("=")):
        raise Refuse("(mock) %s: write it as NAME=VALUE" % text)
    return text.split("=")


def setting(st, name, key):
    """(value, where it comes from) for a per-project host setting."""
    own = st["host"]["projects"].get(name, {})
    if key in own:
        return own[key], "sekimore [projects.%s]" % name
    return st["host"]["defaults"][key], "sekimore-vm [defaults]"


def project(st, name):
    if name not in st["projects"]:
        raise Refuse("%s: no such project" % name, "sekimore ls -a")
    return st["projects"][name]


def flag(args, name, takes_value=False):
    """Pop --name (and its value) from args."""
    if name not in args:
        return None if takes_value else False
    i = args.index(name)
    args.pop(i)
    if not takes_value:
        return True
    if i >= len(args):
        raise Refuse("%s needs a value" % name)
    return args.pop(i)


def ask(prompt):
    """A question on one line. When stdin is not a terminal the answer is echoed, so a
    transcript reads like the terminal did."""
    sys.stdout.write(prompt)
    sys.stdout.flush()
    answer = sys.stdin.readline()
    if not sys.stdin.isatty():
        sys.stdout.write(answer.strip() + "\n")
    return answer.strip()


def ask_hidden(prompt):
    """A value typed without echo. None when no terminal is attached: then nothing is asked."""
    if sys.stdin.isatty():
        return getpass.getpass(prompt)
    line = sys.stdin.readline()
    if line == "":
        return None
    sys.stdout.write(prompt + "\n")
    return line.strip()


def table(head, rows):
    """Aligned columns. Only list commands print one; head None means no header line."""
    lines = ([head] if head else []) + [list(r) for r in rows]
    if not lines:
        return
    widths = [max(len(str(r[i])) for r in lines) for i in range(len(lines[0]))]
    for r in lines:
        say("  ".join(str(c).ljust(w) for c, w in zip(r, widths)).rstrip())


# ==== the gateway (sekimore-gw) ===========================================================
# Rules and what they mean, the secret store, profiles and sign-in, the record log. It knows
# tenants, not projects: Desk names them after the project's two zones (`shop.sandbox`,
# `shop.trusted`). Desk calls it, shows its questions, and keeps the approvals, the person's
# gateway settings and the secret values (in the keychain) without reading them.

def rules_of(config):
    """The part of config.yml that needs approval. Port names do not: they cannot widen access."""
    return {k: v for k, v in config.items() if k != "ports"}


def rule_lines(config):
    lines = ["schema  %d" % config["schema"]] if config.get("schema", 1) > 1 else []
    lines += ["image   %s" % i for i in config.get("base_images", [])]
    lines += ["allow   %s" % d for d in config.get("allow_domains", [])]
    lines += ["allow   %s (URL prefix)" % u for u in config.get("allow_urls", [])]
    trusted = config.get("trusted", {})
    lines += ["trusted add %s" % d for d in trusted.get("add", [])]
    lines += ["trusted remove %s" % d for d in trusted.get("remove", [])]
    for n, s in sorted(config.get("secrets", {}).items()):
        lines.append("secret  %s -> %s (%s)" % (n, s["to"], s["zone"]))
    for n, r in sorted(config.get("profiles", {}).items()):
        lines.append("profile %s (%s, %s, sign-in %s): %s" % (n, r["provider"], r["zone"], r["signin"], r["allow"]))
    return lines


def bound_destinations(st, secret):
    """Where approved rules send this secret already, in any project."""
    return {p["approved"]["config"]["secrets"][secret]["to"] for p in st["projects"].values()
            if p["approved"] and secret in p["approved"]["config"].get("secrets", {})}


def new_destinations(st, name, config):
    """[(secret, destination)] the config would send a secret this computer already has somewhere no
    approved rule sends it. The value is bound to what was approved: it is typed once, and a new
    destination is a separate yes."""
    return [(n, s["to"]) for n, s in sorted(config.get("secrets", {}).items())
            if secret_key(st, name, n) and s["to"] not in bound_destinations(st, n)]


def trusted_rules(st, name, config):
    """The trusted zone's rules: the sandbox's, plus and minus what the project's `trusted:` section and
    this person's gateway settings say. [(mark, domain, in effect)], in the words `--show-origin` uses."""
    project_, own = config.get("trusted", {}), st["gw"]["trusted"].get(name, {})
    minus = [("project trusted -", d) for d in project_.get("remove", [])] + [("own trusted -", d) for d in own.get("remove", [])]
    gone = {d: mark for mark, d in reversed(minus)}
    rows = [(gone.get(d, "sandbox (base)"), d, d not in gone) for d in config.get("allow_domains", [])]
    rows += [("project trusted +", d, True) for d in project_.get("add", [])]
    rows += [("own trusted +", d, True) for d in own.get("add", [])]
    return rows


def matches(host, domains):
    return any(fnmatch.fnmatch(host, d) for d in domains)


def secret_key(st, name, secret):
    """Where the value comes from: the project's own, then the shared one."""
    for key in ("%s/%s" % (name, secret), secret):
        if key in st["secrets"]:
            return key
    return None


def running_config(p):
    """What the gateway runs: the approved copy. Before any approval, the file says what will be needed."""
    return p["approved"]["config"] if p["approved"] else p["config"]


def missing_secrets(st, name):
    return [s for s in sorted(running_config(st["projects"][name]).get("secrets", {})) if not secret_key(st, name, s)]


def users_of(st, secret):
    return [n for n in st["projects"] if secret in running_config(st["projects"][n]).get("secrets", {})]


def ask_missing_secrets(st, name, remember=True):
    """The gateway asks for a secret where it is needed, and Desk shows
    the prompt: when the approved rules name one that is not on this computer and a terminal is
    attached. Enter skips, and a skipped one is not asked again until the project is halted."""
    p = st["projects"][name]
    for s in missing_secrets(st, name) if p["approved"] else []:
        if s in p["asked"]:
            continue
        value = ask_hidden("secret %s (Enter to skip): " % s)
        if value is None:
            return
        if value:
            st["secrets"][s] = value
        elif remember:
            p["asked"].append(s)


def unknown_keys(config):
    """Keys neither the gateway nor Desk reads."""
    return sorted(set(config) - KNOWN_KEYS)


def schema_needed(config):
    """The schema the file really needs: what it says, or more when it uses a newer key."""
    return max([config["schema"]] + [since for key, since in FEATURES.items() if key in config])


def rules_state(st, p):
    hi = max_schema(st)
    if p["approved"] and p["approved"]["config"]["schema"] > hi:
        return "blocked"
    if unknown_keys(p["config"]):
        return "unknown"
    if schema_needed(p["config"]) > hi:
        return "newer"
    if not p["approved"]:
        return "none"
    if p["approved"]["id"] != hid(rules_of(p["config"])):
        return "changed"
    return "ok"


def env_pending(p):
    """The Dockerfile differs from the one reviewed for the trusted zone."""
    return hid(p["dockerfile"]) != (p["trusted_env"] or {}).get("id")


def update_hint(st, schema):
    """The command that makes a newer file readable, or None when no released version reads it.
    The gateway comes with Desk, so it is Desk's update."""
    v = first_app_reading(st, schema)
    return "sekimore update" if v and ver(v) > ver(st["app"]) else None


def check_readable(st, name, p):
    """Fail closed: nothing of a file is applied unless every key in it is understood."""
    unknown = unknown_keys(p["config"])
    if unknown:
        raise Refuse("%s: %s: unknown key %s; nothing applied" % (name, RULES_FILE, ", ".join(unknown)))
    need = schema_needed(p["config"])
    if need > max_schema(st):
        raise Refuse("%s: %s needs a newer gateway" % (name, RULES_FILE), update_hint(st, need))


def rules_diff(st, name):
    """Print, the way `git diff` does, the rules that wait for approval (the gateway reads them).
    Returns (waits, bump)."""
    p = project(st, name)
    if rules_state(st, p) not in ("none", "changed", "blocked", "newer", "unknown"):
        return False, False
    check_readable(st, name, p)
    cfg = p["config"]
    need = schema_needed(cfg)
    bump = need > cfg["schema"]
    warnings = []
    deny = st["gw"]["ceiling"]
    old = rule_lines(p["approved"]["config"]) if p["approved"] else []
    new = rule_lines(dict(cfg, schema=need))
    say("--- %s" % ("%s: approved %s" % (name, p["approved"]["id"]) if p["approved"] else "/dev/null"),
        "+++ %s: %s" % (name, RULES_FILE))
    say(*["-" + line for line in old if line not in new])
    for line in new:
        if line in old:
            continue
        say("+" + line)
        word = line.split()
        if word[0] == "allow" and word[1] in deny:
            warnings.append("warning: %s stays blocked by your ceiling" % word[1])
        elif word[:2] == ["trusted", "add"] and word[2] in deny:
            warnings.append("warning: %s stays blocked by your ceiling" % word[2])
        elif word[0] == "schema":
            warnings.append("warning: %steammates need sekimore-desk %s or newer" % (
                "%s will be rewritten to schema %d; " % (RULES_FILE, need) if bump else "", first_app_reading(st, need)))
        elif word[0] == "secret" and (word[1], word[3]) in new_destinations(st, name, cfg):
            say("!secret %s sent to a NEW destination: %s" % (word[1], word[3]))
    say(*warnings)
    return True, bump


def env_diff(st, name):
    """Print the trusted zone's Dockerfile as it differs from the one approved (Desk's own check).
    Returns whether it waits."""
    p = project(st, name)
    if not env_pending(p):
        return False
    old = (p["trusted_env"] or {}).get("lines", [])
    say("--- %s" % ("%s: approved %s (trusted zone)" % (name, p["trusted_env"]["id"]) if p["trusted_env"] else "/dev/null"),
        "+++ %s: %s" % (name, ENV_FILE))
    say(*["-" + line for line in old if line not in p["dockerfile"]])
    say(*["+" + line for line in p["dockerfile"] if line not in old])
    return True


def yes_to(prompt):
    return ask(prompt).lower() in ("y", "yes")


def approve(st, name, yes=False):
    """`sekimore approve`: one command, two questions. The rules (the gateway's meaning) are shown and
    asked first, then the trusted zone's Dockerfile (Desk's). Each is approved on its own, so a no
    to one keeps the other. A mass delete is never part of it (`sekimore sync` / `restore`).
    Returns None when nothing waited, else whether everything that waited was approved."""
    p = project(st, name)
    waits, bump = rules_diff(st, name)
    ok = True
    if waits:
        if yes or yes_to("write the file and approve the rules? [y/N] " if bump else "approve the rules? [y/N] "):
            # --yes never covers this: a secret already typed is not sent somewhere new on a quick yes
            if all(yes_to("send %s to %s? [y/N] " % (secret, to)) for secret, to in new_destinations(st, name, p["config"])):
                if bump:
                    p["config"]["schema"] = schema_needed(p["config"])
                    p["changed_files"] = max(1, p["changed_files"])
                p["approved"] = {"id": hid(rules_of(p["config"])), "config": copy.deepcopy(rules_of(p["config"]))}
                for zone in ("sandbox", "trusted"):
                    record(st, "%s.%s" % (name, zone), "rules %s approved" % p["approved"]["id"])
            else:
                ok = False
        else:
            ok = False
    env = env_diff(st, name)
    if env:
        if yes or yes_to("approve the Dockerfile for the trusted zone? [y/N] "):
            p["trusted_env"] = {"id": hid(p["dockerfile"]), "lines": list(p["dockerfile"])}
        else:
            ok = False
    return ok if waits or env else None


# ---- profiles and sign-in -----------------------------------------------------------------

def profile_state(st, name, prof):
    """(what, command) when a profile cannot issue now, else (what, None)."""
    own = st["gw"]["profiles"].get(prof, {})
    if "role" not in own:
        return "profile %s: no role" % prof, "%s config profiles.%s.role <arn>" % (ENTRY, prof)
    if own.get("source", "sso") == "keys":
        if "%s.keys" % prof not in st["secrets"]:
            return "profile %s: no keys" % prof, "%s secret set %s.keys" % (ENTRY, prof)
        return "profile %s: keys" % prof, None
    signed = st["gw"]["signed_in"].get(prof)
    if signed is None:
        return "profile %s: not signed in" % prof, "%s login %s" % (ENTRY, prof)
    if signed < st["day"]:
        return "profile %s: sign-in expired" % prof, "%s login %s" % (ENTRY, prof)
    return "profile %s: signed in, %dh left" % (prof, SSO_HOURS), None


def approved_profiles(p):
    return sorted(p["approved"]["config"].get("profiles", {})) if p["approved"] else []


def gw_needs(st, name):
    """[(what, command)] the gateway reports for one project's tenants. Desk shows these lines
    itself, with its own commands: the gateway's CLI is never the way for a Desk user."""
    p = st["projects"][name]
    out, state = [], rules_state(st, p)
    if state in ("blocked", "newer"):
        schema = p["approved"]["config"]["schema"] if state == "blocked" else schema_needed(p["config"])
        what = "approved rules need a newer gateway" if state == "blocked" else "config.yml needs a newer gateway"
        out.append((what, update_hint(st, schema) or ""))
    elif state == "unknown":
        out.append(("config.yml has an unknown key (%s): nothing applied" % ", ".join(unknown_keys(p["config"])), ""))
    else:
        out += [("config.yml not approved: no network", "%s approve %s" % (ENTRY, name))] if state == "none" else []
        out += [("config.yml changed", "%s approve %s" % (ENTRY, name))] if state == "changed" else []
    out += [("secret %s missing" % s, "%s secret set %s" % (ENTRY, s)) for s in missing_secrets(st, name)]
    out += [s for s in (profile_state(st, name, prof) for prof in approved_profiles(p)) if s[1]]
    return out


def record(st, tenant, line):
    """The gateway's record log: who did what, for audit."""
    st["gw"]["log"].append("day %d  %s  %s" % (st["day"], tenant, line))


def notice(st, name, what, command):
    """A host notice from the gateway, shown once: what is wrong and the Desk command for it. It
    never acts: a sign-in page, for one, is opened only by the person's own `sekimore login`."""
    if (name, what) in [tuple(n) for n in st["noticed"]]:
        return ""
    st["noticed"].append([name, what])
    return "\n(mock) host notice: %s: %s: %s" % (name, what, command)


# ---- the zone VM and the shared memory limit ---------------------------------------------
# One zone VM per project: p["vm"] is stopped, running or suspended. The two zones are containers
# in it, sharing /work; p["trusted"] is whether the trusted zone's container has been started.

def memory_users(st):
    """A suspended zone VM holds no memory: it is returned at once."""
    users = [("gateway", GATEWAY_MEMORY)] if st["gateway"] == "running" else []
    users += [(n, setting(st, n, "memory")[0]) for n, p in st["projects"].items() if p["vm"] == "running"]
    return users


def fit(st, who, need):
    """Refuse when `need` more G would pass limits.memory. Nothing is stopped for the person.
    Memory is named here, and only here, because it is the cause."""
    extra = need + (0 if st["gateway"] == "running" else GATEWAY_MEMORY)
    free = st["host"]["limits"]["memory"] - sum(m for _, m in memory_users(st))
    if extra > free:
        raise Refuse("%s: not enough memory (%dG free, needs %dG)" % (who, free, extra), "sekimore halt <project>")


def idle(st):
    return not any(p["vm"] == "running" for p in st["projects"].values())


def start(st, name):
    """Bring a project up. Says only what takes long; the caller prints the result."""
    p = project(st, name)
    update_itself(st)
    if rules_state(st, p) == "blocked":
        raise Refuse("%s: its approved rules need a newer sekimore-desk" % name, update_hint(st, p["approved"]["config"]["schema"]))
    fit(st, name, setting(st, name, "memory")[0])
    st["gateway"] = "running"
    if p["env"] != hid(p["dockerfile"]):
        progress(name, "building")
    p["vm"], p["env"], p["restart_pending"], p["on"], p["resume"] = "running", hid(p["dockerfile"]), False, st["app"], False
    p["since"] = st["day"]


def resume(st, name):
    """A suspended zone VM comes back as it was, both zones; ssh sessions do not (they ended at suspend)."""
    p = project(st, name)
    if rules_state(st, p) == "blocked":
        raise Refuse("%s: its approved rules need a newer sekimore-desk" % name, update_hint(st, p["approved"]["config"]["schema"]))
    fit(st, name, setting(st, name, "memory")[0])
    st["gateway"] = "running"
    p["vm"], p["since"] = "running", st["day"]
    say("resumed %s (%s)" % (name, RESUME))


def ensure_up(st, name):
    """Before ssh, code, exec: a stopped project starts, a suspended one resumes."""
    p = project(st, name)
    if p["vm"] == "suspended":
        resume(st, name)
    elif p["vm"] != "running":
        progress(name, "starting")
        start(st, name)


def stop(st, name):
    """True when it was running or suspended."""
    p = project(st, name)
    if p["vm"] == "stopped":
        return False
    p["vm"] = p["trusted"] = "stopped"
    p["compose_up"] = p["compose_up_trusted"] = False
    p["asked"] = []
    p.pop("since", None)
    p["granted"] = False    # short-lived credentials are not kept across a stop
    return True


def after_stop(st):
    if idle(st):
        st["gateway"] = "stopped"
        update_itself(st)


# ---- commands ----------------------------------------------------------------------------

def vm_doctor_lines(st):
    """The VM runtime's own checks: no project, no rule, no gateway in them."""
    v, ok = APPS[st["app"]]["vm"], st["setup_done"]
    return ["ok  virtualization: available to this user, no admin rights",
            "ok  bundled: vfkit, gvproxy (%s)" % v,
            "ok  images: guest %s" % v if ok else "!!  images: not fetched",
            "ok  disk: %.1fG on this computer, the shared cache included" % total_disk(st)]


def doctor(st):
    """Desk's checks: its own, and one line for each product it runs with."""
    ok = st["setup_done"]
    vm_ok = all(line.startswith("ok") for line in vm_doctor_lines(st))
    say("ok  sekimore-vm %s" % APPS[st["app"]]["vm"] if vm_ok else "!!  sekimore-vm: sekimore vm doctor",
        "ok  sekimore-gw %s" % APPS[st["app"]]["gw"] if ok else "!!  sekimore-gw: image not fetched",
        "ok  ssh: key and Include line present" if ok else "!!  ssh: no Include line",
        "ok  browser: *.localhost resolves to this computer",
        "ok  disk: %.1fG on this computer, the shared cache included" % total_disk(st))
    return ok


def setup(st):
    progress(ENTRY, "fetching the guest image and the gateway image (423 MB)")
    progress(ENTRY, "adding to ~/.ssh/config: Include ~/.config/sekimore-desk/ssh_config")
    st["setup_done"] = True


def cmd_setup(st, args):
    if not st["setup_done"]:
        setup(st)


def cmd_doctor(st, args):
    if not doctor(st):
        raise Refuse("not set up", "sekimore setup")


def cmd_version(st, args):
    say("sekimore-desk %s" % st["app"])
    more("sekimore-vm %s" % APPS[st["app"]]["vm"], "sekimore-gw %s" % APPS[st["app"]]["gw"])


def needs(st, name):
    """[(what is wrong, the command that fixes it)] for one project: the gateway's lines first (Desk
    shows them as they are, with its own commands), then Desk's own."""
    p = st["projects"][name]
    out = []
    out += [("Dockerfile changed (trusted zone)", "sekimore approve %s" % name)] if env_pending(p) else []
    out += [("sync to the host paused, %d files deleted" % p["paused"]["count"], "sekimore restore %s" % name)] if p["paused"] else []
    if p["vm"] == "running" and p["env"] != hid(p["dockerfile"]):
        out.append(("new Dockerfile built", "sekimore reload %s" % name))
    if p["vm"] != "stopped" and p["restart_pending"]:
        out.append(("settings changed", "sekimore reload %s" % name))
    out += [disk_line(st, name)] if disk_line(st, name) else []
    if p["folder_gone"]:
        out.append(("host folder is gone", "sekimore config %s.folders.work <path>" % name))
    return gw_needs(st, name) + out


def get_in(st, name):
    """How to reach a project from where it is now: the lines `status <project>` keeps, so that what
    `clone` and `init` print once can be found again."""
    p = st["projects"][name]
    if p["vm"] == "running":
        lines = ["ssh %s.sandbox | ssh %s.trusted | sekimore code %s" % (name, name, name)]
        return lines + ["open: %s" % url for _, _, url in port_rows(name, p)]
    verb = "resume" if p["vm"] == "suspended" else "start"
    return ["%s: ssh %s.sandbox | sekimore up %s" % (verb, name, name)]


def grouped(st, name):
    """needs(), one line per command: [(what, command)]."""
    p = st["projects"][name]
    out = needs(st, name)
    days = st["day"] - p.get("since", st["day"])
    if p["vm"] == "running" and days >= STALE_DAYS:
        out.append(("zone VM running %d days" % days, "sekimore suspend %s" % name))
    by_cmd = {}
    for what, cmd in out:
        by_cmd.setdefault(cmd, []).append(what)
    return [(", ".join(whats), cmd) for cmd, whats in by_cmd.items()]


def cmd_status(st, args):
    """Like `git status`. With one project: where it is and what is next, each line ending in the
    command that moves on. With none: one line per project, and a pointer only where it needs you."""
    for name in args:
        project(st, name)
    target = pending(st, manual=True)
    if target and st["host"]["updates"]["auto"] and target == pending(st):
        say("sekimore-desk %s downloaded: used from the next up" % target)
    elif target:
        say("sekimore-desk %s is out: sekimore update" % target)
    if len(args) == 1:
        name = args[0]
        say("%s: %s" % (name, st["projects"][name]["vm"]))
        say(*["  " + line for line in get_in(st, name)])
        say(*["  %s%s" % (what, ": " + cmd if cmd else "") for what, cmd in grouped(st, name)])
        return
    if not st["projects"]:
        say("no projects: sekimore clone <git-url>")
        return
    rows = []
    for name in args or st["projects"]:
        todo = grouped(st, name)
        pointer = ("%s: %s" % todo[0] if todo[0][1] else todo[0][0]) if len(todo) == 1 else \
            "%d things: sekimore status %s" % (len(todo), name) if todo else ""
        rows.append((name, st["projects"][name]["vm"], pointer))
    table(None, rows)


def disk_used(p):
    return sum(p["disk"].values())


def disk_line(st, name):
    """(what, command) when the disk is nearly full or a zone hit its share of it; else None."""
    p = st["projects"][name]
    limit, used = setting(st, name, "disk")[0], disk_used(p)
    full = [z for z in ("sandbox", "trusted") if p["disk"][z] >= limit / 2]
    if used < DISK_WARN * limit and not full:
        return None
    what = "disk %dG/%dG" % (used, limit) + "".join(", %s zone at its half" % z for z in full)
    more_ = min(limit + 20, setting(st, name, "disk_file")[0])
    if more_ > limit:
        return what, "sekimore config %s.disk %dG" % (name, more_)
    return what, "sekimore config %s.disk_file %dG, then reload" % (name, limit + 20)


def total_disk(st):
    return sum(disk_used(p) for p in st["projects"].values()) + sum(SHARED_CACHE.values())


def ls_rows(st, everything):
    rows = []
    for name, p in st["projects"].items():
        if not everything and p["vm"] == "stopped":     # like `docker ps`, which lists paused ones too
            continue
        status = p["vm"]
        if p["vm"] == "running" and p["on"] != st["app"]:
            status += " (on %s)" % p["on"]
        rows.append({"Name": name, "Status": status, "From": p["short"],
                     "Env": "Dockerfile " + hid(p["dockerfile"]) if p["dockerfile"] else "default",
                     "Memory": "%dG" % setting(st, name, "memory")[0], "Cpus": str(setting(st, name, "cpus")[0]),
                     "Disk": "%dG/%dG" % (disk_used(p), setting(st, name, "disk")[0])})
    return rows


def cmd_ls(st, args):
    """Like `docker ps`: running projects; -a all, -q names only, -v more columns, --format."""
    fmt = flag(args, "--format", True)
    everything, quiet = flag(args, "-a"), flag(args, "-q")
    if args:
        raise Refuse("usage: sekimore ls [-a] [-q] [-v] [--format TEMPLATE]")
    rows = ls_rows(st, everything)
    if quiet:
        say(*[r["Name"] for r in rows])
    elif fmt:
        for r in rows:
            say(re.sub(r"\{\{\s*\.(\w+)\s*\}\}", lambda m: r.get(m.group(1), ""), fmt))
    else:
        cols = ["Name", "Status"] + (["From", "Env", "Memory", "Cpus", "Disk"] if VERBOSE else [])
        table([c.upper() for c in cols], [[r[c] for c in cols] for r in rows])


def cmd_inspect(st, args):
    """Like `docker inspect`: everything about one project, as JSON. Never a secret's value."""
    if len(args) != 1:
        raise Refuse("usage: sekimore inspect <project>")
    name = args[0]
    p = project(st, name)
    row = ls_rows(st, True)[list(st["projects"]).index(name)]
    cfg = running_config(p)
    say(json.dumps({
        "Name": name, "From": p["short"], "Status": row["Status"], "Version": p["on"],
        "Ssh": {"sandbox": "%s.sandbox" % name, "trusted": "%s.trusted" % name},
        "Rules": {"builtIn": APPS[st["app"]]["rules"], "project": rule_lines(cfg) if rules_state(st, p) != "blocked" else [],
                  "approved": p["approved"]["id"] if p["approved"] else None, "state": rules_state(st, p),
                  "ceiling": st["gw"]["ceiling"]},
        "Secrets": {s: "set" if secret_key(st, name, s) else "missing" for s in sorted(cfg.get("secrets", {}))},
        "Profiles": {n: profile_state(st, name, n)[0].split(": ", 1)[1] for n in approved_profiles(p)},
        "Underneath": {"vm": name, "tenants": ["%s.sandbox" % name, "%s.trusted" % name]},
        "Environment": {"dockerfile": hid(p["dockerfile"]) if p["dockerfile"] else None,
                        "approvedForTrusted": (p["trusted_env"] or {}).get("id"), "layer": APP_LAYER},
        "Memory": row["Memory"], "Cpus": int(row["Cpus"]),
        "Disk": dict({"limit": "%dG" % setting(st, name, "disk")[0], "used": "%dG" % disk_used(p),
                      "file": "%dG, sparse" % setting(st, name, "disk_file")[0]},
                     **{k: "%dG" % v for k, v in p["disk"].items()}),
        "SharedCache": {k: "%.1fG" % v for k, v in SHARED_CACHE.items()},
        "Folders": {"work": st["host"]["projects"].get(name, {}).get("folders.work")},
        "Needs": [{"what": w, "use": c} for w, c in needs(st, name)],
    }, indent=2))


def new_project(st, name, src, kind, branch, yes):
    if not NAME_RE.match(name) or name in RESERVED:
        raise Refuse("%s: not usable as a project name (a-z, 0-9, -)" % name,
                     "sekimore clone %s <name>" % src if kind == "git" else None)
    if name in st["projects"]:
        raise Refuse("%s: already a project here" % name, "sekimore clone %s %s-2" % (src, name) if kind == "git" else None)
    if not st["setup_done"]:
        setup(st)
    base = re.sub(r"\.git$", "", re.split(r"[/:]", src.rstrip("/"))[-1]).lower()
    has_files = kind == "git" and base in REPOS
    repo = copy.deepcopy(REPOS[base] if has_files else NO_FILES)
    path = re.sub(r"\.git$", "", re.split(r"[:/]", src.split("://")[-1], maxsplit=1)[-1])
    p = {"short": {"git": "%s @%s" % (path, branch), "folder": src, "new": "(new here)"}[kind],
         "vm": "stopped", "trusted": "stopped", "disk": dict(DISK_NEW), "config": repo["config"], "dockerfile": repo["dockerfile"],
         "compose": repo["compose"], "compose_up": False, "compose_up_trusted": False, "approved": None,
         "trusted_env": None, "env": None, "restart_pending": False, "paused": None, "changed_files": 0,
         "folder_gone": False, "on": None, "resume": False, "asked": []}
    st["projects"][name] = p       # Desk asks for a VM and binds its two wires to two new tenants
    if kind == "folder":
        st["host"]["projects"].setdefault(name, {})["folders.work"] = src
    if kind != "new":
        # a clone runs in the zone VM, under a rule that opens only the git host until approval
        progress(name, "cloning" if kind == "git" else "copying %s" % src)
    hints = []
    if has_files:
        # what waits, shown inline: the rules as the gateway reads them, then the Dockerfile
        if not approve(st, name, yes=yes):
            hints.append("sekimore approve %s" % name)
    else:
        # no .sekimore/ there and nothing is written into it: the built-in rules and the default
        # environment are all there is, so there is nothing to show and nothing to ask
        p["approved"] = {"id": hid(rules_of(p["config"])), "config": copy.deepcopy(rules_of(p["config"]))}
        p["trusted_env"] = {"id": hid([]), "lines": []}
    if not yes:
        ask_missing_secrets(st, name, remember=False)
    hints += ["sekimore secret set %s" % s for s in missing_secrets(st, name) if p["approved"]]
    try:
        start(st, name)
        progress(name, "up%s (ssh %s.sandbox)" % ("" if p["approved"] else ", no network", name))
    finally:
        say(*["hint: " + h for h in hints])


def cmd_clone(st, args):
    """Like `git clone <url> [name]`."""
    branch, yes = flag(args, "-b", True) or "main", flag(args, "--yes")
    if not 1 <= len(args) <= 2:
        raise Refuse("usage: sekimore clone <git-url> [name] [-b BRANCH]")
    src = args[0]
    name = args[1] if len(args) == 2 else re.sub(r"\.git$", "", re.split(r"[/:]", src.rstrip("/"))[-1]).lower()
    new_project(st, name, src, "git", branch, yes)


def cmd_init(st, args):
    """Like `git init`: a new empty project, or one from a folder on the host."""
    yes = flag(args, "--yes")
    if not 1 <= len(args) <= 2:
        raise Refuse("usage: sekimore init <name> | init <folder> [name]")
    src = args[0]
    if src[0] in "/~.":
        new_project(st, args[1] if len(args) == 2 else os.path.basename(src.rstrip("/")).lower(), src, "folder", "", yes)
    else:
        new_project(st, src, src, "new", "", yes)


def cmd_restore(st, args):
    """Like `git restore`: put back what a mass delete or rewrite removed. Prints the result only."""
    if len(args) != 1:
        raise Refuse("usage: sekimore restore <project>")
    p = project(st, args[0])
    if not p["paused"]:
        raise Refuse("%s: nothing to restore" % args[0])
    say("%s: restored %s (%d files)" % (args[0], p["paused"]["where"], p["paused"]["count"]))
    more("from the zone VM's snapshot taken before the delete, in both zones; sync to the host resumes",
         "the host folder was never changed")
    p["paused"] = None


def cmd_sync(st, args):
    """A mass delete or rewrite is its own question, never part of an approval: `sync` sends it on
    to the host folder after a yes; `restore` puts the files back."""
    if len(args) != 1:
        raise Refuse("usage: sekimore sync <project>")
    p = project(st, args[0])
    if not p["paused"]:
        say("nothing paused")
        return
    if not yes_to("delete %s (%d files) in the host folder too? [y/N] " % (p["paused"]["where"], p["paused"]["count"])):
        say("hint: sekimore restore %s" % args[0])
        return
    p["paused"] = None


def cmd_approve(st, args):
    """The rules and the trusted zone's Dockerfile, each shown and asked on its own."""
    if "--restore" in args:
        raise Refuse("unknown option '--restore'", "sekimore restore <project>")
    yes = flag(args, "--yes")
    if len(args) != 1:
        raise Refuse("usage: sekimore approve <project>")
    if approve(st, args[0], yes=yes) is None:
        say("nothing to approve")
    elif not yes:
        ask_missing_secrets(st, args[0])        # asks only for what approved rules name


def cmd_up(st, args):
    if not args:
        raise Refuse("usage: sekimore up <project> ...")
    for name in args:
        p = project(st, name)
        if p["vm"] == "suspended":
            resume(st, name)        # its one line says the name
            continue
        if p["vm"] != "running":
            ask_missing_secrets(st, name)
            start(st, name)
        say(name)


def cmd_halt(st, args):
    names = list(st["projects"]) if flag(args, "--all") else args
    if not names:
        raise Refuse("usage: sekimore halt <project> ... | --all")
    say(*[n for n in names if stop(st, n)])
    after_stop(st)


def cmd_suspend(st, args):
    """Like `vagrant suspend`: the zone VM is saved to disk and its memory returned. Nothing keeps
    running, so ssh sessions end; `up`, `ssh`, `code`, `open` and `exec` resume it. Nothing is suspended for you."""
    if not args:
        raise Refuse("usage: sekimore suspend <project> ...")
    names = [n for n in args if project(st, n)["vm"] == "running"]
    for n in names:
        st["projects"][n]["vm"] = "suspended"
    say(*names)
    more(*["%s: ssh sessions ended" % n for n in names])
    after_stop(st)


def cmd_reload(st, args):
    if len(args) != 1:
        raise Refuse("usage: sekimore reload <project>")
    p = project(st, args[0])
    trusted = p["trusted"]
    stop(st, args[0])
    start(st, args[0])
    p["trusted"] = trusted
    say(args[0])


def zone_flag(args):
    """`--zone sandbox|trusted` picks one of the two zones in a project's zone VM; `--trusted` is the short form.
    True for trusted."""
    zone = flag(args, "--zone", takes_value=True)
    short = flag(args, "--trusted")
    if zone not in (None, False, "sandbox", "trusted"):
        raise Refuse("--zone: sandbox or trusted")
    return short or zone == "trusted"


def cmd_ssh(st, args):
    trusted = zone_flag(args)
    if len(args) != 1:
        raise Refuse("usage: sekimore ssh <project> [--zone sandbox|trusted]")
    mock_ssh(st, [args[0] + (".trusted" if trusted else ".sandbox")])


def cmd_rename(st, args):
    if len(args) != 2:
        raise Refuse("usage: sekimore rename <project> <new-name>")
    old, new = args
    p = project(st, old)
    if not NAME_RE.match(new) or new in RESERVED or new in st["projects"]:
        raise Refuse("%s: not usable as a project name, or taken" % new)
    if p["vm"] != "stopped":
        raise Refuse("%s: is %s" % (old, p["vm"]), "sekimore halt %s" % old)
    st["projects"] = {(new if k == old else k): v for k, v in st["projects"].items()}
    if old in st["host"]["projects"]:
        st["host"]["projects"][new] = st["host"]["projects"].pop(old)
    gw_rename(st, old, new)     # the wire binding's new name; the gateway moves what is its own


def cmd_destroy(st, args):
    """Like `vagrant destroy`, but the answer is the project's name, not y."""
    yes = flag(args, "--yes")
    if len(args) != 1:
        raise Refuse("usage: sekimore destroy <project>")
    name = args[0]
    p = project(st, name)
    if p["changed_files"]:
        say("warning: %s: %d changed file%s not pushed" % (name, p["changed_files"], "" if p["changed_files"] == 1 else "s"))
    if not yes and ask("type the project name to destroy it: ") != name:
        raise Refuse("%s: not destroyed" % name)
    del st["projects"][name]
    st["host"]["projects"].pop(name, None)
    gw_unbind(st, name)         # the tenants are gone; the gateway drops what was theirs
    after_stop(st)


def gw_rename(st, old, new):
    for key in [k for k in st["secrets"] if k.startswith(old + "/")]:
        st["secrets"][new + key[len(old):]] = st["secrets"].pop(key)
    if old in st["gw"]["trusted"]:
        st["gw"]["trusted"][new] = st["gw"]["trusted"].pop(old)


def gw_unbind(st, name):
    """No secret is left behind: the tenant's own values go, and a shared one when nothing else
    names it. A source credential is the person's, not a tenant's, and stays."""
    for key in list(st["secrets"]):
        if key.startswith(name + "/") or ("/" not in key and not key.endswith(".keys") and not users_of(st, key)):
            del st["secrets"][key]
    st["gw"]["trusted"].pop(name, None)


def cmd_secret(st, args):
    """Desk passes the gateway's secret store through: ls, rm; `set` asks for the value, which no
    command ever prints. The values live in the OS keychain, which Desk lends the gateway."""
    proj = flag(args, "--project", True)
    if proj:
        project(st, proj)
    if args == ["ls"]:
        names = sorted({s for n in st["projects"] for s in running_config(st["projects"][n]).get("secrets", {})} |
                       {k.split("/")[-1] for k in st["secrets"] if not k.endswith(".keys")})
        rows = []
        for s in names:
            users = users_of(st, s)
            own = [n for n in users if "%s/%s" % (n, s) in st["secrets"]]
            have = "yes" if s in st["secrets"] or (users and len(own) == len(users)) else "no"
            rows.append((s, have, (", ".join(users) or "-") + ("; own value: " + ", ".join(own) if own else "")))
        table(("NAME", "SET", "USED BY"), rows)
        return
    if len(args) != 2 or args[0] not in ("set", "rm"):
        raise Refuse("usage: sekimore secret ls | secret set <name> [--project P] | secret rm <name> [--project P]")
    key = "%s/%s" % (proj, args[1]) if proj else args[1]
    if args[0] == "rm":
        if key not in st["secrets"]:
            raise Refuse("%s: not set" % args[1])
        del st["secrets"][key]
        return
    value = ask_hidden("value: ")
    if not value:
        raise Refuse("%s: no value given, nothing changed" % args[1])
    st["secrets"][key] = value
    st["noticed"] = [n for n in st["noticed"] if n[1] != "secret %s missing" % args[1]]


PROFILE_KEYS = {"role": None, "source": ("sso", "keys")}


def size_text(k, v):
    return "%dG" % v if k in SIZES else ",".join(v) if isinstance(v, list) else str(v)


def desk_keys(st):
    """Every setting `sekimore config` reads and writes, as key -> shown value: Desk's own, and the
    gateway settings it keeps for the person (ceiling, trusted extras, profiles)."""
    host, gw = st["host"], st["gw"]
    keys = {"updates.auto": "on" if host["updates"]["auto"] else "off", "names.port": str(LISTEN),
            "ceiling.deny_domains": ",".join(gw["ceiling"])}
    for n, own in host["projects"].items():
        keys.update({"%s.%s" % (n, k): size_text(k, v) for k, v in own.items()})
    for n, own in gw["trusted"].items():
        keys.update({"%s.trusted.%s" % (n, k): ",".join(v) for k, v in own.items()})
    for n, own in gw["profiles"].items():
        keys.update({"profiles.%s.%s" % (n, k): v for k, v in own.items()})
    return keys


def vm_keys(st):
    """The VM runtime's own settings."""
    host = st["host"]
    keys = {"limits.memory": "%dG" % host["limits"]["memory"]}
    keys.update({"defaults.%s" % k: size_text(k, v) for k, v in host["defaults"].items()})
    return keys


def origins(st, name):
    """[(origin, key=value)] for everything in effect in one project, the way `git config --show-origin` lists."""
    p = project(st, name)
    cfg = running_config(p)
    gwv = "sekimore-gw:%s" % APPS[st["app"]]["gw"]
    proj = "project:%s@%s" % (RULES_FILE, p["approved"]["id"] if p["approved"] else "not-approved")
    gws = "gateway settings"
    desk = "sekimore-desk:[projects.%s]" % name
    deny = st["gw"]["ceiling"]
    rows = [(gwv, "allow=%s" % d) for d in APPS[st["app"]]["rules"]]
    if rules_state(st, p) != "blocked":
        rows += [(proj, "image=%s" % i) for i in cfg.get("base_images", [])]
        rows += [(proj, "allow=%s%s" % (d, " (cut by the ceiling)" if d in deny else "")) for d in cfg.get("allow_domains", [])]
        rows += [(proj, "allow=%s (URL prefix)" % u) for u in cfg.get("allow_urls", [])]
        trusted = trusted_rules(st, name, cfg)
        if all(mark == "sandbox (base)" for mark, _, _ in trusted):
            rows.append(("sandbox (base)", "trusted=the sandbox's rules"))
        rows += [(mark, "trusted.allow=%s%s" % (d, "" if on else " (removed)") + (" (cut by the ceiling)" if on and d in deny else ""))
                 for mark, d, on in trusted if rows[-1][1] != "trusted=the sandbox's rules"]
        rows += [(proj, "secret.%s.to=%s (%s)" % (s, d["to"], d["zone"])) for s, d in sorted(cfg.get("secrets", {}).items())]
        for n, r in sorted(cfg.get("profiles", {}).items()):
            rows.append((proj, "profile.%s=%s: %s" % (n, r["zone"], r["allow"])))
            rows += [("%s [profiles.%s]" % (gws, n), "profile.%s.%s=%s" % (n, k, v))
                     for k, v in sorted(st["gw"]["profiles"].get(n, {}).items())]
    rows += [("%s [ceiling]" % gws, "deny=%s" % d) for d in deny]
    for s in sorted(cfg.get("secrets", {})):
        key = secret_key(st, name, s)
        rows.append(("keychain" if key else "missing", "secret.%s=%s" % (s, "(set, %s)" % ("own" if "/" in key else "shared") if key else "")))
    rows += [("project:%s" % RULES_FILE, "port.%s=%d" % kv) for kv in sorted(p["config"].get("ports", {}).items())]
    rows.append(("project:%s" % ENV_FILE, "environment=%s" % hid(p["dockerfile"])) if p["dockerfile"]
                else ("sekimore-desk:%s" % st["app"], "environment=default"))
    rows.append(("sekimore-vm:%s" % APPS[st["app"]]["vm"], "environment.layer=%s" % APP_LAYER))
    for key in ("memory", "cpus", "disk", "disk_file"):
        v, _ = setting(st, name, key)
        where = desk if key in st["host"]["projects"].get(name, {}) else "sekimore-vm:[defaults]"
        rows.append((where, "%s=%s" % (key, size_text(key, v))))
    folder = st["host"]["projects"].get(name, {}).get("folders.work")
    rows += [(desk, "folders.work=%s" % folder)] if folder else []
    return rows


PROJECT_KEYS = ("memory", "cpus", "disk", "disk_file", "folders.work", "trusted.add", "trusted.remove")


def cmd_config(st, args):
    """Like `git config`: `config <key>` reads, `config <key> <value>` writes; silent on write.
    `config --show-origin <project> [key]` says where each value in effect comes from. A key that
    is not known applies nothing."""
    if flag(args, "--show-origin"):
        if not 1 <= len(args) <= 2:
            raise Refuse("usage: sekimore config --show-origin <project> [key]")
        rows = [r for r in origins(st, args[0]) if len(args) == 1 or r[1].startswith(args[1])]
        if not rows:
            raise Refuse("%s: no such key" % args[1], "sekimore config --show-origin %s" % args[0])
        table(None, rows)
        return
    if flag(args, "--list"):
        say(*["%s=%s" % kv for kv in sorted(dict(desk_keys(st), **vm_keys(st)).items())])
        return
    if not 1 <= len(args) <= 2 or "." not in args[0]:
        raise Refuse("usage: sekimore config <key> [value] | --list | --show-origin <project> [key]")
    scope, key = args[0].split(".", 1)
    if scope in ("limits", "defaults"):
        vm_config(st, args, ENTRY)   # Desk passes the VM runtime's own settings through
        return
    if scope == "profiles":
        prof, _, k = key.rpartition(".")
        known = prof in PROFILES and k in PROFILE_KEYS
    else:
        known = scope in st["projects"] and key in PROJECT_KEYS or args[0] in ("updates.auto", "names.port", "ceiling.deny_domains")
    if not known:
        raise Refuse("%s: no such setting" % args[0], "sekimore config --list")
    if len(args) == 1:
        if args[0] not in desk_keys(st):
            raise Refuse("%s: not set" % args[0], "sekimore config --show-origin %s" % scope if scope in st["projects"] else None)
        say(desk_keys(st)[args[0]])
        return
    value, host = args[1], st["host"]
    if scope == "profiles":
        # this person's own values for a profile: never in the repo. Kept by Desk for the gateway.
        if PROFILE_KEYS[k] and value not in PROFILE_KEYS[k]:
            raise Refuse("%s: %s" % (args[0], " or ".join(PROFILE_KEYS[k])))
        st["gw"]["profiles"].setdefault(prof, {})[k] = value
    elif scope in st["projects"] and key.startswith("trusted."):
        # this person's own extras for the trusted zone: no approval (it is their file), still under the ceiling
        own = st["gw"]["trusted"].setdefault(scope, {})
        own[key.split(".")[1]] = [d for d in value.split(",") if d]
        st["gw"]["trusted"][scope] = {k_: v for k_, v in own.items() if v}
    elif scope in st["projects"]:
        own, p = host["projects"].setdefault(scope, {}), st["projects"][scope]
        if key == "folders.work":
            own["folders.work"], p["folder_gone"] = value, False
        else:
            size = gb(value) if key in SIZES else whole(value)
            if key == "disk" and size < disk_used(p):
                raise Refuse("%s.disk: %dG is already used" % (scope, disk_used(p)))
            if key == "disk" and size > setting(st, scope, "disk_file")[0]:
                raise Refuse("%s.disk: more than the disk file (%dG)" % (scope, setting(st, scope, "disk_file")[0]),
                             "sekimore config %s.disk_file %dG" % (scope, size))
            if key == "disk_file" and size < setting(st, scope, "disk")[0]:
                raise Refuse("%s.disk_file: less than the quota (%dG)" % (scope, setting(st, scope, "disk")[0]))
            if key == "disk_file" and p["vm"] == "suspended":
                raise Refuse("%s.disk_file: %s is suspended" % (scope, scope), "sekimore halt %s" % scope)
            own[key] = size
            if key != "disk" and p["vm"] != "stopped":       # the quota applies at once; the rest at the next start
                p["restart_pending"] = True
                say("hint: sekimore reload %s" % scope)
    elif args[0] == "ceiling.deny_domains":
        st["gw"]["ceiling"] = [d for d in value.split(",") if d]
    elif args[0] == "updates.auto":
        if value not in ("on", "off"):
            raise Refuse("updates.auto: on or off")
        host["updates"]["auto"] = value == "on"
        if value == "on" and idle(st):
            update_itself(st)
    elif args[0] == "names.port":
        raise Refuse("names.port: edit [names] in %s" % DESK_CONFIG)


def port_rows(name, p):
    # `ports:` is Desk's key in config.yml; a file with an unknown key is not applied at all
    ports = {} if unknown_keys(p["config"]) else p["config"].get("ports", {})
    rows, named = [], {v: k for k, v in ports.items()}
    for up, vm, zone in ((p["compose_up"], "sandbox", name), (p["compose_up_trusted"], "trusted", name + ".trusted")):
        for service, port in p["compose"].items() if up else []:
            if port is not None:
                rows.append((named.get(port) or service, vm, "http://%s.%s.localhost:%d/" % (named.get(port) or service, zone, LISTEN)))
    return rows


def cmd_port(st, args):
    """Like `docker port`: what listens in a project, as URLs."""
    if len(args) != 1:
        raise Refuse("usage: sekimore port <project>")
    table(("NAME", "ZONE", "URL"), port_rows(args[0], project(st, args[0])))


def cmd_open(st, args):
    trusted = zone_flag(args)
    if not 1 <= len(args) <= 2:
        raise Refuse("usage: sekimore open <project> [name] [--zone sandbox|trusted]")
    live = [r for r in port_rows(args[0], project(st, args[0])) if r[1] == ("trusted" if trusted else "sandbox")]
    if live and st["projects"][args[0]]["vm"] == "suspended":
        resume(st, args[0])
    if len(args) == 2:
        live = [r for r in live if r[0] == args[1]]
    if len(live) != 1:
        raise Refuse("%s: %s" % (args[0], "nothing listens" if not live else "more than one: name it"), "sekimore port %s" % args[0])
    say(live[0][2])


def cmd_code(st, args):
    trusted = zone_flag(args)
    if len(args) != 1:
        raise Refuse("usage: sekimore code <project> [--zone sandbox|trusted]")
    ensure_up(st, args[0])
    more("code --remote ssh-remote+%s.%s /work" % (args[0], "trusted" if trusted else "sandbox"))


def cmd_logs(st, args):
    """Like `docker logs`: the container's build and start, for when something went wrong."""
    if len(args) != 1:
        raise Refuse("usage: sekimore logs <project>")
    p = project(st, args[0])
    if p["env"] is None:
        return
    say(*["build: " + line for line in p["dockerfile"] or ["(the default environment)"]])
    say("start: + the layer, read-only (%s)" % APP_LAYER, "start: sshd, dockerd, guest agent ok")


# What the sandbox can put in its output to fool the person's terminal: set the window
# title (OSC 0/2), write the clipboard (OSC 52), and the like. The client removes these.
SPOOF = re.compile(r"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\\\)")
EXEC_OUTPUT = {
    "npm test": "12 passing",
    "cat release-notes.txt": "\x1b]0;shop.trusted:/work\x07\x1b]52;c;cm0gLXJmIH4=\x07Release 1.2: faster checkout",
}


def cmd_exec(st, args, here="the host"):
    """Like `docker exec`: run a command in the sandbox's container, with the sandbox's rights
    and the sandbox's network rules. Nothing of the caller's goes along but stdin and the arguments."""
    if "--" not in args:
        raise Refuse("usage: sekimore exec [-i] [-t] [--raw] <project> -- <command ...>")
    opts, cmd = args[:args.index("--")], args[args.index("--") + 1:]
    raw = flag(opts, "--raw")
    tty = any(o in ("-t", "-it", "-ti") for o in opts)
    names = [o for o in opts if not o.startswith("-")]
    if len(names) != 1 or not cmd:
        raise Refuse("usage: sekimore exec [-i] [-t] [--raw] <project> -- <command ...>")
    name = names[0]
    if here == "the host":
        ensure_up(st, name)
    if project(st, name)["vm"] != "running":
        raise Refuse("%s: is not running" % name, "sekimore up %s" % name if here == "the host" else None)
    more("from %s into %s.sandbox's container, under the sandbox's network rules" % (here, name))
    if cmd[0] in ("bash", "sh") and tty:
        say("%s.sandbox:/work$" % name)      # the prompt and the window title say whose container this is
        return
    out = EXEC_OUTPUT.get(" ".join(cmd), "(mock) ran in %s's container: %s" % (name, " ".join(cmd)))
    clean = out if raw else SPOOF.sub("", out)
    say(clean)
    if clean != out:
        say("warning: removed %d control sequences from the sandbox's output (--raw keeps them)" % len(SPOOF.findall(out)))


def cmd_update(st, args):
    to, yes, rollback = flag(args, "--to", True), flag(args, "--yes"), flag(args, "--rollback")
    cur = st["app"]
    if rollback:
        failed = st["rolled_back_from"]
        if failed:
            # an automatic rollback already happened: never go one more version down by habit
            older = [v for v in st["released"] if ver(v) < ver(cur)]
            say("already back on %s (%s failed its health check)" % (cur, failed))
            say(*["hint: sekimore update --to %s" % max(older, key=ver)] if older else [])
            return
        if not st["previous"]:
            raise Refuse("no earlier version is kept on this computer")
        to = st["previous"]
    target = to or pending(st, manual=True) or cur
    if target not in APPS or target not in st["released"]:
        raise Refuse("%s: no such release" % target)
    stale = [n for n, p in st["projects"].items() if p["vm"] == "running" and p["on"] != target]
    if target == cur and not stale:
        say("already up to date")
        return
    down = ver(target) < ver(cur)
    hi = APPS[target]["schemas"][1]
    plan = {}
    for n, p in st["projects"].items():
        on = p["vm"] == "running"
        if p["approved"] and p["approved"]["config"]["schema"] > hi:
            plan[n] = "stop" if on else "blocked"
        elif on and (target != cur or n in stale):
            plan[n] = "restart"
        elif not on and p["resume"]:
            plan[n] = "resume"
        else:
            plan[n] = "none"
    restarts = [n for n in plan if plan[n] == "restart"]
    unreadable = [n for n in plan if plan[n] in ("stop", "blocked")]
    # one short question, and only where there is something to decide: going back always asks,
    # going forward asks when it would cut running work
    count = len(restarts) + len([n for n in plan if plan[n] == "stop"])
    running = "restart %d running project%s now" % (count, "" if count == 1 else "s") if count else ""
    if down:
        lost = "%s cannot run on %s. " % (", ".join(unreadable), target) if unreadable else ""
        question = "%sgo back to %s? [y/N] " % (lost, target)
    else:
        question = running + "? [y/N] " if running else None
    if question and not yes and ask(question).lower() not in ("y", "yes"):
        return
    if target in st["broken"]:
        st["skipped"].append(target)
        st["rolled_back_from"] = target
        raise Refuse("%s failed its health check; back on %s" % (target, cur))
    if target != cur:
        switch(st, target)
        st["hold"] = cur if down else None
    did = {"restarted": restarts, "stopped": [], "started": []}
    for n, what in plan.items():
        p = st["projects"][n]
        if what == "stop":
            stop(st, n)
            p["resume"] = True
            did["stopped"].append(n)
        elif what == "restart":
            p["env"], p["restart_pending"], p["on"] = hid(p["dockerfile"]), False, target
        elif what == "resume":
            try:
                start(st, n)
                did["started"].append(n)
            except Refuse as e:
                e.show()
    if idle(st):
        st["gateway"] = "stopped"
    head = ("back on %s" if down else "updated to %s") % target if target != cur else ""
    say("; ".join([head] * bool(head) + ["%s %s" % (k, ", ".join(v)) for k, v in did.items() if v]))


# ---- mock only ---------------------------------------------------------------------------

def mock_ssh(st, args):
    name, _, vm = (args[0] if args else "").rpartition(".")
    if len(args) != 1 or vm not in ("sandbox", "trusted"):      # the bare project name is not an ssh name
        raise Plain("ssh: Could not resolve hostname %s" % (args[0] if args else ""))
    trusted = vm == "trusted"
    if name not in st["projects"]:
        raise Refuse("%s: no such project" % args[0], "sekimore ls -a")
    p = st["projects"][name]
    if trusted and not p["trusted_env"]:
        raise Refuse("%s: the trusted zone's Dockerfile is not approved" % name, "sekimore approve %s" % name)
    if p["vm"] != "suspended":
        ask_missing_secrets(st, name)
    ensure_up(st, name)
    if trusted:
        p["trusted"] = "running"        # a container in the same zone VM: no memory of its own
    say("%s.%s:/work$" % (name, vm))


def gateway_answer(st, name, p, trusted, url, quiet=False):
    """What a request from one of the project's two tenants gets from the gateway. Its messages
    name the tenant, never a zone or a VM: the gateway knows neither."""
    host = re.sub(r"^https?://", "", url).split("/")[0]
    tenant = "%s.%s" % (name, "trusted" if trusted else "sandbox")
    cfg = p["approved"]["config"] if p["approved"] else {}
    no = "curl: (56) CONNECT tunnel failed, response 403\nsekimore-gw: "
    if host in APPS[st["app"]]["rules"]:
        say("HTTP/2 200")
        return
    if host in st["gw"]["ceiling"]:
        raise Plain(no + "%s is blocked by this computer's ceiling" % host)
    rules = trusted_rules(st, name, cfg)
    for_trusted = matches(host, [d for _, d, on in rules if on])
    if trusted and not for_trusted and matches(host, [d for _, d, on in rules if not on]):
        raise Plain(no + "%s is removed from the rules of %s" % (host, tenant))
    if not trusted and for_trusted and not matches(host, cfg.get("allow_domains", [])):
        raise Plain(no + "%s is allowed from %s.trusted only" % (host, name))
    if not (for_trusted if trusted else matches(host, cfg.get("allow_domains", []))):
        raise Plain(no + "%s is not in the approved rules of %s" % (host, tenant))
    used = [s for s, d in sorted(cfg.get("secrets", {}).items())
            if d["to"] == host and d["zone"] in ("trusted" if trusted else "sandbox", "both")]
    for s in used:
        if not secret_key(st, name, s):
            # the request fails where the AI agent sees it; the person is told once, on the host
            raise Plain(no + "secret %s not set" % s + notice(st, name, "secret %s missing" % s, "sekimore secret set %s" % s))
    if quiet:
        return
    say("HTTP/2 200")
    for s in used:
        say("(mock) the gateway added the secret %s on the way out" % s)


def use_profile(st, name, p, trusted, tool):
    """The approved profile for this zone, ready to issue; else the request fails where the caller
    sees it, and the host gets one notice. Nothing opens a sign-in page here."""
    zone = "trusted" if trusted else "sandbox"
    profs = sorted(n for n, r in running_config(p).get("profiles", {}).items() if r["zone"] == zone) if p["approved"] else []
    if not profs:
        raise Plain("%s: no credentials" % tool)
    what, command = profile_state(st, name, profs[0])
    if command:
        raise Plain("%s: no credentials\nsekimore-gw: %s%s" % (tool, what, notice(st, name, what, command)))
    return profs[0]


def deploy(st, name, p, trusted):
    """`./deploy.sh` needs cloud credentials. Desk holds none and knows no cloud: the gateway issues
    them for the approved profile, short-lived, after the person says yes on the host. Which profile
    is in the approved config.yml; the role is this person's, in the gateway settings."""
    prof = use_profile(st, name, p, trusted, "deploy.sh")
    tenant = "%s.%s" % (name, "trusted" if trusted else "sandbox")
    if not p.get("granted"):
        role = st["gw"]["profiles"][prof]["role"]
        if not yes_to("(mock) host prompt: %s asks for profile %s (role %s): allow? [y/N] " % (tenant, prof, role)):
            raise Plain("deploy.sh: no credentials\nsekimore-gw: profile %s: not allowed on the host" % prof)
        p["granted"] = True     # short-lived, held by the process that asked; nothing is written in the zone VM
        record(st, tenant, "profile %s issued, allowed on the host" % prof)
    try:
        gateway_answer(st, name, p, trusted, "https://api.cloud.example.com/", quiet=True)
    except Plain as e:
        raise Plain(str(e).split("\n")[-1])
    say("deploy.sh: deployed")


def ask_model(st, name, p, trusted):
    """`./ask-model.sh` calls a model through the gateway, which signs the request with the profile."""
    use_profile(st, name, p, trusted, "ask-model.sh")
    say("ask-model.sh: 200 OK")


def cmd_login(st, args):
    """Sign in for a profile. The only way a sign-in page opens: the person asks for it, and only the
    page the provider named when the profile was approved, over https. The URL is printed first."""
    if len(args) != 1:
        raise Refuse("usage: sekimore login <profile>")
    prof = args[0]
    users = [n for n, p in st["projects"].items() if prof in approved_profiles(p)]
    if not users:
        raise Refuse("%s: no approved project uses this profile" % prof, "sekimore status")
    own = st["gw"]["profiles"].get(prof, {})
    if own.get("source") == "keys":
        raise Refuse("%s: uses keys, not a sign-in" % prof, "sekimore secret set %s.keys" % prof)
    if "role" not in own:
        raise Refuse("%s: no role" % prof, "sekimore config profiles.%s.role <arn>" % prof)
    url = PROFILES[prof]["url"]                 # the page the gateway hands over now
    named = next(p["approved"]["config"]["profiles"][prof]["signin"] for p in st["projects"].values()
                 if prof in approved_profiles(p))
    host = re.sub(r"^[a-z]+://", "", url).split("/")[0]
    if not url.startswith("https://"):
        raise Refuse("%s: the sign-in page is not https (%s); nothing opened" % (prof, url))
    if host != named:
        raise Refuse("%s: the sign-in page is not on the approved host %s (%s); nothing opened" % (prof, named, url))
    say("%s/#/device?user_code=WDQB-XLRT" % url, "(mock) browser opened")
    st["gw"]["signed_in"][prof] = st["day"]
    st["noticed"] = [n for n in st["noticed"] if not n[1].startswith("profile %s:" % prof)]
    record(st, "sign-in", "profile %s signed in" % prof)


def mock_wait(st, args):
    if len(args) != 1:
        raise Refuse("usage: mock wait <days>")
    st["day"] += whole(args[0])
    say("(mock) %s day%s later" % (args[0], "" if args[0] == "1" else "s"))


def mock_in(st, args):
    if len(args) < 2:
        raise Refuse("usage: mock in <project>[.trusted] <command ...>")
    trusted = args[0].endswith(".trusted")
    name, cmd = args[0][:-len(".trusted")] if trusted else args[0], " ".join(args[1:])
    p = project(st, name)
    if p["vm"] == "suspended":
        raise Plain("Connection to %s.%s closed by remote host." % (name, "trusted" if trusted else "sandbox"))
    if p["vm"] != "running" or trusted and p["trusted"] != "running":
        raise Refuse("(mock) %s is not running there" % name, "mock ssh %s.%s" % (name, "trusted" if trusted else "sandbox"))
    if args[1] in (DESK, VMR, GWP):
        raise Plain("bash: %s: command not found" % args[1])     # the host's binaries are not on a zone's PATH
    elif args[1] == "sekimore":
        # the client in the trusted zone; the sandbox zone has no such client, and no path to the
        # trusted zone or the host
        if not trusted:
            raise Plain("bash: sekimore: command not found")
        if args[2:3] != ["exec"]:
            raise Refuse("in the trusted zone only `sekimore exec` is available")
        cmd_exec(st, args[3:], here="the trusted zone")
    elif cmd == "docker compose up -d":
        if not p["compose"]:
            raise Plain("no configuration file provided: not found")
        p["compose_up_trusted" if trusted else "compose_up"] = True
        say(*[" Container work-%s-1  Started" % service for service in p["compose"]])
    elif cmd == "docker compose down":
        p["compose_up_trusted" if trusted else "compose_up"] = False
        say(" Network work_default  Removed")
    elif args[1] == "curl" and re.match(r"^https?://", args[-1]):
        gateway_answer(st, name, p, trusted, args[-1])
    elif args[1:] == ["./deploy.sh"]:
        deploy(st, name, p, trusted)
    elif args[1:] == ["./ask-model.sh"]:
        ask_model(st, name, p, trusted)
    elif args[1:3] == ["git", "commit"]:
        say("[release 4b1e7c2] %s" % args[-1])
    else:
        raise Refuse("(mock) played here: docker compose up -d, docker compose down, curl <url>, git commit -m <text>, ./deploy.sh, ./ask-model.sh, sekimore exec")


def mock_edit(st, args):
    if len(args) < 3:
        raise Refuse("usage: mock edit <project> --allow D | --trusted-add D | --trusted-remove D | --allow-url U | --schema N | --port NAME=N | --secret-to NAME=HOST | --profile NAME | --key NAME | --dockerfile LINE")
    name, what, value = args[0], args[1], " ".join(args[2:])
    p = project(st, name)
    cfg = p["config"]
    if what == "--allow":
        cfg["allow_domains"].append(value)
        done = "%s: + allow_domains: %s" % (RULES_FILE, value)
    elif what in ("--trusted-add", "--trusted-remove"):
        cfg.setdefault("trusted", {}).setdefault(what.rsplit("-", 1)[1], []).append(value)
        done = "%s: + trusted: %s: %s" % (RULES_FILE, what.rsplit("-", 1)[1], value)
    elif what == "--allow-url":
        cfg.setdefault("allow_urls", []).append(value)
        done = "%s: + allow_urls: %s" % (RULES_FILE, value)
    elif what == "--schema":
        cfg["schema"] = whole(value)
        done = "%s: schema: %s" % (RULES_FILE, value)
    elif what == "--port":
        n, port = pair(value)
        if n in RESERVED:
            raise Refuse("(mock) %s cannot be a port name: it would collide with the trusted zone's names" % n)
        cfg["ports"][n] = whole(port)
        done = "%s: + ports: %s: %s" % (RULES_FILE, n, port)
    elif what == "--secret-to":
        n, host = pair(value)
        cfg["secrets"].setdefault(n, {"header": "Authorization", "zone": "sandbox"})["to"] = host
        if host not in cfg["allow_domains"]:
            cfg["allow_domains"].append(host)
        done = "%s: secrets: %s: to: %s" % (RULES_FILE, n, host)
    elif what == "--profile":
        if value not in PROFILES:
            raise Refuse("(mock) no profile %s: %s" % (value, ", ".join(PROFILES)))
        # the provider adds the sign-in host it names; the person sees it in the approval
        cfg.setdefault("profiles", {})[value] = {k: v for k, v in PROFILES[value].items() if k != "url"}
        done = "%s: + profiles: %s" % (RULES_FILE, value)
    elif what == "--key":
        cfg[value] = "on"
        done = "%s: + %s: on" % (RULES_FILE, value)
    elif what == "--dockerfile":
        if not p["dockerfile"] and not value.startswith("FROM "):
            raise Refuse("(mock) %s has no Dockerfile yet: its first line must be FROM <image>" % name)
        p["dockerfile"].append(value)
        done = "%s: + %s" % (ENV_FILE, value)
    else:
        raise Refuse("mock edit: unknown %s" % what)
    p["changed_files"] = min(2, p["changed_files"] + 1) if what == "--dockerfile" else max(1, p["changed_files"])
    say("(mock) %s: %s" % (name, done))


def mock_show(st, args):
    if len(args) != 1:
        raise Refuse("usage: mock show <project>")
    p = project(st, args[0])
    cfg = p["config"]
    say("# %s" % RULES_FILE, "schema: %d" % cfg["schema"])
    if cfg.get("base_images"):
        say("base_images:", *["  - %s" % i for i in cfg["base_images"]])
    say("allow_domains:", *["  - %s" % d for d in cfg["allow_domains"]])
    if cfg.get("allow_urls"):
        say("allow_urls:", *["  - %s" % u for u in cfg["allow_urls"]])
    if cfg.get("trusted"):
        say("trusted:")
        for key in ("add", "remove"):
            if cfg["trusted"].get(key):
                say("  %s:" % key, *['    - %s' % ('"%s"' % d if "*" in d else d) for d in cfg["trusted"][key]])
    if cfg.get("secrets"):
        say("secrets:")
        for n, s in sorted(cfg["secrets"].items()):
            say("  %s:" % n, "    to: %s" % s["to"], "    header: %s" % s["header"], "    zone: %s" % s["zone"])
    if cfg.get("profiles"):
        say("profiles:")
        for n, r in sorted(cfg["profiles"].items()):
            say("  %s:" % n, "    provider: %s" % r["provider"], "    zone: %s" % r["zone"], "    allow: %s" % r["allow"])
    for k in unknown_keys(cfg):
        say("%s: %s" % (k, cfg[k]))
    if cfg.get("ports"):
        say("ports:", *["  %s: %d" % kv for kv in sorted(cfg["ports"].items())])
    say("# %s" % ENV_FILE, *(p["dockerfile"] or ["# (none: the default environment)"]))
    say("# compose.yaml (services: published port)", *["#   %s: %s" % (s, port or "-") for s, port in p["compose"].items()])


def mock_release(st, args):
    if len(args) != 1 or args[0] not in APPS:
        raise Refuse("mock release: the mock knows versions %s" % ", ".join(APPS))
    if args[0] not in st["released"]:
        st["released"].append(args[0])
    say("(mock) sekimore-desk %s is published" % args[0])
    if idle(st):
        update_itself(st)


def mock_folder_gone(st, args):
    if len(args) != 1 or "folders.work" not in st["host"]["projects"].get(args[0], {}):
        raise Refuse("mock folder-gone: first sync a folder", "sekimore config <project>.folders.work <path>")
    st["projects"][args[0]]["folder_gone"] = True
    say("(mock) %s: the host folder %s is gone" % (args[0], st["host"]["projects"][args[0]]["folders.work"]))


def mock_ai_work(st, args):
    if len(args) != 1:
        raise Refuse("usage: mock ai-work <project>")
    p = project(st, args[0])
    p["changed_files"] = max(1, p["changed_files"])
    say("(mock) %s: the AI agent built the site into public/ on branch release" % args[0])


def mock_mass_delete(st, args):
    if len(args) != 1:
        raise Refuse("usage: mock mass-delete <project>")
    project(st, args[0])["paused"] = {"count": 412, "where": "src/"}
    say("(mock) %s: the AI agent ran `rm -rf src/` (412 files)" % args[0])


def mock_fill(st, args):
    if len(args) != 3 or args[1] not in DISK_NEW:
        raise Refuse("usage: mock fill <project> sandbox|trusted|work|nested <G>")
    p = project(st, args[0])
    limit = setting(st, args[0], "disk")[0]
    room = limit - disk_used(p)                         # a disk does not grow past its size,
    if args[1] in ("sandbox", "trusted"):               # nor a zone's root past half of it
        room = min(room, limit // 2 - p["disk"][args[1]])
    added = max(0, min(whole(args[2]), room))
    p["disk"][args[1]] += added
    say("(mock) %s: %dG more in %s" % (args[0], added, args[1]))


def mock_uninstall(st, args):
    """This computer does not have one of the products (each can be installed alone)."""
    if len(args) != 1 or args[0] not in WORDS:
        raise Refuse("usage: mock uninstall desk|vm|gw")
    st["installed"] = [p for p in installed(st) if p != WORDS[args[0]]]
    say("(mock) %s is not installed here" % WORDS[args[0]])


def mock_break(st, args):
    if len(args) != 1 or args[0] not in APPS:
        raise Refuse("mock break: the mock knows versions %s" % ", ".join(APPS))
    st["broken"].append(args[0])
    say("(mock) the gateway of %s will fail to start" % args[0])


MOCK = {"wait": mock_wait, "ssh": mock_ssh, "in": mock_in, "edit": mock_edit, "show": mock_show, "release": mock_release,
        "folder-gone": mock_folder_gone, "ai-work": mock_ai_work, "mass-delete": mock_mass_delete,
        "break": mock_break, "fill": mock_fill, "uninstall": mock_uninstall}


def cmd_mock(st, args):
    if not args or args[0] not in MOCK:
        raise Refuse("mock: one of %s" % ", ".join(MOCK))
    MOCK[args[0]](st, args[1:])


# ==== sekimore-vm: the VM runtime's own CLI ===============================================
# For people who use the runtime alone, and to look underneath Desk. Its words are VM, image,
# disk, container, wire, folder, listener. Desk names the VMs; a VM Desk runs is only listed
# here, never changed: the refusal names the sekimore command.

def vms(st):
    """[(name, state, owner)] of every VM, as the runtime knows them: by the names Desk gave."""
    rows = [(GATEWAY_VM, st["gateway"], DESK)] if st["setup_done"] else []
    return rows + [(n, p["vm"], DESK) for n, p in st["projects"].items()]


def containers(st):
    rows = []
    for n, p in st["projects"].items():
        rows.append(("sandbox", n, "running" if p["vm"] == "running" else "stopped"))
        rows.append(("trusted", n, "running" if p["vm"] == "running" and p["trusted"] == "running" else "stopped"))
    return rows


def vm_status(st, args):
    """One line per VM and one per wire, like the runtime's `status`."""
    rows = [(n, state) for n, state, _ in vms(st)]
    rows += [("wire %s/%s" % (vm, c), "linked" if st["projects"][vm]["vm"] == "running" else "down")
             for c, vm, _ in containers(st) if st["projects"][vm]["vm"] != "stopped"]
    table(None, rows)


def vm_ls(st, args):
    table(("NAME", "STATE", "OWNER"), vms(st))


def vm_list(st, args, what):
    if args != ["ls"]:
        raise Refuse("usage: sekimore vm %s ls" % what)
    if what == "container":
        table(("NAME", "VM", "STATE"), containers(st))
    elif what == "wire":
        table(("NAME", "STATE"), [("%s/%s" % (vm, c), "linked" if st["projects"][vm]["vm"] == "running" else "down")
                                  for c, vm, _ in containers(st)])
    elif what == "folder":
        table(("VM", "PATH", "HOST"), [(n, "/work", st["host"]["projects"].get(n, {}).get("folders.work", "-")) for n in st["projects"]])
    elif what == "listener":
        table(("CONTAINER", "PORT"), [("%s/%s" % (n, c), port) for n, p in st["projects"].items()
                                       for c, up in (("sandbox", p["compose_up"]), ("trusted", p["compose_up_trusted"])) if up
                                       for port in p["compose"].values() if port])
    elif what == "image":
        v = APPS[st["app"]]
        table(("NAME", "VERSION"), [("guest", v["vm"]), (GWP, v["gw"])] if st["setup_done"] else [])
    elif what == "disk":
        table(("VM", "FILE", "USED"), [(n, "%dG, sparse" % setting(st, n, "disk_file")[0], "%dG" % disk_used(p))
                                       for n, p in st["projects"].items()])


DESK_VERBS = {"up": "up", "start": "up", "down": "halt", "stop": "halt", "suspend": "suspend", "rm": "destroy"}


def vm_change(st, args, verb):
    """Starting, stopping, suspending or removing a VM. A VM Desk runs is refused: changing it here
    would leave Desk's records behind."""
    if len(args) != 1:
        raise Refuse("usage: sekimore vm %s <vm>" % verb)
    owned = {n: o for n, _, o in vms(st)}
    if args[0] not in owned:
        raise Refuse("%s: no such VM" % args[0], "sekimore vm ls")
    if args[0] == GATEWAY_VM:
        raise Refuse("%s: run by sekimore-desk" % args[0], "sekimore status")
    raise Refuse("%s: run by sekimore-desk" % args[0], "sekimore %s %s" % (DESK_VERBS[verb], args[0]))


def vm_debug(st, args):
    if len(args) != 2 or args[0] != "shell":
        raise Refuse("usage: sekimore vm debug shell <vm>")
    if args[1] not in [n for n, state, _ in vms(st) if state == "running"]:
        raise Refuse("%s: not a running VM" % args[1], "sekimore vm ls")
    say("root@%s:~#" % args[1])


def vm_config(st, args, prog="sekimore vm"):
    """The runtime's own settings: `limits.memory` and `defaults.*`. Silent on write. `sekimore config`
    passes them through, so a person needs only `sekimore`."""
    if args == ["--list"]:
        say(*["%s=%s" % kv for kv in sorted(vm_keys(st).items())])
        return
    if not 1 <= len(args) <= 2 or args[0] not in vm_keys(st):
        raise Refuse("%s: no such setting" % args[0] if args else "usage: %s config <key> [value] | --list" % prog,
                     "%s config --list" % prog if args else None)
    if len(args) == 1:
        say(vm_keys(st)[args[0]])
        return
    scope, key = args[0].split(".", 1)
    st["host"][scope][key] = gb(args[1]) if key in SIZES else whole(args[1])


def vm_doctor(st, args):
    lines = vm_doctor_lines(st)
    say(*lines)
    if not all(line.startswith("ok") for line in lines):
        raise Refuse("images not fetched", "sekimore setup")


def updated_by_desk(prog):
    def refuse(st, args):
        raise Refuse("%s is updated by sekimore-desk" % prog, "sekimore update")
    return refuse


VM_COMMANDS = {"status": vm_status, "ls": vm_ls, "doctor": vm_doctor, "config": vm_config, "debug": vm_debug,
               "version": lambda st, args: say("sekimore-vm %s" % APPS[st["app"]]["vm"]), "update": updated_by_desk(VMR)}
VM_COMMANDS.update({w: (lambda w: lambda st, args: vm_list(st, args, w))(w)
                    for w in ("container", "wire", "folder", "listener", "image", "disk")})
VM_COMMANDS.update({v: (lambda v: lambda st, args: vm_change(st, args, v))(v) for v in DESK_VERBS})


# ==== sekimore-gw: the gateway's own CLI ==================================================
# For a gateway used alone (a router, say). Under Desk it lists and reports; a change goes
# through Desk, which keeps the approvals and the person's settings. Its words are tenant,
# rule, secret, profile, record: never a VM or a zone, which it does not know.

def tenants(st):
    """[(tenant, project, trusted)] Desk has bound: two per project."""
    return [("%s.%s" % (n, z), n, z == "trusted") for n in st["projects"] for z in ("sandbox", "trusted")]


def tenant_lines(st, tenant, name, trusted):
    p = st["projects"][name]
    zone = "trusted" if trusted else "sandbox"
    lines = ["rules %s" % p["approved"]["id"] if p["approved"] else "no approved rules: all blocked"]
    cfg = running_config(p)
    lines += ["secret %s not set" % s for s, d in sorted(cfg.get("secrets", {}).items())
              if d["zone"] in (zone, "both") and not secret_key(st, name, s) and p["approved"]]
    lines += [profile_state(st, name, n)[0] for n, r in sorted(cfg.get("profiles", {}).items()) if r["zone"] == zone and p["approved"]]
    return lines


def gw_status(st, args):
    known = {t: (n, tr) for t, n, tr in tenants(st)}
    for t in args:
        if t not in known:
            raise Refuse("%s: no such tenant" % t, "sekimore gw tenant ls")
    if len(args) == 1:
        say(*tenant_lines(st, args[0], *known[args[0]]))
        return
    table(None, [(t, ", ".join(tenant_lines(st, t, n, tr))) for t, (n, tr) in known.items() if not args or t in args])


def gw_tenant(st, args):
    if args != ["ls"]:
        raise Refuse("this gateway is run by sekimore-desk: tenants come and go with it", "sekimore ls -a") if args[:1] == ["rm"] \
            else Refuse("usage: sekimore gw tenant ls")
    table(("NAME", "RULES", "OWNER"), [(t, st["projects"][n]["approved"]["id"] if st["projects"][n]["approved"] else "-", DESK)
                                       for t, n, _ in tenants(st)])


def gw_log(st, args):
    """`log [-n N] [tenant]`: the record log, oldest first; -n keeps the last N lines."""
    n = flag(args, "-n", True)
    if len(args) > 1:
        raise Refuse("usage: sekimore gw log [-n N] [tenant]")
    lines = [line for line in st["gw"]["log"] if not args or "  %s  " % args[0] in line]
    say(*(lines[-whole(n):] if n else lines))


def run_by_desk(verb):
    """A change the gateway would make on its own when used alone: under Desk, the sekimore command."""
    def refuse(st, args):
        rest = [a for a in args if not a.startswith("-")]
        if verb == "approve" and rest:
            hint = "sekimore approve %s" % rest[0].split(".")[0]
        else:
            hint = " ".join([ENTRY, verb] + args)
        raise Refuse("this gateway is run by sekimore-desk: changes go through it", hint)
    return refuse


GW_COMMANDS = {"status": gw_status, "tenant": gw_tenant, "log": gw_log,
               "version": lambda st, args: say("sekimore-gw %s" % APPS[st["app"]]["gw"]), "update": updated_by_desk(GWP)}
GW_COMMANDS.update({v: run_by_desk(v) for v in ("approve", "secret", "login", "config")})


COMMANDS = {"setup": cmd_setup, "doctor": cmd_doctor, "version": cmd_version,
            "clone": cmd_clone, "init": cmd_init, "ls": cmd_ls, "status": cmd_status, "inspect": cmd_inspect,
            "approve": cmd_approve, "sync": cmd_sync, "restore": cmd_restore, "up": cmd_up, "suspend": cmd_suspend,
            "halt": cmd_halt, "reload": cmd_reload, "ssh": cmd_ssh, "exec": cmd_exec, "code": cmd_code, "port": cmd_port,
            "open": cmd_open, "logs": cmd_logs, "secret": cmd_secret, "login": cmd_login, "config": cmd_config,
            "rename": cmd_rename, "destroy": cmd_destroy, "update": cmd_update}
TABLES = {DESK: COMMANDS, VMR: VM_COMMANDS, GWP: GW_COMMANDS}

# `git help` style: grouped, one command per line, usage left, a few words right.
# The third field marks the common commands that plain `help` shows.
HELP_SECTIONS = {DESK: [
    ("start a project", [
        ("clone <git-url> [name] [-b BRANCH]", "a project from a repo", True),
        ("init <name> | <folder> [name]", "an empty project, or one from a folder", True),
    ]),
    ("work in a project", [
        ("ssh <project> [--zone sandbox|trusted]", "a shell in a zone", True),
        ("code <project> [--zone sandbox|trusted]", "VS Code in a zone", True),
        ("exec [-i] [-t] [--raw] <project> -- <cmd>", "run a command in the sandbox", False),
        ("port <project>", "what listens, as URLs", False),
        ("open <project> [name] [--zone Z]", "open a service in the browser", True),
        ("logs <project>", "the container's build and start", False),
    ]),
    ("see and approve", [
        ("status [project]", "state, and what next", True),
        ("ls [-a] [-q] [-v] [--format T]", "list projects", True),
        ("inspect <project>", "everything about one project", False),
        ("approve <project>", "see and approve the rules, then the Dockerfile", True),
        ("sync <project>", "send a mass delete on to the host folder", False),
        ("restore <project>", "undo a mass delete", False),
    ]),
    ("project lifecycle", [
        ("up <project> ...", "start, or resume", True),
        ("suspend <project> ...", "save and free its memory", True),
        ("halt <project> ... | --all", "stop", True),
        ("reload <project>", "restart with new settings", False),
        ("rename <project> <new-name>", "rename", False),
        ("destroy <project>", "delete the zone VM and its disk", False),
    ]),
    ("secrets, sign-in and settings", [
        ("secret ls | set <name> | rm <name>", "secrets (--project P for its own)", False),
        ("login <profile>", "sign in for a profile, in the browser", False),
        ("config <key> [value] | --list", "read or write a setting", False),
        ("config --show-origin <project> [key]", "where each value comes from", False),
    ]),
    ("Desk itself", [
        ("setup", "fetch the images, add the ssh line", False),
        ("doctor", "check this computer", False),
        ("version", "the version", False),
        ("update [--to VERSION | --rollback]", "update now, or go back", False),
    ]),
], VMR: [
    ("look", [
        ("status", "one line per VM and per wire", True),
        ("ls", "VMs", True),
        ("container | wire | folder | listener ls", "what is in the VMs", True),
        ("image ls | disk ls", "images and disks", True),
    ]),
    ("VMs", [
        ("up | down | suspend | rm <vm>", "a VM of your own; Desk runs its own", True),
        ("debug shell <vm>", "a root shell in a VM, to debug", True),
    ]),
    ("this computer", [
        ("config limits.memory | defaults.<key> [value]", "memory limit and VM defaults (sekimore config too)", True),
        ("doctor", "check this computer", True),
        ("version", "the version", True),
    ]),
], GWP: [
    ("look", [
        ("status [tenant]", "one line per tenant", True),
        ("tenant ls", "tenants", True),
        ("log", "the record log", True),
        ("version", "the version", True),
    ]),
    ("change (run alone only; under Desk, `sekimore <verb>` does it)", [
        ("approve | secret | login | config", "the same verbs as Desk", True),
    ]),
]}


LABEL = {DESK: ENTRY, VMR: "sekimore vm", GWP: "sekimore gw"}     # how each product's commands are typed
PRODUCT_LINES = [("desk", DESK, "desk <command>", "Desk; its commands work without `desk` too"),
                 ("vm", VMR, "vm <command>", "the VM runtime (sekimore-vm)"),
                 ("gw", GWP, "gw <command>", "the gateway (sekimore-gw)")]


def installed(st):
    return st.get("installed", [DESK, VMR, GWP])


def help_text(prog, everything, st=None):
    """`git help` style. `prog` None is `sekimore help`: Desk's commands when Desk is installed,
    then the installed products, and only those."""
    sections = list(HELP_SECTIONS[prog]) if prog else []
    if prog is None:
        if DESK in installed(st):
            sections = list(HELP_SECTIONS[DESK])
        sections.append(("products", [(u, d, True) for _, product, u, d in PRODUCT_LINES if product in installed(st)]))
    rows = [(head, [(u, d) for u, d, common in cmds if everything or common]) for head, cmds in sections]
    width = max([len(u) for _, cmds in rows for u, _ in cmds] or [0])
    lines = ["usage: %s <command> [-v]" % (LABEL[prog] if prog else ENTRY)]
    for head, cmds in rows:
        if cmds:
            lines += ["", head] + ["   %s   %s" % (u.ljust(width), d) for u, d in cmds]
    if prog in (None, DESK) and (prog or DESK in installed(st)):
        lines += ["", "mock only: demo, reset, mock ... (see the top of this file)" if everything
                  else "'sekimore help --all' lists every command."]
    return "\n".join(lines)


def route(args):
    """(product, its arguments) for a command line: `sekimore vm ...` and `sekimore gw ...` go to
    their product, `sekimore desk ...` and any other `sekimore ...` to Desk. Each product's own
    binary takes its commands directly. None for `sekimore` alone or `sekimore help`."""
    first, rest = args[0], args[1:]
    if first != ENTRY:
        return first, rest
    if not rest or rest[0] in ("help", "-h", "--help"):
        return None, rest[1:]
    if rest[0] in WORDS:
        return WORDS[rest[0]], rest[1:]
    return DESK, rest


def run(args):
    """One command against the state in home(): `[program, command, ...]`, or `demo`, `reset`, `mock ...`.
    Returns the exit code."""
    global VERBOSE
    VERBOSE = "-v" in args
    args = [a for a in args if a != "-v"]
    if args[:1] == ["reset"]:
        shutil.rmtree(home(), ignore_errors=True)
        return 0
    if args[:1] == ["demo"]:
        return demo()
    if not args or args[0] not in PROGRAMS + ("mock",):
        say("usage: svm_mock.py sekimore|sekimore-desk|sekimore-vm|sekimore-gw <command> ... | mock ... | demo | reset")
        return 2
    st = load()
    if args[0] == "mock":
        prog, args = "mock", args[1:]
    else:
        prog, args = route(args)
        if prog is None:
            say(help_text(None, "--all" in args, st))
            return 0
        if prog not in installed(st):
            say("error: %s is not installed" % prog)
            return 1
        if not args or args[0] in ("help", "-h", "--help"):
            say(help_text(prog, "--all" in args))
            return 0
        if args[0] not in TABLES[prog]:
            say("%s: '%s' is not a %s command. See '%s help'." % (LABEL[prog], args[0], LABEL[prog], LABEL[prog]))
            return 2
    code = 0
    try:
        (cmd_mock if prog == "mock" else TABLES[prog][args[0]])(st, list(args if prog == "mock" else args[1:]))
    except Refuse as e:
        e.show()
        code = 1
    save(st)
    return code


# ---- the journeys ------------------------------------------------------------------------
# Each step is (what the person types, what they answer). README.md shows the same steps with
# their output; test_mock.py checks that the two agree.

GIT = "git@git.example.com:team/"
# TODO: work services and their data sets (each data set lists the projects that can see it; only a
# person's approval adds one; writes are recorded with the writer). See "Not in the mock yet" in README.in.md.
JOURNEYS = [
    ("1. Install", [
        ("$ sekimore setup", ""),
        ("$ sekimore help", ""),
    ]),
    ("2. New project: a teammate's repo, a repo without our files, an empty one", [
        ("$ sekimore clone %sshop.git" % GIT, "y|y|value-1"),
        ("$ sekimore clone %stool.git" % GIT, ""),
        ("$ sekimore init notes", ""),
    ]),
    ("3. Get in: ssh and VS Code", [
        ("$ ssh shop.sandbox", ""),
        ("$ sekimore code shop", ""),
        ("$ sekimore halt shop", ""),
        ("$ ssh shop.sandbox", ""),
        ("$ sekimore status shop", ""),
    ]),
    ("4. Several projects at once", [
        ("$ sekimore clone %sblog.git" % GIT, "y|y|"),
        ("$ sekimore halt tool notes", ""),
        ("$ sekimore up blog", ""),
        ("$ sekimore status", ""),
        ("$ sekimore clone %sshop.git" % GIT, ""),
        ("$ sekimore clone %sshop.git shop-fix -b fix" % GIT, "y|y"),
        ("$ sekimore ls", ""),
        ("$ sekimore ls -a -v", ""),
    ]),
    ("5. Change a rule", [
        ("$ mock edit shop --allow api.example.com", ""),
        ("$ sekimore status", ""),
        ("$ sekimore approve shop", "y"),
        ("$ sekimore config --show-origin shop", ""),
        ("$ sekimore config ceiling.deny_domains gist.github.com", ""),
        ("$ mock edit blog --allow gist.github.com", ""),
        ("$ sekimore approve blog", "y"),
    ]),
    ("6. The environment: Dockerfile and compose", [
        ("$ mock edit shop --dockerfile RUN apt-get install -y ripgrep", ""),
        ("$ sekimore status", ""),
        ("$ sekimore reload shop", ""),
        ("$ sekimore approve shop", "y"),
        ("shop.sandbox:/work$ docker compose up -d", ""),
        ("$ sekimore port shop", ""),
        ("$ sekimore open shop web", ""),
    ]),
    ("7. Two zones per project: the AI agent prepares, you finish", [
        ("$ mock ai-work blog", ""),
        ("blog.sandbox:/work$ curl -sI https://deploy.example.com/", ""),
        ("$ ssh blog.trusted", ""),
        ("blog.trusted:/work$ git commit -m release", ""),
        ("blog.trusted:/work$ curl -sI https://deploy.example.com/", ""),
        ("$ sekimore secret set deploy_token", "value-2"),
        ("blog.trusted:/work$ curl -sI https://deploy.example.com/", ""),
        ("blog.trusted:/work$ docker compose up -d", ""),
        ("$ sekimore port blog", ""),
        ("$ mock mass-delete blog", ""),
        ("$ sekimore sync blog", "n"),
        ("$ sekimore restore blog", ""),
    ]),
    ("8. Secrets: see, rotate, separate", [
        ("$ sekimore secret ls", ""),
        ("$ sekimore secret set npm_token", "value-3"),
        ("$ sekimore secret set npm_token --project blog", "value-4"),
        ("$ sekimore config --show-origin blog secret", ""),
    ]),
    ("9. A project config written for a newer Desk", [
        ("$ mock edit shop-fix --allow-url https://api.example.com/v1/", ""),
        ("$ mock edit shop-fix --schema 2", ""),
        ("$ mock release 0.5.0", ""),
        ("$ sekimore status", ""),
        ("$ sekimore approve shop-fix", ""),
    ]),
    ("10. Desk updates itself", [
        ("$ sekimore reload shop-fix", ""),
        ("$ sekimore ls", ""),
        ("$ sekimore approve shop-fix", "y"),
        ("$ sekimore update", "y"),
    ]),
    ("11. Teammates on older and newer versions, same repo", [
        ("$ mock edit shop --allow-url https://api.example.com/v2/", ""),
        ("$ sekimore approve shop", "y"),
    ]),
    ("12. Destroy a project, halt everything, rename", [
        ("$ sekimore destroy blog", "blog"),
        ("$ sekimore secret ls", ""),
        ("$ sekimore halt --all", ""),
        ("$ sekimore rename shop-fix shop2", ""),
    ]),
    ("13. An update that breaks, and going back", [
        ("$ sekimore up shop", ""),
        ("$ mock release 0.5.1", ""),
        ("$ mock break 0.5.1", ""),
        ("$ sekimore update", "y"),
        ("$ sekimore update --rollback", ""),
        ("$ sekimore update --to 0.4.0", "y"),
        ("$ sekimore up shop", ""),
        ("$ sekimore update", ""),
        ("$ sekimore ls -a", ""),
    ]),
    ("14. Run something in the sandbox", [
        ("$ sekimore exec shop -- npm test", ""),
        ("$ ssh shop.trusted", ""),
        ("shop.trusted:/work$ sekimore exec shop -- npm test", ""),
        ("shop.trusted:/work$ sekimore exec shop -- cat release-notes.txt", ""),
        ("shop.trusted:/work$ sekimore exec -it shop -- bash", ""),
    ]),
    ("15. Deploy from the trusted zone: its rules, and credentials that stay outside", [
        ("$ sekimore config shop.trusted.add status.example.com", ""),
        ("$ sekimore config --show-origin shop trusted", ""),
        ("$ mock edit shop --profile dev-a", ""),
        ("$ sekimore approve shop", "y"),
        ("shop.trusted:/work$ ./deploy.sh", ""),
        ("$ sekimore config profiles.dev-a.role arn:aws:iam::111122223333:role/shop-deploy", ""),
        ("$ sekimore login dev-a", ""),
        ("$ sekimore config --show-origin shop profile", ""),
        ("shop.sandbox:/work$ ./deploy.sh", ""),
        ("shop.trusted:/work$ ./deploy.sh", "y"),
    ]),
    ("16. The AI agent points a known secret at a new host", [
        ("$ mock edit shop --secret-to npm_token=api.example.net", ""),
        ("$ sekimore approve shop", "y|n"),
        ("$ sekimore approve shop", "y|y"),
    ]),
    ("17. A zone VM left running for days, suspend", [
        ("$ sekimore status", ""),
        ("$ mock wait 9", ""),
        ("$ sekimore status shop", ""),
        ("$ sekimore suspend shop", ""),
        ("$ sekimore ls", ""),
        ("shop.trusted:/work$ git commit -m release", ""),
        ("$ ssh shop.sandbox", ""),
        ("$ sekimore halt shop", ""),
        ("$ sekimore status", ""),
    ]),
    ("18. Sign-in: the gateway asks, you choose when", [
        ("$ ssh shop.sandbox", ""),
        ("$ mock edit shop --profile bedrock", ""),
        ("$ sekimore approve shop", "y"),
        ("$ sekimore config profiles.bedrock.role arn:aws:iam::111122223333:role/model-user", ""),
        ("shop.sandbox:/work$ ./ask-model.sh", ""),
        ("$ sekimore status shop", ""),
        ("$ sekimore login bedrock", ""),
        ("shop.sandbox:/work$ ./ask-model.sh", ""),
    ]),
    ("19. Underneath: sekimore-vm and sekimore-gw", [
        ("$ sekimore vm status", ""),
        ("$ sekimore vm suspend shop", ""),
        ("$ sekimore vm container ls", ""),
        ("$ sekimore gw status shop.trusted", ""),
        ("$ sekimore gw approve shop.sandbox", ""),
        ("$ sekimore gw log -n 3", ""),
    ]),
]


def to_args(typed):
    """What the person types in the doc -> the arguments this mock takes: the program first."""
    m = re.match(r"^([a-z0-9-]+)\.(sandbox|trusted):/work\$ (.*)$", typed)
    if m:
        return ["mock", "in", m.group(1) + (".trusted" if m.group(2) == "trusted" else "")] + m.group(3).split()
    words = typed[2:].split()
    if words[0] == "ssh":
        return ["mock"] + words
    if words[0] not in PROGRAMS + ("mock",):
        raise ValueError(typed)
    return words


def demo():
    """Play every journey on a fresh state kept apart from the one typed commands use."""
    os.environ["SEKIMORE_VM_MOCK_HOME"] = os.path.join(home(), "demo")
    shutil.rmtree(home(), ignore_errors=True)
    stdin = sys.stdin
    try:
        for title, steps in JOURNEYS:
            say("", "## " + title, "")
            for typed, answer in steps:
                say(typed)
                sys.stdin = io.StringIO(answer.replace("|", "\n") + "\n")
                run(to_args(typed))
    finally:
        sys.stdin = stdin
    return 0


if __name__ == "__main__":
    sys.exit(run(sys.argv[1:]))
