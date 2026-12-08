/* H9.2: a dynamically linked program that the real host loader (ld-linux)
 * must relocate and start on IRON OS. glibc is test-only, never shipped. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(int argc, char **argv) {
    char *buffer = malloc(4096);
    strcpy(buffer, "malloc dinámico ok");
    printf("DINAMICO: hola desde ld-linux en IRON OS (ñ€😀)\n");
    printf("DINAMICO: argv[0]=%s argc=%d %s\n", argv[0], argc, buffer);
    free(buffer);
    return 5;
}
