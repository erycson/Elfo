// What `setpriv`/`gosu` do to leave root and keep capabilities for a moment.
#define _GNU_SOURCE
#include <errno.h>
#include <grp.h>
#include <linux/capability.h>
#include <stdio.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#include <unistd.h>

static unsigned effective(unsigned *permitted) {
    struct __user_cap_header_struct h = {_LINUX_CAPABILITY_VERSION_3, 0};
    struct __user_cap_data_struct d[2];
    syscall(SYS_capget, &h, d);
    if (permitted) *permitted = d[0].permitted;
    return d[0].effective;
}

int main(void) {
    int kept = prctl(PR_SET_KEEPCAPS, 1, 0, 0, 0);
    int bits = prctl(PR_GET_SECUREBITS, 0, 0, 0, 0);
    int uid = syscall(SYS_setresuid, 999, 999, 999);
    unsigned permitted, now = effective(&permitted);
    printf("keep %d bits %d uid %d eff %d prm %d\n", kept, bits, uid, now != 0, permitted != 0);
    int before = syscall(SYS_setresgid, 999, 999, 999);
    struct __user_cap_header_struct h = {_LINUX_CAPABILITY_VERSION_3, 0};
    struct __user_cap_data_struct d[2];
    syscall(SYS_capget, &h, d);
    d[0].effective = d[0].permitted;
    d[1].effective = d[1].permitted;
    syscall(SYS_capset, &h, d);
    int groups = syscall(SYS_setgroups, 0, 0);
    int gid = syscall(SYS_setresgid, 999, 999, 999);
    int ambient = prctl(PR_CAP_AMBIENT, PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0);
    printf("gid %d then %d groups %d ambient %d uid %d\n", before, gid, groups, ambient, (int)getuid());
    return 0;
}
