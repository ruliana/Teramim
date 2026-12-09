/* C side of rvm/tests/ffi.rs: struct arguments and returns of every
   class of the System V x86-64 convention, and callbacks. */
#include <stdint.h>

struct ii { int32_t a; int32_t b; };            /* one integer eightbyte */
struct ll { int64_t a; int64_t b; };            /* two integer eightbytes */
struct dd { double a; double b; };              /* two vector eightbytes */
struct ff { float a; float b; };                /* one vector eightbyte */
struct id { int64_t a; double b; };             /* integer, vector */
struct di { double a; int32_t b; };             /* vector, integer */
struct big { int64_t a; double b; int64_t c; }; /* memory */
struct mix { int8_t a; double b; };

int64_t sum_ii(struct ii s) { return s.a + s.b; }
int64_t sum_ll(struct ll s) { return s.a - s.b; }
double sum_dd(struct dd s) { return s.a + s.b; }
double sum_ff(struct ff s) { return s.a * s.b; }
double sum_id(struct id s) { return s.a + s.b; }
double sum_di(struct di s) { return s.a + s.b; }
double sum_big(struct big s) { return s.a + s.b + s.c; }
double sum_mix(struct mix s) { return s.a + s.b; }

struct ii make_ii(int32_t a, int32_t b) { struct ii s = { a, b }; return s; }
struct ll make_ll(int64_t a, int64_t b) { struct ll s = { a, b }; return s; }
struct dd make_dd(double a, double b) { struct dd s = { a, b }; return s; }
struct ff make_ff(float a, float b) { struct ff s = { a, b }; return s; }
struct id make_id(int64_t a, double b) { struct id s = { a, b }; return s; }
struct di make_di(double a, int32_t b) { struct di s = { a, b }; return s; }
struct big make_big(int64_t a, double b, int64_t c) { struct big s = { a, b, c }; return s; }

/* Registers run out: the struct after five integers goes on the stack
   whole, and the last integer still gets the sixth register. */
int64_t crowded(int64_t a, int64_t b, int64_t c, int64_t d, int64_t e,
                struct ll s, int64_t f, struct big g, double h)
{
  return a + b + c + d + e + s.a * 100 + s.b * 1000 + f * 10000 + g.c + (int64_t) (h + g.b);
}

/* Callbacks. */
int64_t call_ll(int64_t (*f) (struct ll), int64_t a, int64_t b)
{ struct ll s = { a, b }; return f (s); }
double call_big(double (*f) (int64_t, struct big, struct dd), double x)
{ struct big s = { 1, x, 3 }; struct dd d = { x, 2 * x }; return f (7, s, d); }
double call_make_id(struct id (*f) (int64_t), int64_t x)
{ struct id s = f (x); return s.a + s.b; }
double call_make_big(struct big (*f) (double), double x)
{ struct big s = f (x); return s.a + s.b + s.c; }
double call_make_dd(struct dd (*f) (void))
{ struct dd s = f (); return s.a - s.b; }
int64_t call_crowded(int64_t (*f) (int64_t, int64_t, int64_t, int64_t, int64_t,
                                   struct ll, int64_t, struct big, double))
{
  struct ll s = { 6, 7 }; struct big g = { 1, 0.5, 9 };
  return f (1, 2, 3, 4, 5, s, 8, g, 2.5);
}
float call_scalars(float (*f) (int8_t, uint16_t, float, double, uint8_t))
{ return f (-3, 65535, 1.5f, 2.25, 200); }
