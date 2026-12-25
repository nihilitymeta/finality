/* What toybox and vim link against beyond sys/port.c: users, terminals and disks of a one-user computer. */
#include <errno.h>
#include <grp.h>
#include <pwd.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/statfs.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#undef syscall
#define DENY { errno = EPERM; return -1; }
static struct passwd user = {"user", "x", 1000, 1000, "", "/", "/bin/sh"};
static char *nobody[] = {0};
static struct group group = {"user", "x", 1000, nobody};
struct passwd *getpwuid(uid_t u) { return u == 1000 ? &user : 0; }
struct passwd *getpwnam(const char *n) { return strcmp(n, "user") ? 0 : &user; }
int getpwuid_r(uid_t u, struct passwd *p, char *b, size_t n, struct passwd **r) { *r = u == 1000 ? (*p = user, p) : 0; return 0; }
struct group *getgrgid(gid_t g) { return g == 1000 ? &group : 0; }
struct group *getgrnam(const char *n) { return strcmp(n, "user") ? 0 : &group; }
int getgrgid_r(gid_t g, struct group *p, char *b, size_t n, struct group **r) { *r = g == 1000 ? (*p = group, p) : 0; return 0; }
int getgroups(int n, gid_t *g) { if (n) *g = 1000; return 1; }
int setuid(int u) { return 0; }
int setgid(int g) { return 0; }
int initgroups(const char *n, int g) { return 0; }
int chroot(const char *p) DENY
int chown(const char *p, int u, int g) { return 0; }
int lchown(const char *p, int u, int g) { return 0; }
int fchown(int f, int u, int g) { return 0; }
int fchownat(int d, const char *p, int u, int g, int f) { return 0; }
int mknodat(int d, const char *p, unsigned m, int v) DENY
int settimeofday(const struct timeval *t, const void *z) DENY
int clock_settime(clockid_t c, const struct timespec *t) DENY
int statfs(const char *p, struct statfs *s) { memset(s, 0, sizeof *s); s->f_bsize = s->f_frsize = 4096; s->f_namelen = 255; return 0; }
int fstatfs(int f, struct statfs *s) { return statfs("/", s); }
/* The terminal's modes, as the host keeps them. */
#define IMPORT(name) __attribute__((import_module("os"), import_name(#name)))
IMPORT(tty_mode) int h_tty_mode(int set);
IMPORT(tty_size) int h_tty_size(void);
#define LINES 1
#define ECHOES 2
#define SIGNALS 4
#define NEWLINES 8
int tcgetattr(int f, struct termios *t) {
    if (!isatty(f)) return -1;
    int m = h_tty_mode(-1);
    memset(t, 0, sizeof *t);
    t->c_iflag = ICRNL | IXON;
    t->c_cflag = CS8 | CREAD;
    t->c_oflag = m & NEWLINES ? OPOST | ONLCR : 0;
    t->c_lflag = (m & LINES ? ICANON | IEXTEN : 0) | (m & ECHOES ? ECHO | ECHOE | ECHOK : 0) | (m & SIGNALS ? ISIG : 0);
    t->c_cc[VINTR] = 3; t->c_cc[VQUIT] = 28; t->c_cc[VERASE] = 127; t->c_cc[VKILL] = 21; t->c_cc[VEOF] = 4; t->c_cc[VMIN] = 1;
    return 0;
}
int tcsetattr(int f, int a, const struct termios *t) {
    if (!isatty(f)) return -1;
    h_tty_mode((t->c_lflag & ICANON ? LINES : 0) | (t->c_lflag & ECHO ? ECHOES : 0) | (t->c_lflag & ISIG ? SIGNALS : 0)
        | ((t->c_oflag & OPOST) && (t->c_oflag & ONLCR) ? NEWLINES : 0));
    return 0;
}
int cfsetspeed(struct termios *t, speed_t s) { return 0; }
int fin_ioctl(int f, int op, void *p, ...) {
    if (op != TIOCGWINSZ || !isatty(f)) { errno = ENOTTY; return -1; }
    struct winsize *w = p;
    int size = h_tty_size();
    memset(w, 0, sizeof *w);
    w->ws_row = size >> 16; w->ws_col = size & 0xffff;
    return 0;
}
int getrlimit(int w, struct rlimit *r) { r->rlim_cur = r->rlim_max = w == RLIMIT_NOFILE ? 64 : 131072; return 0; }
int setrlimit(int w, const struct rlimit *r) DENY
int getrusage(int w, struct rusage *r) { memset(r, 0, sizeof *r); return 0; }
int wait4(int p, int *s, int f, struct rusage *r) { if (r) memset(r, 0, sizeof *r); return waitpid(p, s, f); }
/* A private copy of the file. */
void *mmap(void *w, size_t n, int prot, int flags, int fd, off_t o) {
    char *b = malloc(n ? n : 1);
    if (!b) return MAP_FAILED;
    off_t was = lseek(fd, 0, SEEK_CUR);
    lseek(fd, o, SEEK_SET);
    for (size_t at = 0; at < n;) { ssize_t r = read(fd, b + at, n - at); if (r <= 0) { memset(b + at, 0, n - at); break; } at += (size_t)r; }
    lseek(fd, was, SEEK_SET);
    return b;
}
int munmap(void *p, size_t n) { free(p); return 0; }
int mkstemp(char *t) {
    size_t n = strlen(t);
    for (int i = 0; i < 100; i++) {
        unsigned r; getentropy(&r, sizeof r);
        for (int j = 1; j <= 6; j++, r /= 36) t[n - j] = "0123456789abcdefghijklmnopqrstuvwxyz"[r % 36];
        int fd = open(t, O_RDWR | O_CREAT | O_EXCL, 0600);
        if (fd >= 0 || errno != EEXIST) return fd;
    }
    return -1;
}
char *mkdtemp(char *t) {
    size_t n = strlen(t);
    for (int i = 0; i < 100; i++) {
        unsigned r; getentropy(&r, sizeof r);
        for (int j = 1; j <= 6; j++, r /= 36) t[n - j] = "0123456789abcdefghijklmnopqrstuvwxyz"[r % 36];
        if (!mkdir(t, 0700)) return t;
        if (errno != EEXIST) return 0;
    }
    return 0;
}
static struct { FILE *f; int pid; } pipes[16];
FILE *popen(const char *cmd, const char *mode) {
    int p[2], out = *mode == 'w', i = 0;
    while (i < 16 && pipes[i].f) i++;
    if (i == 16 || pipe(p)) return 0;
    int pid = fork();
    if (pid < 0) { close(p[0]); close(p[1]); return 0; }
    if (!pid) {
        dup2(p[!out], !out); close(p[0]); close(p[1]);
        execv("/bin/sh", (char *[]){"sh", "-c", (char *)cmd, 0});
        _exit(127);
    }
    close(p[!out]);
    pipes[i].pid = pid;
    if (!(pipes[i].f = fdopen(p[out], mode))) { close(p[out]); waitpid(pid, 0, 0); }
    return pipes[i].f;
}
int pclose(FILE *f) {
    int s = -1;
    for (int i = 0; i < 16; i++) if (pipes[i].f == f) { pipes[i].f = 0; fclose(f); waitpid(pipes[i].pid, &s, 0); }
    return s;
}
int getpwnam_r(const char *n, struct passwd *p, char *b, size_t l, struct passwd **r) { *r = strcmp(n, "user") ? 0 : (*p = user, p); return 0; }
int getgrnam_r(const char *n, struct group *p, char *b, size_t l, struct group **r) { *r = strcmp(n, "user") ? 0 : (*p = group, p); return 0; }
void cfmakeraw(struct termios *t) { t->c_lflag = 0; }
int system(const char *cmd) {
    int s = -1, pid = fork();
    if (!pid) { execv("/bin/sh", (char *[]){"sh", "-c", (char *)cmd, 0}); _exit(127); }
    if (pid > 0) waitpid(pid, &s, 0);
    return s;
}
