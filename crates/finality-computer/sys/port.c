/* The whole system interface of the computer's programs. src/lib.rs implements every IMPORT. */
#include <dirent.h>
#include <errno.h>
#include <poll.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/select.h>
#include <sys/times.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <time.h>
#define IMPORT(name) __attribute__((import_module("os"), import_name(#name)))
/* These may suspend the process; build-programs.sh lists them for asyncify. */
IMPORT(fork) int h_fork(void);
IMPORT(read) int h_read(int, void *, int);
IMPORT(write) int h_write(int, const void *, int);
IMPORT(wait) int h_wait(int *, int, int);
IMPORT(suspend) int h_suspend(void);
IMPORT(sleep) int h_sleep(int);
IMPORT(ready) int h_ready(int fd, int ms);
/* These answer at once. */
IMPORT(open) int h_open(const char *, int);
IMPORT(close) int h_close(int);
IMPORT(dup) int h_dup(int, int, int);
IMPORT(pipe) int h_pipe(int *);
IMPORT(stat) int h_stat(const char *, int, int *);
IMPORT(seek) int h_seek(int, int, int);
IMPORT(truncate) int h_truncate(int, int);
IMPORT(flags) int h_flags(int);
IMPORT(fdpath) int h_fdpath(int, char *, int);
IMPORT(readdir) int h_readdir(const char *, int, char *, int);
IMPORT(mkdir) int h_mkdir(const char *);
IMPORT(unlink) int h_unlink(const char *, int);
IMPORT(rename) int h_rename(const char *, const char *);
IMPORT(execve) int h_execve(const char *, char *const *, char *const *, const char *cwd);
IMPORT(exit) _Noreturn void h_exit(int);
IMPORT(getpid) int h_getpid(void);
IMPORT(kill) int h_kill(int, int);
IMPORT(clock) long long h_clock(int realtime);
IMPORT(random) void h_random(void *, int);
IMPORT(signal) int h_signal(int sig, int action);
IMPORT(pending) int h_pending(void);

static int ret(int r) { if (r < 0) { errno = -r; return -1; } return r; }
static void deliver(int);
/* Calls that signals interrupt. dash's handler usually leaves by longjmp. */
static int intr(int r) {
    if (r == -EINTR) for (int s; (s = h_pending());) deliver(s);
    return ret(r);
}

/* Paths: the host takes absolute, normalized paths only. */
static char cwd[512] = "/";
__attribute__((constructor)) static void find_cwd(void) {
    const char *d = getenv("COMPUTER_CWD");
    if (d && strlen(d) < sizeof cwd) strcpy(cwd, d);
    unsetenv("COMPUTER_CWD");
}
static int directory(const char *path) {
    int info[2];
    if (ret(h_stat(path, -1, info)) < 0) return 0;
    if (!S_ISDIR(info[0])) { errno = ENOTDIR; return 0; }
    return 1;
}
static const char *at(int dir, const char *path, char *out) {
    char in[1100], base[512];
    if (!*path) { errno = ENOENT; return 0; }
    if (strlen(path) > 511) { errno = ENAMETOOLONG; return 0; }
    if (*path == '/') *base = 0;
    else if (dir == AT_FDCWD) strcpy(base, cwd);
    else if (ret(h_fdpath(dir, base, sizeof base)) < 0) return 0;
    snprintf(in, sizeof in, "%s/%s", base, path);
    size_t n = 0;
    char *save;
    for (char *p = strtok_r(in, "/", &save); p; p = strtok_r(0, "/", &save)) {
        if (!strcmp(p, ".")) {
            if (n && !directory(out)) return 0;
            continue;
        }
        if (!strcmp(p, "..")) {
            /* What is left again must be there. */
            if (n && !directory(out)) return 0;
            while (n && out[--n] != '/');
            out[n] = 0;
            continue;
        }
        n += (size_t)sprintf(out + n, "/%s", p);
    }
    if (!n) out[n++] = '/';
    out[n] = 0;
    /* `name/` is only ever a directory, or one about to be made. */
    int info[2];
    if (path[strlen(path) - 1] == '/' && h_stat(out, -1, info) >= 0 && !S_ISDIR(info[0])) { errno = ENOTDIR; return 0; }
    return out;
}
#define PATH(var, dir, p) char var##_buf[1100]; const char *var = at(dir, p, var##_buf); if (!var) return -1

