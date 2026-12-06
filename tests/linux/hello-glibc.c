#include <dirent.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/utsname.h>
#include <unistd.h>

/* Files through glibc: fopen/fprintf/fgets, mkdir, chdir, getcwd, stat,
 * rename, readdir and unlink on IRON OS's file tree. */
static void files(void) {
    char line[128], cwd[64];
    FILE *os = fopen("/etc/os-release", "r");
    if (!os || !fgets(line, sizeof line, os)) { printf("archivos: fallo os-release\n"); return; }
    fclose(os);
    line[strcspn(line, "\n")] = 0;
    if (mkdir("/tmp/prueba", 0755) || chdir("/tmp/prueba") || !getcwd(cwd, sizeof cwd)) {
        printf("archivos: fallo directorio\n"); return;
    }
    FILE *out = fopen("nota.txt", "w");
    fprintf(out, "línea %d\n", 42);
    fclose(out);
    rename("nota.txt", "final.txt");
    struct stat st;
    stat("final.txt", &st);
    FILE *in = fopen("/tmp/prueba/final.txt", "r");
    char back[32] = "";
    fgets(back, sizeof back, in);
    fclose(in);
    back[strcspn(back, "\n")] = 0;
    int entries = 0;
    DIR *dir = opendir(".");
    for (struct dirent *e; (e = readdir(dir));) entries++;
    closedir(dir);
    unlink("final.txt");
    int gone = access("final.txt", F_OK) != 0;
    printf("archivos: %s cwd=%s tamaño=%ld leído=\"%s\" entradas=%d borrado=%s\n",
           line, cwd, (long)st.st_size, back, entries, gone ? "sí" : "no");
}

int main(int argc, char **argv) {
    struct utsname u;
    uname(&u);
    char *buffer = malloc(100000);
    strcpy(buffer, "malloc ok");
    printf("Hola desde glibc estático en IRON OS (ñ€😀)\n");
    printf("argv[0]=%s argc=%d sistema=%s máquina=%s %s\n", argv[0], argc, u.sysname, u.machine, buffer);
    free(buffer);
    files();
    return 7;
}
