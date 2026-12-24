#pragma once
struct statfs { long f_type, f_bsize, f_blocks, f_bfree, f_bavail, f_files, f_ffree, f_namelen, f_frsize, f_flags; struct { int val[2]; } f_fsid; };
int statfs(const char *, struct statfs *);
int fstatfs(int, struct statfs *);
