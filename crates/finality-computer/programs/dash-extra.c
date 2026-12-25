/* dash builtins without a meaning here: no job control, and the host sets the limits. */
#include <stdio.h>
#include <unistd.h>
static int unsupported(char **argv) { dprintf(2, "%s: not supported on this computer\n", argv[0]); return 2; }
int bgcmd(int c, char **v) { return unsupported(v); }
int fgcmd(int c, char **v) { return unsupported(v); }
int ulimitcmd(int c, char **v) { return unsupported(v); }
