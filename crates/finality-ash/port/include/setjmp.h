#pragma once
typedef struct { int id; } jmp_buf[1];
/* Both suspend the instance; the host saves or restores the unwound call stack. */
__attribute__((import_module("ash"), import_name("setjmp"), returns_twice)) int fin_setjmp(void *);
__attribute__((import_module("ash"), import_name("longjmp"))) void fin_longjmp(void *, int);
#define setjmp(b) fin_setjmp(b)
#define _setjmp(b) fin_setjmp(b)
#define longjmp(b, v) (fin_longjmp((b), (v)), __builtin_unreachable())