int fork(void) { fflush(0); return ret(h_fork()); }
int vfork(void) { return ret(h_fork()); }
int openat(int dir, const char *p, int f, ...) {
    PATH(a, dir, p);
    int flags = (f & O_ACCMODE) == O_RDONLY || !(f & O_WRONLY) ? 0 : (f & O_ACCMODE) == O_RDWR ? 2 : 1;
    if (f & O_CREAT) flags |= 0x40;
    if (f & O_EXCL) flags |= 0x80;
    if (f & O_TRUNC) flags |= 0x200;
    if (f & O_APPEND) flags |= 0x400;
    int fd = ret(h_open(a, flags));
    if (fd >= 0 && (f & O_CLOEXEC)) h_dup(fd, fd, 3);
    return fd;
}
int open(const char *p, int f, ...) { return openat(AT_FDCWD, p, f); }
int creat(const char *p, mode_t m) { return openat(AT_FDCWD, p, O_WRONLY | O_CREAT | O_TRUNC); }
int close(int fd) { return ret(h_close(fd)); }
#ifdef DASH
int reading;
#endif
ssize_t read(int fd, void *b, size_t n) {
#ifdef DASH
    if (reading && n > 1) n = 1; /* how the host tells */
#endif
    int r = intr(h_read(fd, b, (int)n));
#ifdef DASH
    /* dash retries an interrupted read with interrupts deferred, and so would never act on Ctrl+C.
       An empty line gets it out of the read; it then abandons its input. */
    if (r < 0 && errno == EINTR && n) { *(char *)b = '\n'; return 1; }
#endif
    return r;
}
ssize_t write(int fd, const void *b, size_t n) { return intr(h_write(fd, b, (int)n)); }
ssize_t readv(int fd, const struct iovec *v, int n) {
    ssize_t all = 0;
    for (int i = 0; i < n; i++) {
        if (!v[i].iov_len) continue;
        ssize_t r = read(fd, v[i].iov_base, v[i].iov_len);
        if (r < 0) return all ? all : r;
        all += r;
        if ((size_t)r < v[i].iov_len) break;
    }
    return all;
}
ssize_t writev(int fd, const struct iovec *v, int n) {
    ssize_t all = 0;
    for (int i = 0; i < n; i++) for (size_t done = 0; done < v[i].iov_len;) {
        ssize_t r = write(fd, (char *)v[i].iov_base + done, v[i].iov_len - done);
        if (r < 0) return all ? all : r;
        done += (size_t)r; all += r;
    }
    return all;
}
#undef lseek
off_t lseek(int fd, off_t o, int w) {
    if (o > 0x7fffffff || o < -0x7fffffff) { errno = EOVERFLOW; return -1; }
    return ret(h_seek(fd, (int)o, w == SEEK_SET ? 0 : w == SEEK_CUR ? 1 : w == SEEK_END ? 2 : -1));
}

