/* The whole system interface of the shell. Every IMPORT is implemented by src/lib.rs. */
#include <errno.h>
#include <stdarg.h>
#include <stdio.h>
#include <sys/times.h>
#include <sys/wait.h>
#define IMPORT(name) __attribute__((import_module("ash"), import_name(#name)))
IMPORT(fork) int h_fork(void);
IMPORT(read) int h_read(int, void *, int);
IMPORT(write) int h_write(int, const void *, int);
IMPORT(wait) int h_wait(int *, int);
IMPORT(suspend) int h_suspend(void);
IMPORT(open) int h_open(const char *, int);
IMPORT(close) int h_close(int);
IMPORT(dup) int h_dup(int, int, int);
IMPORT(pipe) int h_pipe(int *);
IMPORT(stat) int h_stat(const char *, int, int *);
IMPORT(readdir) int h_readdir(const char *, int, char *, int);
IMPORT(execve) int h_execve(const char *, char *const *, char *const *, const char *cwd);
IMPORT(exit) _Noreturn void h_exit(int);
IMPORT(getpid) int h_getpid(void);
IMPORT(clock) long long h_clock(void);

static int ret(int r) { if (r < 0) { errno = -r; return -1; } return r; }
static void deliver(int);
/* Calls that Ctrl+C interrupts. dash's handler usually leaves by longjmp. */
static int intr(int r) { if (r == -EINTR) deliver(SIGINT); return ret(r); }

/* Paths: the host takes absolute, normalized paths only. */
static char cwd[512] = "/";
static const char *full(const char *path) {
    static char out[1100];
    char in[1100];
    if (!*path || strlen(path) > 511) { errno = ENOENT; return 0; }
    snprintf(in, sizeof in, "%s/%s", *path == '/' ? "" : cwd, path);
    size_t n = 0;
    for (char *p = strtok(in, "/"); p; p = strtok(0, "/")) {
        if (!strcmp(p, ".")) continue;
        if (!strcmp(p, "..")) { while (n && out[--n] != '/'); continue; }
        n += (size_t)sprintf(out + n, "/%s", p);
    }
    if (!n) out[n++] = '/';
    out[n] = 0;
    return out;
}
int fin_fork(void) { return ret(h_fork()); }
int fin_open(const char *p, int f, ...) { const char *a = full(p); return a ? ret(h_open(a, f)) : -1; }
int fin_close(int fd) { return ret(h_close(fd)); }
ssize_t fin_read(int fd, void *b, size_t n) {
    int r = intr(h_read(fd, b, (int)n));
    /* dash retries an interrupted read with interrupts deferred, and so would never act on Ctrl+C.
       An empty line gets it out of the read; it then abandons its input. */
    if (r < 0 && errno == EINTR && n) { *(char *)b = '\n'; return 1; }
    return r;
}
ssize_t fin_write(int fd, const void *b, size_t n) { return intr(h_write(fd, b, (int)n)); }
int fin_dup2(int a, int b) { return ret(h_dup(a, b, 1)); }
int fin_fcntl(int fd, int cmd, ...) {
    va_list ap; va_start(ap, cmd); int arg = cmd == F_GETFL || cmd == F_GETFD ? 0 : va_arg(ap, int); va_end(ap);
    if (cmd == F_DUPFD) return ret(h_dup(fd, arg, 0));
    if (cmd == F_DUPFD_CLOEXEC) return ret(h_dup(fd, arg, 2));
    if (cmd == F_SETFD && (arg & FD_CLOEXEC)) return ret(h_dup(fd, fd, 3));
    return 0;
}
int fin_pipe(int *p) { return ret(h_pipe(p)); }
static int fill(struct stat *s, int r, int *info) {
    if (ret(r) < 0) return -1;
    memset(s, 0, sizeof *s);
    s->st_mode = (mode_t)info[0]; s->st_size = info[1]; s->st_uid = s->st_gid = 1000; s->st_nlink = 1;
    return 0;
}
int fin_stat(const char *p, struct stat *s) {
    int info[2]; const char *a = full(p);
    return a ? fill(s, h_stat(a, -1, info), info) : -1;
}
int fin_fstat(int fd, struct stat *s) { int info[2]; return fill(s, h_stat("", fd, info), info); }
int fin_access(const char *p, int m) {
    int info[2]; const char *a = full(p);
    if (!a || ret(h_stat(a, -1, info)) < 0) return -1;
    if ((m & X_OK) && !(info[0] & 0111)) { errno = EACCES; return -1; }
    return 0;
}
int fin_chdir(const char *p) {
    int info[2]; const char *a = full(p);
    if (!a || ret(h_stat(a, -1, info)) < 0) return -1;
    if (!S_ISDIR(info[0])) { errno = ENOTDIR; return -1; }
    if (strlen(a) >= sizeof cwd) { errno = ENAMETOOLONG; return -1; }
    strcpy(cwd, a);
    return 0;
}
char *fin_getcwd(char *b, size_t n) {
    if (!b) return strdup(cwd);
    if (strlen(cwd) >= n) { errno = ERANGE; return 0; }
    return strcpy(b, cwd);
}
int fin_execve(const char *p, char *const *av, char *const *ev) { const char *a = full(p); return a ? ret(h_execve(a, av, ev, cwd)) : -1; }
_Noreturn void fin_exit(int c) { h_exit(c); }
int fin_getpid(void) { return h_getpid(); }
struct dirs { int next; char path[512]; _Alignas(struct dirent) char ent[sizeof(struct dirent) + 512]; };
void *fin_opendir(const char *p) {
    int info[2]; const char *a = full(p);
    if (!a || ret(h_stat(a, -1, info)) < 0) return 0;
    if (!S_ISDIR(info[0])) { errno = ENOTDIR; return 0; }
    struct dirs *d = calloc(1, sizeof *d);
    if (d) snprintf(d->path, sizeof d->path, "%s", a);
    return d;
}
struct dirent *fin_readdir(void *v) {
    struct dirs *d = v; struct dirent *e = (void *)d->ent;
    if (h_readdir(d->path, d->next, e->d_name, 512) <= 0) return 0;
    d->next++; e->d_ino = 1; e->d_type = DT_UNKNOWN;
    return e;
}
int fin_closedir(void *d) { free(d); return 0; }

