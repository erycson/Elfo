// eventfd, timerfd, memfd, pidfd, splice, statx, close_range e vizinhos.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <sys/timerfd.h>
#include <sys/uio.h>
#include <sys/wait.h>
#include <unistd.h>

static int erros;

static void confere(const char *nome, int ok) {
    printf("%s %s%s%s\n", nome, ok ? "ok" : "FALHOU", ok ? "" : ": ", ok ? "" : strerror(errno));
    fflush(stdout);
    erros += !ok;
}

static int pronto(int fd, int ms) {
    struct pollfd p = {fd, POLLIN, 0};
    return poll(&p, 1, ms) == 1 && (p.revents & POLLIN);
}

int main(void) {
    uint64_t v = 0;
    int e = eventfd(2, EFD_NONBLOCK);
    confere("eventfd", e >= 0 && pronto(e, 0) && read(e, &v, 8) == 8 && v == 2);
    confere("eventfd_vazio", read(e, &v, 8) == -1 && errno == EAGAIN && !pronto(e, 0));
    int s = eventfd(0, EFD_SEMAPHORE);
    v = 3;
    confere("semaforo", write(s, &v, 8) == 8 && read(s, &v, 8) == 8 && v == 1 && pronto(s, 0));

    // Entre pai e filho: o filho acorda o pai.
    int w = eventfd(0, 0);
    pid_t f = fork();
    if (f == 0) {
        usleep(50000);
        uint64_t u = 7;
        _exit(write(w, &u, 8) != 8);
    }
    confere("eventfd_fork", read(w, &v, 8) == 8 && v == 7);
    waitpid(f, 0, 0);

    int t = timerfd_create(CLOCK_MONOTONIC, 0);
    struct itimerspec its = {{0, 10000000}, {0, 10000000}}, atual;
    confere("timerfd_arma", t >= 0 && timerfd_settime(t, 0, &its, 0) == 0 && timerfd_gettime(t, &atual) == 0 &&
                                atual.it_interval.tv_nsec == 10000000);
    confere("timerfd_le", read(t, &v, 8) == 8 && v >= 1);
    usleep(55000);
    confere("timerfd_conta", pronto(t, 0) && read(t, &v, 8) == 8 && v >= 3);
    int ep = epoll_create1(0);
    struct epoll_event ev = {EPOLLIN, {.fd = t}}, saida;
    confere("timerfd_epoll", epoll_ctl(ep, EPOLL_CTL_ADD, t, &ev) == 0 && epoll_wait(ep, &saida, 1, 1000) == 1 &&
                                 saida.data.fd == t);

    int m = memfd_create("teste", MFD_ALLOW_SEALING);
    confere("memfd", m >= 0 && write(m, "abcdef", 6) == 6 && ftruncate(m, 8192) == 0);
    char *p = mmap(0, 8192, PROT_READ | PROT_WRITE, MAP_SHARED, m, 0);
    confere("memfd_mmap", p != MAP_FAILED && !memcmp(p, "abcdef", 6));
    f = fork();
    if (f == 0) {
        p[0] = 'Z';
        _exit(0);
    }
    waitpid(f, 0, 0);
    char c = 0;
    confere("memfd_fork", pread(m, &c, 1, 0) == 1 && c == 'Z');
    munmap(p, 8192);
    confere("memfd_selo", fcntl(m, F_ADD_SEALS, F_SEAL_SHRINK | F_SEAL_WRITE) == 0 &&
                              ftruncate(m, 0) == -1 && errno == EPERM && write(m, "x", 1) == -1 && errno == EPERM &&
                              mmap(0, 4096, PROT_WRITE, MAP_SHARED, m, 0) == MAP_FAILED);

    f = fork();
    if (f == 0) {
        usleep(50000);
        _exit(5);
    }
    int pf = syscall(SYS_pidfd_open, f, 0);
    siginfo_t si = {0};
    confere("pidfd", pf >= 0 && !pronto(pf, 0) && pronto(pf, 5000) &&
                         waitid(3 /* P_PIDFD */, pf, &si, WEXITED) == 0 && si.si_status == 5);

    int a[2], b[2];
    pipe(a);
    pipe(b);
    write(a[1], "tubo", 4);
    char buf[16] = {0};
    confere("splice", splice(a[0], 0, b[1], 0, 16, 0) == 4 && read(b[0], buf, 16) == 4 && !strcmp(buf, "tubo"));

    unsigned char sx[256];
    confere("statx", syscall(SYS_statx, AT_FDCWD, "/", 0, 0x7ff, sx) == 0 && (*(unsigned short *)(sx + 28) & 0170000) == 0040000);

    char origem[] = "vm", destino[3] = {0};
    struct iovec l = {destino, 2}, r = {origem, 2};
    confere("process_vm", process_vm_readv(getpid(), &l, 1, &r, 1, 0) == 2 && !strcmp(destino, "vm"));
    confere("mlock", mlock(origem, 2) == 0);

    int alto = fcntl(0, F_DUPFD, 600);
    confere("fd_alto", alto == 600);
    confere("close_range", syscall(SYS_close_range, 500, ~0u, 0) == 0 && fcntl(alto, F_GETFD) == -1);
    return erros;
}
