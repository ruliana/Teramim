#include <stdio.h>
#include <iconv.h>
#include <string.h>
#include <errno.h>
static void conv(const char *to, const char *label, int ctl) {
  iconv_t cd = iconv_open(to, "UTF-8");
  if (cd == (iconv_t)-1) { printf("%-28s open failed errno=%d\n", label, errno); return; }
  int v = -1, r1 = -9, r2 = -9;
  r1 = iconvctl(cd, 1, &v); printf("%-28s get-translit r=%d v=%d", label, r1, v);
  if (ctl) { int off = 0; r1 = iconvctl(cd, 2, &off); r2 = iconvctl(cd, 4, &off); v = -1; iconvctl(cd, 1, &v); printf(" set r=%d,%d now v=%d", r1, r2, v); }
  char in[] = "\xc3\x81", out[16] = {0}; char *ip = in, *op = out; size_t il = 2, ol = 15;
  size_t n = iconv(cd, &ip, &il, &op, &ol);
  printf(" -> iconv=%ld errno=%d out=", (long)n, n == (size_t)-1 ? errno : 0);
  for (char *p = out; p < op; p++) printf("%02x ", (unsigned char)*p);
  printf("\n"); iconv_close(cd);
}
int main(void) {
  conv("ISO-8859-7", "plain", 0);
  conv("ISO-8859-7", "plain + iconvctl off", 1);
  conv("ISO-8859-7//NOTRANSLIT", "//NOTRANSLIT", 0);
  conv("ISO-8859-7//TRANSLIT", "//TRANSLIT", 0);
  conv("ISO8859-7", "ISO8859-7", 0);
  conv("ASCII", "ASCII", 0);
  conv("ASCII", "ASCII + iconvctl off", 1);
  return 0;
}
