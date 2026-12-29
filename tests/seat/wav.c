// Test host only. QEMU's WAV backend uses buffered stdio. When the USB
// clock stops a partial buffer can otherwise appear in the next user's
// recording interval. Change only this stream, before the first write.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>

FILE *fopen64(const char *path, const char *mode) {
    FILE *(*open_file)(const char *, const char *) = dlsym(RTLD_NEXT, "fopen64");
    if (!open_file)
        abort();
    if (strcmp(path, "/tmp/seat.wav") != 0 || mode[0] != 'w')
        return open_file(path, mode);

    // QEMU opens the backend with truncation on each USB reattach. Keep
    // even the unread tail of the old segment for the isolation checks.
    static atomic_uint next;
    unsigned segment = atomic_fetch_add(&next, 1);
    char name[64];
    if (segment) {
        snprintf(name, sizeof name, "%s.%u", path, segment);
        path = name;
    }
    FILE *file = open_file(path, mode);
    if (!file || setvbuf(file, NULL, _IONBF, 0))
        abort();
    return file;
}
