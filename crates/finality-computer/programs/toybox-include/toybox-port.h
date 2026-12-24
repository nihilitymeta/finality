/* Force-included after sys/port.h: declarations only toybox needs. */
#pragma once
#include <stdio.h>
#define sigjmp_buf jmp_buf
#define sigsetjmp(b, s) setjmp(b)
#define siglongjmp longjmp
#define SIGWINCH 28
#define SIGBUS 7
#define SIGXCPU 24
#define SIGXFSZ 25
#define SIGVTALRM 26
#define SIGPROF 27
#define SIGURG 23
#define SIGIO 29
#define SIGSYS 31
#define SIGSTKFLT 16
#define SIGPWR 30
#define SA_RESTART 0
#define SA_NOCLDWAIT 0
#define TIOCNOTTY 0x5422
#undef S_ISUID
#undef S_ISGID
#undef S_ISVTX
#define S_ISUID 04000
#define S_ISGID 02000
#define S_ISVTX 01000
#define major(d) 0
#define minor(d) 0
#define makedev(a, b) 0
#define syscall(...) (-1)
#define ioctl(fd, op, ...) fin_ioctl((fd), (op), ##__VA_ARGS__, (void *)0)
int fin_ioctl(int, int, void *, ...);
int fchdir(int);
int setuid(int);
int setgid(int);
int chown(const char *, int, int);
int lchown(const char *, int, int);
int fchown(int, int, int);
int fchownat(int, const char *, int, int, int);
int initgroups(const char *, int);
int chroot(const char *);
int mknodat(int, const char *, unsigned, int);
int mkstemp(char *);
int settimeofday(const struct timeval *, const void *);
int clock_settime(clockid_t, const struct timespec *);
FILE *popen(const char *, const char *);
int pclose(FILE *);
struct passwd;
struct group;
int getpwnam_r(const char *, struct passwd *, char *, size_t, struct passwd **);
int getgrnam_r(const char *, struct group *, char *, size_t, struct group **);
#define BLKGETSIZE64 0x1272
int system(const char *);
