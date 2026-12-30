// How Virtualization.framework opens a serial port's file, and what cutting it does on APFS.
// No VM is started. clang -fobjc-arc -framework Foundation -framework Virtualization mac.m
#import <Virtualization/Virtualization.h>
#include <fcntl.h>
#include <pthread.h>
#include <sys/stat.h>
#include <unistd.h>

static void size(const char *what, const char *p) {
  struct stat s;
  stat(p, &s);
  printf("%-46s size %lld, on disk %lld\n", what, (long long)s.st_size, (long long)s.st_blocks * 512);
}
static int opened(int before[256]) {
  for (int i = 3; i < 256; i++)
    if (fcntl(i, F_GETFD) != -1 && !before[i]) return i;
  return -1;
}
static void attach(const char *what, NSString *path, BOOL append) {
  int before[256];
  for (int i = 0; i < 256; i++) before[i] = fcntl(i, F_GETFD) != -1;
  __block NSString *err = nil;
  __block id a = nil;
  dispatch_semaphore_t done = dispatch_semaphore_create(0);
  dispatch_async(dispatch_get_global_queue(0, 0), ^{
    NSError *e = nil;
    a = [[VZFileSerialPortAttachment alloc] initWithURL:[NSURL fileURLWithPath:path] append:append error:&e];
    err = e.localizedDescription;
    dispatch_semaphore_signal(done);
  });
  if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 5LL * NSEC_PER_SEC))) {
    printf("%-46s BLOCKS in init\n", what);
    return;
  }
  int fd = opened(before), fl = fd < 0 ? 0 : fcntl(fd, F_GETFL);
  printf("%-46s %s fd %d%s%s%s offset %lld %s\n", what, a ? "ok" : "refused", fd, fl & O_APPEND ? " APPEND" : "",
         fl & O_NONBLOCK ? " NONBLOCK" : "", (fl & O_ACCMODE) == O_WRONLY ? " WRONLY" : "",
         fd < 0 ? -1LL : (long long)lseek(fd, 0, SEEK_CUR), err ? err.UTF8String : "");
  static NSMutableArray *keep;
  if (!keep) keep = [NSMutableArray new];
  if (a) [keep addObject:a];
}
int main(void) {
  setbuf(stdout, NULL);
  char *f = "file.log";
  int w = open(f, O_WRONLY | O_CREAT | O_TRUNC, 0600);
  write(w, "stale", 5);
  close(w);
  attach("a file, append false", @"file.log", NO);
  size("  after it", f);
  w = open(f, O_WRONLY | O_TRUNC);
  write(w, "stale", 5);
  close(w);
  attach("a file, append true", @"file.log", YES);
  size("  after it", f);
  mkfifo("fifo", 0600);
  int r = open("fifo", O_RDONLY | O_NONBLOCK);
  attach("a fifo with a reader, append false", @"fifo", NO);
  close(r);
  int p[2];
  pipe(p);
  attach("/dev/fd/N of a pipe, append false", [NSString stringWithFormat:@"/dev/fd/%d", p[1]], NO);
  mkfifo("fifo2", 0600);
  attach("a fifo without a reader", @"fifo2", NO);

  static char b[8 << 20];
  memset(b, 'a', sizeof b);
  w = open("cut.log", O_WRONLY | O_CREAT | O_TRUNC, 0600);
  write(w, b, sizeof b);
  size("8 MiB by a writer that does not append", "cut.log");
  truncate("cut.log", 0);
  write(w, "new", 3);
  fsync(w);
  size("  cut to 0, 3 bytes more", "cut.log");
  w = open("punch.log", O_WRONLY | O_CREAT | O_TRUNC, 0600);
  write(w, b, sizeof b);
  int h = open("punch.log", O_RDWR);
  fpunchhole_t ph = {.fp_offset = 1 << 20, .fp_length = 6 << 20};
  int e = fcntl(h, F_PUNCHHOLE, &ph);
  write(w, "new", 3);
  fsync(w);
  printf("F_PUNCHHOLE %d\n", e);
  size("  6 of 8 MiB punched, 3 bytes more", "punch.log");
  return 0;
}
