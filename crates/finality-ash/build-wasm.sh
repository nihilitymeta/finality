#!/bin/sh
# Builds ash.wasm from upstream dash into .local/ash, where build.rs looks for it.
# Needs a C compiler, autoconf, automake, git and curl on Linux x86_64. Downloads pinned tools.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
WORK=${WORK:-$here/../../.local/ash}
DASH_COMMIT=0a896bfccbefdd5e79ae8ef6061f7e17e20c03f4
mkdir -p "$WORK"; cd "$WORK"; WORK=$(pwd)
fetch() { # name url sha256
    [ -d "$1" ] && return
    curl -fsSL "$2/$1.tar.gz" -o download.tar.gz
    echo "$3  download.tar.gz" | sha256sum -c - >/dev/null
    mkdir "$1.part" && tar xzf download.tar.gz -C "$1.part" && mv "$1.part"/* "$1" && rmdir "$1.part" && rm download.tar.gz
}
fetch wasi-sdk-35.0-x86_64-linux https://github.com/WebAssembly/wasi-sdk/releases/download/wasi-sdk-35 \
    92848e3c1e3ba924d88489232ab916af7e7ff143ae9dd5f0e437ee0ba4e88d72
fetch binaryen-version_134.a-x86_64-linux https://github.com/WebAssembly/binaryen/releases/download/version_134.a \
    1d36402f83ccef82f7d53ed5cc4a1f55b73b4e9e141e469397cdcdc33d46f6dd
WASI_SDK=$WORK/wasi-sdk-35.0-x86_64-linux
BINARYEN=$WORK/binaryen-version_134.a-x86_64-linux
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
    -Wl,--export=__stack_pointer -Wl,--export=malloc -Wl,--export=intpending -Wl,-z,stack-size=131072 -Wl,--max-memory=4194304 \
    -o "$WORK/raw.wasm"
"$BINARYEN/bin/wasm-opt" "$WORK/raw.wasm" -O2 --enable-bulk-memory --enable-sign-ext --enable-mutable-globals \
    --enable-nontrapping-float-to-int --enable-multivalue --enable-reference-types --asyncify \
    --pass-arg=asyncify-imports@ash.setjmp,ash.longjmp,ash.fork,ash.read,ash.write,ash.wait,ash.suspend \
    -o "$WORK/ash.wasm"
ls -l "$WORK/ash.wasm"
