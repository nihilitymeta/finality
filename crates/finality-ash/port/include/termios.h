#pragma once
typedef unsigned tcflag_t;
struct termios { tcflag_t c_lflag; unsigned char c_cc[32]; };
#define ICANON 2
#define VMIN 6
#define VTIME 5
#define VEOF 4
/* The host's terminal delivers whole lines. */
static inline int tcgetattr(int fd, struct termios *t) { t->c_lflag = ICANON; return 0; }
