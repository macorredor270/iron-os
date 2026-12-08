/* H9: POSIX threads through the host's glibc (static or dynamic) on IRON OS.
 * Exercises clone(CLONE_SETTLS|CLONE_THREAD), the shared futex ABI, glibc's
 * thread-local storage, mutexes, condition variables and pthread_join.
 * glibc is used only when running tests; it is never part of an IRON image. */
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

#define THREADS 4

static pthread_mutex_t lock = PTHREAD_MUTEX_INITIALIZER;
static pthread_cond_t cond = PTHREAD_COND_INITIALIZER;
static int counter;
static int ready;
static __thread int tls_slot;

static void *worker(void *argument) {
    long id = (long)argument;
    tls_slot = (int)id * 10;
    pthread_mutex_lock(&lock);
    counter += (int)id;
    ready++;
    pthread_cond_signal(&cond);
    pthread_mutex_unlock(&lock);
    return (void *)(id * 100);
}

static void *tls_reader(void *argument) {
    (void)argument;
    /* Each thread must see its own slot, not the creator's. */
    tls_slot = 77;
    usleep(20000);
    return (void *)(long)tls_slot;
}

int main(int argc, char **argv) {
    (void)argc;
    pthread_t threads[THREADS];
    printf("HILOS: inicio pid=%d programa=%s\n", (int)getpid(), argv[0]);

    for (long i = 0; i < THREADS; i++) {
        int error = pthread_create(&threads[i], NULL, worker, (void *)i);
        if (error != 0) {
            printf("HILOS: fallo pthread_create %d=%d\n", (int)i, error);
            return 1;
        }
    }

    /* Wait for every thread through the condition variable (shared futex). */
    pthread_mutex_lock(&lock);
    while (ready < THREADS) {
        if (pthread_cond_wait(&cond, &lock) != 0) {
            printf("HILOS: fallo pthread_cond_wait\n");
            pthread_mutex_unlock(&lock);
            return 1;
        }
    }
    pthread_mutex_unlock(&lock);

    long joined = 0;
    int join_ok = 1;
    for (int i = 0; i < THREADS; i++) {
        void *value = NULL;
        if (pthread_join(threads[i], &value) != 0) join_ok = 0;
        joined += (long)value;
    }

    pthread_t first;
    pthread_create(&first, NULL, tls_reader, NULL);
    long seen = 0;
    pthread_join(first, (void **)&seen);

    /* A timed wait must return ETIMEDOUT instead of hanging. */
    struct timespec deadline;
    clock_gettime(CLOCK_REALTIME, &deadline);
    deadline.tv_nsec += 50000000;
    if (deadline.tv_nsec >= 1000000000) {
        deadline.tv_sec++;
        deadline.tv_nsec -= 1000000000;
    }
    pthread_mutex_lock(&lock);
    int timed = pthread_cond_timedwait(&cond, &lock, &deadline);
    pthread_mutex_unlock(&lock);

    printf("HILOS: creados=%d contador=%d suma_join=%ld join=%s tls=%ld timeout=%s\n",
           THREADS, counter, joined, join_ok ? "sí" : "no",
           seen, timed == ETIMEDOUT ? "sí" : "no");
    printf("HILOS-FIN\n");
    return counter == 6 && ready == THREADS && joined == 600 && join_ok && seen == 77 &&
                   timed == ETIMEDOUT
               ? 0
               : 2;
}
