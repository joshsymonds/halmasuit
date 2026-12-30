/* Offline only. Exercise NVIDIA's private proposal, KAPI dispatch, request
 * conversion and pending-core rejection. Never issue or acknowledge an IOCTL. */
#include "src/nvkms-modeset.c"
#include "src/nvkms-evo4.c"
#include "lib/nvkms-sync.c"
#include "kapi/src/nvkms-kapi.c"
#include "nvkms-ioctl.h"
#include "nvidia-boot-import.h"
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(test) do { if (!(test)) { \
    fprintf(stderr, "import:%d failed: %s\n", __LINE__, #test); exit(1); \
} } while (0)

/* The pending-core guard must return before the first work area allocation.
 * An unexpected continuation is fatal. The linker drops unreachable paths. */
_Noreturn void *nvPreallocGet(NVDevEvoPtr dev, enum NVPreallocType type, size_t size)
{
    abort();
}
#include "src/nvkms-flip.c"

void *nvInternalAlloc(size_t size, NvBool zero) { return zero ? calloc(1, size) : malloc(size); }
void nvInternalFree(void *ptr) { free(ptr); }
void *nvkms_memset(void *p, NvU8 c, size_t n) { return memset(p, c, n); }
void *nvkms_memcpy(void *dst, const void *src, size_t n) { return memcpy(dst, src, n); }
NvU32 nvKmsKapiGetDisplaySemaphoreOffset(NvU32 index) { abort(); }

static unsigned resultLogs;
#ifdef MATCHED
static NvBool sawCurrent, sawDisplaced;
#endif
void nvEvoLog(NVEvoLogType type, const char *format, ...)
{
#ifdef MATCHED
    if (strstr(format, "event=flip_arm ")) return;
    if (strstr(format, "event=flip_observe ")) {
        char line[512];
        va_list args;
        va_start(args, format);
        int n = vsnprintf(line, sizeof(line), format, args);
        va_end(args);
        CHECK(n > 0 && (size_t)n < sizeof(line));
        if (strstr(line, "sample=0 age=1 ")) {
            CHECK(strstr(line, "begun=1 finished=0 fresh=1") && strstr(line, "released=0"));
            sawCurrent = TRUE;
        }
        if (strstr(line, "sample=0 age=2 ")) {
            CHECK(strstr(line, "begun=1 finished=0 fresh=1") && strstr(line, "released=1"));
            sawDisplaced = TRUE;
        }
        return;
    }
#endif
    if (strstr(format, "event=kapi_result ")) {
        char line[512];
        va_list args;
        va_start(args, format);
        int n = vsnprintf(line, sizeof(line), format, args);
        va_end(args);
        CHECK(n > 0 && (size_t)n < sizeof(line));
        CHECK(strstr(line, "ioctl_ok=0 status=-1 disp_status=-1 head_status=-1"));
        ++resultLogs;
    } else {
        CHECK(strstr(format, "event=kapi_modeset ") != NULL);
    }
}

static NVDevEvoRec dev;
static NVDispEvoRec disp;
/* Distinct identities for NVIDIA's pointer comparisons, never dereferenced. */
static const struct NvKmsPerOpenDev *const external = (const void *)&disp;
static NVConnectorEvoRec connector;
static struct BootSample sample;
static struct NvKmsKapiHeadModeSetConfig target;
static NvU32 words[NVCA7D_TILE_SET_TILE_SIZE(0) / sizeof(NvU32) + 1];
#define WORD(method) words[NVCA7D_##method / sizeof(NvU32)]
enum { ROOT_ID = 0x2000, SURFACE = 42, EPOCH = 7 };

static void fixture(void)
{
    /* Only the raster, root, head and class are based on the recording.
     * All other readbacks, validation and ownership are hypothetical. */
    memset(&dev, 0, sizeof(dev));
    memset(&disp, 0, sizeof(disp));
    memset(words, 0, sizeof(words));
    static NVEvoSubDeviceRec sd;
    static NVEvoChannel core, windows[2];
    sd.pCoreDma = words;
    dev.pSubDevices[0] = &sd;
    dev.core = &core;
    dev.coreChannelDma.dmaArmedSize = sizeof(words);
    dev.modesetOwner = external;
    dev.nDispEvo = dev.numSubDevices = 1;
    dev.numHeads = dev.numApiHeads = 4;
    dev.numWindows = 8;
    for (NvU32 win = 0; win < dev.numWindows; ++win) {
        dev.headForWindow[win] = win / 2;
        if (win < ARRAY_LEN(windows)) {
            windows[win].channelMask = NVBIT64(1 + win);
            dev.window[win] = dev.head[0].layer[win] = &windows[win];
        }
    }
    dev.head[0].numLayers = dev.apiHead[0].numLayers = 2;
    dev.coreChannelDma.coreChannelClass = NVCA7D_CORE_CHANNEL_DMA;
    dev.pDispEvo[0] = &disp;
    dev.pNvKmsOpenDev = (void *)&dev;
    disp.pDevEvo = &dev;
    connector = (NVConnectorEvoRec){
        .pDispEvo = &disp, .pDpLibConnector = (void *)&connector,
        .displayId = nvNvU32ToDpyId(ROOT_ID),
        .or = {.type = NV0073_CTRL_SPECIFIC_OR_TYPE_SOR, .primary = 1, .ownerHeadMask = {[1] = 1},
               .protocol = NV0073_CTRL_SPECIFIC_OR_PROTOCOL_SOR_DP_A},
    };
    disp.vbiosDpyConfig[0] = disp.apiHeadState[0].activeDpys =
        nvAddDpyIdToEmptyDpyIdList(connector.displayId);
    nvAssignHwHeadsMaskApiHeadState(&disp.apiHeadState[0], 1);
    disp.headState[0].pConnectorEvo = &connector;
    disp.headState[0].activeRmId = ROOT_ID;
    WORD(HEAD_SET_DISPLAY_ID(0, 0)) = ROOT_ID;
    WORD(SOR_SET_CONTROL(1)) = DRF_DEF(CA7D, _SOR_SET_CONTROL, _PROTOCOL, _DP_A) | 1;
    WORD(HEAD_SET_TILE_MASK(0)) = 1;
    WORD(TILE_SET_TILE_SIZE(0)) = 2560U << 16;
    WORD(WINDOW_SET_PHYSICAL(0)) = 1;
    WORD(WINDOW_SET_PHYSICAL(1)) = 2;
    WORD(HEAD_SET_RASTER_SIZE(0)) = 2720 | (1481U << 16);
    WORD(HEAD_SET_RASTER_SYNC_END(0)) = 31 | (4U << 16);
    WORD(HEAD_SET_RASTER_BLANK_END(0)) = 111 | (37U << 16);
    WORD(HEAD_SET_RASTER_BLANK_START(0)) = 2671 | (1477U << 16);
    WORD(HEAD_SET_PIXEL_CLOCK_FREQUENCY(0)) = 241500000;
    WORD(HEAD_SET_VIEWPORT_SIZE_IN(0)) = WORD(HEAD_SET_VIEWPORT_SIZE_OUT(0)) =
        2560 | (1440U << 16);
    WORD(HEAD_SET_CONTROL_OUTPUT_RESOURCE(0)) =
        DRF_DEF(CA7D, _HEAD_SET_CONTROL_OUTPUT_RESOURCE, _PIXEL_DEPTH, _BPP_24_444) |
        DRF_DEF(CA7D, _HEAD_SET_CONTROL_OUTPUT_RESOURCE, _VSYNC_POLARITY, _NEGATIVE_TRUE);

    /* Use the driver's existing import from the simulated ARMED mapping. */
    EvoInitHwHeadMultiTileConfigCA(&dev);
    sample = (struct BootSample){
        .epoch = EPOCH, .idle = TRUE, .armedComplete = TRUE, .armed = words, .bytes = sizeof(words),
        .nativeGroupReady = TRUE, .windowStateReady = TRUE,
        .activeOk = TRUE, .orOk = TRUE, .linkOk = TRUE, .sinkOk = TRUE, .wireOk = TRUE,
        .fixedRgbSst = TRUE, .topologyStable = TRUE, .modeValidated = TRUE, .resourcesValidated = TRUE,
        .active = {.displayId = ROOT_ID},
        .output = {.displayId = ROOT_ID, .rootPortId = ROOT_ID, .index = 1, .bIsLitByVbios = TRUE,
                   .ditherType = NV0073_CTRL_SPECIFIC_OR_DITHER_TYPE_OFF,
                   .type = NV0073_CTRL_SPECIFIC_OR_TYPE_SOR,
                   .protocol = NV0073_CTRL_SPECIFIC_OR_PROTOCOL_SOR_DP_A},
        .tx = {.displayId = ROOT_ID, .laneCount = 4, .linkBW = 0x14},
        .sink = {.displayId = ROOT_ID, .bandwidth = 0x14, .laneCountSet = 0x84, .coding = 1,
                 .power = 1, .laneStatus = {0x77, 0x77}, .align = 1, .sinkStatus = 1},
        .firmwareMaxLanes = 4, .firmwareMaxBW = 0x14, .policyMaxLanes = 4, .policyMaxBW = 0x14,
        .wire = {.pixelClockHz = 241500000, .refreshRate = 60000,
                 .hVisible = 2560, .hSyncStart = 2608, .hSyncEnd = 2640, .hTotal = 2720,
                 .vVisible = 1440, .vSyncStart = 1443, .vSyncEnd = 1448, .vTotal = 1481,
                 .flags = {.hSyncPos = TRUE, .vSyncNeg = TRUE}},
    };
    target = (struct NvKmsKapiHeadModeSetConfig){
        .bActive = TRUE, .numDisplays = 1, .displays = {ROOT_ID}, .mode.timings = sample.wire,
        .olutFpNormScale = NVKMS_OLUT_FP_NORM_SCALE_DEFAULT,
    };
}

static NvU32 command;
static NvBool committing;
static unsigned pendingRejections;

NvBool nvkms_ioctl_from_kapi_try_pmlock(struct nvkms_per_open *open, NvU32 cmd,
                                       void *data, size_t size)
{
    CHECK(!command);
    command = cmd;
    if (cmd == NVKMS_IOCTL_SET_MODE) {
        const struct NvKmsSetModeParams *p = data;
        CHECK(size == sizeof(*p) && p->request.commit == committing);
        CHECK(p->request.disp[0].requestedHeadsBitMask == 1);
        CHECK(p->request.disp[0].head[0].mode.timings.pixelClockHz == target.mode.timings.pixelClockHz);
#ifdef CONTINUITY
        if (target.bActive && target.numDisplays == 1) {
            const struct NvKmsSetModeOneHeadRequest *h = &p->request.disp[0].head[0];
            const NvBool fixed = target.displays[0] == ROOT_ID &&
                target.mode.timings.pixelClockHz == 241500000 &&
                target.mode.timings.hTotal == 2720 && target.mode.timings.vTotal == 1481 &&
                target.mode.timings.hVisible == 2560 && target.mode.timings.vVisible == 1440;
            CHECK(h->allowGsync == !fixed);
            CHECK(h->allowAdaptiveSync == (fixed ? NVKMS_ALLOW_ADAPTIVE_SYNC_DISABLED :
                                                 NVKMS_ALLOW_ADAPTIVE_SYNC_ALL));
        }
#endif
    } else {
        const struct NvKmsFlipParams *p = data;
        CHECK(cmd == NVKMS_IOCTL_FLIP && size == sizeof(*p));
        CHECK(p->request.commit == committing && p->request.numFlipHeads == 1);
        const struct NvKmsFlipRequestOneHead *h = nvKmsNvU64ToPointer(p->request.pFlipHead);
        CHECK(!h->head && !h->sd && h->flip.layer[0].surface.specified);
        CHECK(h->flip.layer[0].surface.handle[0] == SURFACE);
        if (dev.coreInitMethodsPending) {
            /* Direct unit call, bypassing ioctl plumbing in the test process. */
            struct NvKmsFlipReply reply = {.flipResult = NV_KMS_FLIP_RESULT_SUCCESS};
            CHECK(!nvFlipEvo(&dev, external, h, 1, committing, &reply, FALSE, TRUE));
            CHECK(reply.flipResult == NV_KMS_FLIP_RESULT_INVALID_PARAMS);
            ++pendingRejections;
        }
    }
    return FALSE;
}

/* Model the DRM delta from an empty or inherited CRTC. Never edit an
 * existing request to turn it into a flip. KAPI makes its own decision. */
static void dispatch(const struct NvKmsKapiHeadModeSetConfig *old, NvU32 expected,
                     NvBool hdrChanged, NvBool invalidSync)
{
    static struct NvKmsKapiSurface surface = {.hKmsHandle = SURFACE};
    static struct NvKmsKapiRequestedModeSetConfig req;
    memset(&req, 0, sizeof(req));
    req.headsMask = 1;
    struct NvKmsKapiHeadRequestedConfig *h = &req.headRequestedConfig[0];
    h->modeSetConfig = target;
    h->flags.modeChanged = !old || !sameRaster(&old->mode.timings, &target.mode.timings);
    h->flags.activeChanged = !old || old->bActive != target.bActive;
    h->flags.displaysChanged = !old || old->numDisplays != target.numDisplays ||
                               old->displays[0] != target.displays[0];
    h->flags.hdrInfoFrameChanged = hdrChanged;
    struct NvKmsKapiLayerRequestedConfig *layer = &h->layerRequestedConfig[0];
    layer->flags.surfaceChanged = TRUE;
    layer->config.surface = &surface;
    layer->config.srcWidth = layer->config.dstWidth = target.mode.timings.hVisible;
    layer->config.srcHeight = layer->config.dstHeight = target.mode.timings.vVisible;
    layer->config.syncParams.preSyncptSpecified = invalidSync;

    /* Independent fixtures. The stub always refuses the ioctl. No commit
     * is attempted on a device after failed TEST_ONLY validation. */
    for (unsigned i = 0; i < 2; ++i) {
        static struct NvKmsKapiDevice device;
        static struct NvKmsKapiModeSetReplyConfig reply;
        memset(&device, 0, sizeof(device));
        command = 0;
        resultLogs = 0;
        committing = i;
        CHECK(!ApplyModeSetConfig(&device, &req, &reply, committing));
        CHECK(command == (invalidSync && committing ? 0 : expected));
#ifdef LAB
        CHECK(resultLogs == (unsigned)(command == NVKMS_IOCTL_SET_MODE &&
              target.bActive && target.numDisplays == 1 &&
              target.mode.timings.hVisible == 2560 && target.mode.timings.vVisible == 1440));
#else
        CHECK(!resultLogs);
#endif
    }
}

static unsigned fallbacks;
static void reject(unsigned line)
{
    struct BootRoute route;
    memset(&route, 0xa5, sizeof(route));
    unsigned char before[sizeof(route)];
    memcpy(before, &route, sizeof(route));
    if (stageBootRoute(&disp, external, &sample, EPOCH, &target, &route)) {
        fprintf(stderr, "unexpected import at line %u\n", line);
        exit(1);
    }
    CHECK(!memcmp(before, &route, sizeof(route)));
    dispatch(NULL, NVKMS_IOCTL_SET_MODE, FALSE, FALSE);
    ++fallbacks;
}

static void negativeCases(void)
{
#define REJECT(change) do { fixture(); change; reject(__LINE__); } while (0)
    REJECT(dev.coreInitMethodsPending = TRUE);
    REJECT(dev.modesetOwnerOrSubOwnerChanged = TRUE);
    REJECT(dev.modesetOwner = NULL);
    REJECT(dev.core = NULL);
    REJECT(sample.nativeGroupReady = FALSE);
    REJECT(sample.windowStateReady = FALSE);
    REJECT(sample.epoch--);
    REJECT(sample.idle = FALSE);
    REJECT(sample.armedComplete = FALSE);
    REJECT(sample.bytes--);
    REJECT(dev.coreChannelDma.dmaArmedSize--);
    REJECT(sample.armed = NULL);
    REJECT(dev.coreChannelDma.coreChannelClass = 0);
    REJECT(sample.activeOk = FALSE);
    REJECT(sample.orOk = FALSE);
    REJECT(sample.active.flags = 2); /* stale GOP */
    REJECT(sample.output.bIsDispDynamic = TRUE);
    REJECT(sample.output.rootPortId = 0x800);
    REJECT(sample.output.index = NV_INVALID_OR);
    REJECT(sample.output.protocol = NV0073_CTRL_SPECIFIC_OR_PROTOCOL_SOR_DP_B);
    REJECT(WORD(HEAD_SET_DISPLAY_ID(0, 0)) = 0x800);
    REJECT(WORD(SOR_SET_CONTROL(1)) ^= 3);
    REJECT(connector.or.ownerHeadMask[1] = 8);
    REJECT(connector.or.ownerHeadMask[2] = 1);
    REJECT(disp.apiHeadState[0].hwHeadsMask = 8);
    REJECT(disp.apiHeadState[1].hwHeadsMask = 1);
    REJECT(disp.headState[1].activeRmId = ROOT_ID);
    REJECT(disp.vbiosDpyConfig[1] = disp.vbiosDpyConfig[0]);
    REJECT(disp.headState[1].pConnectorEvo = &connector);
    REJECT(WORD(HEAD_SET_TILE_MASK(0)) = 3);
    REJECT(WORD(WINDOW_SET_CONTROL(1)) = 1);
    REJECT(WORD(WINDOW_SET_PHYSICAL(1)) = 1);
    REJECT(sample.wireOk = FALSE);
    REJECT(sample.fixedRgbSst = FALSE);
    REJECT(sample.wire.hSyncStart++);
    REJECT(dev.head[0].layer[0] = dev.window[1]);
    REJECT(WORD(HEAD_SET_RASTER_SYNC_END(0))++);
    REJECT(WORD(HEAD_SET_RASTER_BLANK_END(0))++);
    REJECT(WORD(HEAD_SET_RASTER_BLANK_START(0))++);
    REJECT(WORD(HEAD_SET_RASTER_SIZE(0))++);
    REJECT(WORD(HEAD_SET_PIXEL_CLOCK_FREQUENCY_HI(0)) = 1);
    REJECT(WORD(HEAD_SET_PIXEL_CLOCK_FREQUENCY(0)) |= 1U << 31);
    REJECT(WORD(HEAD_SET_CONTROL_OUTPUT_RESOURCE(0)) ^= 8);
    REJECT(WORD(HEAD_SET_VIEWPORT_SIZE_IN(0)) = 1024 | (768U << 16));
    REJECT(WORD(HEAD_SET_DSC_CONTROL(0)) = 1);
    REJECT(sample.linkOk = FALSE);
    REJECT(sample.sinkOk = FALSE);
    REJECT(sample.tx.displayId = 0x800);
    REJECT(sample.tx.laneCount = 0);
    REJECT(sample.tx.linkBW = 0);
    REJECT(sample.tx.dp2LinkBW = 1000);
    REJECT(sample.tx.bFECEnabled = TRUE);
    REJECT(sample.sink.laneCountSet = 0x82);
    REJECT(sample.sink.bandwidth = 0x1e);
    REJECT(sample.sink.coding = 2);
    REJECT(sample.sink.power = 2);
    REJECT(sample.sink.mst = 1);
    REJECT(sample.sink.training = 1);
    REJECT(sample.sink.laneStatus[1] = 0x37);
    REJECT(sample.sink.align = 0x81);
    REJECT(sample.sink.sinkStatus = 0);
    REJECT(sample.firmwareMaxBW = 0);
    REJECT(sample.policyMaxLanes = 2);
    REJECT(sample.topologyStable = FALSE);
    REJECT(sample.modeValidated = FALSE);
    REJECT(sample.resourcesValidated = FALSE);
    REJECT(target.mode.timings.vSyncEnd++);
    REJECT(target.mode.timings.flags.interlaced = TRUE);
    REJECT(target.displays[0] = 0x800);
    REJECT(target.numDisplays = 2);
    REJECT(target.vrrEnabled = TRUE);
    REJECT(target.mode.timings.refreshRate = 120000);
    REJECT(target.dithering.state = NV_KMS_DPY_ATTRIBUTE_REQUESTED_DITHERING_ENABLED);
    REJECT(target.colorimetry = NVKMS_OUTPUT_COLORIMETRY_BT2100);
#undef REJECT
    fixture();
    sample.tx.linkBW = sample.sink.bandwidth = sample.firmwareMaxBW = sample.policyMaxBW = 6;
    reject(__LINE__); /* 4 lanes at RBR cannot carry the 24 bpp raster. */
    printf("import rejected=%u unchanged_output fallback=SET_MODE\n", fallbacks);
}

#ifdef MATCHED
/* Drive the actual matched-image hook with in-memory KAPI pages.
 * Each normal notifier and the entire fence pool must survive unchanged. */
static void flipObservation(void)
{
    static struct NvKmsKapiDevice device;
    static struct NvKmsFlipRequestOneHead request;
    static NvU32 page[1024], pool[1024];
    struct NvKmsFlipCommonParams *f = &request.flip;
    struct NvKmsChannelSyncObjects *sync = &f->layer[0].syncObjects.val;
    struct NvKmsNIsoSurface *note = &f->layer[0].completionNotifier.val.surface;
    device.notifier.mapped = TRUE;
    device.notifier.hKmsHandle = 10;
    device.notifier.pLinearAddress = page;
    device.notifier.format = NVKMS_NISO_FORMAT_FOUR_WORD_NVDISPLAY;
    device.semaphore.mapped = TRUE;
    device.semaphore.hKmsHandle = 11;
    device.semaphore.pLinearAddress = pool;
    device.numDisplaySemaphores = 256;
    f->layer[0].surface.specified = TRUE;
    f->layer[0].completionNotifier.specified = TRUE;
    f->layer[0].syncObjects.specified = TRUE;
    note->surfaceHandle = 10;
    note->format = device.notifier.format;
    f->layer[0].surface.handle[0] = 20;
    request.head = 1;
    CHECK(HsObserveFlip(&device, &request, 1) == HS_FLIP_COUNT && !device.hsPrimaryFlips);
    request.head = 0;
    for (unsigned i = 0; i < 60; i++) {
        CHECK(HsObserveFlip(&device, &request, 1) == HS_FLIP_COUNT);
        CHECK(!sync->u.semaphores.release.surface.surfaceHandle);
    }
    /* A shared-only HAL must never get a release-only request. */
    CHECK(HsObserveFlip(&device, &request, 1) == HS_FLIP_COUNT);
    CHECK(!sync->u.semaphores.release.surface.surfaceHandle && !device.hsFlips[0].value);
    device.hsPrimaryFlips = 60;
    device.hsIndependentRelease = TRUE;
    for (unsigned i = 0; i < HS_FLIP_COUNT + 3; i++) {
        const unsigned slot = i % 2;
        f->layer[0].surface.handle[0] = 20 + slot;
        note->offsetInWords = 4 * slot;
        memset(sync, 0, sizeof(*sync));
        if (i == 2) {
            sync->u.semaphores.release.surface.surfaceHandle = 11;
            sync->u.semaphores.release.surface.offsetInWords = 20;
            sync->u.semaphores.release.value = NVKMS_KAPI_SEMAPHORE_VALUE_DONE;
            sync->u.semaphores.acquire.surface = sync->u.semaphores.release.surface;
            sync->u.semaphores.acquire.value = NVKMS_KAPI_SEMAPHORE_VALUE_READY;
        }
        if (i == 3) sync->u.semaphores.acquire.surface.surfaceHandle = 11;
        if (i == 4) sync->useSyncpt = TRUE;
        if (i == 5) note->offsetInWords = 1024;
        NvU32 original[1024], fences[1024];
        memcpy(original, page, sizeof(page));
        memcpy(fences, pool, sizeof(pool));
        struct NvKmsFlipRequestOneHead before = request;
        const NvU32 index = HsObserveFlip(&device, &request, 1);
        if (i < HS_FLIP_COUNT && (i < 2 || i >= 6)) {
            CHECK(index == i && device.hsFlips[i].dedicated);
            const struct NvKmsSemaphore *rel = &sync->u.semaphores.release;
            CHECK(rel->surface.surfaceHandle == 10 && rel->value == 0x48530001U + i);
            CHECK(rel->surface.offsetInWords == 4 * (HS_FLIP_BASE + i));
            CHECK(!page[rel->surface.offsetInWords]);
            before.flip.layer[0].syncObjects.val.u.semaphores.release = *rel;
        } else if (i == 2) {
            CHECK(index == i && !device.hsFlips[i].dedicated && device.hsFlips[i].releaseIndex == 5);
        } else if (i == 3) {
            CHECK(index == i && !device.hsFlips[i].value);
        } else CHECK(index == HS_FLIP_COUNT);
        CHECK(!memcmp(&before, &request, sizeof(request)));
        CHECK(!memcmp(original, page, sizeof(page)) && !memcmp(fences, pool, sizeof(pool)));
        if (i >= HS_FLIP_COUNT) continue;
        if (device.hsFlips[i].dedicated) {
            HsReadFlip(&device, i, 0);
            nvKmsSetNotifier(slot, page, 0x110000010ULL + i * 32);
            if (i == 1) page[4 * HS_FLIP_BASE] = device.hsFlips[0].value;
        }
    }
    CHECK(device.hsPrimaryFlips == 60 + HS_FLIP_COUNT + 2);
    CHECK(sawCurrent && sawDisplaced);
}
#endif

#ifdef CONTINUITY
static void liveNotifier(void)
{
    static struct NvKmsKapiDevice device;
    static NvU32 page[1024];
    struct NvKmsNIsoSurface note = { };
    NvU64 stamp = 0;
    device.notifier.mapped = TRUE;
    device.notifier.hKmsHandle = note.surfaceHandle = 10;
    device.notifier.pLinearAddress = page;
    device.notifier.format = note.format = NVKMS_NISO_FORMAT_FOUR_WORD_NVDISPLAY;
    nvKmsSetNotifier(0, page, 0x110000010ULL);
    CHECK(nvHsReadFirst(&device, &note, &stamp, TRUE));
    CHECK(stamp == 0x110000010ULL);
    CHECK(!nvHsReadFirst(&device, &note, &stamp, FALSE));
    nvKmsSetNotifier(0, page, 0x110000020ULL);
    CHECK(nvHsReadFirst(&device, &note, &stamp, FALSE));
    note.offsetInWords = 4;
    CHECK(!nvHsReadFirst(&device, &note, &stamp, TRUE));
    note.offsetInWords = 1;
    CHECK(!nvHsReadFirst(&device, &note, &stamp, TRUE));
    note.offsetInWords = 0;
    note.surfaceHandle++;
    CHECK(!nvHsReadFirst(&device, &note, &stamp, FALSE));
    note.surfaceHandle--;
    device.notifier.mapped = FALSE;
    CHECK(!nvHsReadFirst(&device, &note, &stamp, TRUE));
}
#endif

int main(void)
{
#ifdef CONTINUITY
    liveNotifier();
#endif
#ifdef MATCHED
    flipObservation();
#endif
    struct BootRoute route;
    fixture();
    dev.coreInitMethodsPending = TRUE;
    dev.modesetOwnerOrSubOwnerChanged = TRUE;
    reject(__LINE__);
    CHECK(!InheritPreviousModesetState(&dev, external));
    /* Even an independently constructed surface-only request fails here. */
    dispatch(&target, NVKMS_IOCTL_FLIP, FALSE, FALSE);
    CHECK(pendingRejections == 2 && dev.coreInitMethodsPending && dev.modesetOwnerOrSubOwnerChanged);
    puts("synthetic matching boot: empty=SET_MODE surface_only=FLIP pending_core=INVALID_PARAMS x2");

    /* Separate already-initialized control. No simulated core transition. */
    fixture();
    CHECK(InheritPreviousModesetState(&dev, external));
    CHECK(stageBootRoute(&disp, external, &sample, EPOCH, &target, &route));
    CHECK(route.timings.pixelClock == 241500 && nvEvoVisibleWidth(&route.timings) == 2560);
    CHECK(nvEvoVisibleHeight(&route.timings) == 1440 && route.timings.vSyncPol);
    CHECK(route.hwHeadsMask == 1 && route.sor == 1 && route.resources.phywinsMask[1] == 2);
    CHECK(route.transport.laneCount == 4 && route.transport.linkBW == 0x14);
    disp.headState[0].timings = disp.apiHeadState[0].timings = route.timings;
    NVProposedModeSetStateOneApiHead proposed = {0};
    InitNVProposedModeSetStateOneApiHead(&disp, 0, &proposed);
    CHECK(!proposed.changed && proposed.activeRmId == ROOT_ID && proposed.hwHeadsMask == 1);
    CHECK(proposed.timings.pixelClock == 241500 && proposed.timings.rasterSyncEnd.x == 31);
    dispatch(&route.kapi, NVKMS_IOCTL_FLIP, FALSE, FALSE);
    dispatch(&route.kapi, NVKMS_IOCTL_SET_MODE, TRUE, FALSE);
    dispatch(&route.kapi, NVKMS_IOCTL_FLIP, FALSE, TRUE);
    puts("synthetic initialized: surface_only=FLIP hdr_delta=SET_MODE invalid_sync=refused");

    /* Recorded first request. No measured boot transport or wire timing. */
    fixture();
    dev.coreInitMethodsPending = dev.modesetOwnerOrSubOwnerChanged = TRUE;
    sample.linkOk = sample.sinkOk = sample.wireOk = FALSE;
    target.mode.timings = (struct NvKmsKapiDisplayModeTimings){
        .pixelClockHz = 488400000, .hVisible = 2560, .vVisible = 1440,
        .hTotal = 2750, .vTotal = 1480, .refreshRate = 120000,
    };
    reject(__LINE__);
    dispatch(&route.kapi, NVKMS_IOCTL_SET_MODE, FALSE, FALSE);
    puts("dual_first_primary_120: missing evidence and changed timing -> SET_MODE");

    /* Synthetic 120 Hz control. The sync edges here are invented. Keep
     * the same physical head and use the independent 60 Hz sample first. */
    fixture();
    target.mode.timings.pixelClockHz = 488400000;
    target.mode.timings.refreshRate = 120000;
    target.mode.timings.hTotal = 2750;
    target.mode.timings.vTotal = 1480;
    reject(__LINE__);
    sample.wire = target.mode.timings;
    WORD(HEAD_SET_RASTER_SIZE(0)) = 2750 | (1480U << 16);
    WORD(HEAD_SET_RASTER_BLANK_END(0)) = 141 | (36U << 16);
    WORD(HEAD_SET_RASTER_BLANK_START(0)) = 2701 | (1476U << 16);
    WORD(HEAD_SET_PIXEL_CLOCK_FREQUENCY(0)) = 488400000;
    CHECK(stageBootRoute(&disp, external, &sample, EPOCH, &target, &route));
    CHECK(route.timings.pixelClock == 488400 && route.timings.rasterBlankEnd.x == 141);
    dispatch(&route.kapi, NVKMS_IOCTL_FLIP, FALSE, FALSE);
    puts("synthetic initialized 120 Hz: matching surface_only=FLIP");
    negativeCases();
    return 0;
}
