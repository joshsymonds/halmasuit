// Host-side QEMU Display1 listener for one GL console on a private bus.
// Scanout selects a buffer. UpdateDMABUF is the virtio-gpu flush and
// QEMU holds the buffer until we reply. Timestamp before readback.
#include <fcntl.h>
#include <EGL/egl.h>
#include <EGL/eglext.h>
#include <GLES3/gl3.h>
#include <GLES2/gl2ext.h>
#include <gbm.h>
#include <gio/gio.h>
#include <stdio.h>
#include <sys/socket.h>
#include <unistd.h>

#define PLANES "org.qemu.Display1.Listener.Unix.ScanoutDMABUF2"
enum { WIDTH = 1280, HEIGHT = 800, ROW = WIDTH * 4 };
static struct gbm_device *device;
static gboolean active;
static gboolean y0_top;
static FILE *raw;
static gboolean trace_only, updated;

static EGLDisplay display;
static GLuint texture;
static PFNGLEGLIMAGETARGETTEXTURE2DOESPROC bind_image;

static void setup(void) {
    display = eglGetPlatformDisplay(EGL_PLATFORM_GBM_KHR, device, NULL);
    if (!eglInitialize(display, NULL, NULL))
        g_error("EGL initialization failed");
    const EGLint config[] = {EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE};
    EGLContext context = eglCreateContext(display, EGL_NO_CONFIG_KHR, EGL_NO_CONTEXT, config);
    if (!eglMakeCurrent(display, EGL_NO_SURFACE, EGL_NO_SURFACE, context))
        g_error("Surfaceless context unavailable");
    bind_image = (PFNGLEGLIMAGETARGETTEXTURE2DOESPROC)
        eglGetProcAddress("glEGLImageTargetTexture2DOES");
    if (!bind_image)
        g_error("EGL image textures unavailable");
    GLuint fbo;
    glGenFramebuffers(1, &fbo);
    glBindFramebuffer(GL_FRAMEBUFFER, fbo);
    glGenTextures(1, &texture);
    glBindTexture(GL_TEXTURE_2D, texture);
}

static void import_image(const struct gbm_import_fd_modifier_data *data) {
    EGLAttrib attrs[7 + GBM_MAX_PLANES * 10] = {
        EGL_WIDTH, WIDTH, EGL_HEIGHT, HEIGHT, EGL_LINUX_DRM_FOURCC_EXT, data->format
    };
    unsigned next = 6;
    for (unsigned i = 0; i < data->num_fds; i++) {
        EGLAttrib base = i == 3 ? EGL_DMA_BUF_PLANE3_FD_EXT : EGL_DMA_BUF_PLANE0_FD_EXT + 3 * i;
        attrs[next++] = base;
        attrs[next++] = data->fds[i];
        attrs[next++] = base + 1;
        attrs[next++] = data->offsets[i];
        attrs[next++] = base + 2;
        attrs[next++] = data->strides[i];
        attrs[next++] = EGL_DMA_BUF_PLANE0_MODIFIER_LO_EXT + 2 * i;
        attrs[next++] = (uint32_t)data->modifier;
        attrs[next++] = EGL_DMA_BUF_PLANE0_MODIFIER_HI_EXT + 2 * i;
        attrs[next++] = data->modifier >> 32;
    }
    attrs[next] = EGL_NONE;
    EGLImage image = eglCreateImage(display, EGL_NO_CONTEXT, EGL_LINUX_DMA_BUF_EXT, NULL, attrs);
    if (!image)
        g_error("EGL import failed: %x", eglGetError());
    bind_image(GL_TEXTURE_2D, image);
    eglDestroyImage(display, image);
    glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, texture, 0);
    if (glGetError() || glCheckFramebufferStatus(GL_FRAMEBUFFER) != GL_FRAMEBUFFER_COMPLETE)
        g_error("Incomplete QEMU framebuffer");
}

