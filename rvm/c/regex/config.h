/* Configuration of the vendored gnulib regex (see README).  The system's
   regcomp differs between platforms (Apple's rejects `(|x)`, which
   glibc's and Guile's accept); this one is the same everywhere. */
#include <stdbool.h>
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include <limits.h>
#include <errno.h>
#include <wchar.h>
#include <wctype.h>
#include "uchar.h"
#include <sys/types.h>

/* regexec locks the DFA cache it grows: one compiled pattern serves
   regexp objects on several threads (src/runtime/regex.rs). */
#define GNULIB_PTHREAD 1
#define _REGEX_AVOID_UCHAR_H 1
#define _REGEX_LARGE_OFFSETS 1
#define _GL_USE_STDLIB_ALLOC 1
#define _GL_CONFIG_H_INCLUDED 1
#define _GL_GNUC_PREREQ(m, n) (defined __GNUC__ && (__GNUC__ << 16) + __GNUC_MINOR__ >= ((m) << 16) + (n))
#define _GL_ATTRIBUTE_FALLTHROUGH __attribute__ ((__fallthrough__))

/* Our own names: the C library exports regcomp and the re_* family. */
#define regcomp tera_regcomp
#define regexec tera_regexec
#define regerror tera_regerror
#define regfree tera_regfree
#define re_compile_fastmap tera_re_compile_fastmap
#define re_compile_pattern tera_re_compile_pattern
#define re_match tera_re_match
#define re_match_2 tera_re_match_2
#define re_search tera_re_search
#define re_search_2 tera_re_search_2
#define re_set_registers tera_re_set_registers
#define re_set_syntax tera_re_set_syntax
#define re_syntax_options tera_re_syntax_options
#define case_folded_counterparts tera_case_folded_counterparts
#define init_localeinfo tera_init_localeinfo

/* localeinfo.c wants Gnulib's <uchar.h> functions: the C library's wide
   functions do the same on the 32-bit wchar_t of Linux and macOS. */
static inline size_t tera_mbrtoc32 (char32_t *pc, const char *s, size_t n, mbstate_t *ps)
{ wchar_t w; size_t r = mbrtowc (&w, s, n, ps); if (r < (size_t) -2 && pc) *pc = w; return r; }
#define mbrtoc32 tera_mbrtoc32
#define btoc32 btowc
#define c32toupper towupper
#define c32tolower towlower
#define mbszero(p) memset ((p), 0, sizeof *(p))
