// Memory that disappears and comes back in a RAM file: ftruncate with mmap, fallocate and madvise.
// Runs with ELFO_TMPFS=/ram. Argument: o = everything; t, u, w, x = accesses that must kill the process.
// Exits with the number of checks that failed.
static long sc6(long n,long a,long b,long c,long d,long e,long f){long r;register long r10 asm("r10")=d,r8 asm("r8")=e,r9 asm("r9")=f;
 asm volatile("syscall":"=a"(r):"a"(n),"D"(a),"S"(b),"d"(c),"r"(r10),"r"(r8),"r"(r9):"rcx","r11","memory");return r;}
#define MB (1L<<20)
#define MMAP(len,pr,fl,fd,off) ((char*)sc6(9,0,len,pr,fl,fd,off))
static void say(const char*s){long n=0;while(s[n])n++;sc6(1,1,(long)s,n,0,0,0);}
static int fails;
static void ok(int c,const char*s){fails+=!c;say(c?"ok ":"FAILED ");say(s);say("\n");}
void run(long*sp){
 char m=((char**)(sp+1))[1]?((char**)(sp+1))[1][0]:'o';
 long fd=sc6(2,(long)"/ram/z",0102|01000,0644,0,0,0);
 ok(sc6(285,fd,0,0,24*MB,0,0)==0,"fallocate extends");
 char*a=MMAP(24*MB,3,1,fd,0);
 a[0]=1;a[12*MB]=2;a[20*MB]=3;
 ok(sc6(11,(long)a+12*MB,4096,0,0,0,0)==0,"munmap of 1 page");
 ok(sc6(10,(long)a+20*MB,4096,1,0,0,0)==0,"mprotect read");
 ok(sc6(77,fd,0,0,0,0,0)==0,"ftruncate 0");
 if(m=='t'){say("reading past the end\n");volatile char x=a[0];(void)x;say("DID NOT FAIL\n");}
 ok(sc6(77,fd,24*MB,0,0,0,0)==0,"ftruncate 24MB");
 ok(a[0]==0&&a[12*MB+4096]==0&&a[20*MB]==0,"comes back zeroed at the same pointer");
 a[20*MB+4096]=9;
 if(m=='u'){say("reading unmapped page\n");volatile char x=a[12*MB];(void)x;say("DID NOT FAIL\n");}
 if(m=='w'){say("writing read-only page\n");a[20*MB]=1;say("DID NOT FAIL\n");}
 a[5*MB]=7;
 ok(sc6(28,(long)a+5*MB,4096,9,0,0,0)==0&&a[5*MB]==0,"MADV_REMOVE zeroes the file");
 a[5*MB]=7;
 ok(sc6(28,(long)a+5*MB,4096,4,0,0,0)==0&&a[5*MB]==7,"shared DONTNEED keeps the data");
 char*b=MMAP(4*MB,3,0x22,-1,0);b[0]=5;b[8192]=6;
 sc6(10,(long)b,4096,1,0,0,0);
 ok(sc6(28,(long)b,4*MB,4,0,0,0)==0&&b[0]==0&&b[8192]==0,"anonymous DONTNEED reads zero");
 b[8192]=1;
 ok(sc6(28,(long)b,4*MB,8,0,0,0)==0,"MADV_FREE");
 ok(sc6(28,(long)b+1,4096,4,0,0,0)==-22,"misaligned EINVAL");
 ok(sc6(28,(long)b,4096,99,0,0,0)==-22,"unknown advice EINVAL");
 ok(sc6(28,0x10000,4096,4,0,0,0)==-12,"unmapped ENOMEM");
 ok(sc6(285,fd,2,0,4096,0,0)==-95,"PUNCH without KEEP_SIZE EOPNOTSUPP");
 ok(sc6(285,fd,0,0,0,0,0)==-22,"len 0 EINVAL");
 ok(sc6(285,fd,1,0,64*MB,0,0)==0&&sc6(8,fd,0,2,0,0,0)==24*MB,"KEEP_SIZE does not change the size");
 ok(sc6(285,99,0,0,4096,0,0)==-9,"bad fd EBADF");
 if(m=='x'){say("writing after DONTNEED on read-only\n");b[0]=1;say("DID NOT FAIL\n");}
 long h=sc6(12,0,0,0,0,0,0);sc6(12,h+MB,0,0,0,0,0);char*hp=(char*)((h+4095)&~4095L);hp[0]=4;
 ok(sc6(28,(long)hp,4096,4,0,0,0)==0&&hp[0]==0,"DONTNEED on the heap reads zero");
 sc6(87,(long)"/ram/z",0,0,0,0,0);
 sc6(231,fails,0,0,0,0,0);
}
__attribute__((naked)) void _start(void){asm("mov %rsp,%rdi\n and $-16,%rsp\n call run");}
