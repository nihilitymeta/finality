/* Force-included into every program: what POSIX has and wasi-libc lacks. sys/port.c defines it,
   and also replaces the file functions of wasi-libc, by asking the host. */
#pragma once
#ifndef _GNU_SOURCE
#define _GNU_SOURCE 1
#endif
#include <sys/types.h>
#include <sys/stat.h>
#include <sys/time.h>
#include <fcntl.h>
#include <unistd.h>
#include <signal.h>
#include <setjmp.h>
#ifdef __cplusplus
extern "C" {
#endif
#undef F_DUPFD
#undef F_DUPFD_CLOEXEC
#undef O_CLOEXEC
#undef O_NONBLOCK
#undef O_NOFOLLOW
#define F_DUPFD 0
#define F_DUPFD_CLOEXEC 1030
#define O_CLOEXEC 0x00100000
#define O_NONBLOCK 0
#define O_NOFOLLOW 0
#ifndef O_NOCTTY
#define O_NOCTTY 0
#endif
#ifndef O_PATH
#define O_PATH 0
#endif
#ifndef AT_SYMLINK_NOFOLLOW
#define AT_SYMLINK_NOFOLLOW 1
#endif
int fork(void);
int vfork(void);
int execve(const char *, char *const *, char *const *);
int execvp(const char *, char *const *);
int execv(const char *, char *const *);
int dup(int);
int dup2(int, int);
int pipe(int *);
int getpid(void);
int umask(int);
char *mktemp_unsupported(void);
#define getppid() 0
#define getpgrp() 1
#define getpgid(a) 1
#define getsid(a) 1
#define setpgid(a, b) 0
#define setsid() 1
#define getuid() 1000
#define geteuid() 1000
#define getgid() 1000
#define getegid() 1000
#define stat64 stat
#define lstat64 lstat
#define fstat64 fstat
#define open64 open
#define dirent64 dirent
#define readdir64 readdir
#ifdef __cplusplus
}
#endif
