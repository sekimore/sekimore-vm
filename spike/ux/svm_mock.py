#!/usr/bin/env python3
"""sekimore-vm UX mock (Issue #18). Python stdlib only, no VMs.

It keeps fake state in one JSON file under $SEKIMORE_VM_MOCK_HOME (default: a folder in the
system temp dir) and prints what the real app would print, so a person can walk the journeys
of README.md and say where it is confusing.

    python3 svm_mock.py demo          play every journey in order, on a fresh state
    python3 svm_mock.py reset         forget the fake state
    python3 svm_mock.py help          the commands
    python3 svm_mock.py mock ...      mock only: stands for things outside the app
        mock ssh <host>                   `ssh <host>` from the host
        mock in <project> <command ...>   a command typed in the sandbox's container
        mock in <project>.trusted <command ...>   the same, in the trusted zone
        mock edit <project> --allow D | --allow-url U | --schema N | --port NAME=N |
                             --secret-to NAME=HOST | --plugin NAME | --dockerfile LINE
                                          the AI or a teammate changes a file in the repo
        mock ai-work <project>         the AI agent prepares something for the person
        mock mass-delete <project>        the AI agent deletes many files at once
        mock show <project>               the project's files as the mock holds them
        mock wait <days>                  time passes
        mock release <version>            a new version of the app is published
        mock break <version>              that version's gateway will fail to start
        mock folder-gone <project>        the synced host folder was moved or deleted
        mock fill <project> <where> <G>   the disk fills: sandbox, trusted, work or nested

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

# What each app version can read. A real app has this built in; the list of released
# versions and what they read comes with the update check.
APPS = {
    "0.4.0": {"schemas": (1, 1), "host_format": 1, "rules": ["deb.debian.org"]},
    "0.5.0": {"schemas": (1, 2), "host_format": 2, "rules": ["deb.debian.org", "security.debian.org"]},
    "0.5.1": {"schemas": (1, 2), "host_format": 2, "rules": ["deb.debian.org", "security.debian.org"]},
}
# "rules" are the gateway's built-in rules: they belong to the app and change with it. No
# project file repeats them. The same goes for APP_LAYER, which the app puts on top of every
# container at build time without the project's Dockerfile mentioning it.
APP_LAYER = "sshd, docker"     # put in read-only at each container start; never part of a build
# Everything the app owns has the app's version and moves with it in one update.
OWNED = "the app, guest image (with the guest agent), the gateway it runs with, vfkit, gvproxy, the app layer"
FEATURES = {"allow_urls": 2}  # config.yml key -> the schema that introduced it
GATEWAY_MEMORY = 1
RESUME = "1.5s"     # measured: save about 0.7 s, resume about 1.5 s, memory returned at once
HOST_CONFIG = "~/.config/sekimore-vm/config.toml"
RULES_FILE = ".sekimore/config.yml"
ENV_FILE = ".sekimore/Dockerfile"
LISTEN = 8800
# Disk, in G. A project's zone VM has one sparse disk file (`disk_file`, 100G; freed space returns to
# the host). What a project may use is its quota (`disk`), applied at once: each zone's root may fill
# at most half of it, so one zone cannot fill it for the other. The app's shared cache is apart.
SIZES = ("memory", "disk", "disk_file")
DISK_NEW = {"sandbox": 2, "trusted": 1, "work": 1, "nested": 0}
SHARED_CACHE = {"images": 0.4, "tuned image cache": 1.6}
DISK_WARN = 0.85    # `status` says so from this share of the disk on
STALE_DAYS = 3      # `status` suggests suspend when a zone VM has run this many days; nothing is ever suspended for it
GW = "gw"            # the gateway's CLI: a provisional name
GW_CONFIG = "~/.config/gw/config.toml"      # the gateway's per-person settings (the mock's path)
# The gateway's plugins. A provider turns a source credential into a short-lived, narrowed one.
PLUGINS = {"aws": "provider", "mcp": "proxy"}
# Profiles the mock knows, as a project's config.yml would ask for them (approved like any rule).
# Which account and role each maps to, and the source credential, are each person's, in the gateway.
PROFILES = {
    "bedrock": {"provider": "aws", "zone": "sandbox", "allow": "bedrock:InvokeModel on anthropic.claude-*", "delivery": "signed in the gateway"},
    "dev-a": {"provider": "aws", "zone": "trusted", "allow": "s3:PutObject on shop-site/*", "delivery": "helper"},
    "dev-b": {"provider": "aws", "zone": "trusted", "allow": "cloudformation:* in eu-west-1", "delivery": "helper"},
}
SSO_HOURS = 8       # an SSO session; the mock's clock moves in days, so any `mock wait` ends it
NAME_RE = re.compile(r"^[a-z0-9][a-z0-9-]{0,30}$")
RESERVED = ("gateway", "sandbox", "trusted", "all", "gw")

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
# A repo without .sekimore/ gets no file written into it: it runs on what the app brings.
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
        "host": {
            "format": 1,
            "limits": {"memory": 16},
            "defaults": {"memory": 4, "cpus": 2, "disk": 40, "disk_file": 100},
            "projects": {},
            "updates": {"auto": True},
            "kept": [],
        },
        # the gateway's own state; in the product the gateway keeps it, the mock keeps one file
        "gw": {"ceiling": [], "trusted": {}, "profiles": {}, "signed_in": {}, "log": []},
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
    By itself the app also stays below a version the person went back from."""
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
        say("warning: sekimore-vm %s failed its health check; staying on %s" % (target, st["app"]))
        return
    progress("sekimore-vm", "updated itself, %s -> %s" % (st["app"], target))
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
        return own[key], "host config [projects.%s]" % name
    return st["host"]["defaults"][key], "host config [defaults]"


def project(st, name):
    if name not in st["projects"]:
        raise Refuse("%s: no such project" % name, "sekimore-vm ls -a")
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


# ==== the gateway (gw) ====================================================================
# Rules and their approval, secrets, plugins, profiles and sign-in, the MCP proxy, record logs.
# It knows tenants, not projects: on a desktop the app names them after the project and zone
# (`shop.sandbox`, `shop.trusted`), and `gw` commands take that name (`shop` for both).
# The app reaches it only through the functions under "the interface" below.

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
        lines.append("profile %s (%s, %s): %s" % (n, r["provider"], r["zone"], r["allow"]))
    for n, r in sorted(config.get("mcp", {}).items()):
        lines.append("mcp     %s -> %s (%s)" % (n, r["url"], r["zone"]))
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
    """The gateway asks for a secret where it is needed, and the front end (the app or `gw`) shows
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


def schema_needed(config):
    """The schema the file really needs: what it says, or more when it uses a newer key."""
    return max([config["schema"]] + [since for key, since in FEATURES.items() if key in config])


def rules_state(st, p):
    hi = max_schema(st)
    if p["approved"] and p["approved"]["config"]["schema"] > hi:
        return "blocked"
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
    On a desktop the gateway comes with the app, so it is the app's update."""
    v = first_app_reading(st, schema)
    return "sekimore-vm update" if v and ver(v) > ver(st["app"]) else None