#undef __lseek
off_t __lseek(int fd, off_t o, int w) { return lseek(fd, o, w); }
int ftruncate(int fd, off_t n) {
    if (n < 0) { errno = EINVAL; return -1; }
    if (n > 0x7fffffff) { errno = EFBIG; return -1; }
    return ret(h_truncate(fd, (int)n));
}
int fsync(int fd) { return 0; }
int isatty(int fd) { int i[2]; if (h_stat("", fd, i) >= 0 && i[0] == 0020620) return 1; errno = ENOTTY; return 0; }
int __isatty(int fd) { return isatty(fd); }
/* Only reading can wait here, and programs wait for one descriptor: the terminal. */
int select(int n, fd_set *restrict r, fd_set *restrict w, fd_set *restrict e, struct timeval *restrict t) {
    int ms = t ? (int)(t->tv_sec * 1000 + t->tv_usec / 1000) : -1, count = 0;
    if (e) FD_ZERO(e);
    for (int fd = 0; w && fd < n; fd++) count += !!FD_ISSET(fd, w);
    for (int fd = 0; r && fd < n; fd++) {
        if (!FD_ISSET(fd, r)) continue;
        int ok = intr(h_ready(fd, count ? 0 : ms));
        if (ok < 0) return -1;
        if (ok) count++, ms = 0; else FD_CLR(fd, r);
    }
    if (!r && ms > 0) usleep((unsigned)ms * 1000);
    return count;
}
int poll(struct pollfd *p, nfds_t n, int ms) {
    int count = 0;
    for (nfds_t i = 0; i < n; i++) {
        p[i].revents = p[i].events & POLLOUT;
        if (p[i].events & POLLIN) {
            int ok = intr(h_ready(p[i].fd, count ? 0 : ms));
            if (ok < 0) return -1;
            if (ok) p[i].revents |= POLLIN;
        }
        count += !!p[i].revents;
    }
    return count;
}
int dup(int fd) { return ret(h_dup(fd, 0, 0)); }
int dup2(int a, int b) { return ret(h_dup(a, b, 1)); }
int fcntl(int fd, int cmd, ...) {
    va_list ap; va_start(ap, cmd); int arg = cmd == F_GETFL || cmd == F_GETFD ? 0 : va_arg(ap, int); va_end(ap);
    if (cmd == F_DUPFD) return ret(h_dup(fd, arg, 0));
    if (cmd == F_DUPFD_CLOEXEC) return ret(h_dup(fd, arg, 2));
    if (cmd == F_SETFD && (arg & FD_CLOEXEC)) return ret(h_dup(fd, fd, 3));
    int f = ret(h_flags(fd));
    if (f < 0 || cmd != F_GETFL) return f < 0 ? -1 : 0;
    return (f & 3 ? f & 2 ? O_RDWR : O_WRONLY : O_RDONLY) | (f & 0x400 ? O_APPEND : 0);
}
int pipe(int *p) { return ret(h_pipe(p)); }
static int fill(struct stat *s, int r, int *info) {
    if (ret(r) < 0) return -1;
    memset(s, 0, sizeof *s);
    s->st_mode = (mode_t)info[0]; s->st_size = info[1]; s->st_uid = s->st_gid = 1000; s->st_nlink = 1;
    s->st_blksize = 4096; s->st_blocks = (info[1] + 511) / 512;
    return 0;
}
/* Files have no inode numbers; programs compare them to recognize the same file. */
static ino_t number(const char *path) { unsigned h = 2166136261u; for (; *path; path++) h = (h ^ (unsigned char)*path) * 16777619u; return h | 1; }
int fstatat(int dir, const char *p, struct stat *s, int f) {
    int info[2]; PATH(a, dir, p);
    if (fill(s, h_stat(a, -1, info), info) < 0) return -1;
    s->st_ino = number(a); s->st_dev = 1;
    return 0;
}
int stat(const char *p, struct stat *s) { return fstatat(AT_FDCWD, p, s, 0); }
int lstat(const char *p, struct stat *s) { return fstatat(AT_FDCWD, p, s, 0); }
int fstat(int fd, struct stat *s) {
    int info[2]; char path[512];
    if (fill(s, h_stat("", fd, info), info) < 0) return -1;
    if (h_fdpath(fd, path, sizeof path) >= 0) { s->st_ino = number(path); s->st_dev = 1; }
    return 0;
}
int faccessat(int dir, const char *p, int m, int f) {
    int info[2]; PATH(a, dir, p);
    if (ret(h_stat(a, -1, info)) < 0) return -1;
    if ((m & X_OK) && !(info[0] & 0111)) { errno = EACCES; return -1; }
    return 0;
}
int access(const char *p, int m) { return faccessat(AT_FDCWD, p, m, 0); }
static int enter(const char *a) {
    int info[2];
    if (ret(h_stat(a, -1, info)) < 0) return -1;
    if (!S_ISDIR(info[0])) { errno = ENOTDIR; return -1; }
    if (strlen(a) >= sizeof cwd) { errno = ENAMETOOLONG; return -1; }
    strcpy(cwd, a);
    return 0;
}
int chdir(const char *p) { PATH(a, AT_FDCWD, p); return enter(a); }
int fchdir(int fd) { char a[512]; return ret(h_fdpath(fd, a, sizeof a)) < 0 ? -1 : enter(a); }
char *getcwd(char *b, size_t n) {
    if (!b) return strdup(cwd);
    if (strlen(cwd) >= n) { errno = ERANGE; return 0; }
    return strcpy(b, cwd);
}
int mkdirat(int dir, const char *p, mode_t m) { PATH(a, dir, p); return ret(h_mkdir(a)); }
int mkdir(const char *p, mode_t m) { return mkdirat(AT_FDCWD, p, m); }
int unlinkat(int dir, const char *p, int f) { PATH(a, dir, p); return ret(h_unlink(a, !!(f & AT_REMOVEDIR))); }
int unlink(const char *p) { return unlinkat(AT_FDCWD, p, 0); }
int rmdir(const char *p) { return unlinkat(AT_FDCWD, p, AT_REMOVEDIR); }
int remove(const char *p) { return !unlink(p) ? 0 : errno == EISDIR ? rmdir(p) : -1; }
int renameat(int d1, const char *p, int d2, const char *q) { PATH(a, d1, p); PATH(b, d2, q); return ret(h_rename(a, b)); }
int rename(const char *p, const char *q) { return renameat(AT_FDCWD, p, AT_FDCWD, q); }
/* No permissions, owners, links or times: changing them succeeds or fails as if on such a disk. */
int fchmodat(int d, const char *p, mode_t m, int f) { return faccessat(d, p, F_OK, 0); }
int chmod(const char *p, mode_t m) { return access(p, F_OK); }
int fchmod(int fd, mode_t m) { return 0; }
int utimensat(int d, const char *p, const struct timespec t[2], int f) { return p ? faccessat(d, p, F_OK, 0) : 0; }
int futimens(int fd, const struct timespec t[2]) { return 0; }
ssize_t readlinkat(int d, const char *p, char *b, size_t n) { if (!faccessat(d, p, F_OK, 0)) errno = EINVAL; return -1; }
ssize_t readlink(const char *p, char *b, size_t n) { return readlinkat(AT_FDCWD, p, b, n); }
int symlinkat(const char *a, int d, const char *b) { errno = EPERM; return -1; }
int symlink(const char *a, const char *b) { errno = EPERM; return -1; }
int linkat(int d, const char *a, int e, const char *b, int f) { errno = EPERM; return -1; }
int link(const char *a, const char *b) { errno = EPERM; return -1; }
char *realpath(const char *p, char *out) {
    char b[1100]; const char *a = at(AT_FDCWD, p, b);
    if (!a || access(a, F_OK)) return 0;
    return out ? strcpy(out, a) : strdup(a);
}
int umask(int m) { return 022; }

