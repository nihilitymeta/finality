// /bin/luau: runs a Luau script as an ordinary process of the computer. It has Luau's own safe
// libraries plus the globals below, which only use the computer's files and programs.
#include "lua.h"
#include "lualib.h"
#include "Luau/Compiler.h"
#include "Luau/Parser.h"
#include <dirent.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <string>
#include <time.h>
#include <sys/wait.h>

// Built with C++ exceptions ignored. The compiler throws only when a script exceeds its limits:
// report that and end the process.
extern "C" void* __cxa_allocate_exception(size_t n) throw() { return malloc(n); }
extern "C" void __cxa_free_exception(void* p) throw() { free(p); }
extern "C" [[noreturn]] void __cxa_throw(void* e, std::type_info*, void* (*)(void*)) {
    dprintf(2, "luau: %s\n", static_cast<std::exception*>(e)->what());
    _exit(1);
}

static std::string pending;
static bool terminal;
static void flush() {
    for (size_t at = 0; at < pending.size();) {
        ssize_t n = write(1, pending.data() + at, pending.size() - at);
        if (n < 0) {
            dprintf(2, "luau: cannot write: %s\n", strerror(errno));
            _exit(1);
        }
        at += size_t(n);
    }
    pending.clear();
}
static void put(const char* s, size_t n) {
    pending.append(s, n);
    if (terminal || pending.size() > 4096) flush();
}
static int l_print(lua_State* L) {
    std::string line;
    for (int i = 1, n = lua_gettop(L); i <= n; i++) {
        size_t len;
        const char* s = luaL_tolstring(L, i, &len);
        if (i > 1) line += '\t';
        line.append(s, len);
        lua_pop(L, 1);
    }
    line += '\n';
    put(line.data(), line.size());
    return 0;
}
static int l_write(lua_State* L) {
    for (int i = 1, n = lua_gettop(L); i <= n; i++) {
        size_t len;
        const char* s = luaL_checklstring(L, i, &len);
        put(s, len);
    }
    return 0;
}
static bool input(std::string& line) {
    static char buf[4096];
    static ssize_t at, end;
    line.clear();
    for (;;) {
        if (at == end) {
            end = read(0, buf, sizeof buf), at = 0;
            if (end <= 0) { at = end = 0; return !line.empty(); }
        }
        char c = buf[at++];
        if (c == '\n') return true;
        line += c;
    }
}
static int l_read(lua_State* L) {
    flush();
    std::string line;
    if (input(line)) lua_pushlstring(L, line.data(), line.size());
    else lua_pushnil(L);
    return 1;
}
static int l_sleep(lua_State* L) {
    double s = luaL_optnumber(L, 1, 0);
    flush();
    if (!(s > 0)) s = 0;
    if (s > 86400) s = 86400;
    timespec t = {time_t(s), long((s - double(time_t(s))) * 1e9)};
    nanosleep(&t, nullptr);
    return 0;
}
static int l_exit(lua_State* L) { flush(); _exit(luaL_optinteger(L, 1, 0)); }
[[noreturn]] static void fail(lua_State* L, const char* path) { luaL_error(L, "%s: %s", path, strerror(errno)); }

