#pragma once
#include <errno.h>
#define fin_no_xattr(...) (errno = ENOTSUP, -1)
#define getxattr fin_no_xattr
#define lgetxattr fin_no_xattr
#define fgetxattr fin_no_xattr
#define listxattr fin_no_xattr
#define llistxattr fin_no_xattr
#define flistxattr fin_no_xattr
#define setxattr fin_no_xattr
#define lsetxattr fin_no_xattr
#define fsetxattr fin_no_xattr
