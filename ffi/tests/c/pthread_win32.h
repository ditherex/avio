#ifndef AVIO_C_HARNESS_PTHREAD_WIN32_H
#define AVIO_C_HARNESS_PTHREAD_WIN32_H

/* Minimal pthread shim for the Windows C ABI harnesses.
 *
 * SCOPE, deliberately tiny: node.c is the only harness that uses pthreads, and
 * it uses exactly two calls -- pthread_create and pthread_join -- to park a
 * loader thread while the main thread exercises engine_hook_continue.
 *
 * This header is reached through common.h, which node.c includes BEFORE its
 * own `#include <pthread.h>` (node.c:32 then :34). Because this file is named
 * pthread_win32.h rather than pthread.h, the later `#include <pthread.h>`
 * still resolves normally on Unix; on Windows it fails to find one, which is
 * the case this exists to fix. Any further pthread use must be added here
 * deliberately rather than discovered at compile time on a CI box.
 *
 * HANDLE is a void*, so it satisfies pthread_t's use here (an opaque token).
 */

#if defined(_WIN32)

#include <windows.h>

typedef HANDLE pthread_t;

typedef struct {
    void *(*start)(void *);
    void *arg;
} pthread_win32_start;

static DWORD WINAPI pthread_win32_trampoline(LPVOID p) {
    pthread_win32_start *s = (pthread_win32_start *)p;
    void *(*fn)(void *) = s->start;
    void *arg = s->arg;
    HeapFree(GetProcessHeap(), 0, s);
    return (DWORD)(uintptr_t)fn(arg);
}

static int pthread_create(pthread_t *thread,
                          const void *attr,
                          void *(*start)(void *),
                          void *arg) {
    (void)attr; /* detach/sched attributes are not used by any harness */
    if (!thread || !start) return 1;
    pthread_win32_start *s =
        (pthread_win32_start *)HeapAlloc(GetProcessHeap(), 0, sizeof(*s));
    if (!s) return 1;
    s->start = start;
    s->arg = arg;
    HANDLE h = CreateThread(NULL, 0, pthread_win32_trampoline, s, 0, NULL);
    if (!h) {
        HeapFree(GetProcessHeap(), 0, s);
        return 1;
    }
    *thread = h;
    return 0;
}

static int pthread_join(pthread_t thread, void **retval) {
    if (retval) *retval = NULL;
    if (!thread) return 1;
    WaitForSingleObject(thread, INFINITE);
    CloseHandle(thread);
    return 0;
}

#endif /* _WIN32 */

#endif /* AVIO_C_HARNESS_PTHREAD_WIN32_H */