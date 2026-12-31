/* sekimore-login.so, loaded into sshd of the app layer: who logs in. sshd looks a user up by name in the
 * container's own files; the user of somebody's image can have no entry there, no shell, or a locked
 * password, and there is none for sshd itself. SEKIVM_LOGIN is <name>:<uid>:<gid>:<home>:<shell>, as the
 * script that starts sshd found it (crates/cli/src/ssh/sshd.sh). Nobody else can log in. */
#include <grp.h>
#include <pwd.h>
#include <shadow.h>
#include <stdlib.h>
#include <string.h>

static struct passwd *login(void) {
  static char buf[4096];
  static struct passwd p;
  const char *s = getenv("SEKIVM_LOGIN");
  char *f[5], *rest = buf;
  if (p.pw_name) return &p;
  if (!s || strlen(s) >= sizeof buf) return NULL;
  strcpy(buf, s);
  for (int i = 0; i < 5; i++)
    if (!(f[i] = strsep(&rest, ":"))) return NULL;
  p = (struct passwd){.pw_name = f[0], .pw_passwd = "*", .pw_uid = strtoul(f[1], NULL, 10),
                      .pw_gid = strtoul(f[2], NULL, 10), .pw_gecos = "", .pw_dir = f[3], .pw_shell = f[4]};
  return &p;
}

/* what sshd as root gives its rights up to; and root, for ssh-keygen */
static struct passwd nobody = {"sshd", "*", 65534, 65534, "", "/run/sshd", "/bin/false"};
static struct passwd root = {"root", "*", 0, 0, "", "/root", "/bin/sh"};

/* "dev" is what our client configuration says, whoever it is */
struct passwd *getpwnam(const char *n) {
  struct passwd *p = login();
  if (p && (!strcmp(n, "dev") || !strcmp(n, p->pw_name))) return p;
  return strcmp(n, "sshd") ? NULL : &nobody;
}

struct passwd *getpwuid(uid_t u) {
  struct passwd *p = login();
  if (p && u == p->pw_uid) return p;
  return u ? NULL : &root;
}

struct spwd *getspnam(const char *n) { (void)n; return NULL; }

/* asked for "tty" alone: without it a terminal belongs to the user's own group, which needs no rights */
struct group *getgrnam(const char *n) { (void)n; return NULL; }
