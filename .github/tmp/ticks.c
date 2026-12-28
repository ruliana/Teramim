// How long does a sleep of 1 ms take on this Mac, asked for in several ways?
#include <mach/mach.h>
#include <mach/mach_time.h>
#include <mach/thread_policy.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/event.h>
#include <sys/qos.h>
#include <time.h>
#include <unistd.h>

static double now(void) { return clock_gettime_nsec_np(CLOCK_UPTIME_RAW) / 1e6; }
static void nap(double ms) { struct timespec t = {0, (long)(ms * 1e6)}; nanosleep(&t, 0); }
static volatile int stop;
static void *burn(void *x) { while (!stop) ; return 0; }

static double waits(int how) {
  static int kq = -1;
  double start = now(), a = start;
  switch (how) {
  case 0: case 1: case 2: nap(1); break;
  case 3: while (now() - a < 1) nap(0.05); break;
  case 4: {
    mach_timebase_info_data_t b; mach_timebase_info(&b);
    mach_wait_until(mach_absolute_time() + 1000000ull * b.denom / b.numer); break; }
  case 5: {
    if (kq < 0) kq = kqueue();
    struct kevent e; EV_SET(&e, 1, EVFILT_TIMER, EV_ADD | EV_ONESHOT, NOTE_USECONDS | NOTE_CRITICAL, 1000, 0);
    kevent(kq, &e, 1, &e, 1, 0); break; }
  }
  return now() - start;
}
static int cmp(const void *a, const void *b) { double x = *(double *)a, y = *(double *)b; return (x > y) - (x < y); }
static const char *names[] = {"nanosleep", "nanosleep, user-interactive", "nanosleep, real-time thread", "naps of 0.05 ms", "mach_wait_until", "kevent, critical"};
static void *measure(void *x) {
  int how = (int)(intptr_t)x;
  if (how == 1) pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
  if (how == 2) {
    mach_timebase_info_data_t b; mach_timebase_info(&b);
    uint32_t ms = (uint32_t)(1000000ull * b.denom / b.numer);
    struct thread_time_constraint_policy p = {ms, ms / 10, ms / 2, 1};
    kern_return_t r = thread_policy_set(mach_thread_self(), THREAD_TIME_CONSTRAINT_POLICY, (thread_policy_t)&p, THREAD_TIME_CONSTRAINT_POLICY_COUNT);
    if (r) printf("  thread_policy_set: %d\n", r);
  }
  double t[600]; int n = 600;
  for (int i = 0; i < n; i++) t[i] = waits(how);
  qsort(t, n, sizeof *t, cmp);
  double sum = 0; for (int i = 0; i < n; i++) sum += t[i];
  printf("  %-30s mean %6.2f ms, middle %6.2f, one in ten over %6.2f, longest %6.2f\n", names[how], sum / n, t[n / 2], t[n * 9 / 10], t[n - 1]);
  return 0;
}
int main(void) {
  for (int busy = 0; busy <= 3; busy += 1) {
    pthread_t b[3], m; stop = 0;
    for (int i = 0; i < busy; i++) pthread_create(&b[i], 0, burn, 0);
    printf("%d busy threads\n", busy);
    for (int how = 0; how < 6; how++) { pthread_create(&m, 0, measure, (void *)(intptr_t)how); pthread_join(m, 0); }
    stop = 1; for (int i = 0; i < busy; i++) pthread_join(b[i], 0);
    fflush(stdout);
  }
  return 0;
}
