/*
 * lab-crc: per-head NVIDIA scanout CRC sampler for the gnomon lab.
 *
 * Opens only the card whose driver is nvidia, drops DRM master right after
 * opening, and samples the private DRM_IOCTL_NVIDIA_GET_CRTC_CRC32_V2 for
 * every active CRTC. Send native journal datagrams across switch-root.
 */
#define _GNU_SOURCE
#include <ctype.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <limits.h>
#include <linux/capability.h>
#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/un.h>
#include <systemd/sd-daemon.h>
#include <time.h>
#include <unistd.h>

#include <drm.h>
#include <xf86drm.h>
#include <xf86drmMode.h>

#define DRM_NVIDIA_GET_CRTC_CRC32_V2 (DRM_COMMAND_BASE + 0x0c)

struct drm_nvidia_crc_tap {
	uint32_t value;
	uint8_t supported;
	uint8_t pad0;
	uint16_t pad1;
};

struct drm_nvidia_get_crtc_crc32_v2_params {
	uint32_t crtc_id;
	struct drm_nvidia_crc_tap comp;
	struct drm_nvidia_crc_tap rg;
	struct drm_nvidia_crc_tap out;
};

_Static_assert(sizeof(struct drm_nvidia_get_crtc_crc32_v2_params) == 28,
	       "drm_nvidia_get_crtc_crc32_v2_params must match the 28-byte ioctl size");

#define DRM_IOCTL_NVIDIA_GET_CRTC_CRC32_V2 \
	DRM_IOWR(DRM_NVIDIA_GET_CRTC_CRC32_V2, struct drm_nvidia_get_crtc_crc32_v2_params)

#define NS_PER_SEC 1000000000L
#define CARD_SCAN_PERIOD_NS (100L * 1000000L)
#define PACING_NS (2L * 1000000L)
#define ACTIVITY_PERIOD_NS (1000L * 1000000L)

struct head {
	uint32_t id;
	bool active;
	bool has_sample;
	bool error_reported;
	uint32_t value[3];
	bool supported[3];
};

/*
 * /run moves with us. Resolve the socket afresh for each datagram: the
 * initrd stdout stream can die with journald. Keep a bounded FIFO through
 * a socket outage, including quiet rounds when no CRC changes. Never wait
 * for the journal in the sampling loop.
 */
#define JOURNAL_CAPACITY 1024
static int journal_fd = -1;
static const char *launch_stage;
static char pending[JOURNAL_CAPACITY][512];
static size_t first, queued;
static unsigned long dropped;

static void flush_journal(void)
{
	static const struct sockaddr_un addr = {
		.sun_family = AF_UNIX, .sun_path = "systemd/journal/socket",
	};

	for (unsigned i = 0; queued && i < 16; i++) {
		const char *line = pending[first];

		if (sendto(journal_fd, line, strlen(line), MSG_NOSIGNAL,
			   (const struct sockaddr *)&addr, sizeof addr) < 0)
			return;
		first = (first + 1) % JOURNAL_CAPACITY;
		queued--;
	}
}

static void enqueue(const char *message)
{
	char *line = pending[(first + queued) % JOURNAL_CAPACITY];

	if (queued == JOURNAL_CAPACITY) {
		dropped++;
		return;
	}
	snprintf(line, sizeof pending[0],
		 "SYSLOG_IDENTIFIER=lab-crc\nLAB_CRC_STAGE=%s\nMESSAGE=%s\n",
		 launch_stage, message);
	queued++;
}

static void service_journal(void)
{
	flush_journal();
	if (dropped && queued < JOURNAL_CAPACITY) {
		char warning[96];

		snprintf(warning, sizeof warning, "lab-crc: journal queue dropped %lu records", dropped);
		dropped = 0;
		enqueue(warning);
	}
}

__attribute__((format(printf, 1, 2)))
static void record(const char *format, ...)
{
	char message[448];
	va_list args;

	va_start(args, format);
	vsnprintf(message, sizeof message, format, args);
	va_end(args);
	if (journal_fd < 0) {
		fprintf(stderr, "%s\n", message);
		return;
	}
	enqueue(message);
	service_journal();
}

static _Noreturn void fatal(const char *what, int err)
{
	if (err != 0)
		record("lab-crc: %s: %s", what, strerror(err));
	else
		record("lab-crc: %s", what);
	exit(EXIT_FAILURE);
}

static struct timespec now_mono(void)
{
	struct timespec ts;

	if (clock_gettime(CLOCK_MONOTONIC, &ts) != 0)
		fatal("clock_gettime", errno);
	return ts;
}