/* wasi-libc's own would look for preopened directories. */
FILE *fopen(const char *p, const char *m) {
    int plus = !!strchr(m, '+'), f = *m == 'r' ? (plus ? O_RDWR : O_RDONLY) : (plus ? O_RDWR : O_WRONLY) | O_CREAT | (*m == 'a' ? O_APPEND : O_TRUNC);
    int fd = open(p, f, 0666);
    FILE *r = fd < 0 ? 0 : fdopen(fd, m);
    if (!r && fd >= 0) close(fd);
    return r;
}

/* The names are read at once, so that a program may delete files while it goes through them. */
struct _DIR { size_t at, size; int fd; char *names; _Alignas(struct dirent) char ent[sizeof(struct dirent) + 512]; };
static DIR *listing(const char *a, int fd) {
    int info[2];
    char name[512];
    if (ret(h_stat(a, -1, info)) < 0) return 0;
    if (!S_ISDIR(info[0])) { errno = ENOTDIR; return 0; }
    struct _DIR *d = calloc(1, sizeof *d);
    if (!d || !(d->names = malloc(5))) { free(d); return 0; }
    /* Like any Unix directory, starting with itself and its parent. */
    memcpy(d->names, ".\0..", 5);
    d->size = 5;
    d->fd = fd;
    for (int i = 0; h_readdir(a, i, name, sizeof name) > 0; i++) {
        size_t n = strlen(name) + 1;
        char *more = realloc(d->names, d->size + n);
        if (!more) { free(d->names); free(d); errno = ENOMEM; return 0; }
        memcpy(more + d->size, name, n);
        d->names = more;
        d->size += n;
    }
    return (DIR *)d;
}
DIR *opendir(const char *p) { char b[1100]; const char *a = at(AT_FDCWD, p, b); return a ? listing(a, -1) : 0; }
DIR *fdopendir(int fd) { char a[512]; return ret(h_fdpath(fd, a, sizeof a)) < 0 ? 0 : listing(a, fd); }
struct dirent *readdir(DIR *v) {
    struct _DIR *d = (void *)v; struct dirent *e = (void *)d->ent;
    if (d->at >= d->size) return 0;
    strcpy(e->d_name, d->names + d->at);
    d->at += strlen(e->d_name) + 1; e->d_ino = 1; e->d_type = DT_UNKNOWN;
    return e;
}
void rewinddir(DIR *d) { ((struct _DIR *)d)->at = 0; }
int dirfd(DIR *d) { return ((struct _DIR *)d)->fd; }
int closedir(DIR *v) { struct _DIR *d = (void *)v; if (d->fd >= 0) close(d->fd); free(d->names); free(d); return 0; }

