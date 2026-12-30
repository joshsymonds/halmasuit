/* SPDX-License-Identifier: MIT */
#include <fcntl.h>
#include <stdio.h>
#include <sys/stat.h>
#include <unistd.h>
#include "report.h"

int main(void) {
        static const char *const reasons[] = {
                "ok", "enumeration", "unmarked", "ambiguous", "protocol", "mode", "dimensions",
                "allocate", "map", "table", "bitmap", "read",
        };
        _Static_assert(sizeof(reasons) / sizeof(*reasons) == GOP_REASONS, "missing reason");
        GopSample samples[GOP_STAGES];
        struct stat st;
        int fd = open("/.extra/halmasuit-gop", O_RDONLY | O_NOFOLLOW | O_NONBLOCK);
        if (fd < 0 || fstat(fd, &st) || !S_ISREG(st.st_mode) || st.st_size != sizeof(samples) ||
            read(fd, samples, sizeof(samples)) != sizeof(samples))
                return 1;
        close(fd);
        for (unsigned i = 0; i < GOP_STAGES; i++) {
                GopSample s = samples[i];
                uint32_t write = s.flags & (GOP_WRITTEN | GOP_FAILED);
                if (write && (i != GOP_ENTRY || !(s.flags & GOP_MATCH) || write == (GOP_WRITTEN | GOP_FAILED) ||
                              s.width != 1024 || s.height != 768))
                        return 1;
                s.flags &= ~(GOP_WRITTEN | GOP_FAILED);
                if (s.stage != i || s.reason >= GOP_REASONS || (s.flags == GOP_SKIP) != (s.reason != GOP_OK) ||
                    (s.flags != GOP_SKIP && (s.flags & ~(GOP_MATCH | GOP_BAND))))
                        return 1;
        }
        for (unsigned i = 0; i < GOP_STAGES; i++) {
                GopSample s = samples[i];
                if (s.flags & (GOP_WRITTEN | GOP_FAILED))
                        printf("halmasuit-early blt=%s rows=%u\n", s.flags & GOP_WRITTEN ? "ok" : "failed",
                               s.flags & GOP_BAND ? 672U : 768U);
                printf("halmasuit-gop stage=%s width=%u height=%u elapsed_us=%u match=%d band=%d skip=%d%s%s\n",
                       i == GOP_ENTRY ? "entry" : "initrd", s.width, s.height, s.elapsed_us,
                       !!(s.flags & GOP_MATCH), !!(s.flags & GOP_BAND), !!(s.flags & GOP_SKIP),
                       s.reason ? " reason=" : "", s.reason ? reasons[s.reason] : "");
        }
        return 0;
}
