/* Force-included into every dash file: POSIX calls go to port.c, which asks the host. */
#pragma once
#define _GNU_SOURCE 1
#include <sys/types.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <fcntl.h>
#include <unistd.h>
#include <dirent.h>
#include <stdlib.h>
#include <string.h>
#include <signal.h>
#include <setjmp.h>

#undef O_RDONLY
#undef O_WRONLY
#undef O_RDWR
#undef O_CREAT
#undef O_EXCL
#undef O_TRUNC
#undef O_APPEND
#undef O_NONBLOCK
#undef O_CLOEXEC
#undef O_NOFOLLOW
#define O_RDONLY 0
#define O_WRONLY 1
#define O_RDWR 2
#define O_CREAT 0x40
#define O_EXCL 0x80
#define O_TRUNC 0x200
#define O_APPEND 0x400
#define O_NONBLOCK 0
#define O_CLOEXEC 0
#define O_NOFOLLOW 0
#undef F_DUPFD
#undef F_GETFD
#undef F_SETFD
#undef F_GETFL
#undef F_SETFL
#undef F_DUPFD_CLOEXEC
#undef FD_CLOEXEC
#define F_DUPFD 0
#define F_GETFD 1
#define F_SETFD 2
#define F_GETFL 3
#define F_SETFL 4
#define F_DUPFD_CLOEXEC 1030
#define FD_CLOEXEC 1

int fin_fork(void);
int fin_open(const char *, int, ...);
int fin_close(int);
ssize_t fin_read(int, void *, size_t);
ssize_t fin_write(int, const void *, size_t);
int fin_dup2(int, int);
int fin_fcntl(int, int, ...);
int fin_pipe(int *);
int fin_stat(const char *, struct stat *);
int fin_fstat(int, struct stat *);
int fin_access(const char *, int);
int fin_chdir(const char *);
char *fin_getcwd(char *, size_t);
int fin_execve(const char *, char *const *, char *const *);
_Noreturn void fin_exit(int);
int fin_getpid(void);
void *fin_opendir(const char *);
struct dirent *fin_readdir(void *);
int fin_closedir(void *);
#define fork fin_fork
#define vfork fin_fork
#define open fin_open
#define open64 fin_open
#define close fin_close
#define read fin_read
#define write fin_write
#define dup2 fin_dup2
#define dup(fd) fin_fcntl((fd), F_DUPFD, 0)
#define fcntl fin_fcntl
#define pipe fin_pipe
#define stat64 stat
#define lstat64 stat
#define fstat64 fstat
#define lstat stat
#define dirent64 dirent
#define readdir64 fin_readdir
#define stat(...) fin_stat(__VA_ARGS__)
#define fstat fin_fstat
#define access fin_access
#define faccessat(d, p, m, f) fin_access((p), (m))
#define chdir fin_chdir
#define getcwd fin_getcwd
#define execve fin_execve
#define _exit fin_exit
#define getpid fin_getpid
#define getppid() 0
#define getpgrp() 1
#define setpgid(a, b) 0
#define getuid() 1000
#define geteuid() 1000
#define getgid() 1000
#define getegid() 1000
#define umask(m) 022
#define isatty(fd) ((fd) <= 2)
#define lseek(fd, o, w) (-1)
#define opendir fin_opendir
#define readdir fin_readdir
#define closedir fin_closedir
