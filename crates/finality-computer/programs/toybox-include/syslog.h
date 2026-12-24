#pragma once
#define LOG_PID 1
#define LOG_DAEMON 0
#define LOG_AUTH 0
#define LOG_ERR 3
#define LOG_INFO 6
#define openlog(a, b, c) ((void)0)
#define closelog() ((void)0)
#define syslog(...) ((void)0)
#define vsyslog(...) ((void)0)
