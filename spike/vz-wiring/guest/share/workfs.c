/*
 * workfs: a FUSE view of a directory that shows only regular files and directories.
 *
 *   workfs SRC MOUNTPOINT [-o allow_other,noforget,...]
 *
 * The app VM exports this view (not SRC itself) to the host over NFS, so the host never sees a
 * symlink, a device node, a FIFO or a socket, nor a setuid/setgid bit:
 *   - lookup / getattr / readdir: anything else is "no such file"; mode bits 07000 are cleared
 *   - symlink, link, readlink, and mknod of anything but a regular file: refused
 *   - create never opens what is already there unless it is a regular file (a hidden FIFO or
 *     device node under the same name is refused, not opened)
 *   - chmod: 07000 dropped; chown: ignored (the daemon's uid owns everything it creates)
 *   - every path is resolved with openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS), so the daemon
 *     itself never follows a link either, not even in a parent directory
 *
 * This holds only while the VM's root does not replace the daemon or the NFS server: see
 * README.md. Linux 5.6+ (openat2), libfuse 3.
 */
#define FUSE_USE_VERSION 31
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <fuse.h>
#include <limits.h>
#include <linux/openat2.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/syscall.h>
#include <unistd.h>

static int root_fd = -1;

#define SPECIAL_BITS (S_ISUID | S_ISGID | S_ISVTX)

static int shown(mode_t m) { return S_ISREG(m) || S_ISDIR(m); }

/* "/a/b" -> "a/b", "/" -> "." */
static const char *rel(const char *path)
{
	while (*path == '/')
		path++;
	return *path ? path : ".";
}

/* at <path> <flags>: an fd for path below the root, never through a symlink (-errno on error) */
static int at(const char *path, int flags)
{
	struct open_how how = {
		.flags = (unsigned long long)(flags | O_NOFOLLOW | O_CLOEXEC),
		.resolve = RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS,
	};
	int fd = (int)syscall(SYS_openat2, root_fd, rel(path), &how, sizeof(how));
	return fd < 0 ? -errno : fd;
}

/* parent <path> <name out>: an O_PATH fd of path's parent directory, *name its last component */
static int parent(const char *path, char *buf, const char **name)
{
	const char *r = rel(path);
	const char *slash = strrchr(r, '/');
	if (strcmp(r, ".") == 0)
		return -EINVAL;
	if (!slash) {
		*name = r;
		return at("/", O_PATH | O_DIRECTORY);
	}
	if ((size_t)(slash - r) >= PATH_MAX)
		return -ENAMETOOLONG;
	memcpy(buf, r, (size_t)(slash - r));
	buf[slash - r] = '\0';
	*name = slash + 1;
	return at(buf, O_PATH | O_DIRECTORY);
}

/* node <path> <st>: an O_PATH fd of a shown file or directory, its stat in *st */
static int node(const char *path, struct stat *st)
{
	int fd = at(path, O_PATH);
	if (fd < 0)
		return fd;
	if (fstat(fd, st) < 0) {
		int e = errno;
		close(fd);
		return -e;
	}
	if (!shown(st->st_mode)) {
		close(fd);
		return -ENOENT;
	}
	return fd;
}

/* reopen <O_PATH fd> <flags>: a real fd for the same inode (via /proc, no path walk) */
static int reopen(int pfd, int flags)
{
	char p[64];
	snprintf(p, sizeof(p), "/proc/self/fd/%d", pfd);
	int fd = open(p, (flags & ~(O_CREAT | O_EXCL | O_NOFOLLOW)) | O_CLOEXEC);
	return fd < 0 ? -errno : fd;
}

static void scrub(struct stat *st) { st->st_mode &= ~(mode_t)SPECIAL_BITS; }

static void *wf_init(struct fuse_conn_info *conn, struct fuse_config *cfg)
{
	(void)conn;
	cfg->use_ino = 1;
	/* the VM writes to SRC directly too: keep the kernel's caches short */
	cfg->entry_timeout = 1;
	cfg->attr_timeout = 1;
	cfg->negative_timeout = 0;
	return NULL;
}

static int wf_getattr(const char *path, struct stat *st, struct fuse_file_info *fi)
{
	if (fi) {
		if (fstat((int)fi->fh, st) < 0)
			return -errno;
	} else {
		int fd = node(path, st);
		if (fd < 0)
			return fd;
		close(fd);
	}
	if (!shown(st->st_mode))
		return -ENOENT;
	scrub(st);
	return 0;
}

static int wf_access(const char *path, int mask)
{
	struct stat st;
	int fd = node(path, &st);
	if (fd < 0)
		return fd;
	char p[64];
	snprintf(p, sizeof(p), "/proc/self/fd/%d", fd);
	int r = access(p, mask) < 0 ? -errno : 0;
	close(fd);
	return r;
}

