#define _GNU_SOURCE
#include <pthread.h>
#include <sched.h>
#include <stdio.h>
#include <time.h>
#include <unistd.h>
static volatile unsigned long long seen[2];
static void *spin(void *a){
  struct timespec s,t; clock_gettime(CLOCK_MONOTONIC,&s);
  do{ int c=sched_getcpu(); if(c>=0&&c<128) __sync_fetch_and_or(&seen[c/64],1ULL<<(c%64));
      clock_gettime(CLOCK_MONOTONIC,&t);}
  while((t.tv_sec-s.tv_sec)*1000+(t.tv_nsec-s.tv_nsec)/1000000<1500);
  return 0;}
int main(void){
  pthread_t th[32]; int n=sysconf(_SC_NPROCESSORS_ONLN);
  for(int i=0;i<32;i++)pthread_create(&th[i],0,spin,0);
  for(int i=0;i<32;i++)pthread_join(th[i],0);
  printf("nproc=%d used=",n);
  for(int c=0;c<128;c++) if(seen[c/64]>>(c%64)&1) printf("%d ",c);
  printf("\n"); return 0;}
