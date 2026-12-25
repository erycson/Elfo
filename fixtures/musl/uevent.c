/* The udev monitor of a container: the socket opens, binds and takes its options, and no event
 * ever arrives. */
#include <errno.h>
#include <linux/filter.h>
#include <linux/netlink.h>
#include <poll.h>
#include <stdio.h>
#include <string.h>
#include <sys/epoll.h>
#include <sys/socket.h>
#include <unistd.h>

int main(void) {
    int s = socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC | SOCK_NONBLOCK, NETLINK_KOBJECT_UEVENT);
    if (s < 0) {
        printf("socket: %s\n", strerror(errno));
        return 1;
    }
    struct sock_filter accept = {BPF_RET | BPF_K, 0, 0, 0xffffffff};
    struct sock_fprog filter = {1, &accept};
    printf("filter=%d\n", setsockopt(s, SOL_SOCKET, SO_ATTACH_FILTER, &filter, sizeof filter));
    struct sockaddr_nl a = {.nl_family = AF_NETLINK, .nl_groups = 1};
    printf("bind=%d\n", bind(s, (void *)&a, sizeof a));
    socklen_t n = sizeof a;
    int got = getsockname(s, (void *)&a, &n);
    printf("name=%d family=%d pid=%d\n", got, a.nl_family, a.nl_pid != 0);
    int on = 1, size = 1 << 20;
    printf("passcred=%d\n", setsockopt(s, SOL_SOCKET, SO_PASSCRED, &on, sizeof on));
    printf("rcvbuf=%d\n", setsockopt(s, SOL_SOCKET, SO_RCVBUF, &size, sizeof size));
    int group = 2;
    printf("member=%d\n",
           setsockopt(s, 270 /* SOL_NETLINK */, NETLINK_ADD_MEMBERSHIP, &group, sizeof group));
    struct pollfd p = {s, POLLIN, 0};
    printf("poll=%d\n", poll(&p, 1, 200));
    int e = epoll_create1(0);
    struct epoll_event ev = {.events = EPOLLIN};
    epoll_ctl(e, EPOLL_CTL_ADD, s, &ev);
    printf("epoll=%d\n", epoll_wait(e, &ev, 1, 200));
    char buf[64];
    printf("recv=%zd %s\n", recv(s, buf, sizeof buf, 0), errno == EAGAIN ? "EAGAIN" : strerror(errno));
    close(s);
    return 0;
}
