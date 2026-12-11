// /proc: tipos de entrada (DT_LNK) e /proc/self/exe sempre com caminho completo.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int erros;
static void confere(const char *nome, int ok) {
    printf("%s %s", nome, ok ? "ok" : "FALHOU");
    if (!ok) printf(": %s", strerror(errno));
    printf("\n");
    fflush(stdout);
    erros += !ok;
}

static int tipo_em(const char *dir, const char *nome) {
    DIR *d = opendir(dir);
    if (!d) return -1;
    struct dirent *e;
    int t = -1;
    while ((e = readdir(d)))
        if (!strcmp(e->d_name, nome)) t = e->d_type;
    closedir(d);
    return t;
}

int main(int argc, char **argv) {
    char exe[PATH_MAX];
    ssize_t n = readlink("/proc/self/exe", exe, sizeof exe - 1);
    if (n < 0) n = 0;
    exe[n] = 0;
    if (argc > 1 && !strcmp(argv[1], "reexec")) {
        // Chegou por caminho relativo: o link continua completo.
        confere("exe_apos_exec_relativo", exe[0] == '/' && strstr(exe, "proclinks") && !strstr(exe, "./"));
        printf("fim %d\n", erros);
        return erros != 0;
    }
    confere("exe_absoluto", exe[0] == '/' && strstr(exe, "proclinks") && !strstr(exe, "/./") && !strstr(exe, ".."));

    confere("dt_proc_self", tipo_em("/proc", "self") == DT_LNK);
    confere("dt_proc_mounts", tipo_em("/proc", "mounts") == DT_LNK);
    confere("dt_proc_meminfo", tipo_em("/proc", "meminfo") == DT_REG);
    confere("dt_self_exe", tipo_em("/proc/self", "exe") == DT_LNK);
    confere("dt_self_cwd", tipo_em("/proc/self", "cwd") == DT_LNK);
    confere("dt_self_root", tipo_em("/proc/self", "root") == DT_LNK);
    confere("dt_self_fd", tipo_em("/proc/self", "fd") == DT_DIR);
    confere("dt_self_status", tipo_em("/proc/self", "status") == DT_REG);
    confere("dt_self_task", tipo_em("/proc/self", "task") == DT_DIR);
    confere("dt_fd_0", tipo_em("/proc/self/fd", "0") == DT_LNK);

    // Todo item de fd é link e leva a um alvo legível.
    DIR *d = opendir("/proc/self/fd");
    struct dirent *e;
    int todos_links = 1, lidos = 0;
    while ((e = readdir(d))) {
        if (e->d_name[0] == '.') continue;
        lidos++;
        char dest[PATH_MAX];
        char caminho[64];
        snprintf(caminho, sizeof caminho, "/proc/self/fd/%s", e->d_name);
        if (e->d_type != DT_LNK) todos_links = 0;
        if (readlink(caminho, dest, sizeof dest) < 0 && errno != ENOENT) todos_links = 0;
    }
    closedir(d);
    confere("fd_todos_links", lidos >= 3 && todos_links);

    // lstat de /proc/self é link, stat segue.
    struct stat st;
    confere("lstat_self_link", lstat("/proc/self", &st) == 0 && S_ISLNK(st.st_mode));
    confere("stat_self_dir", stat("/proc/self", &st) == 0 && S_ISDIR(st.st_mode));
    char alvo[64];
    n = readlink("/proc/self", alvo, sizeof alvo - 1);
    alvo[n > 0 ? n : 0] = 0;
    confere("self_e_o_pid", n > 0 && atoi(alvo) == getpid());
    confere("via_pid", access("/proc/self/exe", R_OK) == 0);

    // Exec por caminho relativo depois de chdir para a pasta do executável.
    char dir[PATH_MAX];
    strcpy(dir, exe);
    *strrchr(dir, '/') = 0;
    if (chdir(dir[0] ? dir : "/") != 0) return 1;
    char *novo[] = {"./proclinks", "reexec", 0};
    execv("./proclinks", novo);
    confere("execv", 0);
    return 1;
}