static void scanout(GDBusMessage *message) {
    struct gbm_import_fd_modifier_data data = {0};
    guint x, y, w, h;
    g_autoptr(GVariant) handles = NULL, offsets = NULL, strides = NULL;
    g_variant_get(g_dbus_message_get_body(message), "(@ahuuuu@au@auuuuutb)",
                  &handles, &x, &y, &w, &h, &offsets, &strides, &data.num_fds,
                  &data.format, &data.width, &data.height, &data.modifier, &y0_top);
    if (!texture)
        setup();
    active = FALSE;
    if (access("record", F_OK))
        return;

    if (x || y || w != WIDTH || h != HEIGHT || data.width != w || data.height != h ||
        (data.format != GBM_FORMAT_XBGR8888 && data.format != GBM_FORMAT_ABGR8888))
        g_error("Unexpected scanout %ux%u at %u,%u in %ux%u format %08x",
                w, h, x, y, data.width, data.height, data.format);
    if (!data.num_fds || data.num_fds > GBM_MAX_PLANES ||
        g_variant_n_children(handles) != data.num_fds ||
        g_variant_n_children(offsets) != data.num_fds ||
        g_variant_n_children(strides) != data.num_fds)
        g_error("Invalid DMA-BUF planes");
    GUnixFDList *list = g_dbus_message_get_unix_fd_list(message);
    for (unsigned i = 0; i < data.num_fds; i++) {
        int index;
        g_variant_get_child(handles, i, "h", &index);
        data.fds[i] = g_unix_fd_list_get(list, index, NULL);
        g_variant_get_child(offsets, i, "u", &data.offsets[i]);
        g_variant_get_child(strides, i, "u", &data.strides[i]);
    }
    import_image(&data);
    for (unsigned i = 0; i < data.num_fds; i++)
        close(data.fds[i]);
    active = TRUE;
}

// Four preallocated buffers let the display resume before file I/O.
// Backpressure on a full queue is preferable to silently dropping a frame.
struct frame {
    gint64 stamp, cost;
    gboolean invert;
    unsigned char pixels[HEIGHT][ROW];
};

static struct frame frames[4], stop;
static GAsyncQueue *available, *pending;

static gpointer writer(gpointer unused G_GNUC_UNUSED) {
    for (;;) {
        struct frame *frame = g_async_queue_pop(pending);
        if (frame == &stop)
            return NULL;
        for (unsigned y = 0; y < HEIGHT; y++) {
            unsigned row = frame->invert ? HEIGHT - 1 - y : y;
            if (fwrite(frame->pixels[row], ROW, 1, raw) != 1)
                g_error("Frame write failed");
        }
        if (fflush(raw) || printf("%" G_GINT64_FORMAT "\t%" G_GINT64_FORMAT "\n",
                                   frame->stamp, frame->cost) < 0 || fflush(stdout))
            g_error("Frame flush failed");
        g_async_queue_push(available, frame);
    }
}

static void capture(void) {
    gint64 stamp = g_get_monotonic_time();
    struct frame *frame = g_async_queue_pop(available);
    frame->stamp = stamp;
    // glReadPixels starts at the lower left. Match virgl's scanout
    // orientation when serializing rows in top-to-bottom file order.
    frame->invert = y0_top;
    glReadPixels(0, 0, WIDTH, HEIGHT, GL_RGBA, GL_UNSIGNED_BYTE, frame->pixels);
    if (glGetError())
        g_error("QEMU readback failed");
    frame->cost = g_get_monotonic_time() - stamp;
    g_async_queue_push(pending, frame);
}

