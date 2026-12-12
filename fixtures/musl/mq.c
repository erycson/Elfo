// POSIX message queues: priority, blocking, timeout, notification, unlink, poll and fork.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <mqueue.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#include <pthread.h>

static int errors;
static void check(const char *name, int ok) {
    printf("%s %s", name, ok ? "ok" : "FAILED");
    if (!ok) printf(": %s", strerror(errno));
    printf("\n");
    fflush(stdout);
    errors += !ok;
}

static volatile int notices;
static volatile long seen_value;
static void notify_thread(union sigval v) { seen_value = (long)v.sival_int; notices++; }

static volatile int signals_seen;
static void handler(int s) { signals_seen++; }

int main(void) {
    struct mq_attr at = {.mq_maxmsg = 3, .mq_msgsize = 32};
    check("absent", mq_open("/elfo_mq", O_RDWR, 0600, 0) == (mqd_t)-1 && errno == ENOENT);
    mqd_t q = mq_open("/elfo_mq", O_CREAT | O_EXCL | O_RDWR, 0600, &at);
    check("open", q != (mqd_t)-1);
    check("excl", mq_open("/elfo_mq", O_CREAT | O_EXCL | O_RDWR, 0600, &at) == (mqd_t)-1 && errno == EEXIST);
    struct mq_attr read_attr;
    check("getattr", mq_getattr(q, &read_attr) == 0 && read_attr.mq_maxmsg == 3 && read_attr.mq_msgsize == 32 && read_attr.mq_curmsgs == 0);

    check("send1", mq_send(q, "low", 4, 1) == 0);
    check("send2", mq_send(q, "high", 5, 9) == 0);
    check("send3", mq_send(q, "medium", 7, 5) == 0);
    check("curmsgs", mq_getattr(q, &read_attr) == 0 && read_attr.mq_curmsgs == 3);
    check("big", mq_send(q, "x", 33, 0) == -1 && errno == EMSGSIZE);
    char b[32];
    unsigned prio;
    check("small_buffer", mq_receive(q, b, 8, &prio) == -1 && errno == EMSGSIZE);
    check("recv_high", mq_receive(q, b, 32, &prio) == 5 && prio == 9 && !strcmp(b, "high"));
    check("recv_medium", mq_receive(q, b, 32, &prio) == 7 && prio == 5 && !strcmp(b, "medium"));
    check("recv_low", mq_receive(q, b, 32, &prio) == 4 && prio == 1 && !strcmp(b, "low"));
    // Same priority: arrival order.
    mq_send(q, "a", 2, 4);
    mq_send(q, "b", 2, 4);
    mq_receive(q, b, 32, 0);
    check("fifo_within_priority", !strcmp(b, "a"));
    mq_receive(q, b, 32, 0);

    // Timeout on an empty queue.
    struct timespec t;
    clock_gettime(CLOCK_REALTIME, &t);
    t.tv_nsec += 100000000;
    if (t.tv_nsec >= 1000000000) { t.tv_sec++; t.tv_nsec -= 1000000000; }
    check("timedreceive", mq_timedreceive(q, b, 32, 0, &t) == -1 && errno == ETIMEDOUT);
    // Full queue with timeout.
    mq_send(q, "1", 2, 0);
    mq_send(q, "2", 2, 0);
    mq_send(q, "3", 2, 0);
    clock_gettime(CLOCK_REALTIME, &t);
    t.tv_nsec += 100000000;
    if (t.tv_nsec >= 1000000000) { t.tv_sec++; t.tv_nsec -= 1000000000; }
    check("timedsend", mq_timedsend(q, "4", 2, 0, &t) == -1 && errno == ETIMEDOUT);
    mq_receive(q, b, 32, 0);
    mq_receive(q, b, 32, 0);
    mq_receive(q, b, 32, 0);

    // Between processes: the parent waits, the child sends.
    pid_t f = fork();
    if (f == 0) {
        usleep(150000);
        mq_send(q, "by child", 9, 2);
        _exit(0);
    }
    check("recv_blocks", mq_receive(q, b, 32, &prio) == 9 && !strcmp(b, "by child") && prio == 2);
    waitpid(f, 0, 0);
    // The child empties a full queue that was blocking the parent.
    mq_send(q, "1", 2, 0);
    mq_send(q, "2", 2, 0);
    mq_send(q, "3", 2, 0);
    f = fork();
    if (f == 0) {
        usleep(150000);
        char c[32];
        mq_receive(q, c, 32, 0);
        _exit(0);
    }
    check("send_blocks", mq_send(q, "4", 2, 0) == 0);
    waitpid(f, 0, 0);
    for (int i = 0; i < 3; i++) mq_receive(q, b, 32, 0);

    // poll
    struct pollfd pf = {q, POLLIN, 0};
    check("poll_empty", poll(&pf, 1, 0) == 0);
    mq_send(q, "p", 2, 0);
    check("poll_full", poll(&pf, 1, 0) == 1 && (pf.revents & POLLIN));
    mq_receive(q, b, 32, 0);

    // Signal notification: fires once, on the first message of an empty queue.
    signal(SIGUSR1, handler);
    struct sigevent sev = {.sigev_notify = SIGEV_SIGNAL, .sigev_signo = SIGUSR1};
    check("notify", mq_notify(q, &sev) == 0);
    check("notify_busy", mq_notify(q, &sev) == -1 && errno == EBUSY);
    mq_send(q, "n", 2, 0);
    usleep(50000);
    check("notify_signal", signals_seen == 1);
    mq_send(q, "m", 2, 0);
    usleep(50000);
    check("notify_once", signals_seen == 1);
    mq_receive(q, b, 32, 0);
    mq_receive(q, b, 32, 0);

    // Non-blocking.
    mqd_t nb = mq_open("/elfo_mq", O_RDWR | O_NONBLOCK, 0, 0);
    check("nonblock_open", nb != (mqd_t)-1);
    check("nonblock_empty", mq_receive(nb, b, 32, 0) == -1 && errno == EAGAIN);
    mq_send(nb, "1", 2, 0);
    mq_send(nb, "2", 2, 0);
    mq_send(nb, "3", 2, 0);
    check("nonblock_full", mq_send(nb, "4", 2, 0) == -1 && errno == EAGAIN);
    mq_close(nb);

    // Read-only does not write.
    mqd_t ro = mq_open("/elfo_mq", O_RDONLY, 0, 0);
    check("rdonly_send", mq_send(ro, "x", 2, 0) == -1 && errno == EBADF);
    mq_close(ro);

    // unlink: the name vanishes, the descriptor remains valid, and the name can be reused.
    check("unlink", mq_unlink("/elfo_mq") == 0);
    check("unlink_again", mq_unlink("/elfo_mq") == -1 && errno == ENOENT);
    check("after_unlink", mq_receive(q, b, 32, 0) == 2 && !strcmp(b, "1"));
    mqd_t fresh = mq_open("/elfo_mq", O_CREAT | O_RDWR, 0600, 0);
    check("name_reused", fresh != (mqd_t)-1 && mq_getattr(fresh, &read_attr) == 0 && read_attr.mq_curmsgs == 0 && read_attr.mq_maxmsg == 10);
    mq_close(fresh);
    mq_unlink("/elfo_mq");
    // SIGEV_THREAD: the function runs on a new thread, once, with the request's value.
    mqd_t nt = mq_open("/elfo_mq_t", O_CREAT | O_RDWR, 0600, &at);
    struct sigevent st = {.sigev_notify = SIGEV_THREAD, .sigev_notify_function = notify_thread};
    st.sigev_value.sival_int = 77;
    check("notify_thread", mq_notify(nt, &st) == 0);
    mq_send(nt, "x", 2, 0);
    for (int i = 0; i < 200 && !notices; i++) usleep(10000);
    check("thread_called", notices == 1 && seen_value == 77);
    mq_send(nt, "y", 2, 0);
    usleep(50000);
    check("thread_once", notices == 1);
    // Another process sends the message: the notification reaches the registrant.
    mq_receive(nt, b, 32, 0);
    mq_receive(nt, b, 32, 0);
    notices = 0;
    check("notify_thread2", mq_notify(nt, &st) == 0);
    pid_t child_mq = fork();
    if (child_mq == 0) { mq_send(nt, "z", 2, 0); _exit(0); }
    for (int i = 0; i < 300 && !notices; i++) usleep(10000);
    check("thread_from_other_process", notices == 1 && seen_value == 77);
    waitpid(child_mq, 0, 0);
    // Cancelling frees the thread without calling the function.
    mq_receive(nt, b, 32, 0);
    notices = 0;
    check("notify_thread3", mq_notify(nt, &st) == 0);
    check("cancel", mq_notify(nt, 0) == 0);
    usleep(50000);
    check("cancelled_without_call", notices == 0);
    mq_close(nt);
    mq_unlink("/elfo_mq_t");
    check("close", mq_close(q) == 0);
    check("close_again", mq_close(q) == -1 && errno == EBADF);
    printf("end %d\n", errors);
    return errors != 0;
}