static uint64_t monotonic_us(void)
{
	struct timespec ts = now_mono();

	return (uint64_t)ts.tv_sec * 1000000u + (uint64_t)ts.tv_nsec / 1000u;
}

static struct timespec add_ns(struct timespec t, long ns)
{
	t.tv_nsec += ns;
	t.tv_sec += t.tv_nsec / NS_PER_SEC;
	t.tv_nsec %= NS_PER_SEC;
	return t;
}

static bool before(struct timespec a, struct timespec b)
{
	return a.tv_sec < b.tv_sec || (a.tv_sec == b.tv_sec && a.tv_nsec < b.tv_nsec);
}

static void sleep_until(struct timespec deadline)
{
	int rc;

	do {
		rc = clock_nanosleep(CLOCK_MONOTONIC, TIMER_ABSTIME, &deadline, NULL);
	} while (rc == EINTR);
	if (rc != 0)
		fatal("clock_nanosleep", rc);
}

static bool is_card_name(const char *name)
{
	const char *digits = name + strlen("card");

	if (strncmp(name, "card", strlen("card")) != 0 || *digits == '\0')
		return false;
	for (; *digits != '\0'; digits++) {
		if (!isdigit((unsigned char)*digits))
			return false;
	}
	return true;
}

/*
 * A card whose sysfs driver link is missing or unreadable is not yet the
 * nvidia card, so it is treated the same as a card bound to another driver.
 */
static bool is_nvidia_card(int sys, const char *card)
{
	char link[sizeof "class/drm/" + NAME_MAX + sizeof "/device/driver"];
	char target[256];
	ssize_t n;
	const char *base;

	snprintf(link, sizeof link, "class/drm/%s/device/driver", card);
	n = readlinkat(sys, link, target, sizeof target - 1);
	if (n < 0)
		return false;
	target[n] = '\0';
	base = strrchr(target, '/');
	base = (base != NULL) ? base + 1 : target;
	return strcmp(base, "nvidia") == 0;
}

/*
 * Returns the fd of the first nvidia card that opens, with its name copied
 * into card, or -1 when no nvidia card is openable yet.
 */
static int open_nvidia_card(int dev, int sys, char *card, size_t card_len)
{
	DIR *dir;
	struct dirent *ent;
	int fd = -1;
	int dri = openat(dev, "dri", O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);

	if (dri < 0)
		return -1;
	dir = fdopendir(dri);
	if (dir == NULL) {
		close(dri);
		return -1;
	}
	while ((ent = readdir(dir)) != NULL) {
		if (!is_card_name(ent->d_name) || !is_nvidia_card(sys, ent->d_name))
			continue;
		fd = openat(dri, ent->d_name, O_RDWR | O_CLOEXEC | O_NOFOLLOW);
		if (fd >= 0) {
			snprintf(card, card_len, "%s", ent->d_name);
			break;
		}
	}
	closedir(dir);
	return fd;
}

static int wait_for_nvidia_card(int dev, int sys, char *card, size_t card_len)
{
	int fd;

	while ((fd = open_nvidia_card(dev, sys, card, card_len)) < 0) {
		service_journal();
		sleep_until(add_ns(now_mono(), CARD_SCAN_PERIOD_NS));
	}
	return fd;
}

static struct head *read_heads(int fd, size_t *count)
{
	drmModeResPtr res;
	struct head *heads;

	res = drmModeGetResources(fd);
	if (res == NULL)
		fatal("drmModeGetResources", errno);
	if (res->count_crtcs <= 0)
		fatal("nvidia card reports no CRTCs", 0);

	*count = (size_t)res->count_crtcs;
	heads = calloc(*count, sizeof *heads);
	if (heads == NULL)
		fatal("calloc", errno);
	for (size_t i = 0; i < *count; i++)
		heads[i].id = res->crtcs[i];
	drmModeFreeResources(res);
	return heads;
}

static void refresh_activity(int fd, struct head *heads, size_t count)
{
	for (size_t i = 0; i < count; i++) {
		drmModeCrtcPtr crtc = drmModeGetCrtc(fd, heads[i].id);

		if (crtc == NULL)
			fatal("drmModeGetCrtc", errno);
		heads[i].active = crtc->mode_valid != 0;
		drmModeFreeCrtc(crtc);
	}
}

static bool any_head_active(const struct head *heads, size_t count)
{
	for (size_t i = 0; i < count; i++) {
		if (heads[i].active)
			return true;
	}
	return false;
}

