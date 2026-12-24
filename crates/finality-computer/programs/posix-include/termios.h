#pragma once
typedef unsigned tcflag_t, speed_t;
typedef unsigned char cc_t;
struct termios { tcflag_t c_iflag, c_oflag, c_cflag, c_lflag; cc_t c_line, c_cc[32]; speed_t s; };
struct winsize { unsigned short ws_row, ws_col, ws_xpixel, ws_ypixel; };
enum { VINTR, VQUIT, VERASE, VKILL, VEOF, VTIME, VMIN, VSWTC, VSTART, VSTOP, VSUSP, VEOL, VREPRINT, VDISCARD, VWERASE, VLNEXT };
#define BRKINT 2
#define ICRNL 0400
#define IXON 02000
#define IXANY 04000
#define IUTF8 040000
#define OPOST 1
#define ONLCR 4
#define CS8 060
#define CREAD 0200
#define HUPCL 02000
#define CBAUDEX 010000
#define CRTSCTS 0
#define ISIG 1
#define ICANON 2
#define ECHO 010
#define ECHOE 020
#define ECHOK 040
#define ECHOCTL 01000
#define ECHOKE 04000
#define IEXTEN 0100000
#define TCSANOW 0
#define TCSADRAIN 1
#define TCSAFLUSH 2
#define TIOCGWINSZ 0x5413
int tcgetattr(int, struct termios *);
int tcsetattr(int, int, const struct termios *);
int cfsetspeed(struct termios *, speed_t);
void cfmakeraw(struct termios *);
