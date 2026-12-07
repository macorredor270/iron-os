#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/utsname.h>
#include <sys/wait.h>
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

static void pipes(void) {
    int pfd[2];
    if (pipe2(pfd, O_NONBLOCK | O_CLOEXEC) != 0) {
        printf("pipes: fallo pipe2\n");
        return;
    }
    int clo = fcntl(pfd[0], F_GETFD);
    struct stat st;
    if (clo != FD_CLOEXEC || fstat(pfd[0], &st) != 0 || !S_ISFIFO(st.st_mode)) {
        printf("pipes: fallo stat/clo=%d mode=%o\n", clo, (unsigned)st.st_mode);
        return;
    }
    if (write(pfd[1], "hola-tubo", 9) != 9) {
        printf("pipes: fallo write\n");
        return;
    }
    int avail = 0;
    if (ioctl(pfd[0], FIONREAD, &avail) != 0 || avail != 9) {
        printf("pipes: fallo FIONREAD=%d\n", avail);
        return;
    }
    struct pollfd pfds[2] = {
        { .fd = pfd[0], .events = POLLIN, .revents = 0 },
        { .fd = pfd[1], .events = POLLOUT, .revents = 0 },
    };
    if (poll(pfds, 2, 0) != 2 || pfds[0].revents != POLLIN || pfds[1].revents != POLLOUT) {
        printf("pipes: fallo poll %d/%d\n", pfds[0].revents, pfds[1].revents);
        return;
    }
    int dupw = dup(pfd[1]);
    close(pfd[1]);
    char buf[16] = "";
    ssize_t n = read(pfd[0], buf, sizeof buf);
    int eagain_ok = (read(pfd[0], buf, sizeof buf) == -1 && errno == EAGAIN);
    close(dupw);
    int eof_ok = (read(pfd[0], buf, sizeof buf) == 0);
    close(pfd[0]);
    int p2[2];
    int epipe_ok = 0;
    if (pipe(p2) == 0) {
        close(p2[0]);
        epipe_ok = (write(p2[1], "x", 1) == -1 && errno == EPIPE);
        close(p2[1]);
    }
    printf("pipes: leído=\"%.*s\" eagain=%s eof=%s epipe=%s\n",
           (int)n, buf,
           eagain_ok ? "sí" : "no",
           eof_ok ? "sí" : "no",
           epipe_ok ? "sí" : "no");
}

static void fork_exec_wait(void) {
    int pfd[2];
    if (pipe2(pfd, O_CLOEXEC) != 0) {
        printf("fork: fallo pipe2\n");
        return;
    }
    pid_t self = getpid();
    volatile int shared = 10;
    pid_t pid = fork();
    if (pid < 0) {
        printf("fork: fallo fork\n");
        close(pfd[0]);
        close(pfd[1]);
        return;
    }
    if (pid == 0) {
        shared = 77;
        if (getppid() != self) _exit(91);
        if (dup2(pfd[1], STDOUT_FILENO) < 0) _exit(92);
        char *const args[] = {"/bin/uname", "-m", NULL};
        execv("/bin/uname", args);
        _exit(93);
    }
    close(pfd[1]);
    char buf[64] = "";
    size_t total = 0;
    while (total + 1 < sizeof buf) {
        ssize_t n = read(pfd[0], buf + total, sizeof buf - 1 - total);
        if (n <= 0) break;
        total += (size_t)n;
    }
    close(pfd[0]);
    buf[strcspn(buf, "\r\n")] = 0;
    int status = 0;
    pid_t got = waitpid(pid, &status, 0);
    int child_exit = (got == pid && WIFEXITED(status)) ? WEXITSTATUS(status) : -1;

    /* Also test _exit without exec (plain fork + waitpid). */
    pid_t pid2 = fork();
    if (pid2 == 0) _exit(19);
    int status2 = 0;
    pid_t got2 = waitpid(pid2, &status2, 0);
    int plain_exit = (got2 == pid2 && WIFEXITED(status2)) ? WEXITSTATUS(status2) : -1;

    printf("fork: hijo=\"%s\" exit=%d isolated=%s plain=%d\n",
           buf, child_exit, shared == 10 ? "sí" : "no", plain_exit);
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
    pipes();
    fork_exec_wait();
    return 7;
}
