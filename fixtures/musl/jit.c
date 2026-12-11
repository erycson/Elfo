// Código gerado pelo programa: mprotect, RWX, regeração, escrita na própria página e read()
// para dentro de memória executável.
#define _GNU_SOURCE
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

typedef long (*fn)(void);

// mov eax, nr; syscall; ret
static void gera(unsigned char *m, int nr) {
    unsigned char c[] = {0xb8, 0, 0, 0, 0, 0x0f, 0x05, 0xc3};
    memcpy(c + 1, &nr, 4);
    memcpy(m, c, sizeof c);
}

static int confere(const char *nome, int ok) {
    printf("%s %s\n", nome, ok ? "ok" : "FALHOU");
    fflush(stdout);
    return !ok;
}

static unsigned char *compartilhado;

static void *outra(void *p) {
    long certo = getpid();
    for (int i = 0; i < 200; i++)
        if (((fn)compartilhado)() != certo) return p;
    return 0;
}

int main(void) {
    int erros = 0;
    long pid = getpid(), uid = getuid();

    unsigned char *a = mmap(0, 8192, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    gera(a, 39);
    erros += confere("mprotect", mprotect(a, 4096, PROT_READ | PROT_EXEC) == 0 && ((fn)a)() == pid);
    erros += confere("volta_rw", mprotect(a, 4096, PROT_READ | PROT_WRITE) == 0 && a[5] == 0x0f && a[6] == 0x05);
    gera(a, 102);
    erros += confere("regera", mprotect(a, 4096, PROT_READ | PROT_EXEC) == 0 && ((fn)a)() == uid);

    unsigned char *m = mmap(0, 12288, PROT_READ | PROT_WRITE | PROT_EXEC, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    erros += confere("rwx", m != MAP_FAILED);
    int ok = 1;
    for (int i = 0; i < 50; i++) {
        gera(m, i & 1 ? 39 : 102);
        ok &= ((fn)m)() == (i & 1 ? pid : uid);
        ok &= m[5] == 0x0f || m[5] == 0xcc;
    }
    erros += confere("rwx_regera", ok);

    // syscall atravessando a divisa de página
    gera(m + 4090, 39);
    erros += confere("divisa", ((fn)(m + 4090))() == pid);

    // código que escreve na própria página: mov byte [rip+d], 7; mov eax, 39; syscall; ret
    unsigned char s[] = {0xc6, 0x05, 0x40, 0, 0, 0, 7, 0xb8, 39, 0, 0, 0, 0x0f, 0x05, 0xc3};
    memcpy(m + 8192, s, sizeof s);
    erros += confere("propria_pagina", ((fn)(m + 8192))() == pid && m[8192 + 7 + 0x40] == 7);

    int p[2];
    pipe(p);
    unsigned char c[8];
    gera(c, 39);
    write(p[1], c, 8);
    ((fn)m)();
    erros += confere("read_em_rx", read(p[0], m, 8) == 8 && ((fn)m)() == pid);

    compartilhado = m;
    pthread_t t;
    pthread_create(&t, 0, outra, (void *)1);
    for (int i = 0; i < 200; i++) m[100 + i % 50] = i;
    void *r;
    pthread_join(t, &r);
    erros += confere("threads", r == 0);
    return erros;
}
