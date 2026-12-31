// Guest probe for bench-kernel.py. Never installed on the release image.
#define _GNU_SOURCE
#include <fcntl.h>
#include <linux/sched.h>
#include <linux/sched/types.h>
#include <sched.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/timerfd.h>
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

static void pin(int cpu)
{
    cpu_set_t mask;
    CPU_ZERO(&mask);
    CPU_SET(cpu, &mask);
    CHECK(sched_setaffinity(0, sizeof(mask), &mask) == 0 && sched_getcpu() == cpu);
}

// Wake on a 120 Hz schedule. These are timer deadlines, not rendered frames.
static int64_t wake_at(int64_t start, int i, int timer)
{
    int64_t deadline = start + (i + 1) * 1000000000LL / 120;
    struct timespec target = {.tv_sec = deadline / 1000000000, .tv_nsec = deadline % 1000000000};
    if (timer < 0) {
        CHECK(clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &target, NULL) == 0);
    } else {
        // Gamescope's default Wayland backend arms a one-shot timerfd.
        struct itimerspec spec = {.it_value = target};
        uint64_t expirations;
        CHECK(timerfd_settime(timer, TFD_TIMER_ABSTIME, &spec, NULL) == 0);
        CHECK(read(timer, &expirations, sizeof(expirations)) == sizeof(expirations) && expirations == 1);
    }
    return deadline;
}

static double p95_us(int64_t *late)
{
    qsort(late, 120, sizeof(*late), compare);
    CHECK(late[0] >= 0);
    return late[113] / 1e3;
}

static struct sched_attr fair_attributes(void)
{
    struct sched_attr attr = {0};
    CHECK(syscall(SYS_sched_getattr, 0, &attr, sizeof(attr), 0) == 0);
    CHECK(attr.sched_policy == SCHED_OTHER);
    return attr;
}

// A local client and service exchange a sequence number in both directions.
// Measure either a burst in ms or lateness until a checked reply at 120 Hz.
static double roundtrips(int service_cpu, double *timer_p95_us)
{
    int paced = timer_p95_us != NULL;
    int count = paced ? 120 : 4000;
    int64_t wake[120], late[120];
    struct sched_attr client = fair_attributes();
    int pair[2];
    CHECK(socketpair(AF_UNIX, SOCK_SEQPACKET, 0, pair) == 0);
    pid_t service = fork();
    CHECK(service >= 0);
    if (!service) {
        close(pair[0]);
        if (service_cpu >= 0)
            pin(service_cpu);
        struct sched_attr server = fair_attributes();
        CHECK(server.sched_runtime == client.sched_runtime && server.sched_nice == client.sched_nice);
        for (int i = 0; i < count; i++) {
            int request;
            CHECK(read(pair[1], &request, sizeof(request)) == sizeof(request) && request == i);
            request++;
            CHECK(write(pair[1], &request, sizeof(request)) == sizeof(request));
        }
        _exit(0);
    }
    close(pair[1]);
    int timer = paced ? timerfd_create(CLOCK_MONOTONIC, 0) : -1;
    CHECK(!paced || timer >= 0);
    int64_t start = now_ns();
    for (int i = 0; i < count; i++) {
        int64_t deadline = paced ? wake_at(start, i, timer) : 0;
        if (paced)
            wake[i] = now_ns() - deadline;
        int reply;
        CHECK(write(pair[0], &i, sizeof(i)) == sizeof(i));
        CHECK(read(pair[0], &reply, sizeof(reply)) == sizeof(reply) && reply == i + 1);
        if (paced)
            late[i] = now_ns() - deadline;
    }
    double elapsed_ms = (now_ns() - start) / 1e6;
    if (paced) {
        close(timer);
        *timer_p95_us = p95_us(wake);
    }
    close(pair[0]);
    int status;
    CHECK(waitpid(service, &status, 0) == service && WIFEXITED(status) && WEXITSTATUS(status) == 0);
    return paced ? p95_us(late) : elapsed_ms;
}

static double wake_p95_us(void)
{
    int64_t late[120];
    int64_t start = now_ns();
    for (int i = 0; i < 120; i++) {
        int64_t deadline = wake_at(start, i, -1);
        late[i] = now_ns() - deadline;
    }
    return p95_us(late);
}

