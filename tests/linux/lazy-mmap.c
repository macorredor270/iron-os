/* H9.5: anonymous mappings reserve address space without physical frames.
 * V8 reserves its 128 MiB code range and 512 MiB pointer table this way and
 * only commits pages as it touches them. */
#define _GNU_SOURCE
#include <stdio.h>
#include <sys/mman.h>
#include <unistd.h>

int main(void) {
    const size_t reserve = 512ul << 20;
    char *p = mmap(NULL, reserve, PROT_NONE,
                   MAP_PRIVATE | MAP_ANONYMOUS | MAP_NORESERVE, -1, 0);
    if (p == MAP_FAILED) {
        perror("reserve");
        return 1;
    }
    /* Commit two pages in the middle of the reservation. */
    char *a = p + (64ul << 20);
    if (mprotect(a, 8192, PROT_READ | PROT_WRITE) != 0) {
        perror("mprotect");
        return 2;
    }
    a[0] = 42;
    a[4095] = 7;

    /* A second mapping, committed lazily page by page. */
    const size_t len = 128ul << 20;
    char *b = mmap(NULL, len, PROT_READ | PROT_WRITE,
                   MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (b == MAP_FAILED) {
        perror("mmap rw");
        return 3;
    }
    for (size_t i = 0; i < len; i += 1ul << 20)
        b[i] = (char)(i >> 20);
    int sum = 0;
    for (size_t i = 0; i < len; i += 1ul << 20)
        sum += b[i];

    printf("LAZY: reserva=%luMiB commit=%d suma=%d\n",
           (unsigned long)(reserve >> 20), a[0] + a[4095], sum);
    int ok = a[0] == 42 && a[4095] == 7;
    munmap(a, 8192);
    munmap(p, reserve);
    munmap(b, len);
    if (!ok)
        return 4;
    printf("LAZY-FIN\n");
    return 0;
}
