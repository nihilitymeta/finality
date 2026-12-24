#pragma once
#include <stdio.h>
struct mntent { char *mnt_fsname, *mnt_dir, *mnt_type, *mnt_opts; int mnt_freq, mnt_passno; };
#define setmntent(a, b) ((FILE *)0)
#define getmntent(f) ((struct mntent *)0)
#define endmntent(f) 0
#define hasmntopt(a, b) ((char *)0)
