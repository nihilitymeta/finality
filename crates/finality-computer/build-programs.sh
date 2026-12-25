#!/bin/sh
# Builds the computer's programs into .local/computer, where build.rs looks for them:
# dash (/bin/sh), toybox (cat, ls, sed, awk, ...), Luau (/bin/luau) and Vim (/bin/vim).
# Needs a C compiler, make, autoconf, automake, git and curl on Linux x86_64. Downloads pinned tools.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
WORK=${WORK:-$here/../../.local/computer}
DASH_COMMIT=0a896bfccbefdd5e79ae8ef6061f7e17e20c03f4
TOYBOX_COMMIT=887dc6590e76e48f0f0d114730883ca2a3631cde
LUAU_TAG=0.751
LUAU_COMMIT=658989e5a686c2983fc47bbf28c20a4733aef232
VIM_TAG=v9.2.1590
VIM_COMMIT=41c2ab31138b282c8bc31e6162e6d088e797ae35
rm -f "$WORK/out/manifest"
mkdir -p "$WORK/out"; cd "$WORK"; WORK=$(pwd)
fetch() { # name url sha256
    [ -d "$1" ] && return
    curl -fsSL "$2/$1.tar.gz" -o download.tar.gz
    echo "$3  download.tar.gz" | sha256sum -c - >/dev/null
    rm -rf "$1.part"
    mkdir "$1.part" && tar xzf download.tar.gz -C "$1.part" && mv "$1.part"/* "$1" && rmdir "$1.part" && rm download.tar.gz
}
fetch wasi-sdk-35.0-x86_64-linux https://github.com/WebAssembly/wasi-sdk/releases/download/wasi-sdk-35 \
    92848e3c1e3ba924d88489232ab916af7e7ff143ae9dd5f0e437ee0ba4e88d72
fetch binaryen-version_134.a-x86_64-linux https://github.com/WebAssembly/binaryen/releases/download/version_134.a \
    1d36402f83ccef82f7d53ed5cc4a1f55b73b4e9e141e469397cdcdc33d46f6dd
WASI_SDK=$WORK/wasi-sdk-35.0-x86_64-linux
BINARYEN=$WORK/binaryen-version_134.a-x86_64-linux
CC="$WASI_SDK/bin/clang --target=wasm32-wasip1 -O2 -w -isystem $here/sys/include -include $here/sys/port.h"
LINK="-Wl,--allow-multiple-definition -Wl,--export=__stack_pointer -Wl,--export=malloc -Wl,-z,stack-size=131072"

# Compile sys/port.c for one program: its symbols come before those of wasi-libc.
port() { $CC -std=gnu11 -c "$here/sys/port.c" -o "$WORK/port-$1.o" ${2:-}; }
# Let the host unwind and rewind the program's stack: fork, setjmp and waiting need it.
finish() {
    "$BINARYEN/bin/wasm-opt" "$WORK/$1.raw.wasm" ${2:-} -O2 --enable-bulk-memory --enable-bulk-memory-opt --enable-sign-ext \
        --enable-mutable-globals --enable-nontrapping-float-to-int --enable-multivalue --enable-reference-types --asyncify \
        --pass-arg=asyncify-export-globals --pass-arg=asyncify-imports@os.setjmp,os.longjmp,os.fork,os.read,os.write,os.wait,os.suspend,os.sleep,os.ready \
        -o "$WORK/out/$1.wasm"
    ls -l "$WORK/out/$1.wasm"
}
# Sources get their own name once they are complete, so that running this again after a failure starts over.
source_at() { # directory url ref commit
    if [ ! -d "$1" ]; then
        rm -rf "$1.part"
        git init -q "$1.part"
        git -C "$1.part" fetch -q --depth 1 "$2" "$3"
        git -C "$1.part" checkout -q FETCH_HEAD
        mv "$1.part" "$1"
    fi
    [ "$(git -C "$1" rev-parse HEAD)" = "$4" ] || { echo "$WORK/$1 is not at $4: remove it and run this again" >&2; exit 1; }
}

if [ ! -d dash ]; then
    rm -rf dash.part
    git clone -q https://git.kernel.org/pub/scm/utils/dash/dash.git dash.part
    # The native build generates the parser tables and init.c, which are portable.
    (cd dash.part && git checkout -q "$DASH_COMMIT" && ./autogen.sh && ./configure && make) >/dev/null 2>&1
    mv dash.part dash
fi
sed -E '/HAVE_(FACCESSAT|F_DUPFD|GETPWNAM|GETRLIMIT|KILLPG|MEMFD_CREATE|SIGSETMASK|SYSCONF|TEE|ALIAS_ATTRIBUTE|WAIT3)/d; /USE_(TEE|MEMFD_CREATE)/d' dash/config.h > config.h
printf '#define JOBS 0\n#define HAVE_WAIT3 1\n#define HAVE_FACCESSAT 1\n#define HAVE_KILLPG 1\n#define HAVE_F_DUPFD_CLOEXEC 1\n#define USE_TEE 0\n#define USE_MEMFD_CREATE 0\n' >> config.h
[ "$(git -C dash rev-parse HEAD)" = "$DASH_COMMIT" ] || { echo "$WORK/dash is not at $DASH_COMMIT: remove it and run this again" >&2; exit 1; }
cd dash/src
# Two changes. Ctrl+C spares background jobs. dash expects job control to see to that.
sed -i 's/if (!oldlvl \&\& iflag) {/if (!oldlvl \&\& iflag \&\& mode != FORK_BG) {/' jobs.c
grep -q 'iflag && mode != FORK_BG' jobs.c
# And the computer can tell a prompt from the `read` command, which is a program at work.
sed -i 's/^\tpushstdin();$/\tpushstdin(); reading = isatty(0);/; s/^\tpopfile();$/\tpopfile(); reading = 0;/' miscbltin.c
sed -i 's/^\t\tn = parsecmd(inter);/\t\treading = 0; n = parsecmd(inter);/' main.c
grep -q 'reading = isatty' miscbltin.c; grep -q 'reading = 0; n = parsecmd' main.c
port dash -DDASH
src=$(ls alias.c arith_yacc.c arith_yylex.c builtins.c cd.c error.c eval.c exec.c expand.c histedit.c init.c input.c jobs.c mail.c main.c memalloc.c miscbltin.c mystring.c nodes.c options.c output.c parser.c redir.c show.c syntax.c system.c trap.c var.c bltin/printf.c bltin/test.c bltin/times.c)
$CC -std=gnu11 -DSHELL -DBSD=1 -I"$WORK" -I. -include "$WORK/config.h" -include "$here/programs/dash-port.h" \
    $src "$here/programs/dash-signames.c" "$here/programs/dash-extra.c" "$WORK/port-dash.o" \
    $LINK -Wl,--export=intpending -o "$WORK/dash.raw.wasm"
finish dash
cd "$WORK"

source_at luau https://github.com/luau-lang/luau.git "refs/tags/$LUAU_TAG" "$LUAU_COMMIT"
cd luau
port luau
$CC -xc++ -std=c++17 -fignore-exceptions -DLUA_USE_LONGJMP=1 -DNDEBUG \
    -ICommon/include -IAst/include -ICompiler/include -IBytecode/include -IVM/include -IVM/src \
    "$here/programs/luau.cpp" $(ls Common/src/*.cpp Ast/src/*.cpp Compiler/src/*.cpp Bytecode/src/*.cpp VM/src/*.cpp 2>/dev/null) \
    -xnone "$WORK/port-luau.o" -lstdc++ $LINK -o "$WORK/luau.raw.wasm"
finish luau
cd "$WORK"

source_at toybox https://github.com/landley/toybox.git "$TOYBOX_COMMIT" "$TOYBOX_COMMIT"
cd toybox
if [ ! -e toybox ] || [ "$here/programs/toybox.config" -nt toybox ]; then
    # The native build generates the option parsers and picks the source files.
    make clean >/dev/null 2>&1 || true
    for c in $(cat "$here/programs/toybox.config"); do echo "CONFIG_$c=y"; done > mini.config
    { make allnoconfig KCONFIG_ALLCONFIG=mini.config && make; } >"$WORK/toybox.log" 2>&1 || { tail "$WORK/toybox.log" >&2; exit 1; }
fi
port toybox
$CC -Os -funsigned-char -fno-strict-aliasing -D__linux__=1 -DTOYBOX_VERSION='"0"' -I"$here/programs/posix-include" -I. \
    -include posix-port.h \
    $(ls lib/*.c | grep -v 'lib/net.c\|lib/password.c') $(sed -n '/^FILES="/,/^"/p' generated/build.sh | grep '\.c') \
    "$here/programs/posix-extra.c" "$WORK/port-toybox.o" -Wl,--gc-sections $LINK -o "$WORK/toybox.raw.wasm"
# toybox calls some functions through pointers of another type, which wasm would refuse.
finish toybox --fpcast-emu
./toybox | tr -s ' \n' '\n\n' | grep . > "$WORK/out/toybox.names"
cd "$WORK"

source_at vim https://github.com/vim/vim.git "refs/tags/$VIM_TAG" "$VIM_COMMIT"
cd vim/src
if [ ! -e vim ]; then
    # The native build picks the source files and generates a few.
    { ./configure --with-features=normal --with-tlib=ncurses --disable-gui --without-x --without-wayland --disable-nls \
        --disable-channel --disable-terminal --disable-netbeans --disable-gpm --disable-sysmouse --disable-acl --disable-xsmp \
        --disable-canberra --disable-libsodium --disable-cscope --disable-selinux --disable-smack --disable-xattr \
        && make; } >"$WORK/vim.log" 2>&1 || { tail "$WORK/vim.log" >&2; exit 1; }
fi
[ -e auto/config.native.h ] || mv auto/config.h auto/config.native.h
# What the computer does not have. Terminals are described by Vim's own built-in table.
sed -E '/TERMINFO|TGETENT|HAVE_(OSPEED|UP_BC_PC|DEL_CURTERM|SVR4_PTYS|SIGCONTEXT|ICONV|POSIX_OPENPT|SGTTY_H|SIGALTSTACK|SIGSTACK|SIGSET|SYSINFO|SYS_SYSINFO|SYS_STATFS|TERMCAP_H|TERMIO_H|TIMER_CREATE|DLFCN|DLOPEN|DLSYM|FLOCK|SYSCONF|LIBINTL|SYNC|SETPGID|SETSID|GETPWENT|GETRLIMIT|UTIME|FCHOWN|NL_LANGINFO)|PROC_EXE_LINK|USEMAN_S|SIZEOF_LONG/d' \
    auto/config.native.h > auto/config.h
echo '#define VIM_SIZEOF_LONG 4' >> auto/config.h
cat > "$WORK/vim-pathdef.c" <<'EOF'
#include "vim.h"
char_u *default_vim_dir = (char_u *)"/usr/share/vim";
char_u *default_vimruntime_dir = (char_u *)"/usr/share/vim";
char_u *all_cflags = (char_u *)"", *all_lflags = (char_u *)"", *compiled_user = (char_u *)"", *compiled_sys = (char_u *)"";
void term_set_winsize(int height, int width) {}
EOF
port vim
$CC -Os -fno-strict-aliasing -DHAVE_CONFIG_H -DUSE_SYSTEM -DBUILD_DATE='""' -I. -Iproto \
    -I"$here/programs/posix-include" -include posix-port.h -USIGTSTP \
    $(for f in $(cd objects && ls *.o | grep -v pathdef); do f=${f%.o}.c; [ -e "$f" ] || f=xdiff/$f; echo "$f"; done) \
    "$WORK/vim-pathdef.c" "$here/programs/posix-extra.c" "$WORK/port-vim.o" -Wl,--gc-sections $LINK -o "$WORK/vim.raw.wasm"
finish vim --fpcast-emu
# Vim's files under /usr/share/vim: for each a line with path and size, then its contents.
cd ../runtime
{
    cat "$here/programs/vimrc" > "$WORK/vimrc"
    echo '" The settings are in vimrc.' > "$WORK/defaults.vim"
    for f in vimrc defaults.vim syntax/syntax.vim syntax/synload.vim syntax/syncolor.vim syntax/nosyntax.vim colors/lists/default.vim \
        $(for l in luau lua sh awk json; do for d in syntax indent; do [ ! -e $d/$l.vim ] || echo $d/$l.vim; done; done) \
        LICENSE; do
        from=$f
        [ $f != vimrc ] || from=$WORK/vimrc
        [ $f != LICENSE ] || from=../LICENSE
        [ $f != defaults.vim ] || from=$WORK/defaults.vim
        printf '/usr/share/vim/%s %s\n' "$f" "$(wc -c < "$from")"
        cat "$from"
    done
} > "$WORK/out/system.pack"
ls -l "$WORK/out/system.pack"
# build.rs embeds only a complete set.
cd "$WORK/out"
sha256sum dash.wasm toybox.wasm luau.wasm vim.wasm toybox.names system.pack > manifest
cat manifest
