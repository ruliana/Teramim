/* What the C libraries in the binary (aws-lc, libcrypt.a) would ask of a
   glibc newer than 2.35, so that the binary starts there although it was
   built on a newer system (tests/install-check.sh looks at the versions).

   glibc 2.38 gave strtol and its kin second names, which its headers give
   to C code; the second ones also read "0b101", which these libraries do
   not use. */
#include <features.h>
#if defined __GLIBC__ && (__GLIBC__ > 2 || __GLIBC_MINOR__ >= 38)
#include <errno.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

#define OLD(type, name)                                                   \
  extern type old_##name(const char *, char **, int) __asm__(#name);      \
  type __isoc23_##name(const char *s, char **end, int base) {             \
    return old_##name(s, end, base);                                      \
  }
OLD(long, strtol)
OLD(unsigned long, strtoul)
OLD(long long, strtoll)
OLD(unsigned long long, strtoull)

extern int old_vsscanf(const char *, const char *, va_list) __asm__("__isoc99_vsscanf");
int __isoc23_sscanf(const char *s, const char *format, ...) {
  va_list args;
  va_start(args, format);
  int n = old_vsscanf(s, format, args);
  va_end(args);
  return n;
}

/* (2.36; getentropy gives at most 256 bytes a call.) */
void arc4random_buf(void *to, size_t n) {
  for (char *p = to; n > 0;) {
    size_t k = n < 256 ? n : 256;
    if (getentropy(p, k) != 0) abort();
    p += k;
    n -= k;
  }
}

/* (2.39.) Rust's library asks for these weakly and does without, but an
   older ld.so would complain about the version at every start. Only a
   program that wants a pidfd of its child calls them; tera does not. */
int pidfd_getpid(int fd) {
  (void)fd;
  errno = ENOSYS;
  return -1;
}
int pidfd_spawnp(void) { return ENOSYS; }
#endif
