/* The Rust side sees regex_t as bytes: its size, the `re_nsub` field and
   the width of an offset come from here. */
#include <config.h>
#include <regex.h>

size_t tera_regex_size (void) { return sizeof (regex_t); }
size_t tera_regex_nsub (const regex_t *rx) { return rx->re_nsub; }
size_t tera_regoff_size (void) { return sizeof (regoff_t); }
size_t tera_regmatch_size (void) { return sizeof (regmatch_t); }
