/* Apple's C library has no <uchar.h>; localeinfo.c wants only char32_t. */
#ifndef TERA_UCHAR_H
#define TERA_UCHAR_H
#include <stdint.h>
typedef uint_least32_t char32_t;
#endif