static int wf_readdir(const char *path, void *buf, fuse_fill_dir_t fill, off_t off,
		      struct fuse_file_info *fi, enum fuse_readdir_flags flags)
{
	(void)off;
	(void)fi;
	(void)flags;
	int fd = at(path, O_RDONLY | O_DIRECTORY);
	if (fd < 0)
		return fd;
	DIR *d = fdopendir(fd);
	if (!d) {
		int e = errno;
		close(fd);
		return -e;
	}
	struct dirent *e;
	while ((e = readdir(d)) != NULL) {
		unsigned char t = e->d_type;
		if (t == DT_UNKNOWN) {
			struct stat st;
			if (fstatat(dirfd(d), e->d_name, &st, AT_SYMLINK_NOFOLLOW) < 0)
				continue;
			t = S_ISREG(st.st_mode) ? DT_REG : S_ISDIR(st.st_mode) ? DT_DIR : DT_LNK;
		}
		if (t != DT_REG && t != DT_DIR)
			continue;
		if (fill(buf, e->d_name, NULL, 0, 0))
			break;
	}
	closedir(d);
	return 0;
}

static int wf_open(const char *path, struct fuse_file_info *fi)
{
	struct stat st;
	int pfd = node(path, &st);
	if (pfd < 0)
		return pfd;
	if (!S_ISREG(st.st_mode)) {
		close(pfd);
		return -EISDIR;
	}
	int fd = reopen(pfd, fi->flags);
	close(pfd);
	if (fd < 0)
		return fd;
	fi->fh = (uint64_t)fd;
	return 0;
}

static int wf_create(const char *path, mode_t mode, struct fuse_file_info *fi)
{
	char b[PATH_MAX];
	const char *name;
	int dfd = parent(path, b, &name);
	if (dfd < 0)
		return dfd;
	int fd = openat(dfd, name, fi->flags | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, mode & 0777);
	int e = errno;
	if (fd < 0 && e == EEXIST && !(fi->flags & O_EXCL)) {
		/* there already: open it only if it is a regular file (lookup hides the rest, so the
		 * kernel sends create for a hidden FIFO or device node too) */
		struct stat st;
		int pfd = openat(dfd, name, O_PATH | O_NOFOLLOW | O_CLOEXEC);
		if (pfd < 0) {
			e = errno;
		} else if (fstat(pfd, &st) < 0 || !S_ISREG(st.st_mode)) {
			e = EACCES;
			close(pfd);
		} else {
			fd = reopen(pfd, fi->flags);
			e = fd < 0 ? -fd : 0;
			close(pfd);
		}
	}
	close(dfd);
	if (fd < 0)
		return -e;
	fi->fh = (uint64_t)fd;
	return 0;
}

static int wf_read(const char *path, char *buf, size_t size, off_t off, struct fuse_file_info *fi)
{
	(void)path;
	ssize_t n = pread((int)fi->fh, buf, size, off);
	return n < 0 ? -errno : (int)n;
}

static int wf_write(const char *path, const char *buf, size_t size, off_t off,
		    struct fuse_file_info *fi)
{
	(void)path;
	ssize_t n = pwrite((int)fi->fh, buf, size, off);
	return n < 0 ? -errno : (int)n;
}

static int wf_release(const char *path, struct fuse_file_info *fi)
{
	(void)path;
	close((int)fi->fh);
	return 0;
}

static int wf_fsync(const char *path, int datasync, struct fuse_file_info *fi)
{
	(void)path;
	int r = datasync ? fdatasync((int)fi->fh) : fsync((int)fi->fh);
	return r < 0 ? -errno : 0;
}

static int wf_truncate(const char *path, off_t size, struct fuse_file_info *fi)
{
	if (fi)
		return ftruncate((int)fi->fh, size) < 0 ? -errno : 0;
	struct stat st;
	int pfd = node(path, &st);
	if (pfd < 0)
		return pfd;
	int fd = S_ISREG(st.st_mode) ? reopen(pfd, O_WRONLY) : -EISDIR;
	close(pfd);
	if (fd < 0)
		return fd;
	int r = ftruncate(fd, size) < 0 ? -errno : 0;
	close(fd);
	return r;
}

/* WITHPARENT: run an *at() call on path's parent directory (an O_PATH fd is a valid dirfd) */
#define WITHPARENT(path, call)                         \
	do {                                           \
		char b_[PATH_MAX];                     \
		const char *name;                      \
		int dfd = parent(path, b_, &name);     \
		if (dfd < 0)                           \
			return dfd;                    \
		int r_ = (call) < 0 ? -errno : 0;      \
		close(dfd);                            \
		return r_;                             \
	} while (0)

static int wf_mkdir(const char *path, mode_t mode) { WITHPARENT(path, mkdirat(dfd, name, mode & 0777)); }