static bool slurp(int fd, std::string& out) {
    char buf[4096];
    for (;;) {
        ssize_t n = read(fd, buf, sizeof buf);
        if (n <= 0) return n == 0;
        out.append(buf, size_t(n));
    }
}
static bool load(const char* path, std::string& out) {
    int fd = open(path, O_RDONLY);
    if (fd < 0) return false;
    bool ok = slurp(fd, out);
    close(fd);
    return ok;
}
static int fs_read(lua_State* L) {
    const char* path = luaL_checkstring(L, 1);
    std::string data;
    if (!load(path, data)) fail(L, path);
    lua_pushlstring(L, data.data(), data.size());
    return 1;
}
static int store(lua_State* L, int flags) {
    const char* path = luaL_checkstring(L, 1);
    size_t len;
    const char* data = luaL_checklstring(L, 2, &len);
    int fd = open(path, O_WRONLY | O_CREAT | flags, 0666);
    if (fd < 0) fail(L, path);
    ssize_t n = len ? write(fd, data, len) : 0;
    int e = errno;
    close(fd);
    if (size_t(n) != len) { errno = e; fail(L, path); }
    return 0;
}
static int fs_write(lua_State* L) { return store(L, O_TRUNC); }
static int fs_append(lua_State* L) { return store(L, O_APPEND); }
static int fs_list(lua_State* L) {
    const char* path = luaL_optstring(L, 1, ".");
    DIR* d = opendir(path);
    if (!d) fail(L, path);
    lua_newtable(L);
    int i = 0;
    while (dirent* e = readdir(d)) {
        if (!strcmp(e->d_name, ".") || !strcmp(e->d_name, "..")) continue;
        lua_pushstring(L, e->d_name);
        lua_rawseti(L, -2, ++i);
    }
    closedir(d);
    return 1;
}
static int fs_kind(lua_State* L) {
    struct stat s;
    const char* path = luaL_checkstring(L, 1);
    if (stat(path, &s)) {
        if (errno != ENOENT && errno != ENOTDIR) fail(L, path);
        lua_pushnil(L);
        return 1;
    }
    lua_pushstring(L, S_ISDIR(s.st_mode) ? "directory" : S_ISREG(s.st_mode) ? "file" : "device");
    return 1;
}
static int fs_mkdir(lua_State* L) { const char* p = luaL_checkstring(L, 1); if (mkdir(p, 0777)) fail(L, p); return 0; }
static int fs_remove(lua_State* L) { const char* p = luaL_checkstring(L, 1); if (remove(p)) fail(L, p); return 0; }
static int fs_rename(lua_State* L) { const char* p = luaL_checkstring(L, 1); if (rename(p, luaL_checkstring(L, 2))) fail(L, p); return 0; }

// sh(command) -> output, exit status
static int l_sh(lua_State* L) {
    const char* command = luaL_checkstring(L, 1);
    int p[2];
    flush();
    if (pipe(p)) fail(L, "sh");
    int pid = fork();
    if (pid < 0) { close(p[0]); close(p[1]); fail(L, "sh"); }
    if (!pid) {
        dup2(p[1], 1);
        close(p[0]); close(p[1]);
        char* argv[] = {(char*)"sh", (char*)"-c", (char*)command, nullptr};
        execv("/bin/sh", argv);
        _exit(127);
    }
    close(p[1]);
    std::string out;
    bool read = slurp(p[0], out);
    close(p[0]);
    int status = 0;
    if (waitpid(pid, &status, 0) < 0 || !read) fail(L, "sh");
    lua_pushlstring(L, out.data(), out.size());
    lua_pushinteger(L, WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status));
    return 2;
}

// Leaves a function or an error message.
static bool compile(lua_State* L, std::string source, const std::string& name) {
    if (source.compare(0, 2, "#!") == 0) source.insert(0, "--");
    Luau::CompileOptions options;
    std::string code = Luau::compile(source, options);
    std::string chunk = "=" + name;
    return luau_load(L, chunk.c_str(), code.data(), code.size(), 0) == 0;
}
static int traceback(lua_State* L) {
    std::string text = lua_isstring(L, 1) ? lua_tostring(L, 1) : luaL_tolstring(L, 1, nullptr);
    text += "\n";
    text += lua_debugtrace(L);
    lua_pushlstring(L, text.data(), text.size());
    return 1;
}
// require("./module") or require("module"): next to the requiring script.
static int l_require(lua_State* L) {
    std::string name = luaL_checkstring(L, 1), dir;
    if (name[0] != '/') {
        lua_Debug ar;
        for (int level = 1; lua_getinfo(L, level, "s", &ar); level++) {
            if (!ar.source || !strcmp(ar.source, "=[C]")) continue;
            dir = ar.source + (ar.source[0] == '=');
            break;
        }
        size_t slash = dir.rfind('/');
        dir = slash == std::string::npos ? "" : dir.substr(0, slash + 1);
    }
    std::string source, tried = dir + name, path;
    for (const char* end : {"", ".luau", ".lua"}) {
        struct stat s;
        if (!stat((tried + end).c_str(), &s) && S_ISREG(s.st_mode) && load((tried + end).c_str(), source)) { path = tried + end; break; }
    }
    if (path.empty()) luaL_error(L, "module '%s' not found", name.c_str());
    char* real = realpath(path.c_str(), nullptr);
    luaL_findtable(L, LUA_REGISTRYINDEX, "_MODULES", 1);
    lua_getfield(L, -1, real);
    if (lua_isboolean(L, -1)) luaL_error(L, "module '%s' requires itself", name.c_str());
    if (!lua_isnil(L, -1)) { free(real); return 1; }
    lua_pop(L, 1);
    lua_pushboolean(L, 0);
    lua_setfield(L, -2, real);
    bool ok = compile(L, source, path) && lua_pcall(L, 0, 1, 0) == 0;
    if (ok && (lua_isnil(L, -1) || lua_isboolean(L, -1))) {
        lua_pop(L, 1);
        lua_pushfstring(L, "module '%s' must return a value", name.c_str());
        ok = false;
    }
    if (!ok) {
        // It may be tried again.
        lua_pushnil(L);
        lua_setfield(L, -3, real);
        free(real);
        lua_error(L);
    }
    lua_pushvalue(L, -1);
    lua_setfield(L, -3, real);
    free(real);
    return 1;
}
static int l_loadstring(lua_State* L) {
    size_t len;
    const char* s = luaL_checklstring(L, 1, &len);
    if (compile(L, std::string(s, len), luaL_optstring(L, 2, "loadstring"))) return 1;
    lua_pushnil(L);
    lua_insert(L, -2);
    return 2;
}