def check_readable(st, name, p):
    """Fail closed: the gateway never applies a file it does not fully understand."""
    need = schema_needed(p["config"])
    if need > max_schema(st):
        raise Refuse("%s: %s needs a newer gateway" % (name, RULES_FILE), update_hint(st, need))


def show_diff(st, name, rules=True, env=True):
    """Print, the way `git diff` does, what waits for approval: the rules (the gateway's) and the
    trusted zone's Dockerfile (the app's). Returns (rules, env, bump)."""
    p = project(st, name)
    want_rules = rules and rules_state(st, p) in ("none", "changed", "blocked", "newer")
    if want_rules:
        check_readable(st, name, p)
    cfg = p["config"]
    need = schema_needed(cfg)
    bump = want_rules and need > cfg["schema"]
    want_env = env and env_pending(p)
    warnings = []
    deny = st["gw"]["ceiling"]
    if want_rules:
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
                warnings.append("warning: %steammates need sekimore-vm %s or newer" % (
                    "%s will be rewritten to schema %d; " % (RULES_FILE, need) if bump else "", first_app_reading(st, need)))
            elif word[0] == "secret" and (word[1], word[3]) in new_destinations(st, name, cfg):
                say("!secret %s sent to a NEW destination: %s" % (word[1], word[3]))
    if want_env:
        old = (p["trusted_env"] or {}).get("lines", [])
        say("--- %s" % ("%s: approved %s (trusted zone)" % (name, p["trusted_env"]["id"]) if p["trusted_env"] else "/dev/null"),
            "+++ %s: %s" % (name, ENV_FILE))
        say(*["-" + line for line in old if line not in p["dockerfile"]])
        say(*["+" + line for line in p["dockerfile"] if line not in old])
    say(*warnings)
    return want_rules, want_env, bump


def approve(st, name, yes=False, rules=True, env=True):
    """Show the diff and ask once. True when approved, None when nothing waited. Rules are approved
    in the gateway and the environment in the app: two records, one question where both show."""
    p = project(st, name)
    want_rules, want_env, bump = show_diff(st, name, rules, env)
    if not want_rules and not want_env:
        return None
    if not yes and ask("write the file and approve? [y/N] " if bump else "approve? [y/N] ").lower() not in ("y", "yes"):
        return False
    # --yes never covers this: a secret already typed is not sent somewhere new on a quick yes
    for secret, to in new_destinations(st, name, p["config"]) if want_rules else []:
        if ask("send %s to %s? [y/N] " % (secret, to)).lower() not in ("y", "yes"):
            return False
    if bump:
        p["config"]["schema"] = schema_needed(p["config"])
        p["changed_files"] = max(1, p["changed_files"])
    if want_rules:
        p["approved"] = {"id": hid(rules_of(p["config"])), "config": copy.deepcopy(rules_of(p["config"]))}
    if want_env:
        p["trusted_env"] = {"id": hid(p["dockerfile"]), "lines": list(p["dockerfile"])}
    return True


# ---- profiles and sign-in -----------------------------------------------------------------

def profile_state(st, name, prof):
    """(what, command) when a profile cannot issue now, else (what, None)."""
    own = st["gw"]["profiles"].get(prof, {})
    if "role" not in own:
        return "profile %s: no role" % prof, "%s config profiles.%s.role <arn>" % (GW, prof)
    if own.get("source", "sso") == "keys":
        if "%s.keys" % prof not in st["secrets"]:
            return "profile %s: no keys" % prof, "%s secret set %s.keys" % (GW, prof)
        return "profile %s: keys" % prof, None
    signed = st["gw"]["signed_in"].get(prof)
    if signed is None:
        return "profile %s: not signed in" % prof, "%s login %s" % (GW, prof)
    if signed < st["day"]:
        return "profile %s: sign-in expired" % prof, "%s login %s" % (GW, prof)
    return "profile %s: signed in, %dh left" % (prof, SSO_HOURS), None


def approved_profiles(p):
    return sorted(p["approved"]["config"].get("profiles", {})) if p["approved"] else []


def gw_needs(st, name):
    """[(what, command)] the gateway needs from the person for one name, in `gw` commands."""
    p = st["projects"][name]
    out, state = [], rules_state(st, p)
    if state in ("blocked", "newer"):
        schema = p["approved"]["config"]["schema"] if state == "blocked" else schema_needed(p["config"])
        what = "approved rules need a newer gateway" if state == "blocked" else "config.yml needs a newer gateway"
        out.append((what, update_hint(st, schema) or ""))
    else:
        out += [("config.yml not approved: no network", "%s approve %s" % (GW, name))] if state == "none" else []
        out += [("config.yml changed", "%s approve %s" % (GW, name))] if state == "changed" else []
    out += [("secret %s missing" % s, "%s secret set %s" % (GW, s)) for s in missing_secrets(st, name)]
    out += [s for s in (profile_state(st, name, prof) for prof in approved_profiles(p)) if s[1]]
    return out


def record(st, name, line):
    st["gw"]["log"].append("day %d  %s  %s" % (st["day"], name, line))


# ---- the interface: the only calls the app makes into the gateway ---------------------------
# bind(name)        a wire binding: the tenants for a project's two zones, named after it
# unbind(name)      the tenants are gone; the gateway drops what was theirs
# pending(name)     what waits for the person, which the app shows inline (`clone`)
# prompts(name)     the gateway's questions the app shows on its own terminal (a missing secret)
# needs_person(name)  one line for the app's `status`: the `gw` command, never the details


def gw_needs_person(st, name):
    return "%s status %s" % (GW, name) if gw_needs(st, name) else None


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
        raise Refuse("%s: not enough memory (%dG free, needs %dG)" % (who, free, extra), "sekimore-vm halt <project>")


def idle(st):
    return not any(p["vm"] == "running" for p in st["projects"].values())


def start(st, name):
    """Bring a project up. Says only what takes long; the caller prints the result."""
    p = project(st, name)
    update_itself(st)
    if rules_state(st, p) == "blocked":
        raise Refuse("%s: its approved rules need a newer app" % name, update_hint(st, p["approved"]["config"]["schema"]))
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
        raise Refuse("%s: its approved rules need a newer app" % name, update_hint(st, p["approved"]["config"]["schema"]))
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

def doctor(st):
    v, ok = st["app"], st["setup_done"]
    say("ok  virtualization: available to this user, no admin rights",
        "ok  bundled: vfkit, gvproxy (%s)" % v,
        "ok  images: VM base %s, gateway %s" % (v, v) if ok else "!!  images: not fetched",
        "ok  ssh: key and Include line present" if ok else "!!  ssh: no Include line",
        "ok  browser: *.localhost resolves to this computer",
        "ok  disk: %.1fG on this computer, the shared cache included" % total_disk(st))
    return ok


def setup(st):
    progress("sekimore-vm", "fetching the VM base image and the gateway image (423 MB)")
    progress("sekimore-vm", "adding to ~/.ssh/config: Include ~/.config/sekimore-vm/ssh_config")
    st["setup_done"] = True


