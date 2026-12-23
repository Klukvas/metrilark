/*
 * Preloaded ahead of libfaketime in journal-clock.Dockerfile.
 *
 * libfaketime 0.9.10 runs every blocking wait it wraps (epoll_wait, poll,
 * select, nanosleep, ...) with its per-thread "don't fake" flag set. A signal
 * handler that reads the clock while the backend blocks in such a wait gets
 * the real clock instead of the frozen one. PostgreSQL's SIGALRM handler does
 * exactly that: a backend idle in a transaction waits for the client in
 * epoll_wait, the handler compares the real clock (days after the frozen
 * fixture date) with a deadline computed on the frozen clock, and the session
 * dies on idle_in_transaction_session_timeout after milliseconds of idleness.
 *
 * These waits take relative timeouts and the harness sets no clock rate, so
 * libfaketime would pass them to the C library unchanged; calling the C
 * library directly keeps the flag clear and every timeout on one clock, the
 * frozen one. Waits with absolute deadlines stay with libfaketime.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/epoll.h>
#include <sys/select.h>
#include <time.h>
#include <unistd.h>

static int (*libc_epoll_wait)(int, struct epoll_event *, int, int);
static int (*libc_epoll_pwait)(int, struct epoll_event *, int, int, const sigset_t *);
static int (*libc_poll)(struct pollfd *, nfds_t, int);
static int (*libc_ppoll)(struct pollfd *, nfds_t, const struct timespec *, const sigset_t *);
static int (*libc_select)(int, fd_set *, fd_set *, fd_set *, struct timeval *);
static int (*libc_pselect)(int, fd_set *, fd_set *, fd_set *, const struct timespec *, const sigset_t *);
static int (*libc_nanosleep)(const struct timespec *, struct timespec *);
static int (*libc_usleep)(useconds_t);

static void *resolve(void *libc, const char *name)
{
    void *symbol = dlsym(libc, name);
    if (symbol == NULL) {
        fprintf(stderr, "realwait: %s not found in libc.so.6\n", name);
        abort();
    }
    return symbol;
}

/* Resolved once before main: a missing symbol stops the server at start. */
__attribute__((constructor)) static void resolve_all(void)
{
    void *libc = dlopen("libc.so.6", RTLD_LAZY | RTLD_NOLOAD);
    if (libc == NULL) {
        fprintf(stderr, "realwait: libc.so.6 is not loaded\n");
        abort();
    }
    libc_epoll_wait = resolve(libc, "epoll_wait");
    libc_epoll_pwait = resolve(libc, "epoll_pwait");
    libc_poll = resolve(libc, "poll");
    libc_ppoll = resolve(libc, "ppoll");
    libc_select = resolve(libc, "select");
    libc_pselect = resolve(libc, "pselect");
    libc_nanosleep = resolve(libc, "nanosleep");
    libc_usleep = resolve(libc, "usleep");
}

int epoll_wait(int fd, struct epoll_event *events, int count, int timeout)
{
    return libc_epoll_wait(fd, events, count, timeout);
}

int epoll_pwait(int fd, struct epoll_event *events, int count, int timeout, const sigset_t *mask)
{
    return libc_epoll_pwait(fd, events, count, timeout, mask);
}

int poll(struct pollfd *fds, nfds_t count, int timeout)
{
    return libc_poll(fds, count, timeout);
}

int ppoll(struct pollfd *fds, nfds_t count, const struct timespec *timeout, const sigset_t *mask)
{
    return libc_ppoll(fds, count, timeout, mask);
}

int select(int count, fd_set *read, fd_set *write, fd_set *except, struct timeval *timeout)
{
    return libc_select(count, read, write, except, timeout);
}

int pselect(int count, fd_set *read, fd_set *write, fd_set *except, const struct timespec *timeout,
            const sigset_t *mask)
{
    return libc_pselect(count, read, write, except, timeout, mask);
}

int nanosleep(const struct timespec *duration, struct timespec *remaining)
{
    return libc_nanosleep(duration, remaining);
}

int usleep(useconds_t duration)
{
    return libc_usleep(duration);
}
