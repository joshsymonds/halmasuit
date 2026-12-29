// Numbered synthetic frames for the VM's v4l2loopback output. No capture.
#define _POSIX_C_SOURCE 200809L
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <fcntl.h>
#include <sys/ioctl.h>
#include <time.h>
#include <unistd.h>
#include <linux/videodev2.h>

int main(void) {
    enum { WIDTH = 320, HEIGHT = 180, BYTES = WIDTH * HEIGHT * 2 };
    int fd = open("/dev/video0", O_WRONLY | O_CLOEXEC);
    struct v4l2_capability cap = {0};
    if (fd < 0 || ioctl(fd, VIDIOC_QUERYCAP, &cap) < 0 ||
        memcmp(cap.card, "Halmasuit-Lab", sizeof "Halmasuit-Lab") ||
        !(cap.capabilities & V4L2_CAP_VIDEO_OUTPUT))
        return 1;

    struct v4l2_format fmt = {.type = V4L2_BUF_TYPE_VIDEO_OUTPUT};
    struct v4l2_pix_format *pix = &fmt.fmt.pix;
    pix->width = WIDTH;
    pix->height = HEIGHT;
    pix->pixelformat = V4L2_PIX_FMT_YUYV;
    pix->field = V4L2_FIELD_NONE;
    if (ioctl(fd, VIDIOC_S_FMT, &fmt) < 0 || pix->width != WIDTH ||
        pix->height != HEIGHT || pix->pixelformat != V4L2_PIX_FMT_YUYV ||
        pix->sizeimage != BYTES)
        return 2;

    unsigned char frame[BYTES] = "SEATTEST";
    for (;;) {
        struct timespec now;
        if (clock_gettime(CLOCK_MONOTONIC, &now) != 0)
            return 3;
        uint64_t stamp = (uint64_t)now.tv_sec * 1000000000 + now.tv_nsec;
        memcpy(frame + 8, &stamp, sizeof stamp);
        if (write(fd, frame, sizeof frame) != sizeof frame) {
            perror("writing synthetic camera frame");
            return 4;
        }
        nanosleep(&(struct timespec){.tv_nsec = 40000000}, NULL);
    }
}
