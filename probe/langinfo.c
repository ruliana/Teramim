#include <stdio.h>
#include <locale.h>
#include <langinfo.h>
#include <string.h>
static void show(const char *name, int item) { const char *s = nl_langinfo(item); printf("  nl %-18s", name); for (; s && *s; s++) printf(" %d", (unsigned char)*s); printf("\n"); }
static void dump(const char *loc) {
  printf("locale %s -> %s\n", loc, setlocale(LC_ALL, loc) ? "ok" : "FAIL");
  struct lconv *l = localeconv();
  printf("  lconv decimal=[%s] thousands=[%s] grouping=", l->decimal_point, l->thousands_sep);
  for (const char *g = l->grouping; *g; g++) printf("%d,", *g); printf(" mon_decimal=[%s] mon_thou=[%s] int_curr=[%s] curr=[%s] pos=[%s] neg=[%s] frac=%d/%d p_cs=%d\n", l->mon_decimal_point, l->mon_thousands_sep, l->int_curr_symbol, l->currency_symbol, l->positive_sign, l->negative_sign, l->int_frac_digits, l->frac_digits, l->p_cs_precedes);
#define S(n) show(#n, n)
  S(CODESET); S(RADIXCHAR); S(THOUSEP); S(YESEXPR); S(NOEXPR); S(CRNCYSTR); S(D_T_FMT); S(DAY_2); S(MON_3);
#ifdef GROUPING
  S(GROUPING);
#else
  printf("  GROUPING undefined\n");
#endif
#ifdef MON_DECIMAL_POINT
  S(MON_DECIMAL_POINT);
#else
  printf("  MON_DECIMAL_POINT undefined\n");
#endif
#ifdef INT_CURR_SYMBOL
  S(INT_CURR_SYMBOL);
#else
  printf("  INT_CURR_SYMBOL undefined\n");
#endif
}
int main(void) { dump("C"); dump("fr_FR.ISO8859-1"); dump("fr_FR.UTF-8"); dump("en_US.UTF-8"); dump("de_DE.UTF-8"); return 0; }
