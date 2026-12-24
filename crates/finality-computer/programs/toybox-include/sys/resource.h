#pragma once
#include <sys/time.h>
struct rusage { struct timeval ru_utime, ru_stime; long ru_maxrss, ru_majflt, ru_minflt, ru_nvcsw, ru_nivcsw, ru_inblock, ru_oublock; };
struct rlimit { unsigned long long rlim_cur, rlim_max; };
#define RUSAGE_CHILDREN (-1)
#define RUSAGE_SELF 0
#define RLIMIT_STACK 3
#define RLIMIT_NOFILE 7
#define RLIM_INFINITY (~0ull)
int getrlimit(int, struct rlimit *);
int setrlimit(int, const struct rlimit *);
int getrusage(int, struct rusage *);
int wait4(int, int *, int, struct rusage *);