// Run the compiled chunk on top of the stack.
static bool run(lua_State* L, int args, int results) {
    lua_pushcfunction(L, traceback, "traceback");
    int handler = lua_gettop(L) - args - 1;
    lua_insert(L, handler);
    bool ok = lua_pcall(L, args, results, handler) == 0;
    flush();
    if (!ok) dprintf(2, "%s", lua_tostring(L, -1)), dprintf(2, "\n");
    lua_remove(L, handler);
    return ok;
}
static int interact(lua_State* L) {
    std::string line;
    for (;;) {
        put("> ", 2);
        flush();
        if (!input(line)) return 0;
        if (line.empty()) continue;
        if (!compile(L, "return " + line, "stdin")) {
            lua_pop(L, 1);
            if (!compile(L, line, "stdin")) {
                dprintf(2, "%s\n", lua_tostring(L, -1));
                lua_settop(L, 0);
                continue;
            }
        }
        if (run(L, 0, LUA_MULTRET) && lua_gettop(L)) {
            lua_getglobal(L, "print");
            lua_insert(L, 1);
            lua_pcall(L, lua_gettop(L) - 1, 0, 0);
        }
        lua_settop(L, 0);
    }
}

int main(int argc, char** argv) {
    terminal = isatty(1);
    lua_State* L = luaL_newstate();
    if (!L) return 1;
    luaL_openlibs(L);
    static const luaL_Reg globals[] = {{"print", l_print}, {"write", l_write}, {"read", l_read}, {"sleep", l_sleep},
        {"exit", l_exit}, {"sh", l_sh}, {"require", l_require}, {"loadstring", l_loadstring}, {nullptr, nullptr}};
    for (const luaL_Reg* g = globals; g->name; g++) {
        lua_pushcfunction(L, g->func, g->name);
        lua_setglobal(L, g->name);
    }
    static const luaL_Reg fs[] = {{"read", fs_read}, {"write", fs_write}, {"append", fs_append}, {"list", fs_list}, {"kind", fs_kind},
        {"mkdir", fs_mkdir}, {"remove", fs_remove}, {"rename", fs_rename}, {nullptr, nullptr}};
    luaL_register(L, "fs", fs);
    lua_pop(L, 1);

    std::string source, name = "stdin";
    int first = 2;
    if (argc > 2 && !strcmp(argv[1], "-e")) source = argv[2], name = "-e", first = 3;
    else if (argc > 1) {
        name = argv[1];
        if (!load(argv[1], source)) { dprintf(2, "luau: %s: %s\n", argv[1], strerror(errno)); return 1; }
    } else if (isatty(0)) return interact(L);
    else slurp(0, source);
    if (!compile(L, source, name)) { dprintf(2, "%s\n", lua_tostring(L, -1)); return 1; }
    for (int i = first; i < argc; i++) lua_pushstring(L, argv[i]);
    return run(L, argc > first ? argc - first : 0, 0) ? 0 : 1;
}