static void sample_head(int fd, const char *card, struct head *h)
{
	struct drm_nvidia_get_crtc_crc32_v2_params p;
	uint32_t value[3];
	bool supported[3];
	bool changed;
	uint64_t t;
	int rc;

	memset(&p, 0, sizeof p);
	p.crtc_id = h->id;
	do {
		rc = ioctl(fd, DRM_IOCTL_NVIDIA_GET_CRTC_CRC32_V2, &p);
	} while (rc < 0 && errno == EINTR);
	t = monotonic_us();

	if (rc < 0) {
		int err = errno;

		if (!h->error_reported) {
			record("error card=%s crtc=%" PRIu32 " t=%" PRIu64 " errno=%d",
			       card, h->id, t, err);
			h->error_reported = true;
		}
		/* The card fd is gone: the device was removed or never valid. */
		if (err == ENODEV || err == ENXIO || err == EBADF)
			fatal("nvidia card fd lost", err);
		return;
	}

	value[0] = p.comp.value;
	value[1] = p.rg.value;
	value[2] = p.out.value;
	supported[0] = p.comp.supported != 0;
	supported[1] = p.rg.supported != 0;
	supported[2] = p.out.supported != 0;

	changed = !h->has_sample;
	for (size_t i = 0; i < 3; i++) {
		if (value[i] != h->value[i] || supported[i] != h->supported[i])
			changed = true;
	}

	h->error_reported = false;
	h->has_sample = true;
	memcpy(h->value, value, sizeof value);
	memcpy(h->supported, supported, sizeof supported);
	if (!changed)
		return;

	record("sample card=%s crtc=%" PRIu32 " t=%" PRIu64
	       " comp=%08" PRIx32 " rg=%08" PRIx32 " out=%08" PRIx32
	       " comp_sup=%d rg_sup=%d out_sup=%d",
	       card, h->id, t, value[0], value[1], value[2],
	       supported[0], supported[1], supported[2]);
}

static _Noreturn void sample_forever(int fd, const char *card)
{
	struct head *heads;
	size_t count;
	struct timespec next_refresh = { 0, 0 };

	heads = read_heads(fd, &count);

	for (;;) {
		struct timespec round_start = now_mono();

		/*
		 * Activity is re-read every round while no head is active, so a
		 * head that comes up is sampled in the round it first reads active.
		 */
		if (!any_head_active(heads, count) || !before(round_start, next_refresh)) {
			refresh_activity(fd, heads, count);
			next_refresh = add_ns(round_start, ACTIVITY_PERIOD_NS);
		}
		for (size_t i = 0; i < count; i++) {
			if (heads[i].active)
				sample_head(fd, card, &heads[i]);
		}
		service_journal();
		sleep_until(add_ns(now_mono(), PACING_NS));
	}
}

/*
 * Only the live mounts are needed. Anchor /dev and /sys for late card
 * discovery, and use /run as both cwd and root. No initrd directory,
 * private mount namespace or handle to PID 1's root is needed.
 */
static int prepare_sampler(char *card, size_t card_len)
{
	struct __user_cap_header_struct header = { .version = _LINUX_CAPABILITY_VERSION_3 };
	struct __user_cap_data_struct empty[_LINUX_CAPABILITY_U32S_3] = { 0 };
	const uint64_t start = monotonic_us();
	int dev, sys, rc, fd;

	launch_stage = access("/etc/initrd-release", F_OK) == 0 ? "initrd" : "rootfs";
	dev = open("/dev", O_PATH | O_DIRECTORY | O_CLOEXEC);
	if (dev < 0)
		fatal("open /dev", errno);
	sys = open("/sys", O_PATH | O_DIRECTORY | O_CLOEXEC);
	if (sys < 0)
		fatal("open /sys", errno);
	if (chdir("/run") < 0)
		fatal("chdir /run", errno);
	/* NOTIFY_SOCKET still resolves here. All subsequent paths are relative. */
	rc = sd_notify(1, "READY=1");
	if (rc < 0)
		fatal("sd_notify", -rc);
	if (chroot(".") < 0)
		fatal("chroot /run", errno);
	if (syscall(SYS_capset, &header, empty) < 0)
		fatal("capset", errno);
	journal_fd = socket(AF_UNIX, SOCK_DGRAM | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
	if (journal_fd < 0)
		fatal("journal socket", errno);
	record("start t=%" PRIu64, start);

	fd = wait_for_nvidia_card(dev, sys, card, card_len);
	if (drmIsMaster(fd) && drmDropMaster(fd) != 0)
		fatal("drmDropMaster", errno);
	close(dev);
	close(sys);
	return fd;
}

int main(void)
{
	char card[NAME_MAX + 1];
	int fd = prepare_sampler(card, sizeof card);

	sample_forever(fd, card);
}
