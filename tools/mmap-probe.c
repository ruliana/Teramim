#include <stdlib.h>
#include <stdio.h>
#include <sys/mman.h>
#include <errno.h>
#include <string.h>
#include <stdint.h>
int main(void){
  size_t sizes[]={1ul<<38,1ul<<37,1ul<<36,1ul<<34,1ul<<32};
  uintptr_t hints[]={0x1000000000ul,0x10000000000ul,0x100000000000ul,0x400000000ul,0};
  for(int i=0;i<5;i++)for(int j=0;j<5;j++){
    void*p=mmap((void*)hints[i],sizes[j],PROT_READ|PROT_WRITE,MAP_PRIVATE|MAP_ANON|MAP_NORESERVE,-1,0);
    printf("hint %lx size 2^%d -> %p %s\n",hints[i],__builtin_ctzl(sizes[j]),p,p==MAP_FAILED?strerror(errno):"");
    if(p!=MAP_FAILED)munmap(p,sizes[j]);
  }
  /* what sits where */
  int x; printf("stack %p heap-ish %p code %p\n",&x,malloc(10),(void*)main);
  return 0;}
