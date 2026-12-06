#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/utsname.h>
int main(int argc, char **argv) {
    struct utsname u;
    uname(&u);
    char *buffer = malloc(100000);
    strcpy(buffer, "malloc ok");
    printf("Hola desde glibc estático en IRON OS (ñ€😀)\n");
    printf("argv[0]=%s argc=%d sistema=%s máquina=%s %s\n", argv[0], argc, u.sysname, u.machine, buffer);
    free(buffer);
    return 7;
}
