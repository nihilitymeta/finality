#!/bin/sh
# Builds ash.wasm from upstream dash. Needs: a C compiler, autotools, wasi-sdk, binaryen.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
: "${WASI_SDK:?path to wasi-sdk}" "${BINARYEN:?path to binaryen}" "${WORK:?build directory}"
DASH_COMMIT=${DASH_COMMIT:-0a896bfccbefdd5e79ae8ef6061f7e17e20c03f4}
mkdir -p "$WORK"; cd "$WORK"
if [ ! -d dash ]; then
    git clone -q https://git.kernel.org/pub/scm/utils/dash/dash.git
    # The native build generates the parser tables and init.c, which are portable.
    (cd dash && git checkout -q "$DASH_COMMIT" && ./autogen.sh && ./configure && make) >/dev/null 2>&1
fi
sed -E '/HAVE_(FACCESSAT|F_DUPFD|GETPWNAM|GETRLIMIT|KILLPG|MEMFD_CREATE|SIGSETMASK|SYSCONF|TEE|ALIAS_ATTRIBUTE|WAIT3)/d; /USE_(TEE|MEMFD_CREATE)/d' dash/config.h > config.h
printf '#define JOBS 0\n#define HAVE_WAIT3 1\n#define HAVE_FACCESSAT 1\n#define HAVE_KILLPG 1\n#define HAVE_F_DUPFD_CLOEXEC 1\n#define USE_TEE 0\n#define USE_MEMFD_CREATE 0\n' >> config.h
cd dash/src
src=$(ls alias.c arith_yacc.c arith_yylex.c builtins.c cd.c error.c eval.c exec.c expand.c histedit.c init.c input.c jobs.c mail.c main.c memalloc.c miscbltin.c mystring.c nodes.c options.c output.c parser.c redir.c show.c syntax.c system.c trap.c var.c bltin/printf.c bltin/test.c bltin/times.c)
"$WASI_SDK/bin/clang" --target=wasm32-wasip1 -O2 -std=gnu11 -w -DSHELL -DBSD=1 \
    -I"$here/port/include" -I"$WORK" -I. -include "$WORK/config.h" -include "$here/port/port.h" \
    $src "$here/port/signames.c" "$here/port/port.c" \
    -Wl,--export=__stack_pointer -Wl,--export=malloc -Wl,-z,stack-size=131072 -Wl,--max-memory=4194304 \
    -o "$WORK/raw.wasm"
"$BINARYEN/bin/wasm-opt" "$WORK/raw.wasm" -O2 --enable-bulk-memory --enable-sign-ext --enable-mutable-globals \
    --enable-nontrapping-float-to-int --enable-multivalue --enable-reference-types --asyncify \
    --pass-arg=asyncify-imports@ash.setjmp,ash.longjmp,ash.fork,ash.read,ash.write,ash.wait,ash.suspend \
    -o "$WORK/ash.wasm"
ls -l "$WORK/ash.wasm"
