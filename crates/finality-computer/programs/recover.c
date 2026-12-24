/* /bin/recover: lists the world's lost disks and copies their files here. The host decides who may
   (src/kernel.rs, Disks); this only asks. */
#include <errno.h>
#include <stdio.h>
#include <string.h>
__attribute__((import_module("os"), import_name("disk"))) int h_disk(int index, char *out, int max);
__attribute__((import_module("os"), import_name("recover"))) int h_recover(const char *id, const char *dir, char *out, int max);

static char text[512];
static int failed(void) { fflush(stdout); fprintf(stderr, "recover: %s\n", text); return 1; }

static int list(int all) {
    int count, shown = 0, hidden = 0;
    /* The game looks for the computers between two ticks. */
    while ((count = h_disk(-1, text, sizeof text)) == -EAGAIN) if (usleep(50000) < 0) return 130;
    if (count < 0) return failed();
    for (int i = 0; i < count; i++) {
        int kind = h_disk(i, text, sizeof text);
        if (kind < 0) return failed();
        if (kind == 1 || all) { shown++; puts(text); fflush(stdout); }
        else hidden++;
    }
    if (!shown) puts("No lost disks.");
    if (hidden) printf("(%d more, in use or empty: recover -a)\n", hidden);
    if (shown) puts("Copy one's files with: recover ID [DIRECTORY]");
    return 0;
}
int main(int argc, char **argv) {
    if (argc == 1) return list(0);
    if (argc == 2 && !strcmp(argv[1], "-a")) return list(1);
    size_t n = strlen(argv[1]);
    if (argc > 3 || n < 4 || n > 32 || strspn(argv[1], "0123456789abcdef") != n) {
        fputs("usage: recover [-a]            list lost disks, or all\n"
              "       recover ID [DIRECTORY]  copy a disk's files, by default to ./lost-ID\n", stderr);
        return 2;
    }
    char name[64], from[512], dir[512];
    snprintf(name, sizeof name, "lost-%s", argv[1]);
    const char *to = argc == 3 ? argv[2] : name;
    if (!getcwd(from, sizeof from)) { perror("recover"); return 1; }
    int made = !mkdir(to, 0777);
    if (chdir(to) || !getcwd(dir, sizeof dir)) { fprintf(stderr, "recover: %s: %s\n", to, strerror(errno)); return 1; }
    if (h_recover(argv[1], dir, text, sizeof text) < 0) {
        if (made && !chdir(from)) rmdir(dir);
        return failed();
    }
    printf("Copied to %s. The lost disk itself is unchanged.\n", dir);
    return 0;
}