def cmd_setup(st, args):
    if not st["setup_done"]:
        setup(st)


def cmd_doctor(st, args):
    if not doctor(st):
        raise Refuse("not set up", "sekimore-vm setup")


def cmd_version(st, args):
    say("sekimore-vm %s" % st["app"])


def needs(st, name):
    """[(what is wrong, the command that fixes it)] for one project, the app's own. The gateway's
    part is one line that names the `gw` command, never what it is about."""
    p = st["projects"][name]
    out = []
    if rules_state(st, p) == "blocked":
        out.append(("approved rules need a newer gateway", update_hint(st, p["approved"]["config"]["schema"]) or ""))
    out += [("Dockerfile changed (trusted zone)", "sekimore-vm approve %s" % name)] if env_pending(p) else []
    out += [("sync to the host paused, %d files deleted" % p["paused"]["count"], "sekimore-vm restore %s" % name)] if p["paused"] else []
    if p["vm"] == "running" and p["env"] != hid(p["dockerfile"]):
        out.append(("new Dockerfile built", "sekimore-vm reload %s" % name))
    if p["vm"] != "stopped" and p["restart_pending"]:
        out.append(("settings changed", "sekimore-vm reload %s" % name))
    out += [disk_line(st, name)] if disk_line(st, name) else []
    if p["folder_gone"]:
        out.append(("host folder is gone", "sekimore-vm config %s.folders.work <path>" % name))
    gw = gw_needs_person(st, name)
    out += [("gateway needs you", gw)] if gw else []
    return out


def get_in(st, name):
    """How to reach a project from where it is now: the lines `status <project>` keeps, so that what
    `clone` and `init` print once can be found again."""
    p = st["projects"][name]
    if p["vm"] == "running":
        lines = ["ssh %s.sandbox | ssh %s.trusted | sekimore-vm code %s" % (name, name, name)]
        return lines + ["open: %s" % url for _, _, url in port_rows(name, p)]
    verb = "resume" if p["vm"] == "suspended" else "start"
    return ["%s: ssh %s.sandbox | sekimore-vm up %s" % (verb, name, name)]


def grouped(st, name):
    """needs(), one line per command: [(what, command)]."""
    p = st["projects"][name]
    out = needs(st, name)
    days = st["day"] - p.get("since", st["day"])
    if p["vm"] == "running" and days >= STALE_DAYS:
        out.append(("zone VM running %d days" % days, "sekimore-vm suspend %s" % name))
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
        say("sekimore-vm %s downloaded: used from the next up" % target)
    elif target:
        say("sekimore-vm %s is out: sekimore-vm update" % target)
    if len(args) == 1:
        name = args[0]
        say("%s: %s" % (name, st["projects"][name]["vm"]))
        say(*["  " + line for line in get_in(st, name)])
        say(*["  %s%s" % (what, ": " + cmd if cmd else "") for what, cmd in grouped(st, name)])
        return
    if not st["projects"]:
        say("no projects: sekimore-vm clone <git-url>")
        return
    rows = []
    for name in args or st["projects"]:
        todo = grouped(st, name)
        pointer = ("%s: %s" % todo[0] if todo[0][1] else todo[0][0]) if len(todo) == 1 else \
            "%d things: sekimore-vm status %s" % (len(todo), name) if todo else ""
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
        return what, "sekimore-vm config %s.disk %dG" % (name, more_)
    return what, "sekimore-vm config %s.disk_file %dG, then reload" % (name, limit + 20)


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
                     "Env": "Dockerfile " + hid(p["dockerfile"]) if p["dockerfile"] else "app default",
                     "Memory": "%dG" % setting(st, name, "memory")[0], "Cpus": str(setting(st, name, "cpus")[0]),
                     "Disk": "%dG/%dG" % (disk_used(p), setting(st, name, "disk")[0])})
    return rows


