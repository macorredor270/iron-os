/* H9.5: provisions the standard loader layout for dynamically linked programs.
 *
 * IRON OS ships no glibc: tests pass the host's own loader and libraries as
 * boot modules, which land in /bin. This static helper (glibc, test only)
 * creates /lib64, /lib, /lib/x86_64-linux-gnu and /usr/lib and symlinks every
 * /bin/*.so* file into them, so the real ld-linux finds DT_NEEDED libraries
 * through its default search path, exactly like on a Linux system. */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static void make_dir(const char *path) {
    if (mkdir(path, 0755) != 0 && errno != EEXIST) {
        printf("PROVISION: mkdir %s failed (%d)\n", path, errno);
    }
}

static void link_into(const char *dir, const char *name) {
    char target[256];
    char path[320];
    snprintf(target, sizeof target, "/bin/%s", name);
    snprintf(path, sizeof path, "%s/%s", dir, name);
    if (symlink(target, path) != 0 && errno != EEXIST) {
        printf("PROVISION: ln -s %s %s failed (%d)\n", target, path, errno);
    }
}

int main(void) {
    static const char *const dirs[] = {"/lib64", "/lib", "/lib/x86_64-linux-gnu", "/usr/lib"};
    setvbuf(stdout, NULL, _IONBF, 0);
    for (unsigned i = 0; i < sizeof dirs / sizeof dirs[0]; i++) {
        make_dir(dirs[i]);
    }
    DIR *bin = opendir("/bin");
    if (bin == NULL) {
        printf("PROVISION: no /bin (%d)\n", errno);
        return 1;
    }
    int linked = 0;
    struct dirent *entry;
    while ((entry = readdir(bin)) != NULL) {
        if (strstr(entry->d_name, ".so") == NULL) continue;
        for (unsigned i = 0; i < sizeof dirs / sizeof dirs[0]; i++) {
            link_into(dirs[i], entry->d_name);
        }
        linked++;
    }
    closedir(bin);
    printf("PROVISION: %d libraries linked into /lib64 /lib /lib/x86_64-linux-gnu /usr/lib\n", linked);
    printf("PROVISION-FIN\n");
    return 0;
}