extern char **environ;
int execve(const char *p, char *const *av, char *const *ev) { PATH(a, AT_FDCWD, p); return ret(h_execve(a, av, ev, cwd)); }
int execv(const char *p, char *const *av) { return execve(p, av, environ); }
int execvp(const char *p, char *const *av) {
    char b[600];
    if (strchr(p, '/')) return execv(p, av);
    snprintf(b, sizeof b, "/bin/%s", p);
    return execv(b, av);
}
_Noreturn void _exit(int c) { h_exit(c); }
_Noreturn void _Exit(int c) { h_exit(c); }
int getpid(void) { return h_getpid(); }

static struct sigaction actions[NSIG];
int sigaction(int s, const struct sigaction *n, struct sigaction *o) {
    if (s <= 0 || s >= NSIG) { errno = EINVAL; return -1; }
    if (o) *o = actions[s];
    /* The host decides what Ctrl+C ends, and whom to tell of a new window size. */
    if (n) { actions[s] = *n; h_signal(s, n->sa_handler == SIG_DFL ? 0 : n->sa_handler == SIG_IGN ? 1 : 2); }
    return 0;
}
sighandler_t signal(int s, sighandler_t h) { struct sigaction n = {.sa_handler = h}, o; return sigaction(s, &n, &o) ? SIG_ERR : o.sa_handler; }
int sigprocmask(int a, const sigset_t *n, sigset_t *o) { if (o) *o = 0; return 0; }
int sigfillset(sigset_t *s) { *s = ~0ull; return 0; }
int sigemptyset(sigset_t *s) { *s = 0; return 0; }
int sigismember(const sigset_t *s, int n) { return *s >> n & 1; }
int sigaddset(sigset_t *s, int n) { *s |= 1ull << n; return 0; }
static void deliver(int s) { sighandler_t h = actions[s].sa_handler; if (h != SIG_DFL && h != SIG_IGN) h(s); }
int sigsuspend(const sigset_t *m) { if (intr(h_suspend()) >= 0) deliver(SIGCHLD); errno = EINTR; return -1; }
int raise(int s) { if (actions[s].sa_handler == SIG_DFL) h_kill(h_getpid(), s); deliver(s); return 0; }
int kill(int pid, int s) { if (pid == h_getpid()) return s ? raise(s) : 0; return ret(h_kill(pid, s)); }
int killpg(int p, int s) { errno = ESRCH; return -1; }
char *strsignal(int s) {
    if (s == SIGKILL) return "Killed";
    if (s == SIGTERM) return "Terminated";
    if (s == SIGSEGV) return "Crashed";
    static char b[24]; snprintf(b, sizeof b, "Signal %d", s); return b; }
int waitpid(int pid, int *st, int flags) { return intr(h_wait(st, flags, pid)); }
int wait(int *st) { return waitpid(-1, st, 0); }
int wait3(int *st, int flags, void *ru) { return waitpid(-1, st, flags); }

clock_t times(struct tms *t) { memset(t, 0, sizeof *t); return (clock_t)(h_clock(0) / 10); }
#ifdef CLOCKS_PER_SEC
clock_t clock(void) { return (clock_t)(h_clock(0) * (CLOCKS_PER_SEC / 1000)); }
#endif
int clock_gettime(clockid_t c, struct timespec *t) { long long ms = h_clock(c == CLOCK_REALTIME); t->tv_sec = ms / 1000; t->tv_nsec = (long)(ms % 1000) * 1000000; return 0; }
int gettimeofday(struct timeval *t, void *z) { long long ms = h_clock(1); t->tv_sec = ms / 1000; t->tv_usec = (suseconds_t)(ms % 1000) * 1000; return 0; }
time_t time(time_t *t) { time_t n = h_clock(1) / 1000; if (t) *t = n; return n; }
int nanosleep(const struct timespec *t, struct timespec *left) {
    if (left) left->tv_sec = left->tv_nsec = 0;
    long long ms = t->tv_sec * 1000ll + t->tv_nsec / 1000000;
    return intr(h_sleep(ms > 0x7fffffff ? 0x7fffffff : (int)ms)) < 0 ? -1 : 0;
}
unsigned sleep(unsigned s) { struct timespec t = {.tv_sec = s}; nanosleep(&t, 0); return 0; }
int usleep(unsigned us) { struct timespec t = {.tv_sec = us / 1000000, .tv_nsec = us % 1000000 * 1000}; return nanosleep(&t, 0); }
int getentropy(void *b, size_t n) { h_random(b, (int)n); return 0; }
ssize_t getrandom(void *b, size_t n, unsigned f) { h_random(b, (int)n); return (ssize_t)n; }
