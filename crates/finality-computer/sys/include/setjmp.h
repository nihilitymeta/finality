#pragma once
#ifdef __cplusplus
extern "C" {
#endif
typedef struct { int id; } jmp_buf[1];
/* Both suspend the instance; the host saves or restores the unwound call stack. */
__attribute__((import_module("os"), import_name("setjmp"))) __attribute__((returns_twice)) int fin_setjmp(void *);
__attribute__((import_module("os"), import_name("longjmp"))) void fin_longjmp(void *, int);
#define setjmp(b) fin_setjmp(b)
#define _setjmp(b) fin_setjmp(b)
#define longjmp(b, v) (fin_longjmp((b), (v)), __builtin_unreachable())
#ifdef __cplusplus
}
#endif