// This peer connection carries only the QEMU Display1.Listener protocol.
static GDBusMessage *receive(GDBusConnection *peer, GDBusMessage *msg,
                             gboolean incoming, gpointer unused G_GNUC_UNUSED) {
    if (!incoming || g_dbus_message_get_message_type(msg) != G_DBUS_MESSAGE_TYPE_METHOD_CALL)
        return msg;
    const char *method = g_dbus_message_get_member(msg);
    g_autoptr(GDBusMessage) reply = g_dbus_message_new_method_reply(msg);
    if (g_str_equal(method, "GetAll")) {
        GVariantBuilder props;
        g_variant_builder_init(&props, G_VARIANT_TYPE_VARDICT);
        const char *interfaces[] = {PLANES, NULL};
        g_variant_builder_add(&props, "{sv}", "Interfaces", g_variant_new_strv(interfaces, -1));
        g_dbus_message_set_body(reply, g_variant_new("(a{sv})", &props));
    } else if (g_str_equal(method, "ScanoutDMABUF2")) {
        scanout(msg);
    } else if (g_str_equal(method, "UpdateDMABUF")) {
        if (active) {
            updated = TRUE;
            if (!trace_only && !access("record", F_OK))
                capture();
        }
    } else if (!access("record", F_OK)) {
        g_error("Unexpected display event while recording: %s", method);
    }
    if (!g_dbus_connection_send_message(peer, reply, G_DBUS_SEND_MESSAGE_FLAGS_NONE, NULL, NULL))
        g_error("Failed to acknowledge QEMU");
    g_object_unref(msg);
    return NULL;
}

static gboolean connected;

static void connect_console(GDBusConnection *bus, const char *name G_GNUC_UNUSED,
                            const char *owner, gpointer loop G_GNUC_UNUSED) {
    int sockets[2];
    if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, sockets))
        g_error("socketpair failed");
    g_autoptr(GUnixFDList) fds = g_unix_fd_list_new_from_array(&sockets[1], 1);
    GError *error = NULL;
    g_autoptr(GVariant) result = g_dbus_connection_call_with_unix_fd_list_sync(
        bus, owner, "/org/qemu/Display1/Console_0", "org.qemu.Display1.Console",
        "RegisterListener", g_variant_new("(h)", 0), NULL, G_DBUS_CALL_FLAGS_NONE,
        10000, fds, NULL, NULL, &error);
    if (!result)
        g_error("QEMU registration failed: %s", error->message);
    g_autoptr(GSocket) socket = g_socket_new_from_fd(sockets[0], NULL);
    g_autoptr(GSocketConnection) stream = g_socket_connection_factory_create_connection(socket);
    GDBusConnection *peer = g_dbus_connection_new_sync(G_IO_STREAM(stream), NULL,
        G_DBUS_CONNECTION_FLAGS_AUTHENTICATION_CLIENT |
        G_DBUS_CONNECTION_FLAGS_DELAY_MESSAGE_PROCESSING, NULL, NULL, &error);
    if (!peer)
        g_error("Display connection failed: %s", error->message);
    g_dbus_connection_add_filter(peer, receive, NULL, NULL);
    g_dbus_connection_start_message_processing(peer);
    connected = TRUE;
    g_printerr("Listening on QEMU console 0\n");
}

static void disconnected(GDBusConnection *bus G_GNUC_UNUSED, const char *name G_GNUC_UNUSED,
                         gpointer loop) {
    if (connected)
        g_main_loop_quit(loop);
}

int main(int argc, char **argv) {
    trace_only = argc == 2 && g_str_equal(argv[1], "--trace");
    if (argc != 1 && !trace_only)
        g_error("usage: listener [--trace]");
    int fd = open("/dev/dri/renderD128", O_RDWR | O_CLOEXEC);
    if (fd < 0 || !(device = gbm_create_device(fd)))
        g_error("Cannot open render node");
    raw = fopen("frames.rgba", "wx");
    if (!raw)
        g_error("Cannot create raw output");
    available = g_async_queue_new();
    pending = g_async_queue_new();
    for (unsigned i = 0; i < G_N_ELEMENTS(frames); i++)
        g_async_queue_push(available, &frames[i]);
    GThread *thread = g_thread_new("writer", writer, NULL);
    GMainLoop *loop = g_main_loop_new(NULL, FALSE);
    g_bus_watch_name(G_BUS_TYPE_SESSION, "org.qemu", G_BUS_NAME_WATCHER_FLAGS_NONE,
                     connect_console, disconnected, loop, NULL);
    g_main_loop_run(loop);
    g_async_queue_push(pending, &stop);
    g_thread_join(thread);
    long bytes = ftell(raw);
    gboolean valid = trace_only ? updated && bytes == 0 : bytes > 0;
    return !fclose(raw) && valid ? 0 : 1;
}
