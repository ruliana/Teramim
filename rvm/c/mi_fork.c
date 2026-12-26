// fork(2) and mimalloc v3 (src/runtime/posix.rs `fork_with`).
//
// mimalloc v3 takes the main heap's `theaps_lock` whenever a thread
// starts or ends, and installs no fork handler.  A thread starting or
// ending in another thread while one forks leaves that lock held in the
// child, whose first new thread then waits forever.  The forking thread
// holds the lock across the fork, the way a pthread_atfork handler
// would; it also covers clone(2), which runs no atfork handlers.  The
// child makes the lock new instead of unlocking it: its thread is not
// the owner the lock recorded (macOS traps on an unlock with waiters
// queued by threads the child does not have).
#include "mimalloc.h"
#include "mimalloc/internal.h"

void tera_mi_fork_prepare(void) { mi_lock_acquire(&mi_heap_main()->theaps_lock); }
void tera_mi_fork_release(void) { mi_lock_release(&mi_heap_main()->theaps_lock); }

// Freed pages go back to the system after 10 ms, not after a second:
// what a compile frees at once is not needed again soon (2 to 5% less
// memory, no time lost in bench/apps, Hoot and Nyacc).
void tera_mi_init(void) { mi_option_set_default(mi_option_purge_delay, 10); }

// The process is about to exit: do not return its free memory page by
// page first (some 300 madvise calls, 1 ms, after `hello`).
void tera_mi_at_exit(void) { mi_option_set(mi_option_purge_delay, -1); }

void tera_mi_fork_child(void) { mi_lock_init(&mi_heap_main()->theaps_lock); }