def cmd_ls(st, args):
    """Like `docker ps`: running projects; -a all, -q names only, -v more columns, --format."""
    fmt = flag(args, "--format", True)
    everything, quiet = flag(args, "-a"), flag(args, "-q")
    if args:
        raise Refuse("usage: sekimore-vm ls [-a] [-q] [-v] [--format TEMPLATE]")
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
    """Like `docker inspect`: everything the app has about one project, as JSON."""
    if len(args) != 1:
        raise Refuse("usage: sekimore-vm inspect <project>")
    name = args[0]
    p = project(st, name)
    row = ls_rows(st, True)[list(st["projects"]).index(name)]
    say(json.dumps({
        "Name": name, "From": p["short"], "Status": row["Status"], "AppVersion": p["on"],
        "Ssh": {"sandbox": "%s.sandbox" % name, "trusted": "%s.trusted" % name},
        "Gateway": {"tenants": ["%s.sandbox" % name, "%s.trusted" % name], "status": "%s status %s" % (GW, name)},
        "Environment": {"dockerfile": hid(p["dockerfile"]) if p["dockerfile"] else None,
                        "approvedForTrusted": (p["trusted_env"] or {}).get("id"), "appLayer": APP_LAYER},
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
                     "sekimore-vm clone %s <name>" % src if kind == "git" else None)
    if name in st["projects"]:
        raise Refuse("%s: already a project here" % name, "sekimore-vm clone %s %s-2" % (src, name) if kind == "git" else None)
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
         "folder_gone": False, "on": None, "resume": False, "asked": [], "notified": []}
    st["projects"][name] = p       # and the wire binding: the gateway now has its two tenants
    if kind == "folder":
        st["host"]["projects"].setdefault(name, {})["folders.work"] = src
    if kind != "new":
        # a clone runs in the zone VM, under a rule that opens only the git host until approval
        progress(name, "cloning" if kind == "git" else "copying %s" % src)
    hints = []
    if has_files:
        # what waits, shown inline: the rules as the gateway reports them, the Dockerfile as the app does
        if not approve(st, name, yes=yes):
            hints += ["%s approve %s" % (GW, name)] * bool(rules_state(st, p) != "ok") + \
                     ["sekimore-vm approve %s" % name] * env_pending(p)
    else:
        # no .sekimore/ there and nothing is written into it: the app's own parts are all
        # there is, so there is nothing to show and nothing to ask
        p["approved"] = {"id": hid(rules_of(p["config"])), "config": copy.deepcopy(rules_of(p["config"]))}
        p["trusted_env"] = {"id": hid([]), "lines": []}
    if not yes:
        ask_missing_secrets(st, name, remember=False)
    hints += ["%s secret set %s" % (GW, s) for s in missing_secrets(st, name) if p["approved"]]
    try:
        start(st, name)
        progress(name, "up%s (ssh %s.sandbox)" % ("" if p["approved"] else ", no network", name))
    finally:
        say(*["hint: " + h for h in hints])


def cmd_clone(st, args):
    """Like `git clone <url> [name]`."""
    branch, yes = flag(args, "-b", True) or "main", flag(args, "--yes")
    if not 1 <= len(args) <= 2:
        raise Refuse("usage: sekimore-vm clone <git-url> [name] [-b BRANCH]")
    src = args[0]
    name = args[1] if len(args) == 2 else re.sub(r"\.git$", "", re.split(r"[/:]", src.rstrip("/"))[-1]).lower()
    new_project(st, name, src, "git", branch, yes)


def cmd_init(st, args):
    """Like `git init`: a new empty project, or one from a folder on the host."""
    yes = flag(args, "--yes")
    if not 1 <= len(args) <= 2:
        raise Refuse("usage: sekimore-vm init <name> | init <folder> [name]")
    src = args[0]
    if src[0] in "/~.":
        new_project(st, args[1] if len(args) == 2 else os.path.basename(src.rstrip("/")).lower(), src, "folder", "", yes)
    else:
        new_project(st, src, src, "new", "", yes)


def cmd_restore(st, args):
    """Like `git restore`: put back what a mass delete or rewrite removed. Prints the result only."""
    if len(args) != 1:
        raise Refuse("usage: sekimore-vm restore <project>")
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
        raise Refuse("usage: sekimore-vm sync <project>")
    p = project(st, args[0])
    if not p["paused"]:
        say("nothing paused")
        return
    if ask("delete %s (%d files) in the host folder too? [y/N] " % (p["paused"]["where"], p["paused"]["count"])).lower() not in ("y", "yes"):
        say("hint: sekimore-vm restore %s" % args[0])
        return
    p["paused"] = None


def cmd_approve(st, args):
    """The environment approval: the trusted zone's Dockerfile. The rules are approved in the gateway."""
    if "--restore" in args:
        raise Refuse("unknown option '--restore'", "sekimore-vm restore <project>")
    yes = flag(args, "--yes")
    if len(args) != 1:
        raise Refuse("usage: sekimore-vm approve <project>")
    if approve(st, args[0], yes=yes, rules=False) is None:
        say("nothing to approve")


def cmd_up(st, args):
    if not args:
        raise Refuse("usage: sekimore-vm up <project> ...")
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
        raise Refuse("usage: sekimore-vm halt <project> ... | --all")
    say(*[n for n in names if stop(st, n)])
    after_stop(st)


def cmd_suspend(st, args):
    """Like `vagrant suspend`: the zone VM is saved to disk and its memory returned. Nothing keeps
    running, so ssh sessions end; `up`, `ssh`, `code`, `open` and `exec` resume it. Nothing is suspended for you."""
    if not args:
        raise Refuse("usage: sekimore-vm suspend <project> ...")
    names = [n for n in args if project(st, n)["vm"] == "running"]
    for n in names:
        st["projects"][n]["vm"] = "suspended"
    say(*names)
    more(*["%s: ssh sessions ended" % n for n in names])
    after_stop(st)


def cmd_reload(st, args):
    if len(args) != 1:
        raise Refuse("usage: sekimore-vm reload <project>")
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
        raise Refuse("usage: sekimore-vm ssh <project> [--zone sandbox|trusted]")
    mock_ssh(st, [args[0] + (".trusted" if trusted else ".sandbox")])


def cmd_rename(st, args):
    if len(args) != 2:
        raise Refuse("usage: sekimore-vm rename <project> <new-name>")
    old, new = args
    p = project(st, old)
    if not NAME_RE.match(new) or new in RESERVED or new in st["projects"]:
        raise Refuse("%s: not usable as a project name, or taken" % new)
    if p["vm"] != "stopped":
        raise Refuse("%s: is %s" % (old, p["vm"]), "sekimore-vm halt %s" % old)
    st["projects"] = {(new if k == old else k): v for k, v in st["projects"].items()}
    if old in st["host"]["projects"]:
        st["host"]["projects"][new] = st["host"]["projects"].pop(old)
    gw_rename(st, old, new)     # the wire binding's new name; the gateway moves what is its own


def cmd_destroy(st, args):
    """Like `vagrant destroy`, but the answer is the project's name, not y."""
    yes = flag(args, "--yes")
    if len(args) != 1:
        raise Refuse("usage: sekimore-vm destroy <project>")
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


def gw_secret(st, args):
    """The gateway's secret store. Like `docker secret`: ls, rm; `set` asks for the value, which no
    command ever prints. On a desktop the values live in the OS keychain."""
    proj = flag(args, "--project", True)
    if proj:
        project(st, proj)
    if args == ["ls"]:
        names = sorted({s for n in st["projects"] for s in running_config(st["projects"][n]).get("secrets", {})} |
                       {k.split("/")[-1] for k in st["secrets"]})
        rows = []
        for s in names:
            users = users_of(st, s)
            own = [n for n in users if "%s/%s" % (n, s) in st["secrets"]]
            have = "yes" if s in st["secrets"] or (users and len(own) == len(users)) else "no"
            rows.append((s, have, (", ".join(users) or "-") + ("; own value: " + ", ".join(own) if own else "")))
        table(("NAME", "SET", "USED BY"), rows)
        return
    if len(args) != 2 or args[0] not in ("set", "rm"):
        raise Refuse("usage: %s secret ls | secret set <name> [--project P] | secret rm <name> [--project P]" % GW)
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
    for p in st["projects"].values():
        p["notified"] = [s for s in p["notified"] if s != args[1]]


def host_keys(st):
    """Every host setting as key -> shown value."""
    host = st["host"]
    keys = {"limits.memory": "%dG" % host["limits"]["memory"], "defaults.memory": "%dG" % host["defaults"]["memory"],
            "defaults.disk": "%dG" % host["defaults"]["disk"], "defaults.disk_file": "%dG" % host["defaults"]["disk_file"],
            "defaults.cpus": str(host["defaults"]["cpus"]), "ceiling.deny_domains": ",".join(host["ceiling"]["deny_domains"]),
            "updates.auto": "on" if host["updates"]["auto"] else "off", "names.port": str(LISTEN)}
    for n, own in host["plugins"].items():
        keys.update({"plugins.%s.%s" % (n, k): v for k, v in own.items()})
    for n, own in host["projects"].items():
        keys.update({"%s.%s" % (n, k): "%dG" % v if k in SIZES else ",".join(v) if isinstance(v, list) else str(v)
                     for k, v in own.items()})
    return keys


def origins(st, name):
    """[(origin, key=value)] for everything in effect in one project, the way `git config --show-origin` lists."""
    p = project(st, name)
    cfg = running_config(p)
    app = "app:%s" % st["app"]
    proj = "project:%s@%s" % (RULES_FILE, p["approved"]["id"] if p["approved"] else "not-approved")
    host = "host:%s" % HOST_CONFIG
    deny = st["host"]["ceiling"]["deny_domains"]
    rows = [(app, "allow=%s" % d) for d in APPS[st["app"]]["rules"]]
    if rules_state(st, p) != "blocked":
        rows += [(proj, "image=%s" % i) for i in cfg.get("base_images", [])]
        rows += [(proj, "allow=%s%s" % (d, " (cut by the ceiling)" if d in deny else "")) for d in cfg.get("allow_domains", [])]
        rows += [(proj, "allow=%s (URL prefix)" % u) for u in cfg.get("allow_urls", [])]
        trusted = trusted_rules(st, name, cfg)
        if all(mark == "sandbox (base)" for mark, _, _ in trusted):
            rows.append(("sandbox (base)", "trusted=the sandbox's rules"))
        rows += [(mark, "trusted.allow=%s%s" % (d, "" if on else " (removed)") + (" (cut by the ceiling)" if on and d in deny else ""))
                 for mark, d, on in trusted if rows[-1][1] != "trusted=the sandbox's rules"]
        rows += [(proj, "secret.%s.to=%s (%s)" % (s, d["to"], d["wire"])) for s, d in sorted(cfg.get("secrets", {}).items())]
        rows += [(proj, "plugin.%s=%s: %s" % (n, r["wire"], r["allow"])) for n, r in sorted(cfg.get("plugins", {}).items())]
        for n in sorted(cfg.get("plugins", {})):
            rows += [("%s [plugins.%s]" % (host, n), "plugin.%s.%s=%s" % (n, k, st["host"]["plugins"].get(n, {}).get(k, "")))
                     for k in PLUGINS[n]["values"]]
    rows += [("ceiling:%s" % HOST_CONFIG, "deny=%s" % d) for d in deny]
    for s in sorted(cfg.get("secrets", {})):
        key = secret_key(st, name, s)
        rows.append(("keychain" if key else "missing", "secret.%s=%s" % (s, "(set, %s)" % ("own" if "/" in key else "shared") if key else "")))
    rows += [("project:%s" % RULES_FILE, "port.%s=%d" % kv) for kv in sorted(p["config"].get("ports", {}).items())]
    rows.append(("project:%s" % ENV_FILE, "environment=%s" % hid(p["dockerfile"])) if p["dockerfile"] else (app, "environment=default"))
    rows.append((app, "environment.layer=%s" % APP_LAYER))
    for key in ("memory", "cpus", "disk", "disk_file"):
        v, _ = setting(st, name, key)
        section = "[projects.%s]" % name if key in st["host"]["projects"].get(name, {}) else "[defaults]"
        rows.append(("%s %s" % (host, section), "%s=%s" % (key, "%dG" % v if key in SIZES else v)))
    folder = st["host"]["projects"].get(name, {}).get("folders.work")
    rows += [("%s [projects.%s]" % (host, name), "folders.work=%s" % folder)] if folder else []
    return rows


def cmd_config(st, args):
    """Like `git config`: `config <key>` reads, `config <key> <value>` writes the host config,
    `config --show-origin <project> [key]` says where each value in effect comes from."""
    if flag(args, "--show-origin"):
        if not 1 <= len(args) <= 2:
            raise Refuse("usage: sekimore-vm config --show-origin <project> [key]")
        rows = [r for r in origins(st, args[0]) if len(args) == 1 or r[1].startswith(args[1])]
        if not rows:
            raise Refuse("%s: no such key" % args[1], "sekimore-vm config --show-origin %s" % args[0])
        table(None, rows)
        return
    if flag(args, "--list"):
        say(*["%s=%s" % kv for kv in sorted(host_keys(st).items())])
        return
    if not 1 <= len(args) <= 2 or "." not in args[0]:
        raise Refuse("usage: sekimore-vm config <key> [value] | --list | --show-origin <project> [key]")
    scope, key = args[0].split(".", 1)
    host = st["host"]
    if scope == "plugins":      # this person's own values for a gateway plugin: never in the repo
        plugin, _, value_name = key.rpartition(".")
        if plugin not in PLUGINS or value_name not in PLUGINS[plugin]["values"]:
            raise Refuse("%s: no such setting" % args[0], "sekimore-vm config --list")
        if len(args) == 1:
            if value_name not in host["plugins"].get(plugin, {}):
                raise Refuse("%s: not set" % args[0])
            say(host["plugins"][plugin][value_name])
        else:
            host["plugins"].setdefault(plugin, {})[value_name] = args[1]
        return
    known = scope in st["projects"] and key in ("memory", "cpus", "disk", "disk_file", "folders.work", "trusted.add", "trusted.remove") or args[0] in host_keys(st)
    if not known:
        raise Refuse("%s: no such setting" % args[0], "sekimore-vm config --list")
    if len(args) == 1:
        if args[0] not in host_keys(st):
            raise Refuse("%s: not set" % args[0], "sekimore-vm config --show-origin %s" % scope)
        say(host_keys(st)[args[0]])
        return
    value = args[1]
    if scope in st["projects"]:
        own, p = host["projects"].setdefault(scope, {}), st["projects"][scope]
        if key == "folders.work":
            own["folders.work"], p["folder_gone"] = value, False
        elif key.startswith("trusted."):
            # this person's own extras for the trusted zone: no approval (it is their file), still under the ceiling
            own[key] = [d for d in value.split(",") if d]
            if not own[key]:
                del own[key]
        else:
            size = gb(value) if key in SIZES else whole(value)
            if key == "disk" and size < disk_used(p):
                raise Refuse("%s.disk: %dG is already used" % (scope, disk_used(p)))
            if key == "disk" and size > setting(st, scope, "disk_file")[0]:
                raise Refuse("%s.disk: more than the disk file (%dG)" % (scope, setting(st, scope, "disk_file")[0]),
                             "sekimore-vm config %s.disk_file %dG" % (scope, size))
            if key == "disk_file" and size < setting(st, scope, "disk")[0]:
                raise Refuse("%s.disk_file: less than the quota (%dG)" % (scope, setting(st, scope, "disk")[0]))
            if key == "disk_file" and p["vm"] == "suspended":
                raise Refuse("%s.disk_file: %s is suspended" % (scope, scope), "sekimore-vm halt %s" % scope)
            own[key] = size
            if key != "disk" and p["vm"] != "stopped":       # the quota applies at once; the rest at the next start
                p["restart_pending"] = True
                say("hint: sekimore-vm reload %s" % scope)
    elif args[0] == "ceiling.deny_domains":
        host["ceiling"]["deny_domains"] = [d for d in value.split(",") if d]
    elif args[0] == "updates.auto":
        if value not in ("on", "off"):
            raise Refuse("updates.auto: on or off")
        host["updates"]["auto"] = value == "on"
        if value == "on" and idle(st):
            update_itself(st)
    elif args[0] == "names.port":
        raise Refuse("names.port: edit [names] in %s" % HOST_CONFIG)
    else:
        host[scope][key] = gb(value) if key in SIZES else whole(value)


def port_rows(name, p):
    rows, named = [], {v: k for k, v in p["config"].get("ports", {}).items()}
    for up, vm, zone in ((p["compose_up"], "sandbox", name), (p["compose_up_trusted"], "trusted", name + ".trusted")):
        for service, port in p["compose"].items() if up else []:
            if port is not None:
                rows.append((named.get(port) or service, vm, "http://%s.%s.localhost:%d/" % (named.get(port) or service, zone, LISTEN)))
    return rows


def cmd_port(st, args):
    """Like `docker port`: what listens in a project, as URLs."""
    if len(args) != 1:
        raise Refuse("usage: sekimore-vm port <project>")
    table(("NAME", "ZONE", "URL"), port_rows(args[0], project(st, args[0])))


def cmd_open(st, args):
    trusted = zone_flag(args)
    if not 1 <= len(args) <= 2:
        raise Refuse("usage: sekimore-vm open <project> [name] [--zone sandbox|trusted]")
    live = [r for r in port_rows(args[0], project(st, args[0])) if r[1] == ("trusted" if trusted else "sandbox")]
    if live and st["projects"][args[0]]["vm"] == "suspended":
        resume(st, args[0])
    if len(args) == 2:
        live = [r for r in live if r[0] == args[1]]
    if len(live) != 1:
        raise Refuse("%s: %s" % (args[0], "nothing listens" if not live else "more than one: name it"), "sekimore-vm port %s" % args[0])
    say(live[0][2])


def cmd_code(st, args):
    trusted = zone_flag(args)
    if len(args) != 1:
        raise Refuse("usage: sekimore-vm code <project> [--zone sandbox|trusted]")
    ensure_up(st, args[0])
    more("code --remote ssh-remote+%s.%s /work" % (args[0], "trusted" if trusted else "sandbox"))


def cmd_logs(st, args):
    """Like `docker logs`: the container's build and start, for when something went wrong."""
    if len(args) != 1:
        raise Refuse("usage: sekimore-vm logs <project>")
    p = project(st, args[0])
    if p["env"] is None:
        return
    say(*["build: " + line for line in p["dockerfile"] or ["(the app's default environment)"]])
    say("build: + the app's layer (%s)" % APP_LAYER, "start: sshd, dockerd, guest agent ok")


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
        raise Refuse("usage: sekimore-vm exec [-i] [-t] [--raw] <project> -- <command ...>")
    opts, cmd = args[:args.index("--")], args[args.index("--") + 1:]
    raw = flag(opts, "--raw")
    tty = any(o in ("-t", "-it", "-ti") for o in opts)
    names = [o for o in opts if not o.startswith("-")]
    if len(names) != 1 or not cmd:
        raise Refuse("usage: sekimore-vm exec [-i] [-t] [--raw] <project> -- <command ...>")
    name = names[0]
    if here == "the host":
        ensure_up(st, name)
    if project(st, name)["vm"] != "running":
        raise Refuse("%s: is not running" % name, "sekimore-vm up %s" % name if here == "the host" else None)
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
            say(*["hint: sekimore-vm update --to %s" % max(older, key=ver)] if older else [])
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
        raise Refuse("%s: no such project" % args[0], "sekimore-vm ls -a")
    p = st["projects"][name]
    if trusted and not p["trusted_env"]:
        raise Refuse("%s: the trusted zone's Dockerfile is not approved" % name, "sekimore-vm approve %s" % name)
    if p["vm"] != "suspended":
        ask_missing_secrets(st, name)
    ensure_up(st, name)
    if trusted:
        p["trusted"] = "running"        # a container in the same zone VM: no memory of its own
    say("%s.%s:/work$" % (name, vm))


def gateway_answer(st, name, p, trusted, url, quiet=False):
    """What a request from one of the project's two zones gets from the gateway."""
    host = re.sub(r"^https?://", "", url).split("/")[0]
    cfg = p["approved"]["config"] if p["approved"] else {}
    no = "curl: (56) CONNECT tunnel failed, response 403\nsekimore-gw: "
    if host in APPS[st["app"]]["rules"]:
        say("HTTP/2 200")
        return
    if host in st["host"]["ceiling"]["deny_domains"]:
        raise Plain(no + "%s is blocked by this computer's ceiling" % host)
    rules = trusted_rules(st, name, cfg)
    for_trusted = matches(host, [d for _, d, on in rules if on])
    if trusted and not for_trusted and matches(host, [d for _, d, on in rules if not on]):
        raise Plain(no + "%s is removed from the rules of %s's trusted zone" % (host, name))
    if not trusted and for_trusted and not matches(host, cfg.get("allow_domains", [])):
        raise Plain(no + "%s is allowed from %s's trusted zone only" % (host, name))
    if not (for_trusted if trusted else matches(host, cfg.get("allow_domains", []))):
        raise Plain(no + "%s is not in %s's approved rules" % (host, name))
    used = [s for s, d in sorted(cfg.get("secrets", {}).items())
            if d["to"] == host and d["wire"] in ("trusted" if trusted else "sandbox", "both")]
    for s in used:
        if not secret_key(st, name, s):
            # the request fails where the AI agent sees it; the person is told once, on the host
            note = ""
            if s not in p["notified"]:
                p["notified"].append(s)
                note = "\n(mock) host notification: %s needs the secret %s. sekimore-vm secret set %s" % (name, s, s)
            raise Plain(no + "secret %s not set on the host" % s + note)
    if quiet:
        return
    say("HTTP/2 200")
    for s in used:
        say("(mock) the gateway added the secret %s on the way out" % s)


def deploy(st, name, p, trusted):
    """`./deploy.sh` needs cloud credentials. sekimore-vm holds none and knows no cloud: a plugin of the
    gateway answers, for the trusted wire only, after the person says yes on the host. Which plugin
    is in the approved config.yml; the role and keys are this person's, in the host config."""
    plugins = {n: r for n, r in running_config(p).get("plugins", {}).items() if r["wire"] == "trusted"} if p["approved"] else {}
    if not trusted or not plugins:
        raise Plain("deploy.sh: no credentials")
    plugin = sorted(plugins)[0]
    own = st["host"]["plugins"].get(plugin, {})
    for key in PLUGINS[plugin]["values"]:
        if key not in own:
            raise Plain("deploy.sh: no credentials\nsekimore-gw: %s: %s is not set on this computer (sekimore-vm config plugins.%s.%s <value>)"
                        % (plugin, key, plugin, key))
    if not p.get("granted"):
        if ask("(mock) host prompt: %s.trusted asks the gateway plugin %s for credentials (role %s): allow? [y/N] " % (name, plugin, own["role"])).lower() not in ("y", "yes"):
            raise Plain("deploy.sh: no credentials\nsekimore-gw: %s: not allowed on the host" % plugin)
        p["granted"] = True     # short-lived, held by the process that asked; nothing is written in the zone VM
    try:
        gateway_answer(st, name, p, trusted, "https://api.cloud.example.com/", quiet=True)
    except Plain as e:
        raise Plain(str(e).split("\n")[-1])
    say("deploy.sh: deployed")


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
        raise Refuse("(mock) %s is not running there" % name, "sekimore-vm mock ssh %s.%s" % (name, "trusted" if trusted else "sandbox"))
    if args[1] == "sekimore-vm":
        # the sandbox zone has no such client, and no path to the trusted zone or the host
        if not trusted:
            raise Plain("bash: sekimore-vm: command not found")
        if args[2:3] != ["exec"]:
            raise Refuse("in the trusted zone only `sekimore-vm exec` is available")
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
    elif args[1:3] == ["git", "commit"]:
        say("[release 4b1e7c2] %s" % args[-1])
        if trusted:
            say("sekimore: skipped .git/hooks/pre-commit (hooks are off in the trusted zone)")
    else:
        raise Refuse("(mock) played here: docker compose up -d, docker compose down, curl <url>, git commit -m <text>, ./deploy.sh, sekimore-vm exec")


def mock_edit(st, args):
    if len(args) < 3:
        raise Refuse("usage: mock edit <project> --allow D | --trusted-add D | --trusted-remove D | --allow-url U | --schema N | --port NAME=N | --secret-to NAME=HOST | --plugin NAME | --dockerfile LINE")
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
        cfg["secrets"].setdefault(n, {"header": "Authorization", "wire": "sandbox"})["to"] = host
        if host not in cfg["allow_domains"]:
            cfg["allow_domains"].append(host)
        done = "%s: secrets: %s: to: %s" % (RULES_FILE, n, host)
    elif what == "--plugin":
        if value not in PLUGINS:
            raise Refuse("(mock) no plugin %s: %s" % (value, ", ".join(PLUGINS)))
        cfg.setdefault("plugins", {})[value] = {"wire": "trusted", "allow": "s3:PutObject on shop-site/*"}
        done = "%s: + plugins: %s" % (RULES_FILE, value)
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
            say("  %s:" % n, "    to: %s" % s["to"], "    header: %s" % s["header"], "    wire: %s" % s["wire"])
    if cfg.get("plugins"):
        say("plugins:")
        for n, r in sorted(cfg["plugins"].items()):
            say("  %s:" % n, "    wire: %s" % r["wire"], "    allow: %s" % r["allow"])
    if cfg.get("ports"):
        say("ports:", *["  %s: %d" % kv for kv in sorted(cfg["ports"].items())])
    say("# %s" % ENV_FILE, *(p["dockerfile"] or ["# (none: the app's default environment)"]))
    say("# compose.yaml (services: published port)", *["#   %s: %s" % (s, port or "-") for s, port in p["compose"].items()])


def mock_release(st, args):
    if len(args) != 1 or args[0] not in APPS:
        raise Refuse("mock release: the mock knows versions %s" % ", ".join(APPS))
    if args[0] not in st["released"]:
        st["released"].append(args[0])
    say("(mock) sekimore-vm %s is published" % args[0])
    if idle(st):
        update_itself(st)


def mock_folder_gone(st, args):
    if len(args) != 1 or "folders.work" not in st["host"]["projects"].get(args[0], {}):
        raise Refuse("mock folder-gone: first sync a folder", "sekimore-vm config <project>.folders.work <path>")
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


def mock_break(st, args):
    if len(args) != 1 or args[0] not in APPS:
        raise Refuse("mock break: the mock knows versions %s" % ", ".join(APPS))
    st["broken"].append(args[0])
    say("(mock) the gateway of %s will fail to start" % args[0])


MOCK = {"wait": mock_wait, "ssh": mock_ssh, "in": mock_in, "edit": mock_edit, "show": mock_show, "release": mock_release,
        "folder-gone": mock_folder_gone, "ai-work": mock_ai_work, "mass-delete": mock_mass_delete,
        "break": mock_break, "fill": mock_fill}


def cmd_mock(st, args):
    if not args or args[0] not in MOCK:
        raise Refuse("mock: one of %s" % ", ".join(MOCK))
    MOCK[args[0]](st, args[1:])


COMMANDS = {"setup": cmd_setup, "doctor": cmd_doctor, "version": cmd_version,
            "clone": cmd_clone, "init": cmd_init, "ls": cmd_ls, "status": cmd_status, "inspect": cmd_inspect,
            "approve": cmd_approve, "restore": cmd_restore, "up": cmd_up, "suspend": cmd_suspend, "halt": cmd_halt, "reload": cmd_reload,
            "ssh": cmd_ssh, "exec": cmd_exec, "code": cmd_code, "port": cmd_port, "open": cmd_open, "logs": cmd_logs,
            "secret": cmd_secret, "config": cmd_config, "rename": cmd_rename, "destroy": cmd_destroy,
            "update": cmd_update, "mock": cmd_mock}

# `git help` style: grouped, one command per line, usage left, a few words right.
# The third field marks the common commands that plain `help` shows.
HELP_SECTIONS = [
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
        ("approve <project>", "see and approve what it asks for", True),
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
    ("secrets and settings", [
        ("secret ls | set <name> | rm <name>", "secrets (--project P for its own)", False),
        ("config <key> [value] | --list", "read or write the host config", False),
        ("config --show-origin <project> [key]", "where each value comes from", False),
    ]),
    ("the app", [
        ("setup", "fetch the images, add the ssh line", False),
        ("doctor", "check this computer", False),
        ("version", "the app's version", False),
        ("update [--to VERSION | --rollback]", "update now, or go back", False),
    ]),
]


def help_text(everything):
    rows = [(head, [(u, d) for u, d, common in cmds if everything or common]) for head, cmds in HELP_SECTIONS]
    width = max(len(u) for _, cmds in rows for u, _ in cmds)
    lines = ["usage: sekimore-vm <command> [-v]"]
    for head, cmds in rows:
        if cmds:
            lines += ["", head] + ["   %s   %s" % (u.ljust(width), d) for u, d in cmds]
    lines += ["", "mock only: demo, reset, mock ... (see the top of this file)" if everything
              else "'sekimore-vm help --all' lists every command."]
    return "\n".join(lines)


def run(args):
    """One command against the state in home(). Returns the exit code."""
    global VERBOSE
    VERBOSE = "-v" in args
    args = [a for a in args if a != "-v"]
    if not args or args[0] in ("help", "-h", "--help"):
        say(help_text("--all" in args))
        return 0
    if args[0] == "reset":
        shutil.rmtree(home(), ignore_errors=True)
        return 0
    if args[0] == "demo":
        return demo()
    if args[0] not in COMMANDS:
        say("sekimore-vm: '%s' is not a sekimore-vm command. See 'sekimore-vm help'." % args[0])
        return 2
    st = load()
    code = 0
    try:
        COMMANDS[args[0]](st, list(args[1:]))
    except Refuse as e:
        e.show()
        code = 1
    save(st)
    return code


# ---- the journeys ------------------------------------------------------------------------
# Each step is (what the person types, what they answer). README.md shows the same steps with
# their output; test_mock.py checks that the two agree.

GIT = "git@git.example.com:team/"
JOURNEYS = [
    ("1. Install", [
        ("$ sekimore-vm setup", ""),
        ("$ sekimore-vm help", ""),
    ]),
    ("2. New project: a teammate's repo, a repo without our files, an empty one", [
        ("$ sekimore-vm clone %sshop.git" % GIT, "y|value-1"),
        ("$ sekimore-vm clone %stool.git" % GIT, ""),
        ("$ sekimore-vm init notes", ""),
    ]),
    ("3. Get in: ssh and VS Code", [
        ("$ ssh shop.sandbox", ""),
        ("$ sekimore-vm code shop", ""),
        ("$ sekimore-vm halt shop", ""),
        ("$ ssh shop.sandbox", ""),
        ("$ sekimore-vm status shop", ""),
    ]),
    ("4. Several projects at once", [
        ("$ sekimore-vm clone %sblog.git" % GIT, "y|"),
        ("$ sekimore-vm halt tool notes", ""),
        ("$ sekimore-vm up blog", ""),
        ("$ sekimore-vm status", ""),
        ("$ sekimore-vm clone %sshop.git" % GIT, ""),
        ("$ sekimore-vm clone %sshop.git shop-fix -b fix" % GIT, "y"),
        ("$ sekimore-vm ls", ""),
        ("$ sekimore-vm ls -a -v", ""),
    ]),
    ("5. Change a rule", [
        ("$ sekimore-vm mock edit shop --allow api.example.com", ""),
        ("$ sekimore-vm status", ""),
        ("$ sekimore-vm approve shop", "y"),
        ("$ sekimore-vm config --show-origin shop", ""),
        ("$ sekimore-vm config ceiling.deny_domains gist.github.com", ""),
        ("$ sekimore-vm mock edit blog --allow gist.github.com", ""),
        ("$ sekimore-vm approve blog", "y"),
    ]),
    ("6. The environment: Dockerfile and compose", [
        ("$ sekimore-vm mock edit shop --dockerfile RUN apt-get install -y ripgrep", ""),
        ("$ sekimore-vm status", ""),
        ("$ sekimore-vm reload shop", ""),
        ("$ sekimore-vm approve shop", "y"),
        ("shop.sandbox:/work$ docker compose up -d", ""),
        ("$ sekimore-vm port shop", ""),
        ("$ sekimore-vm open shop web", ""),
    ]),
    ("7. Two zones per project: the AI agent prepares, you finish", [
        ("$ sekimore-vm mock ai-work blog", ""),
        ("blog.sandbox:/work$ curl -sI https://deploy.example.com/", ""),
        ("$ ssh blog.trusted", ""),
        ("blog.trusted:/work$ git commit -m release", ""),
        ("blog.trusted:/work$ curl -sI https://deploy.example.com/", ""),
        ("$ sekimore-vm secret set deploy_token", "value-2"),
        ("blog.trusted:/work$ curl -sI https://deploy.example.com/", ""),
        ("blog.trusted:/work$ docker compose up -d", ""),
        ("$ sekimore-vm port blog", ""),
        ("$ sekimore-vm mock mass-delete blog", ""),
        ("$ sekimore-vm approve blog", "n"),
        ("$ sekimore-vm restore blog", ""),
    ]),
    ("8. Secrets: see, rotate, separate", [
        ("$ sekimore-vm secret ls", ""),
        ("$ sekimore-vm secret set npm_token", "value-3"),
        ("$ sekimore-vm secret set npm_token --project blog", "value-4"),
        ("$ sekimore-vm config --show-origin blog secret", ""),
    ]),
    ("9. A project config written for a newer app", [
        ("$ sekimore-vm mock edit shop-fix --allow-url https://api.example.com/v1/", ""),
        ("$ sekimore-vm mock edit shop-fix --schema 2", ""),
        ("$ sekimore-vm mock release 0.5.0", ""),
        ("$ sekimore-vm status", ""),
        ("$ sekimore-vm approve shop-fix", ""),
    ]),
    ("10. The app updates itself", [
        ("$ sekimore-vm reload shop-fix", ""),
        ("$ sekimore-vm ls", ""),
        ("$ sekimore-vm approve shop-fix", "y"),
        ("$ sekimore-vm update", "y"),
    ]),
    ("11. Teammates on older and newer apps, same repo", [
        ("$ sekimore-vm mock edit shop --allow-url https://api.example.com/v2/", ""),
        ("$ sekimore-vm approve shop", "y"),
    ]),
    ("12. Destroy a project, halt everything, rename", [
        ("$ sekimore-vm destroy blog", "blog"),
        ("$ sekimore-vm secret ls", ""),
        ("$ sekimore-vm halt --all", ""),
        ("$ sekimore-vm rename shop-fix shop2", ""),
    ]),
    ("13. An update that breaks, and going back", [
        ("$ sekimore-vm up shop", ""),
        ("$ sekimore-vm mock release 0.5.1", ""),
        ("$ sekimore-vm mock break 0.5.1", ""),
        ("$ sekimore-vm update", "y"),
        ("$ sekimore-vm update --rollback", ""),
        ("$ sekimore-vm update --to 0.4.0", "y"),
        ("$ sekimore-vm up shop", ""),
        ("$ sekimore-vm update", ""),
        ("$ sekimore-vm ls -a", ""),
    ]),
    ("14. Run something in the sandbox", [
        ("$ sekimore-vm exec shop -- npm test", ""),
        ("$ ssh shop.trusted", ""),
        ("shop.trusted:/work$ sekimore-vm exec shop -- npm test", ""),
        ("shop.trusted:/work$ sekimore-vm exec shop -- cat release-notes.txt", ""),
        ("shop.trusted:/work$ sekimore-vm exec -it shop -- bash", ""),
    ]),
    ("15. Deploy from the trusted zone: its rules, and credentials that stay outside", [
        ("$ sekimore-vm config shop.trusted.add status.example.com", ""),
        ("$ sekimore-vm config --show-origin shop trusted", ""),
        ("$ sekimore-vm mock edit shop --plugin aws-sts", ""),
        ("$ sekimore-vm approve shop", "y"),
        ("shop.trusted:/work$ ./deploy.sh", ""),
        ("$ sekimore-vm config plugins.aws-sts.role arn:aws:iam::111122223333:role/shop-deploy", ""),
        ("$ sekimore-vm config plugins.aws-sts.access_key_id AKIAEXAMPLE", ""),
        ("$ sekimore-vm config --show-origin shop plugin", ""),
        ("shop.sandbox:/work$ ./deploy.sh", ""),
        ("shop.trusted:/work$ ./deploy.sh", "y"),
    ]),
    ("16. The AI agent points a known secret at a new host", [
        ("$ sekimore-vm mock edit shop --secret-to npm_token=api.example.net", ""),
        ("$ sekimore-vm approve shop", "y|n"),
        ("$ sekimore-vm approve shop", "y|y"),
    ]),
    ("17. A zone VM left running for days, suspend", [
        ("$ sekimore-vm status", ""),
        ("$ sekimore-vm mock wait 9", ""),
        ("$ sekimore-vm status", ""),
        ("$ sekimore-vm suspend shop", ""),
        ("$ sekimore-vm ls", ""),
        ("shop.trusted:/work$ git commit -m release", ""),
        ("$ ssh shop.sandbox", ""),
        ("$ sekimore-vm halt shop", ""),
        ("$ sekimore-vm status", ""),
    ]),
]


def to_args(typed):
    """What the person types in the doc -> the arguments this mock takes."""
    m = re.match(r"^([a-z0-9-]+)\.(sandbox|trusted):/work\$ (.*)$", typed)
    if m:
        return ["mock", "in", m.group(1) + (".trusted" if m.group(2) == "trusted" else "")] + m.group(3).split()
    words = typed[2:].split()
    if words[0] == "ssh":
        return ["mock"] + words
    if words[0] != "sekimore-vm":
        raise ValueError(typed)
    return words[1:]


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
