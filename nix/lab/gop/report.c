/* SPDX-License-Identifier: MIT */
#include <fcntl.h>
#include <stdio.h>
#include <sys/stat.h>
#include <unistd.h>
#include "report.h"

int main(void) {
        GopSample samples[GOP_STAGES];
        struct stat st;
        int fd = open("/.extra/halmasuit-gop", O_RDONLY | O_NOFOLLOW | O_NONBLOCK);
        if (fd < 0 || fstat(fd, &st) || !S_ISREG(st.st_mode) || st.st_size != sizeof(samples) ||
            read(fd, samples, sizeof(samples)) != sizeof(samples))
                return 1;
        close(fd);
        for (unsigned i = 0; i < GOP_STAGES; i++) {
                GopSample s = samples[i];
                if (s.stage != i || (s.flags != GOP_SKIP && (s.flags & ~(GOP_MATCH | GOP_BAND))))
                        return 1;
        }
        for (unsigned i = 0; i < GOP_STAGES; i++) {
                GopSample s = samples[i];
                printf("halmasuit-gop stage=%s width=%u height=%u elapsed_us=%u match=%d band=%d skip=%d\n",
                       i == GOP_ENTRY ? "entry" : "initrd", s.width, s.height, s.elapsed_us,
                       !!(s.flags & GOP_MATCH), !!(s.flags & GOP_BAND), !!(s.flags & GOP_SKIP));
        }
        return 0;
}