static struct sigaction actions[NSIG];
int sigaction(int s, const struct sigaction *n, struct sigaction *o) {
    if (s <= 0 || s >= NSIG) { errno = EINVAL; return -1; }
    if (o) *o = actions[s];
    if (n) actions[s] = *n;
    return 0;
}
sighandler_t signal(int s, sighandler_t h) { struct sigaction n = {.sa_handler = h}, o; return sigaction(s, &n, &o) ? SIG_ERR : o.sa_handler; }
int sigprocmask(int a, const sigset_t *n, sigset_t *o) { if (o) *o = 0; return 0; }
int sigfillset(sigset_t *s) { *s = ~0ull; return 0; }
int sigemptyset(sigset_t *s) { *s = 0; return 0; }
static void deliver(int s) { sighandler_t h = actions[s].sa_handler; if (h != SIG_DFL && h != SIG_IGN) h(s); }
int sigsuspend(const sigset_t *m) { if (intr(h_suspend()) >= 0) deliver(SIGCHLD); errno = EINTR; return -1; }
int raise(int s) { if (actions[s].sa_handler == SIG_DFL) h_exit(128 + s); deliver(s); return 0; }
int kill(int pid, int s) { if (pid == h_getpid()) return s ? raise(s) : 0; errno = ESRCH; return -1; }
int killpg(int p, int s) { errno = ESRCH; return -1; }
char *strsignal(int s) { static char b[24]; snprintf(b, sizeof b, "Signal %d", s); return b; }
int wait3(int *st, int flags, void *ru) { return intr(h_wait(st, flags)); }
clock_t times(struct tms *t) { memset(t, 0, sizeof *t); return (clock_t)h_clock(); }

/* Builtins without a meaning here: no job control, and the host sets the limits. */
static int unsupported(char **argv) { char b[96]; int n = snprintf(b, sizeof b, "%s: not supported on this computer\n", argv[0]); fin_write(2, b, (size_t)n); return 2; }
int bgcmd(int c, char **v) { return unsupported(v); }
int fgcmd(int c, char **v) { return unsupported(v); }
int ulimitcmd(int c, char **v) { return unsupported(v); }
