#pragma once
#define IN_CLOEXEC 0
#define inotify_init1(f) (-1)
#define inotify_init() (-1)
#define inotify_add_watch(a, b, c) (-1)
struct inotify_event { int wd; unsigned mask, cookie, len; char name[]; };
#define IN_MODIFY 2
#define IN_MOVED_TO 0x80
#define IN_CREATE 0x100
#define IN_ATTRIB 4
#define IN_CLOSE_WRITE 8