int main(int argc, char **argv)
{
    CHECK(argc == 1 || (argc == 2 && (!strcmp(argv[1], "short") || !strcmp(argv[1], "near"))));
    long cpus = sysconf(_SC_NPROCESSORS_ONLN);
    struct timespec resolution;
    CHECK(sleep(2) == 0);
    CHECK(cpus >= 2 && cpus <= 4 && clock_getres(CLOCK_MONOTONIC, &resolution) == 0);
    puts("IDLE-BEGIN");
    fflush(stdout);
    long long before = local_timers();
    int64_t start = now_ns();
    CHECK(sleep(5) == 0);
    int64_t idle = now_ns() - start;
    long long interrupts = local_timers() - before;
    CHECK(idle >= 5000000000LL && interrupts > 0);
    puts("IDLE-END");
    fflush(stdout);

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

    double wake_us = wake_p95_us();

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

    double ipc_ms = roundtrips(-1, NULL);

    // /tmp is tmpfs. This measures metadata and syscall cost, not disk speed.
    char dir[] = "/tmp/bench.XXXXXX";
    CHECK(mkdtemp(dir) && chdir(dir) == 0);
    start = now_ns();
    for (int i = 0; i < 1000; i++) {
        int fd = open("new", O_CREAT | O_EXCL | O_WRONLY, 0600);
        CHECK(fd >= 0 && write(fd, &i, sizeof(i)) == sizeof(i) && close(fd) == 0);
        CHECK(rename("new", "setting") == 0);
        fd = open("setting", O_RDONLY);
        int saved;
        CHECK(fd >= 0 && read(fd, &saved, sizeof(saved)) == sizeof(saved) && saved == i);
        CHECK(close(fd) == 0);
    }
    double files_ms = (now_ns() - start) / 1e6;
    CHECK(unlink("setting") == 0 && chdir("/") == 0 && rmdir(dir) == 0);

    // MADV_PAGEOUT is advisory. Count pages actually swapped before reading back.
    const size_t length = 32 * 1024 * 1024;
    unsigned char *data = mmap(NULL, length, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    CHECK(data != MAP_FAILED);
    for (size_t i = 0; i < length; i++)
        data[i] = (unsigned char)(i * 29 + (i >> 12));
    CHECK(madvise(data, length, MADV_PAGEOUT) == 0);
    FILE *fp = fopen("/proc/self/status", "r");
    CHECK(fp);
    char line[256];
    long swapped_kb = -1;
    while (fgets(line, sizeof(line), fp))
        if (sscanf(line, "VmSwap: %ld kB", &swapped_kb) == 1)
            break;
    CHECK(fclose(fp) == 0 && swapped_kb >= 0);
    for (size_t i = 0; i < length; i++)
        CHECK(data[i] == (unsigned char)(i * 29 + (i >> 12)));
    CHECK(munmap(data, length) == 0);

    // Compare a local context switch with a cross-vCPU wakeup. Pin only the
    // two test processes, after all the normal scheduler measurements.
    pin(0);
    double same_ms = roundtrips(0, NULL);
    double cross_ms = roundtrips(1, NULL);

    // Repeat with competition on every online CPU. Each worker signals after
    // pinning, stays runnable until stopped, and must accrue actual CPU time.
    CHECK(setgid(770) == 0 && setuid(770) == 0 && geteuid() == 770);
    struct sched_attr normal = fair_attributes();
    CHECK(normal.sched_runtime > 250001);
    puts("LOAD-BEGIN");
    fflush(stdout);
    start = now_ns();
    int ready[2];
    CHECK(pipe(ready) == 0);
    for (int i = 0; i < cpus; i++) {
        workers[i] = fork();
        CHECK(workers[i] >= 0);
        if (!workers[i]) {
            pin(i);
            int64_t limit = now_ns() + 60000000000LL;
            CHECK(write(ready[1], "x", 1) == 1);
            while (now_ns() < limit) {}
            _exit(1);
        }
    }
    close(ready[1]);
    char started;
    for (int i = 0; i < cpus; i++)
        CHECK(read(ready[0], &started, 1) == 1);
    close(ready[0]);
    // Request a shorter fair-scheduler slice only for the foreground pair.
    // The already-running competitors retain their normal slice and nice value.
    struct sched_attr attr = normal;
    if (argc == 2) {
        // PREEMPT_SHORT compares slices strictly. Isolate that boundary from
        // the effect of reducing the slice itself by almost an order of magnitude.
        attr.sched_runtime = !strcmp(argv[1], "short") ? 250000 : normal.sched_runtime - 1;
        attr.sched_flags = SCHED_FLAG_KEEP_POLICY;
        CHECK(syscall(SYS_sched_setattr, 0, &attr, 0) == 0);
        struct sched_attr applied = fair_attributes();
        CHECK(applied.sched_runtime == attr.sched_runtime && applied.sched_nice == normal.sched_nice);
    }
    double busy_wake_us = wake_p95_us();
    double timer_us;
    double busy_reply_us = roundtrips(1, &timer_us);
    double busy_ipc_ms = roundtrips(1, NULL);
    int64_t worker_us = 0;
    long switches = 0;
    for (int i = 0; i < cpus; i++) {
        struct rusage usage;
        int status;
        CHECK(kill(workers[i], SIGTERM) == 0);
        CHECK(wait4(workers[i], &status, 0, &usage) == workers[i]);
        CHECK(WIFSIGNALED(status) && WTERMSIG(status) == SIGTERM);
        CHECK(usage.ru_utime.tv_sec || usage.ru_utime.tv_usec || usage.ru_stime.tv_sec || usage.ru_stime.tv_usec);
        worker_us += usage.ru_utime.tv_sec * 1000000LL + usage.ru_utime.tv_usec;
        switches += usage.ru_nivcsw;
    }
    double worker_pct = worker_us * 100000.0 / ((now_ns() - start) * cpus);
    printf("kernel-bench {\"cpus\":%ld,\"resolution_ns\":%ld,\"local_timers_s\":%.2f,"
           "\"sleep100_us\":%.2f,\"sleep100_p95_us\":%.2f,\"late120hz_p95_us\":%.2f,"
           "\"shell50_ms\":%.2f,\"four_workers_ms\":%.2f,\"ipc4000_ms\":%.2f,"
           "\"ipc_same_ms\":%.2f,\"ipc_cross_ms\":%.2f,"
           "\"busy_late120hz_p95_us\":%.2f,\"busy_ipc_cross_ms\":%.2f,"
           "\"busy_timerfd120hz_p95_us\":%.2f,\"busy_reply120hz_p95_us\":%.2f,\"busy_slice_ns\":%llu,"
           "\"worker_user_pct\":%.2f,\"worker_preemptions\":%ld,"
           "\"tmpfs1000_ms\":%.2f,\"swapped_kb\":%ld}\n",
           cpus, resolution.tv_nsec, interrupts * 1e9 / idle, elapsed[250] / 1e3,
           elapsed[475] / 1e3, wake_us, shell_ms, work_ms, ipc_ms, same_ms, cross_ms,
           busy_wake_us, busy_ipc_ms, timer_us, busy_reply_us, attr.sched_runtime, worker_pct, switches, files_ms, swapped_kb);
    return 0;
}
