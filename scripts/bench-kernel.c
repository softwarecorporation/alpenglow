// Guest probe for bench-kernel.py. Never installed on the release image.
#define _POSIX_C_SOURCE 200809L
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define CHECK(expr) do { if (!(expr)) { fprintf(stderr, "probe failed: %s\n", #expr); exit(1); } } while (0)

static int64_t now_ns(void)
{
    struct timespec t;
    CHECK(clock_gettime(CLOCK_MONOTONIC, &t) == 0);
    return (int64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}

static long long local_timers(void)
{
    FILE *fp = fopen("/proc/interrupts", "r");
    CHECK(fp);
    char line[4096];
    long long sum = 0;
    while (fgets(line, sizeof(line), fp)) {
        char *p = strstr(line, "LOC:");
        if (!p)
            continue;
        p += 4;
        for (;;) {
            char *end;
            sum += strtoll(p, &end, 10);
            if (p == end)
                break;
            p = end;
        }
        break;
    }
    fclose(fp);
    CHECK(sum > 0);
    return sum;
}

static int compare(const void *a, const void *b)
{
    int64_t x = *(const int64_t *)a, y = *(const int64_t *)b;
    return (x > y) - (x < y);
}

int main(void)
{
    long cpus = sysconf(_SC_NPROCESSORS_ONLN);
    struct timespec resolution;
    CHECK(sleep(2) == 0);
    CHECK(cpus > 0 && clock_getres(CLOCK_MONOTONIC, &resolution) == 0);
    long long before = local_timers();
    int64_t start = now_ns();
    CHECK(sleep(5) == 0);
    int64_t idle = now_ns() - start;
    long long interrupts = local_timers() - before;
    CHECK(idle >= 5000000000LL && interrupts > 0);

    // Measure elapsed sleep, including scheduler delay, not just clock resolution.
    struct timespec request = {.tv_nsec = 100000};
    int64_t elapsed[501];
    for (size_t i = 0; i < 501; i++) {
        start = now_ns();
        CHECK(nanosleep(&request, NULL) == 0);
        elapsed[i] = now_ns() - start;
        CHECK(elapsed[i] >= request.tv_nsec);
    }
    qsort(elapsed, 501, sizeof(*elapsed), compare);

    // Wake on a 120 Hz schedule. These are timer deadlines, not rendered frames.
    int64_t late[120];
    start = now_ns();
    for (int i = 0; i < 120; i++) {
        int64_t deadline = start + (i + 1) * 1000000000LL / 120;
        struct timespec target = {.tv_sec = deadline / 1000000000, .tv_nsec = deadline % 1000000000};
        CHECK(clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &target, NULL) == 0);
        late[i] = now_ns() - deadline;
        CHECK(late[i] >= 0);
    }
    qsort(late, 120, sizeof(*late), compare);

    // Include program startup and reading system files, not just CPU throughput.
    start = now_ns();
    for (int i = 0; i < 50; i++) {
        pid_t child = fork();
        CHECK(child >= 0);
        if (!child) {
            execl("/bin/sh", "sh", "-c", "read name rest < /proc/version && test \"$name\" = Linux",
                  (char *)NULL);
            _exit(127);
        }
        int status;
        CHECK(waitpid(child, &status, 0) == child && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    }
    double shell_ms = (now_ns() - start) / 1e6;

    // Four independent dependency chains do exactly the same work at both CPU limits.
    pid_t workers[4];
    start = now_ns();
    for (int i = 0; i < 4; i++) {
        workers[i] = fork();
        CHECK(workers[i] >= 0);
        if (!workers[i]) {
            uint32_t x = 77;
            for (int j = 0; j < 40000000; j++)
                x = (x * 1664525u + 1013904223u) ^ (x >> 9);
            _exit(x == 0x95045ad7u ? 0 : 1);
        }
    }
    for (int i = 0; i < 4; i++) {
        int status;
        CHECK(waitpid(workers[i], &status, 0) == workers[i]);
        CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    }
    double work_ms = (now_ns() - start) / 1e6;
    printf("kernel-bench {\"cpus\":%ld,\"resolution_ns\":%ld,\"local_timers_s\":%.2f,"
           "\"sleep100_us\":%.2f,\"sleep100_p95_us\":%.2f,\"late120hz_p95_us\":%.2f,"
           "\"shell50_ms\":%.2f,\"four_workers_ms\":%.2f}\n",
           cpus, resolution.tv_nsec, interrupts * 1e9 / idle, elapsed[250] / 1e3,
           elapsed[475] / 1e3, late[113] / 1e3, shell_ms, work_ms);
    return 0;
}
