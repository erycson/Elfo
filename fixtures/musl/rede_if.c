// Interfaces de rede vistas pelo convidado: getifaddrs (NETLINK_ROUTE), if_nametoindex e SIOCGIF*.
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <ifaddrs.h>
#include <net/if.h>
#include <netinet/in.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <unistd.h>
#include <linux/netlink.h>
#include <linux/rtnetlink.h>

static int erros;
static void confere(const char *nome, int ok) {
    printf("%s %s%s%s\n", nome, ok ? "ok" : "FALHOU", ok ? "" : ": ", ok ? "" : strerror(errno));
    fflush(stdout);
    erros += !ok;
}

int main(void) {
    struct ifaddrs *lista, *p;
    confere("getifaddrs", getifaddrs(&lista) == 0);
    int lo4 = 0, lo6 = 0, outras = 0;
    for (p = lista; p; p = p->ifa_next) {
        if (!p->ifa_addr) continue;
        if (!strcmp(p->ifa_name, "lo") && p->ifa_addr->sa_family == AF_INET) {
            struct sockaddr_in *a = (void *)p->ifa_addr, *m = (void *)p->ifa_netmask;
            lo4 = a->sin_addr.s_addr == htonl(INADDR_LOOPBACK) && m && m->sin_addr.s_addr == htonl(0xff000000);
            lo4 = lo4 && (p->ifa_flags & IFF_LOOPBACK) && (p->ifa_flags & IFF_UP);
        }
        if (!strcmp(p->ifa_name, "lo") && p->ifa_addr->sa_family == AF_INET6) lo6 = 1;
        if (strncmp(p->ifa_name, "eth", 3) == 0 || strcmp(p->ifa_name, "lo") == 0) continue;
        outras++;  // nome que não é do Linux (vazou do Windows)
    }
    confere("lo_ipv4", lo4);
    confere("lo_ipv6", lo6);
    confere("sem_nomes_do_windows", outras == 0);
    freeifaddrs(lista);

    confere("nametoindex_lo", if_nametoindex("lo") == 1);
    char nome[IF_NAMESIZE] = {0};
    confere("indextoname", if_indextoname(1, nome) && !strcmp(nome, "lo"));
    confere("nametoindex_inexistente", if_nametoindex("nao0") == 0 && errno == ENODEV);

    int s = socket(AF_INET, SOCK_DGRAM, 0);
    struct ifreq r;
    memset(&r, 0, sizeof r);
    strcpy(r.ifr_name, "lo");
    confere("SIOCGIFADDR", ioctl(s, SIOCGIFADDR, &r) == 0 &&
            ((struct sockaddr_in *)&r.ifr_addr)->sin_addr.s_addr == htonl(INADDR_LOOPBACK));
    confere("SIOCGIFNETMASK", ioctl(s, SIOCGIFNETMASK, &r) == 0 &&
            ((struct sockaddr_in *)&r.ifr_netmask)->sin_addr.s_addr == htonl(0xff000000));
    confere("SIOCGIFFLAGS", ioctl(s, SIOCGIFFLAGS, &r) == 0 && (r.ifr_flags & IFF_LOOPBACK));
    confere("SIOCGIFMTU", ioctl(s, SIOCGIFMTU, &r) == 0 && r.ifr_mtu == 65536);
    confere("SIOCGIFINDEX", ioctl(s, SIOCGIFINDEX, &r) == 0 && r.ifr_ifindex == 1);
    strcpy(r.ifr_name, "nao0");
    confere("SIOCGIFINDEX_erro", ioctl(s, SIOCGIFINDEX, &r) == -1 && errno == ENODEV);
    struct ifconf c;
    struct ifreq v[16];
    c.ifc_len = sizeof v;
    c.ifc_req = v;
    int total = 0, achou = 0;
    if (ioctl(s, SIOCGIFCONF, &c) == 0) {
        total = c.ifc_len / sizeof(struct ifreq);
        for (int i = 0; i < total; i++) achou |= !strcmp(v[i].ifr_name, "lo");
    }
    confere("SIOCGIFCONF", total >= 1 && achou);
    confere("ioctl_em_pipe", (pipe((int[2]){0}), ioctl(0, SIOCGIFADDR, &r) == -1));
    close(s);

    // Netlink direto: pedido de links, resposta com RTM_NEWLINK até NLMSG_DONE.
    int n = socket(AF_NETLINK, SOCK_RAW, NETLINK_ROUTE);
    struct { struct nlmsghdr h; struct rtgenmsg g; } q = {{sizeof q, RTM_GETLINK, NLM_F_REQUEST | NLM_F_DUMP, 5, 0}, {AF_UNSPEC}};
    struct sockaddr_nl alvo = {AF_NETLINK};
    confere("netlink_sendto", sendto(n, &q, sizeof q, 0, (void *)&alvo, sizeof alvo) == sizeof q);
    char buf[8192];
    int links = 0, fim = 0;
    while (!fim) {
        int t = recv(n, buf, sizeof buf, 0);
        if (t <= 0) break;
        for (struct nlmsghdr *h = (void *)buf; NLMSG_OK(h, t); h = NLMSG_NEXT(h, t)) {
            if (h->nlmsg_seq != 5) continue;
            if (h->nlmsg_type == NLMSG_DONE) fim = 1;
            else if (h->nlmsg_type == RTM_NEWLINK) links++;
        }
    }
    confere("netlink_links", fim && links >= 1);
    close(n);
    return erros;
}