static int wf_unlink(const char *path) { WITHPARENT(path, unlinkat(dfd, name, 0)); }

static int wf_rmdir(const char *path) { WITHPARENT(path, unlinkat(dfd, name, AT_REMOVEDIR)); }

static int wf_rename(const char *from, const char *to, unsigned int flags)
{
	char b1[PATH_MAX], b2[PATH_MAX];
	const char *n1, *n2;
	int d1 = parent(from, b1, &n1);
	if (d1 < 0)
		return d1;
	int d2 = parent(to, b2, &n2);
	if (d2 < 0) {
		close(d1);
		return d2;
	}
	int r = syscall(SYS_renameat2, d1, n1, d2, n2, flags) < 0 ? -errno : 0;
	close(d1);
	close(d2);
	return r;
}

static int wf_chmod(const char *path, mode_t mode, struct fuse_file_info *fi)
{
	mode &= 0777;
	if (fi)
		return fchmod((int)fi->fh, mode) < 0 ? -errno : 0;
	struct stat st;
	int pfd = node(path, &st);
	if (pfd < 0)
		return pfd;
	char p[64];
	snprintf(p, sizeof(p), "/proc/self/fd/%d", pfd);
	int r = chmod(p, mode) < 0 ? -errno : 0;
	close(pfd);
	return r;
}

static int wf_chown(const char *path, uid_t uid, gid_t gid, struct fuse_file_info *fi)
{
	/* Ownership is the daemon's: the host's uid means nothing in the VM. */
	(void)path;
	(void)uid;
	(void)gid;
	(void)fi;
	return 0;
}

static int wf_utimens(const char *path, const struct timespec ts[2], struct fuse_file_info *fi)
{
	if (fi)
		return futimens((int)fi->fh, ts) < 0 ? -errno : 0;
	struct stat st;
	int pfd = node(path, &st);
	if (pfd < 0)
		return pfd;
	char p[64];
	snprintf(p, sizeof(p), "/proc/self/fd/%d", pfd);
	int r = utimensat(AT_FDCWD, p, ts, 0) < 0 ? -errno : 0;
	close(pfd);
	return r;
}

static int wf_statfs(const char *path, struct statvfs *sv)
{
	(void)path;
	return fstatvfs(root_fd, sv) < 0 ? -errno : 0;
}

static int wf_refuse_link(const char *a, const char *b) { (void)a; (void)b; return -EPERM; }

static int wf_mknod(const char *path, mode_t mode, dev_t dev)
{
	(void)dev;
	/* the kernel uses mknod for a plain create when create is missing; refuse anything else */
	if (!S_ISREG(mode))
		return -EPERM;
	struct fuse_file_info fi = {.flags = O_WRONLY | O_EXCL};
	int r = wf_create(path, mode, &fi);
	if (r == 0)
		close((int)fi.fh);
	return r;
}

static int wf_readlink(const char *path, char *buf, size_t size)
{
	(void)path;
	(void)buf;
	(void)size;
	return -EINVAL;
}

static const struct fuse_operations ops = {
	.init = wf_init,
	.getattr = wf_getattr,
	.access = wf_access,
	.readdir = wf_readdir,
	.open = wf_open,
	.create = wf_create,
	.read = wf_read,
	.write = wf_write,
	.release = wf_release,
	.fsync = wf_fsync,
	.truncate = wf_truncate,
	.mkdir = wf_mkdir,
	.unlink = wf_unlink,
	.rmdir = wf_rmdir,
	.rename = wf_rename,
	.chmod = wf_chmod,
	.chown = wf_chown,
	.utimens = wf_utimens,
	.statfs = wf_statfs,
	.symlink = wf_refuse_link,
	.link = wf_refuse_link,
	.mknod = wf_mknod,
	.readlink = wf_readlink,
};

int main(int argc, char *argv[])
{
	if (argc < 3 || argv[1][0] == '-') {
		fprintf(stderr, "usage: %s SRC MOUNTPOINT [fuse options]\n", argv[0]);
		return 2;
	}
	/* nfsd's file cache keeps files open: each one is an fd here (EMFILE at the default 1024) */
	struct rlimit rl;
	if (getrlimit(RLIMIT_NOFILE, &rl) == 0 && rl.rlim_cur < rl.rlim_max) {
		rl.rlim_cur = rl.rlim_max;
		setrlimit(RLIMIT_NOFILE, &rl);
	}
	root_fd = open(argv[1], O_PATH | O_DIRECTORY | O_CLOEXEC);
	if (root_fd < 0) {
		perror(argv[1]);
		return 1;
	}
	/* drop SRC: fuse_main sees MOUNTPOINT and the options */
	argv[1] = argv[0];
	return fuse_main(argc - 1, argv + 1, &ops, NULL);
}
