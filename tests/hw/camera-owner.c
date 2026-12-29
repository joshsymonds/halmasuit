// Disposable V4L2 test client. Allocate driver buffers, never map or read
// them. Report only ownership, frame completion and buffer size.
#include <errno.h>
#include <fcntl.h>
#include <linux/videodev2.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

static void check(int result, const char *what) {
    if (result < 0) {
        perror(what);
        exit(1);
    }
}

static enum v4l2_buf_type type = V4L2_BUF_TYPE_VIDEO_CAPTURE;

static int acquire(const char *path, int expect_busy) {
    int fd = open(path, O_RDWR | O_NONBLOCK | O_CLOEXEC);
    check(fd, "open video device");
    struct v4l2_capability cap = {0};
    check(ioctl(fd, VIDIOC_QUERYCAP, &cap), "VIDIOC_QUERYCAP");
    unsigned flags = (cap.capabilities & V4L2_CAP_DEVICE_CAPS)
                         ? cap.device_caps : cap.capabilities;
    if (!(flags & V4L2_CAP_VIDEO_CAPTURE) || !(flags & V4L2_CAP_STREAMING)) {
        fprintf(stderr, "expected a streaming single-plane capture node\n");
        exit(1);
    }
    struct v4l2_requestbuffers buffers = {
        .type = type, .memory = V4L2_MEMORY_MMAP, .count = 4,
    };
    int result = ioctl(fd, VIDIOC_REQBUFS, &buffers);
    if (expect_busy && result < 0 && errno == EBUSY) {
        check(close(fd), "close contender");
        puts("busy");
        return -1;
    }
    check(result, "VIDIOC_REQBUFS");
    if (expect_busy || !buffers.count) {
        fprintf(stderr, "unexpected buffer ownership\n");
        exit(1);
    }
    for (unsigned i = 0; i < buffers.count; ++i) {
        struct v4l2_buffer buffer = {
            .type = type, .memory = V4L2_MEMORY_MMAP, .index = i,
        };
        check(ioctl(fd, VIDIOC_QBUF, &buffer), "VIDIOC_QBUF");
    }
    check(ioctl(fd, VIDIOC_STREAMON, &type), "VIDIOC_STREAMON");
    // Some UVC devices flag an incomplete frame at stream startup.
    // Return that buffer to the driver and count it in the result.
    for (unsigned skipped = 0; skipped < 12; ++skipped) {
        struct pollfd item = {.fd = fd, .events = POLLIN};
        if (poll(&item, 1, 4000) != 1 || !(item.revents & POLLIN)) {
            fprintf(stderr, "camera produced no frame\n");
            exit(1);
        }
        struct v4l2_buffer frame = {.type = type, .memory = V4L2_MEMORY_MMAP};
        check(ioctl(fd, VIDIOC_DQBUF, &frame), "VIDIOC_DQBUF");
        if (!(frame.flags & V4L2_BUF_FLAG_ERROR) && frame.bytesused) {
            printf("frame %u skipped %u\n", frame.bytesused, skipped);
            return fd;
        }
        check(ioctl(fd, VIDIOC_QBUF, &frame), "return incomplete buffer");
    }
    fprintf(stderr, "camera delivered only invalid frames\n");
    exit(1);
}

int main(int argc, char **argv) {
    if (argc != 2 || !getuid()) return 2;
    setvbuf(stdout, NULL, _IOLBF, 0);
    printf("ready %u\n", (unsigned)getuid());
    int fd = -1;
    char cmd[32];
    while (fgets(cmd, sizeof cmd, stdin)) {
        if (fd < 0 && !strcmp(cmd, "acquire\n")) {
            fd = acquire(argv[1], 0);
        } else if (fd < 0 && !strcmp(cmd, "contend\n")) {
            acquire(argv[1], 1);
        } else if (fd >= 0 && !strcmp(cmd, "release\n")) {
            check(ioctl(fd, VIDIOC_STREAMOFF, &type), "VIDIOC_STREAMOFF");
            check(close(fd), "close camera");
            fd = -1;
            puts("released");
        } else if (fd >= 0 && !strcmp(cmd, "exit-held\n")) {
            // Exercise kernel cleanup without STREAMOFF or close.
            _exit(0);
        } else {
            return 2;
        }
    }
    return fd >= 0;
}
