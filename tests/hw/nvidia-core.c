/* Userspace only. Inspect NVIDIA's queued first-update methods on ordinary
 * memory. No ioctl, DMA, real commit or hardware completion. */
#include "src/nvkms-modeset.c"
/* These private names collide when the two HALs share a translation unit. */
#define SetOLUTSurfaceAddress SetOLUTSurfaceAddress3
#define SetCursorSurfaceAddress SetCursorSurfaceAddress3
#define SetCrcSurfaceAddress SetCrcSurfaceAddress3
#include "src/nvkms-evo3.c"
#undef SetOLUTSurfaceAddress
#undef SetCursorSurfaceAddress
#undef SetCrcSurfaceAddress
#undef NV_EVO5_NUM_HEAD_SET_DSC_PPS_DATA_DWORDS
#include "src/nvkms-evo4.c"
#include "class/clca7e.h"
/* In the upstream release build nvEvoAttachConnector's loop index is
 * referenced only by a debug assertion. Keep -Werror for the probe. */
#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wunused-but-set-variable"
#include "src/nvkms-evo.c"
#pragma GCC diagnostic pop
/* Call the real flip helper explicitly in the binding experiment. The
 * original unchanged-head control still traps an unexpected flip. */
extern __typeof__(nvFlipEvoOneHead) replayFlipEvoOneHead;
#define nvFlipEvoOneHead replayFlipEvoOneHead
#include "src/nvkms-hw-flip.c"
#undef nvFlipEvoOneHead
#include "lib/nvkms-format.c"
#include "lib/nvkms-sync.c"
#include "kapi/src/nvkms-kapi.c"
#include "nvkms-ioctl.h"
/* Retain the real notifier readers, never the device kickoff/space paths. */
extern __typeof__(nvDmaKickoffEvo) unusedDeviceKickoff;
extern __typeof__(nvEvoMakeRoom) unusedDeviceMakeRoom;
#define nvDmaKickoffEvo unusedDeviceKickoff
#define nvEvoMakeRoom unusedDeviceMakeRoom
static void advanceClock(void);
#define nvkms_yield() advanceClock()
#include "src/nvkms-dma.c"
#undef nvkms_yield
#undef nvEvoMakeRoom
#undef nvDmaKickoffEvo
#include "nvidia-ownership.h"
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(test) do { if (!(test)) { \
    fprintf(stderr, "core:%d failed: %s\n", __LINE__, #test); exit(1); \
} } while (0)

/* Use the pinned reference and lookup helpers verbatim. The simulated
 * owner keeps its registration throughout. Reaching final teardown
 * would mean the replay released a reference it didn't own. */
static void FreeSurfaceEvoStruct(NVSurfaceEvoPtr s) { abort(); }
static void FreeSurfaceEvoRm(NVDevEvoPtr d, NVSurfaceEvoPtr s) { abort(); }
void nvDIFRNotifyFlip(NVDIFRStateEvoPtr d) { abort(); }
void nvEvoMoveCursorInternal(NVDispEvoPtr d, NvU32 h, NvS16 x, NvS16 y) { abort(); }
void nvEvoClearSurfaceUsage(NVDevEvoPtr d, NVSurfaceEvoPtr s, NvBool skipSync) { abort(); }
//@src/nvkms-evo1.c@^NvU32 nvEvoGetHeadSetStoragePitchValue[(]@^}
//@src/nvkms-surface.c@^void nvEvoDecrementSurfaceStructRefCnt[(]@^}
//@src/nvkms-surface.c@^void nvEvoIncrementSurfaceRefCnts[(]@^}
//@src/nvkms-surface.c@^void nvEvoDecrementSurfaceRefCnts[(]@^}
//@src/nvkms-surface.c@^void nvEvoDecrementSurfaceRefCntsWithSync[(]@^}
//@src/nvkms-surface.c@^NvBool nvEvoSurfaceRefCntsTooLarge[(]@^}
//@src/nvkms-surface.c@^static NVSurfaceEvoPtr GetSurfaceFromHandle[(]@^}
//@src/nvkms-surface.c@^NVSurfaceEvoPtr nvEvoGetSurfaceFromHandle[(]@^}

//@src/nvkms-utils-flip.c@^static NvBool nvAssignNIsoEvoHwState@^}
//@src/nvkms-utils-flip.c@^NvBool nvAssignCompletionNotifierEvoHwState@^}
//@src/nvkms-utils-flip.c@^NvBool nvAssignSemaphoreEvoHwState@^}

//@src/nvkms-flip.c@^NvU32 nvCollectSurfaceUsageMaskOneApiHead[(]@^}
//@src/nvkms-surface.c@^struct ClearSurfaceUsageCache [{]@^}$

enum { ROOT_ID = 0x2000, SOR = 1, WINDOWS = 8 };
static NVDevEvoRec dev;
static NVSurfaceEvoRec *console;
enum { FIRST_EVENT = 2, RELEASE_SLOT, NEXT_EVENT };
static NVSurfaceEvoPtr nonIso[NEXT_EVENT + 1];
static NVDispEvoRec disp;
static NVConnectorEvoRec connector;
static NVDpyEvoRec dpy;
static NVEvoChannel core, windows[WINDOWS];
static NVProposedModeSetHwState proposed;
static NVModeSetWorkArea work;
static const struct NvKmsPerOpenDev *const external = (const void *)&disp;
static NvU32 armed[NVCA7D_HEAD_SET_VSC_SDP_CTRL(0) / 4 + 1];
#define ARMED(method) armed[NVCA7D_##method / 4]
static NvU32 coreWords[4096], winWords[WINDOWS][256];
static unsigned idleQueries, kicks, windowKicks, commands;
static NvBool bindingTrial;
static NvU32 busyClass, failedClass;

void *nvInternalAlloc(size_t size, NvBool zero) { return zero ? calloc(1, size) : malloc(size); }
void nvInternalFree(void *ptr) { free(ptr); }
void *nvkms_memset(void *p, NvU8 c, size_t n) { return memset(p, c, n); }
void *nvkms_memcpy(void *dst, const void *src, size_t n) { return memcpy(dst, src, n); }
NvU32 nvKmsKapiGetDisplaySemaphoreOffset(NvU32 index) { abort(); }
static NvU64 mockUsec;
static unsigned lostNotifications;
static NvU32 notifier[NV_DISP_NOTIFIER_SIZEOF / sizeof(NvU32)];
static NvU32 fakeControl[NVC57D_GET / sizeof(NvU32) + 1];
NvU64 nvkms_get_usec(void) { CHECK(mockUsec); return mockUsec; }
static void advanceClock(void)
{
    CHECK(mockUsec == 1);
    mockUsec += NV_EVO_NOTIFIER_SHORT_TIMEOUT_USEC + 1;
}
void nvEvoLogDisp(const NVDispEvoRec *d, NVEvoLogType type, const char *fmt, ...)
{
    CHECK(d == &disp && type == EVO_LOG_WARN && strstr(fmt, "Lost display notification"));
    ++lostNotifications;
}
void nvEvoMakeRoom(NVEvoChannelPtr ch, NvU32 count) { abort(); }
void nvEvoLogDev(const NVDevEvoRec *d, NVEvoLogType type, const char *fmt, ...)
{
    CHECK(failedClass && d == &dev && type == EVO_LOG_ERROR &&
          strstr(fmt, "Failed to query display engine channel state"));
}
static unsigned windowLogs, viewportLogs, waitLogs, synthesized;
#ifdef LAB
static unsigned impQueries, impLogs, impFits, impSkips;
static NvU32 impStatus;
static NVC372_CTRL_IS_MODE_POSSIBLE_PARAMS answer;
static NvBool measuredImp;
#endif

const NVEvoApiHandlesRec *nvGetSurfaceHandlesFromOpenDevConst(const struct NvKmsPerOpenDev *open)
{
    CHECK(open == dev.pNvKmsOpenDev);
    return (const void *)&dev;
}

void *nvEvoGetPointerFromApiHandle(const NVEvoApiHandlesRec *handles, NvKmsGenericHandle handle)
{
    CHECK(handles == (const void *)&dev);
    if (handle == 1) return console;
    CHECK(bindingTrial && handle >= FIRST_EVENT && handle <= NEXT_EVENT);
    return nonIso[handle];
}

void nvEvoLog(NVEvoLogType type, const char *fmt, ...)
{
    CHECK(strstr(fmt, "HS-DP "));
#ifdef LAB
    if (strstr(fmt, "event=retained_imp ")) {
        char msg[256];
        va_list ap;
        va_start(ap, fmt);
        int n = vsnprintf(msg, sizeof(msg), fmt, ap);
        va_end(ap);
        CHECK(n > 0 && (size_t)n < sizeof(msg));
        if (strstr(msg, "skip=")) ++impSkips;
        else {
            ++impLogs;
            CHECK(strstr(msg, "head=0 tiles=3 window=0 fetch=1046"));
            if (measuredImp) {
                CHECK(strstr(msg, "h=1 v=1 bound=0 status=0x0 possible=1 assignments=1 required=2 fits=1"));
            } else {
                CHECK(strstr(msg, "h=4 v=4 bound=1"));
            }
            impFits += strstr(msg, "fits=1") != NULL;
        }
    }
#endif
    if (strstr(fmt, "event=armed_window ") || strstr(fmt, "event=boot_viewport ") ||
        strstr(fmt, "event=core_wait ")) {
        char line[256];
        va_list ap;
        va_start(ap, fmt);
        int length = vsnprintf(line, sizeof(line), fmt, ap);
        va_end(ap);
        CHECK(length > 0 && (size_t)length < sizeof(line));
        if (strstr(line, "event=core_wait ")) {
            ++waitLogs;
            CHECK(strstr(line, "offset=0 timeout="));
            synthesized += strstr(line, "timeout=1") != NULL;
        } else if (strstr(line, "event=boot_viewport ")) {
            ++viewportLogs;
            CHECK(strstr(line, "in_w=1024 in_h=768 out_w=2560 out_h=1440 console=1"));
            CHECK(strstr(line, "width=1024 height=768 depth=32 pitch=4096"));
        } else if (windowLogs++ == 0) {
            CHECK(strstr(line, "head=0 connector=8192 tiles=0x1 window=0 owner=1 target=0 "));
            CHECK(strstr(line, "physical=0x1 usage=0xa00 formats=0x20 fetch=2560"));
        }
    }
}

#ifdef CONTINUITY
static NvU32 activeId = 2048;
static NvBool staleId;
#endif

NvU32 nvRmApiControl(NvU32 client, NvU32 object, NvU32 cmd, void *data, NvU32 bytes)
{
#ifdef CONTINUITY
    if (cmd == NV0073_CTRL_CMD_SYSTEM_GET_ACTIVE) {
        NV0073_CTRL_SYSTEM_GET_ACTIVE_PARAMS *a = data;
        CHECK(!a->head && bytes == sizeof(*a) && object == dev.displayCommonHandle);
        CHECK(a->flags == DRF_DEF(0073, _CTRL_SYSTEM_GET_ACTIVE_FLAGS, _CLIENT, _DISABLE));
        a->displayId = activeId;
        a->flags |= DRF_NUM(0073, _CTRL_SYSTEM_GET_ACTIVE_FLAGS, _GOP_STALE_HEAD_NEEDS_CLEANUP, staleId);
        return NVOS_STATUS_SUCCESS;
    }
#endif
#ifdef LAB
    if (cmd == NVC372_CTRL_CMD_IS_MODE_POSSIBLE) {
        NVC372_CTRL_IS_MODE_POSSIBLE_PARAMS *imp = data;
        CHECK(bytes == sizeof(*imp) && !kicks);
        CHECK(client == nvEvoGlobal.clientHandle && object == dev.rmCtrlHandle);
        CHECK(imp->numHeads == 1 && imp->head[0].tileMask == 3 && !imp->head[0].bEnableDsc);
        CHECK(imp->head[0].maxPixelClkKHz == 241500 && imp->head[0].outputScalerVerticalTaps == (measuredImp ? 2 : 5));
        CHECK(imp->numWindows == 1 && imp->window[0].maxPixelsFetchedPerLine == (bindingTrial ? 2582 : 1046));
        CHECK(!imp->options && !imp->bIsPossible && !imp->numTilingAssignments);
        ++impQueries;
        *imp = answer;
        return impStatus;
    }
#endif
    NVC370_CTRL_CMD_GET_CHANNEL_INFO_PARAMS *info = data;
    CHECK(cmd == NVC370_CTRL_CMD_GET_CHANNEL_INFO && bytes == sizeof(*info));
    CHECK(info->channelInstance == 0 && info->base.subdeviceIndex == 0);
    CHECK(info->channelClass == NVCA7D_CORE_CHANNEL_DMA ||
          (bindingTrial && info->channelClass == NVCA7E_WINDOW_CHANNEL_DMA));
    info->channelState = info->channelClass == busyClass ?
        NVC370_CTRL_GET_CHANNEL_INFO_STATE_BUSY : NVC370_CTRL_GET_CHANNEL_INFO_STATE_IDLE;
    ++idleQueries;
    return info->channelClass == failedClass ? NV_ERR_NOT_SUPPORTED : NV_OK;
}

void nvDmaKickoffEvo(NVEvoChannelPtr ch)
{
    if (bindingTrial && ch == &windows[0]) {
        CHECK(kicks == 1 && windowKicks < 2);
        ++windowKicks;
        return;
    }
    CHECK(ch == &core && !kicks && !windowKicks);
    ++kicks;
}

const struct NvKmsModesetPermissions *nvGetModesetPermissionsFromOpenDev(
    const struct NvKmsPerOpenDev *open)
{
    static struct NvKmsModesetPermissions permissions;
    CHECK(open == external);
    return &permissions;
}

NvBool nvkms_ioctl_from_kapi_try_pmlock(struct nvkms_per_open *open, NvU32 cmd,
                                       void *data, size_t size)
{
    const struct NvKmsSetModeParams *p = data;
    CHECK(!commands && cmd == NVKMS_IOCTL_SET_MODE && size == sizeof(*p));
    CHECK(p->request.disp[0].requestedHeadsBitMask == 2);
    commands = cmd;
    return FALSE;
}

void nvFlipEvoOneHead(NVDevEvoPtr d, NvU32 sd, NvU32 head,
                      const NVT_HDR_STATIC_METADATA *hdr, const NVFlipEvoHwState *flip,
                      NvBool allowFlipLock, NVEvoUpdateState *state)
{
    abort();
}

void nvHdmiDpEnableDisableAudio(const NVDispEvoRec *d, NvU32 head, NvBool enable)
{
    CHECK(d == &disp && !head && !enable);
}
void nvCancelSDRTransitionTimer(NVDpyEvoRec *p) { CHECK(p == &dpy); }
void nvDisable3DVisionAegis(const NVDpyEvoRec *p) { CHECK(p == &dpy); }
void nvkms_free_timer(nvkms_timer_handle_t *timer) { CHECK(!timer); }

static void blankLut(NVDevEvoPtr d, NvU32 sd, NvU32 head, const NVFlipLutHwState *lut,
                     NvU32 scale, NVEvoUpdateState *state, NvBool bypass)
{
    CHECK(!sd && !head && !lut->pLutSurfaceEvo && !bypass);
}

/* Use the complete CA7D flip producer for the new binding. Preserve the
 * isolated disable control for the unchanged-head and shutdown probes. */
static void windowFlip(NVDevEvoPtr d, NVEvoChannelPtr ch, const NVFlipChannelEvoHwState *flip,
                        NVEvoUpdateState *state, NvBool bypass)
{
    if (flip->pSurfaceEvo[NVKMS_LEFT]) {
        CHECK(bindingTrial && ch == &windows[0] && !bypass);
        nvEvoFlipC6(d, ch, flip, state, bypass);
        return;
    }
    CHECK(!bindingTrial && !bypass && !flip->pSurfaceEvo[NVKMS_LEFT]);
    CHECK(!EvoFlipC3Common(d, ch, flip, state));
}

/* Selected nvEvoCA slots. No output LUT change in the binding trial. */
static NVEvoHAL hal = {
    .caps.supportsIndependentAcqRelSemaphore = TRUE,
    .InitChannel = EvoInitChannelC9,
    .InitWindowMapping = EvoInitWindowMappingCA,
    .InitHwHeadMultiTileConfig = EvoInitHwHeadMultiTileConfigCA,
    .SetMultiTileConfig = EvoSetMultiTileConfigCA,
    .GetWindowScalingCaps = nvEvoGetWindowScalingCapsC3,
    .SetUsageBounds = nvEvoSetUsageBoundsC5,
    .SetNotifier = nvEvoSetNotifierC3,
    .SetCoreNotifierSurfaceAddressAndControl = EvoSetCoreNotifierSurfaceAddressAndControlC9,
    .Update = nvEvoUpdateC3,
    .SetHeadControl = EvoSetHeadControlC9,
    .HeadSetDisplayId = EvoHeadSetDisplayIdC9,
    .ORSetControl = nvEvoORSetControlC3,
    .SetCursorImage = EvoSetCursorImageC9,
    .SetOutputLut = blankLut,
    .Flip = windowFlip,
    .FlipTransitionWAR = nvEvoFlipTransitionWARC6,
    .SetILUTSurfaceAddress = EvoSetILUTSurfaceAddressC9,
    .SetTmoLutSurfaceAddress = EvoSetTmoLutSurfaceAddressC9,
    .SetSemaphoreSurfaceAddressAndControl = EvoSetSemaphoreSurfaceAddressAndControlC9,
    .SetAcqSemaphoreSurfaceAddressAndControl = EvoSetAcqSemaphoreSurfaceAddressAndControlC9,
    .SetISOSurfaceAddress = EvoSetISOSurfaceAddressC9,
    .SetWinNotifierSurfaceAddressAndControl = EvoSetWinNotifierSurfaceAddressAndControlC9,
};

/* Keep GCC from pooling fixture pointers with unused KAPI dispatch tables
 * (which would retain unrelated kernel entry points under --gc-sections). */
#if defined(__GNUC__) && !defined(__clang__)
__attribute__((optimize("no-tree-slp-vectorize")))
#endif
static void fixture(NvBool ownerChanged)
{
    static NVEvoSubDeviceRec sd;
    static NVEvoSubDevRec gpu;
    memset(&gpu, 0, sizeof(gpu));
    memset(&dev, 0, sizeof(dev));
    memset(&disp, 0, sizeof(disp));
    memset(&work, 0, sizeof(work));
    memset(armed, 0, sizeof(armed));
    idleQueries = kicks = windowKicks = 0;
    bindingTrial = FALSE;
    busyClass = failedClass = 0;
    memset(nonIso, 0, sizeof(nonIso));
    console = NULL;
    dev.hal = &hal;
    dev.pNvKmsOpenDev = (void *)&dev;
    dev.modesetOwner = external;
    dev.modesetOwnerOrSubOwnerChanged = ownerChanged;
    dev.coreInitMethodsPending = TRUE;
    dev.numHeads = dev.numApiHeads = 4;
    dev.numWindows = WINDOWS;
    dev.coreChannelDma.dmaArmedSize = sizeof(armed);
    dev.nDispEvo = dev.numSubDevices = 1;
    dev.gpus = &gpu;
    dev.gpus[0].pDispEvo = dev.pDispEvo[0] = &disp;
    dev.pSubDevices[0] = &sd;
    sd.pCoreDma = armed;
    dev.core = &core;
    core = (NVEvoChannel){
        .hwclass = NVCA7D_CORE_CHANNEL_DMA, .channelMask = 1,
        .pb = {.buffer = coreWords, .fifo_free_count = ARRAY_LEN(coreWords)},
    };
    dev.coreChannelDma.coreChannelClass = core.hwclass;
    core.notifierDma.surfaceDesc.memAperture = NV0041_CTRL_CMD_GET_SURFACE_PHYS_ATTR_APERTURE_VIDMEM;
    for (NvU32 w = 0; w < WINDOWS; ++w) {
        NvU32 h = w / 2;
        windows[w] = (NVEvoChannel){
            .hwclass = NVCA7E_WINDOW_CHANNEL_DMA,
            .instance = w, .channelMask = NVBIT64(1 + w),
            .pb = {.buffer = winWords[w], .fifo_free_count = ARRAY_LEN(winWords[w])},
        };
        dev.window[w] = dev.head[h].layer[w % 2] = &windows[w];
        dev.head[h].numLayers = dev.apiHead[h].numLayers = 2;
        dev.headForWindow[w] = h;
        ARMED(WINDOW_SET_CONTROL(w)) = h;
    }
    disp.pDevEvo = &dev;
    nvListInit(&disp.connectorList);
    nvListInit(&disp.dpyList);
    nvListAdd(&dpy.dpyListEntry, &disp.dpyList);
    dpy.pConnectorEvo = &connector;
    connector = (NVConnectorEvoRec){
        .displayId = nvNvU32ToDpyId(ROOT_ID), .pDispEvo = &disp,
        .pDpLibConnector = (void *)&connector,
        .or = {.type = NV0073_CTRL_SPECIFIC_OR_TYPE_SOR, .primary = SOR,
               .ownerHeadMask = {[SOR] = 1}},
    };
    nvListAdd(&connector.connectorListEntry, &disp.connectorList);
    dpy.id = connector.displayId;
    disp.apiHeadState[0].activeDpys = disp.validDisplays = nvAddDpyIdToEmptyDpyIdList(dpy.id);
    nvAssignHwHeadsMaskApiHeadState(&disp.apiHeadState[0], 1);
    disp.headState[0].pConnectorEvo = &connector;
    disp.headState[0].activeRmId = ROOT_ID;
    ARMED(HEAD_SET_TILE_MASK(0)) = ARMED(WINDOW_SET_PHYSICAL(0)) = 1;
    ARMED(WINDOW_SET_PHYSICAL(1)) = 2;
    hal.InitHwHeadMultiTileConfig(&dev);
}

static void stageShutdown(void)
{
    ApplyProposedModeSetStateOneApiHeadShutDown(
#ifdef LAB
        proposed.disp[0].apiHead[0].changed ? "incompatible" : "main",
#endif
        &disp, 0, &proposed.disp[0], &work);
}

/* The window path also emits incrementing multi-word packets. Keep the
 * original single-word contract for the other producers. */
static unsigned countWrites(const NvU32 *p, const NVEvoChannel *ch, NvU32 method,
                            NvU32 *value)
{
    unsigned count = 0;
    while (p < ch->pb.buffer) {
        CHECK(ch->pb.buffer - p >= 2);
        CHECK(DRF_VAL(_UDISP, _DMA, _OPCODE, p[0]) == NV_UDISP_DMA_OPCODE_METHOD);
        const NvU32 words = DRF_VAL(_UDISP, _DMA, _METHOD_COUNT, p[0]);
        const NvU32 base = 4 * DRF_VAL(_UDISP, _DMA, _METHOD_OFFSET, p[0]);
        CHECK(words && ch->pb.buffer - p > words);
        CHECK(words == 1 || (bindingTrial && ch == &windows[0]));
        for (NvU32 i = 0; i < words; ++i) {
            if (base + 4 * i != method) continue;
            if (value) *value = p[1 + i];
            ++count;
        }
        p += words + 1;
    }
    return count;
}

static NvU32 single(const NvU32 *start, const NVEvoChannel *ch, NvU32 method)
{
    NvU32 value = 0;
    CHECK(countWrites(start, ch, method, &value) == 1);
    return value;
}

#define CORE(method) single(coreWords, &core, NVCA7D_##method)
#define ABSENT(method) CHECK(countWrites(coreWords, &core, NVCA7D_##method, NULL) == 0)
#define FETCH(data) DRF_VAL(CA7D, _WINDOW_SET_WINDOW_USAGE_BOUNDS, _MAX_PIXELS_FETCHED_PER_LINE, data)

static void dispatch(void)
{
    static struct NvKmsKapiDevice device;
    static struct NvKmsKapiRequestedModeSetConfig req;
    static struct NvKmsKapiModeSetReplyConfig reply;
    static struct NvKmsSetModeParams raw;
    fixture(TRUE);
    for (unsigned commit = 0; commit < 2; ++commit) {
        memset(&req, 0, sizeof(req));
        commands = 0;
        CHECK(ApplyModeSetConfig(&device, &req, &reply, commit));
        CHECK(!commands);

        /* Force only the conversion helper. This zero-head SET_MODE is
         * hypothetical. Check structural validation and a permissions control. */
        CHECK(NvKmsKapiRequestedModeSetConfigToKms(&device, &req, &raw, commit));
        CHECK(raw.request.commit == commit && raw.request.requestedDispsBitMask == 1);
        CHECK(!raw.request.disp[0].requestedHeadsBitMask);
        CHECK(ValidateRequest(&dev, external, &raw.request, &raw.reply));
        raw.request.disp[0].requestedHeadsBitMask = 1;
        CHECK(ValidateRequest(&dev, external, &raw.request, &raw.reply) == !commit);
        if (commit) {
            CHECK(raw.reply.disp[0].head[0].status ==
                  NVKMS_SET_MODE_ONE_HEAD_STATUS_INVALID_PERMISSIONS);
        }

        /* Independent control. A request touching only inactive API head 1
         * can select SET_MODE while omitting the boot head. */
        req.headsMask = 2;
        req.headRequestedConfig[1].flags.activeChanged = TRUE;
        CHECK(!ApplyModeSetConfig(&device, &req, &reply, commit));
        CHECK(commands == NVKMS_IOCTL_SET_MODE && dev.coreInitMethodsPending);
    }
    puts("core dispatch x2: empty=success/no_ioctl raw_empty=structurally_valid other=SET_MODE");
}

static void ownerChange(void)
{
    fixture(TRUE);
    InitProposedModeSetHwState(&dev, external, &proposed);
    for (unsigned h = 0; h < dev.numApiHeads; ++h) {
        CHECK(proposed.disp[0].apiHead[h].changed);
        CHECK(!proposed.disp[0].apiHead[h].hwHeadsMask);
    }
    CHECK(nvApiHeadIsActive(&disp, 0));
    CHECK(IsProposedModeSetStateOneApiHeadIncompatible(&disp, 0, &proposed.disp[0]));
    hal.InitWindowMapping(&disp, &work.modesetUpdateState);
    stageShutdown();
    CHECK(!nvHeadIsActive(&disp, 0) && !nvApiHeadIsActive(&disp, 0));
    CHECK(nvDpyIdIsInDpyIdList(dpy.id, work.modesetUpdateState.connectorIds));
    CHECK(!connector.or.ownerHeadMask[SOR] && !CORE(SOR_SET_CONTROL(SOR)));
    CHECK(!DRF_VAL(CA7D, _HEAD_SET_CONTROL_CURSOR, _ENABLE, CORE(HEAD_SET_CONTROL_CURSOR(0))));
    CHECK(!CORE(HEAD_SET_DISPLAY_ID(0, 0)) && !CORE(HEAD_SET_TILE_MASK(0)));
    for (unsigned w = 0; w < 2; ++w) {
        CHECK(!CORE(WINDOW_SET_PHYSICAL(w)));
        for (unsigned i = 0; i < NVKMS_MAX_EYES * NVKMS_MAX_PLANES_PER_SURFACE; ++i) {
            CHECK(!single(winWords[w], &windows[w], NVCA7E_SET_SURFACE_ADDRESS_LO_ISO(i)));
        }
    }
    puts("core owner_changed: omitted boot head -> blank ISO x2 SOR=0 display_id=0 tile=0 phywins=0");
}

/* Stop before the RM IS_MODE_POSSIBLE call. Include the retained head
 * with modesetRequested=false, as in the unchanged-head IMP path. */
static NvBool buildImp(NVC372_CTRL_IS_MODE_POSSIBLE_PARAMS *imp, NvU32 tileMask)
{
    NVProposedModeSetHwStateOneHead *h = &proposed.disp[0].head[0];
    NVEvoIsModePossibleDispInput input = {0};
    input.head[0].pTimings = &h->timings;
    input.head[0].pUsage = &h->timings.viewPort.guaranteedUsage;
    input.head[0].multiTileConfig = h->multiTileConfig;
    input.head[0].multiTileConfig.tilesMask = tileMask;
    return EvoSetCtrlIsModePossibleParamsCA(&disp, &input, imp);
}

static void syntheticLayer(NvU16 width, NvU16 height)
{
    static NVSurfaceEvoRec surface;
    surface = (NVSurfaceEvoRec) {
        .format = NvKmsSurfaceMemoryFormatX8R8G8B8,
        .layout = NvKmsSurfaceMemoryLayoutPitch,
        .widthInPixels = width, .heightInPixels = height,
        .planes[0] = {.pitch = width * 4u, .rmObjectSizeInBytes = (NvU64)width * height * 4},
    };
    NVEvoSubDevHeadStateRec *gpu = &dev.gpus[0].headState[0];
    dev.caps.layerCaps[0].supportedSurfaceMemoryFormats = NVBIT64(surface.format);
    gpu->layer[0].pSurfaceEvo[NVKMS_LEFT] = &surface;
    gpu->layer[0].sizeIn.width = gpu->layer[0].sizeOut.width = width;
    gpu->layer[0].sizeIn.height = gpu->layer[0].sizeOut.height = height;
    gpu->layer[0].hTaps = gpu->layer[0].vTaps = NV_EVO_SCALER_2TAPS;
    disp.apiHeadState[0].attributes.color.format = NV_KMS_DPY_ATTRIBUTE_CURRENT_COLOR_FORMAT_RGB;
    disp.apiHeadState[0].attributes.color.bpc = NV_KMS_DPY_ATTRIBUTE_CURRENT_COLOR_BPC_8;
    disp.headState[0].timings = disp.apiHeadState[0].timings = (NVHwModeTimingsEvo){
        .pixelClock = 241500, .rasterSize = {2720, 1481}, .rasterSyncEnd = {31, 4},
        .rasterBlankStart = {2671, 1477}, .rasterBlankEnd = {111, 37},
        .vSyncPol = TRUE, .protocol = NVKMS_PROTOCOL_SOR_DP_A,
        .viewPort = {.hTaps = NV_EVO_SCALER_2TAPS, .vTaps = NV_EVO_SCALER_2TAPS,
                     .in = {.width = width, .height = height},
                     .out = {.width = 2560, .height = 1440}},
    };
}

/* The cache records limits, not a surface. Grant a synthetic X8R8G8B8
 * layer with no window scaling and vary the input to the head scaler.
 * Stop at method generation. Never submit or assume RM permission. */
static struct HsProposal recordedMapping(NvU16 width, NvU16 height, NvBool report,
                                         NvBool unbound)
{
    fixture(FALSE);
    ARMED(HEAD_SET_TILE_MASK(0)) = 3;
    NvU64 remapped = 0;
    for (unsigned w = 0; w < WINDOWS; ++w) {
        ARMED(WINDOW_SET_CONTROL(w)) = w ? NVCA7D_WINDOW_SET_CONTROL_OWNER_NONE : 0;
        ARMED(WINDOW_SET_PHYSICAL(w)) = w ? 0 : 3;
        ARMED(WINDOW_SET_WINDOW_USAGE_BOUNDS(w)) = w ? 0x100000 : 0x110400;
        ARMED(WINDOW_SET_WINDOW_FORMAT_USAGE_BOUNDS(w)) = 0x197;
        if (w) remapped |= windows[w].channelMask;
    }
    hal.InitHwHeadMultiTileConfig(&dev);
    syntheticLayer(width, height);
    if (unbound) {
        /* Preserve the registration but give the driver's initial
         * snapshot no active window surface. */
        /* Each fresh binding fixture can issue one wait. The lab trace
         * records twelve per device. Reserve device 0 for core tests. */
        static unsigned bindingFixtures;
        dev.deviceId.rmDeviceId = 1 + bindingFixtures++ / 12;
        CHECK(dev.deviceId.rmDeviceId < NV_MAX_DEVICES);
        bindingTrial = TRUE;
        NVFlipChannelEvoHwState *layer = &dev.gpus[0].headState[0].layer[0];
        console = layer->pSurfaceEvo[NVKMS_LEFT];
        memset(layer, 0, sizeof(*layer));
        console->requireDisplayHardwareAccess = TRUE;
        console->rmRefCnt = console->structRefCnt = 1;
        dev.fbConsoleSurfaceHandle = 1;
        dev.caps.maxPitchValue = 16;
    }
    disp.apiHeadState[0].attributes.color.bpc = NV_KMS_DPY_ATTRIBUTE_CURRENT_COLOR_BPC_10;
    InitProposedModeSetHwState(&dev, external, &proposed);
    CHECK(!proposed.disp[0].apiHead[0].changed);
    CHECK(proposed.disp[0].head[0].multiTileConfig.tilesMask == 3);
    CHECK(disp.headState[0].multiTileConfig.phywinsMask[0] == 3);
    CHECK(disp.headState[0].multiTileConfig.phywinsMask[1] == 0);

    NVEvoModesetUpdateState *m = &work.modesetUpdateState;
    if (unbound) dev.coreInitMethodsPending = FALSE;
    hal.InitWindowMapping(&disp, m);
    CHECK(m->windowMappingChanged && m->updateState.subdev[0].noCoreInterlockMask == remapped);
    CHECK(CORE(WINDOW_SET_CONTROL(0)) == ARMED(WINDOW_SET_CONTROL(0)));
    ABSENT(WINDOW_SET_PHYSICAL(0));
    ABSENT(HEAD_SET_TILE_MASK(0));
    CHECK(FETCH(ARMED(WINDOW_SET_WINDOW_USAGE_BOUNDS(0))) == 1024);
    CHECK(!FETCH(CORE(WINDOW_SET_WINDOW_USAGE_BOUNDS(0))));
    CHECK(!CORE(WINDOW_SET_WINDOW_FORMAT_USAGE_BOUNDS(0)));
    ABSENT(UPDATE);

    /* Contrast the already populated shadow in inherited() with an
     * empty usage shadow at mapping time. Request a fresh allocation
     * through the driver's own producer before any UPDATE. */
    NVFlipEvoHwState *flip = &proposed.sd[0].head[0].flip;
    if (unbound) {
        CHECK(!flip->layer[0].pSurfaceEvo[NVKMS_LEFT]);
        NVFlipChannelEvoHwState *layer = &flip->layer[0];
        layer->pSurfaceEvo[NVKMS_LEFT] = nvEvoGetSurfaceFromHandle(
            &dev, nvGetSurfaceHandlesFromOpenDevConst(dev.pNvKmsOpenDev),
            dev.fbConsoleSurfaceHandle, FALSE, TRUE);
        CHECK(layer->pSurfaceEvo[NVKMS_LEFT] == console);
        layer->sizeIn.width = layer->sizeOut.width = width;
        layer->sizeIn.height = layer->sizeOut.height = height;
        layer->hTaps = layer->vTaps = NV_EVO_SCALER_2TAPS;
        layer->cscMatrix = NVKMS_IDENTITY_CSC_MATRIX;
        layer->tf = NVKMS_INPUT_TF_LINEAR;
        layer->rrParams.rotation = NVKMS_ROTATION_0;
        layer->minPresentInterval = 1;
        flip->dirty.layer[0] = TRUE;
    }
    CHECK(AssignUsageBounds(&dev, 0, flip));
    CHECK(flip->usage.layer[0].usable);
    const NvU32 *afterMapping = core.pb.buffer;
    CHECK(nvSetUsageBoundsEvo(&dev, 0, 0, &flip->usage, &m->updateState));
    NvU32 formats = single(afterMapping, &core, NVCA7D_WINDOW_SET_WINDOW_FORMAT_USAGE_BOUNDS(0));
    NvU32 bounds = single(afterMapping, &core, NVCA7D_WINDOW_SET_WINDOW_USAGE_BOUNDS(0));
    CHECK(formats && (formats & ARMED(WINDOW_SET_WINDOW_FORMAT_USAGE_BOUNDS(0))) == formats);
    CHECK(FETCH(bounds) == width + 22u);
    CHECK(FETCH(bounds) > FETCH(ARMED(WINDOW_SET_WINDOW_USAGE_BOUNDS(0))));
    /* Cross-check the separately assembled bandwidth request. This is
     * local input assembly only. No RM reply or live transfer is assumed. */
    static NVC372_CTRL_IS_MODE_POSSIBLE_PARAMS imp;
    memset(&imp, 0, sizeof(imp));
    proposed.disp[0].head[0].timings.viewPort.guaranteedUsage = flip->usage;
    CHECK(buildImp(&imp, proposed.disp[0].head[0].multiTileConfig.tilesMask));
    CHECK(imp.numHeads == 1 && imp.head[0].tileMask == 3 && imp.numWindows == 1);
    CHECK(imp.window[0].maxPixelsFetchedPerLine == FETCH(bounds));
    CHECK(imp.window[0].formatUsageBound == NVC372_CTRL_FORMAT_RGB_PACKED_4_BPP);
    ABSENT(UPDATE);
    if (report) printf("core recorded mapping: owner0 stable, 7 remapped, fetch 1024->0; "
           "synthetic %ux%u fresh usage + IMP fetch=%u formats=0x%x before UPDATE\n",
           width, height, FETCH(bounds), formats);
    const NVHwModeTimingsEvo *t = &proposed.disp[0].head[0].timings;
    return (struct HsProposal) {
        .root = disp.headState[0].activeRmId, .sor = connector.or.primary,
        .headMask = proposed.disp[0].apiHead[0].hwHeadsMask,
        .tiles = imp.head[0].tileMask, .physical = disp.headState[0].multiTileConfig.phywinsMask[0],
        .fetch = imp.window[0].maxPixelsFetchedPerLine,
        .pixelKHz = t->pixelClock, .hTotal = t->rasterSize.x, .vTotal = t->rasterSize.y,
        .blankStart = t->rasterBlankStart.x, .blankEnd = t->rasterBlankEnd.x,
        .visibleHeight = t->rasterBlankStart.y - t->rasterBlankEnd.y,
    };
}

static void prepareConsole(void)
{
    /* Measured import metadata at mapping time. The simulated handle
     * is not an RM pin or evidence of an active hardware reference. */
    dev.vtFbInfo.width = 1024;
    dev.vtFbInfo.height = 768;
    dev.vtFbInfo.pitch = 4096;
    dev.vtFbInfo.depth = 32;
    dev.fbConsoleSurfaceHandle = 1;
    core.notifierDma.cpuAddress = notifier;
    core.pb.control = fakeControl;
    lostNotifications = 0;
}

/* Deliberately grant inherited ownership, a retained console surface and
 * an empty usage shadow. The owner-change control exercises stock NVKMS. */
struct HsProposal hsPrepareCore(void)
{
    struct HsProposal plan = recordedMapping(1024, 768, FALSE, FALSE);
    CHECK(!kicks && dev.coreInitMethodsPending);
    console = dev.gpus[0].headState[0].layer[0].pSurfaceEvo[NVKMS_LEFT];
    prepareConsole();
    return plan;
}

/* Model a different object with identical metadata. A positive IMP
 * reply says nothing about which object the window references. */
void hsReplaceSurface(void)
{
    static NVSurfaceEvoRec other;
    CHECK(console && dev.fbConsoleSurfaceHandle);
    other = *console;
    dev.gpus[0].headState[0].layer[0].pSurfaceEvo[NVKMS_LEFT] = &other;
}

void hsDropSurface(void)
{
    console = NULL;
    dev.fbConsoleSurfaceHandle = 0;
    dev.gpus[0].headState[0].layer[0].pSurfaceEvo[NVKMS_LEFT] = NULL;
}

int hsSurfaceMatches(void)
{
    const NVSurfaceEvoRec *surface = dev.gpus[0].headState[0].layer[0].pSurfaceEvo[NVKMS_LEFT];
    const NVHwModeViewPortEvo *vp = &proposed.disp[0].head[0].timings.viewPort;
    return dev.fbConsoleSurfaceHandle && surface && surface == console &&
           dev.vtFbInfo.depth == 32 &&
           surface->layout == NvKmsSurfaceMemoryLayoutPitch &&
           surface->format == NvKmsSurfaceMemoryFormatX8R8G8B8 &&
           surface->widthInPixels == dev.vtFbInfo.width && vp->in.width == dev.vtFbInfo.width &&
           surface->heightInPixels == dev.vtFbInfo.height && vp->in.height == dev.vtFbInfo.height &&
           vp->out.width == 2560 && vp->out.height == 1440 &&
           surface->planes[0].pitch == dev.vtFbInfo.pitch &&
           dev.vtFbInfo.pitch >= surface->widthInPixels * 4 &&
           surface->planes[0].rmObjectSizeInBytes >= (NvU64)dev.vtFbInfo.pitch * dev.vtFbInfo.height;
}

unsigned hsCapturedUpdates(void)
{
    return kicks;
}

void hsCaptureUpdate(void)
{
    NVEvoModesetUpdateState *m = &work.modesetUpdateState;
    CHECK(!proposed.disp[0].apiHead[0].changed && m->windowMappingChanged);
    stageShutdown();
    CHECK(nvHeadIsActive(&disp, 0) && nvApiHeadIsActive(&disp, 0));
    CHECK(nvDpyIdListIsEmpty(m->connectorIds) && connector.or.ownerHeadMask[SOR] == 1);
    CHECK(dev.gpus[0].headState[0].layer[0].pSurfaceEvo[NVKMS_LEFT]);
    ABSENT(SOR_SET_CONTROL(SOR));
    ABSENT(HEAD_SET_DISPLAY_ID(0, 0));
    ABSENT(HEAD_SET_TILE_MASK(0));
    ABSENT(WINDOW_SET_PHYSICAL(0));
    ABSENT(HEAD_SET_RASTER_SIZE(0));
    CHECK(windows[0].pb.buffer == winWords[0]);
    CHECK(!kicks && m->updateState.subdev[0].channelMask == core.channelMask);
    /* Prime with stale success. The real init must discard it. */
    notifier[0] = DRF_DEF(_DISP, _NOTIFIER__0, _STATUS, _FINISHED);
    nvEvoInitCompNotifierC3(&disp, 0);
    CHECK(!nvEvoIsCompNotifierCompleteC3(&disp, 0));
    hal.SetNotifier(&dev, TRUE, TRUE, 0, &m->updateState);
    hal.Update(&dev, &m->updateState, TRUE);
    CHECK(kicks == 1 && CORE(UPDATE) == 1 && dev.coreInitMethodsPending);
    CHECK(!CORE(SET_WINDOW_INTERLOCK_FLAGS) && !CORE(SET_INTERLOCK_FLAGS));
    CHECK(DRF_VAL(CA7D, _SET_NOTIFIER_CONTROL, _NOTIFY, CORE(SET_NOTIFIER_CONTROL)));
}

/* Feed ordinary RAM, not a notifier mapped by a GPU. Model an empty
 * pushbuffer and a missing completion, then contrast a normal completion.
 * The real wait helper can synthesize success. Never infer provenance
 * from the status word after it has returned. */
int hsReplayCompletion(int finished)
{
    CHECK(kicks == 1 && !mockUsec && !lostNotifications);
    notifier[0] = DRF_DEF(_DISP, _NOTIFIER__0, _STATUS, _BEGUN);
    CHECK(!nvEvoIsCompNotifierCompleteC3(&disp, 0));
    if (finished) notifier[0] = DRF_DEF(_DISP, _NOTIFIER__0, _STATUS, _FINISHED);
    const NvBool beforeWait = nvEvoIsCompNotifierCompleteC3(&disp, 0);
    CHECK(beforeWait == !!finished);
    const unsigned previousLogs = waitLogs, previousLost = synthesized;
    mockUsec = 1;
    nvEvoWaitForCompNotifierC3(&disp, 0);
    mockUsec = 0;
    CHECK(lostNotifications == !finished);
#ifdef LAB
    CHECK(waitLogs == previousLogs + 1 && synthesized == previousLost + !finished);
#else
    CHECK(waitLogs == previousLogs && synthesized == previousLost);
#endif
    CHECK(nvEvoIsCompNotifierCompleteC3(&disp, 0));
    return beforeWait;
}

static void inherited(void)
{
    static NVC372_CTRL_IS_MODE_POSSIBLE_PARAMS imp;
    static NVDpLibIsModePossibleParamsRec dp;
    fixture(FALSE);
    InitProposedModeSetHwState(&dev, dev.pNvKmsOpenDev, &proposed);
    CHECK(proposed.disp[0].apiHead[0].changed);
    InitProposedModeSetHwState(&dev, external, &proposed);
    CHECK(!proposed.disp[0].apiHead[0].changed);
    CHECK(SetDpLibImpParamsOneConnectorEvo(&proposed.disp[0], &connector, &dp) == 1);
    CHECK(dp.head[0].displayId == ROOT_ID && dp.head[0].pTimings->pixelClock == 0);
    CHECK(!proposed.disp[0].head[0].timings.pixelClock);
    CHECK(!buildImp(&imp, 1));

    syntheticLayer(2560, 1440);
    NVEvoSubDevHeadStateRec *gpu = &dev.gpus[0].headState[0];
    InitProposedModeSetHwState(&dev, external, &proposed);
    CHECK(!proposed.disp[0].apiHead[0].changed && proposed.disp[0].apiHead[0].hwHeadsMask == 1);
    CHECK(proposed.disp[0].head[0].multiTileConfig.tilesMask == 1);
    CHECK(SetDpLibImpParamsOneConnectorEvo(&proposed.disp[0], &connector, &dp) == 1);
    CHECK(dp.head[0].pTimings->pixelClock == 241500);

    /* Reference words for a usable plane. No update is issued. */
    NVFlipEvoHwState *flip = &proposed.sd[0].head[0].flip;
    CHECK(AssignUsageBounds(&dev, 0, flip));
    CHECK(flip->usage.layer[0].usable);
    struct NvKmsUsageBounds empty = flip->usage;
    empty.layer[0].supportedSurfaceMemoryFormats = 0;
    CHECK(!ValidateUsageBounds(&dev, 0, &flip->usage, &empty));
    CHECK(ValidateUsageBounds(&dev, 0, &flip->usage, &flip->usage));
    NVEvoUpdateState scratch = {0};
    CHECK(nvSetUsageBoundsEvo(&dev, 0, 0, &flip->usage, &scratch));
    NvU32 formats = CORE(WINDOW_SET_WINDOW_FORMAT_USAGE_BOUNDS(0));
    NvU32 bounds = CORE(WINDOW_SET_WINDOW_USAGE_BOUNDS(0));
    CHECK(formats == DRF_DEF(CA7D, _WINDOW_SET_WINDOW_FORMAT_USAGE_BOUNDS, _RGB_PACKED4BPP, _TRUE));
    CHECK(FETCH(bounds) == 2582);
    ARMED(WINDOW_SET_WINDOW_FORMAT_USAGE_BOUNDS(0)) = formats;
    ARMED(WINDOW_SET_WINDOW_USAGE_BOUNDS(0)) = bounds;
    disp.headState[0].timings.viewPort.guaranteedUsage = gpu->usage;
    disp.apiHeadState[0].timings.viewPort.guaranteedUsage = gpu->usage;
    gpu->targetUsage = gpu->usage;
    core.pb.buffer = coreWords;
    core.pb.fifo_free_count = ARRAY_LEN(coreWords);
    InitProposedModeSetHwState(&dev, external, &proposed);

    CHECK(!buildImp(&imp, 0));
    CHECK(buildImp(&imp, proposed.disp[0].head[0].multiTileConfig.tilesMask));
    CHECK(imp.numHeads == 1 && imp.head[0].tileMask == 1 && imp.numWindows == 1);
    CHECK(imp.window[0].maxPixelsFetchedPerLine == FETCH(bounds));
    CHECK(imp.window[0].formatUsageBound == NVC372_CTRL_FORMAT_RGB_PACKED_4_BPP);
    puts("core IMP assembly: missing_timing=fail missing_tile=fail synthetic=1_head/1_window");

    /* Selected method producers, not a call to nvSetDispModeEvo. */
    hal.InitChannel(&dev, &core);
    CHECK(countWrites(coreWords, &core, NVCA7D_HEAD_SET_OUTPUT_SCALER_COEFF_VALUE(0), NULL) == 192);
    CHECK(CORE(HEAD_SET_DESKTOP_COLOR_ALPHA_RED(0)) == 255);
    CHECK(!CORE(HEAD_SET_DESKTOP_COLOR_GREEN_BLUE(0)));
    hal.InitWindowMapping(&disp, &work.modesetUpdateState);
    NVEvoModesetUpdateState *m = &work.modesetUpdateState;
    CHECK(idleQueries == 1 && !m->windowMappingChanged);
    CHECK(m->updateState.subdev[0].channelMask == core.channelMask);
    CHECK(!m->updateState.subdev[0].noCoreInterlockMask);
    stageShutdown();
    ApplyProposedModeSetStateOneDispFlip(&disp, &proposed, &proposed.disp[0], &m->updateState);
    CHECK(nvHeadIsActive(&disp, 0) && nvApiHeadIsActive(&disp, 0));
    CHECK(nvDpyIdListIsEmpty(m->connectorIds));
    for (unsigned w = 0; w < WINDOWS; ++w) {
        CHECK(CORE(WINDOW_SET_CONTROL(w)) == ARMED(WINDOW_SET_CONTROL(w)));
        CHECK(!CORE(WINDOW_SET_WINDOW_FORMAT_USAGE_BOUNDS(w)));
        CHECK(CORE(WINDOW_SET_WINDOW_USAGE_BOUNDS(w)) == 0x10110000);
        CHECK(!FETCH(CORE(WINDOW_SET_WINDOW_USAGE_BOUNDS(w))));
        if (w < 2) {
            ABSENT(WINDOW_SET_PHYSICAL(w));
        } else {
            CHECK(!CORE(WINDOW_SET_PHYSICAL(w)));
        }
    }
    for (unsigned h = 1; h < NVCA73_SYS_CAP_HEAD_EXISTS__SIZE_1; ++h) {
        CHECK(!CORE(HEAD_SET_TILE_MASK(h)));
    }
    ABSENT(HEAD_SET_TILE_MASK(0));
    ABSENT(HEAD_SET_RASTER_SIZE(0));
    ABSENT(HEAD_SET_DISPLAY_ID(0, 0));
    ABSENT(SOR_SET_CONTROL(SOR));

    /* Even asking for the same cached usage would elide the repair. */
    const NvU32 *before = core.pb.buffer;
    CHECK(!nvSetUsageBoundsEvo(&dev, 0, 0, &flip->usage, &m->updateState));
    CHECK(core.pb.buffer == before);
    hal.SetNotifier(&dev, TRUE, TRUE, 0, &m->updateState);
    hal.Update(&dev, &m->updateState, TRUE);
    CHECK(kicks == 1 && dev.coreInitMethodsPending);
    CHECK(CORE(UPDATE) == 1);
    CHECK(!CORE(SET_WINDOW_INTERLOCK_FLAGS) && !CORE(SET_INTERLOCK_FLAGS));
    CHECK(DRF_VAL(CA7D, _SET_NOTIFIER_CONTROL, _NOTIFY, CORE(SET_NOTIFIER_CONTROL)));
    CHECK(DRF_VAL(CA7D, _UPDATE, _RELEASE_ELV, CORE(UPDATE)));
    printf("core synthetic same_owner: mapping_changed=0 core_only UPDATE=0x%x "
           "usage=0x%x->0x%x fetch=%u->0 formats=0x%x->0 cached_repair=0\n",
           CORE(UPDATE), bounds, CORE(WINDOW_SET_WINDOW_USAGE_BOUNDS(0)), FETCH(bounds), formats);
}

#ifdef LAB
static void retainedImp(void)
{
    fixture(FALSE);
    /* ApplyProposedModeSetHwState consumes this flag before window mapping. */
    dev.coreInitMethodsPending = FALSE;
    syntheticLayer(1024, 768);
    console = dev.gpus[0].headState[0].layer[0].pSurfaceEvo[NVKMS_LEFT];
    dev.fbConsoleSurfaceHandle = 1;
    disp.vbiosDpyConfig[0] = disp.apiHeadState[0].activeDpys;
    ARMED(HEAD_SET_VIEWPORT_SIZE_IN(0)) = 1024 | (768u << 16);
    ARMED(HEAD_SET_VIEWPORT_SIZE_OUT(0)) = 2560 | (1440u << 16);
    ARMED(HEAD_SET_TILE_MASK(0)) = ARMED(WINDOW_SET_PHYSICAL(0)) = 3;
    ARMED(HEAD_SET_PIXEL_CLOCK_FREQUENCY(0)) = 241500000;
    ARMED(HEAD_SET_RASTER_SIZE(0)) = 2720 | (1481u << 16);
    ARMED(HEAD_SET_RASTER_BLANK_START(0)) = 2671 | (1477u << 16);
    ARMED(HEAD_SET_RASTER_BLANK_END(0)) = 111 | (37u << 16);
    ARMED(HEAD_SET_RASTER_SYNC_END(0)) = 31 | (4u << 16);
    ARMED(HEAD_SET_CONTROL_OUTPUT_SCALER(0)) = 0x44;
    CHECK(!impQueries);
    unsigned skips = impSkips;
    disp.headState[1].activeRmId = 2048;
    nvHsRetainedImp(&disp, armed);
    disp.headState[1].activeRmId = 0;
    console->planes[0].rmObjectSizeInBytes--;
    nvHsRetainedImp(&disp, armed);
    console->planes[0].rmObjectSizeInBytes++;
    ARMED(WINDOW_SET_PHYSICAL(0)) = 1;
    nvHsRetainedImp(&disp, armed);
    ARMED(WINDOW_SET_PHYSICAL(0)) = 3;
    dev.head[0].layer[0] = &windows[1];
    nvHsRetainedImp(&disp, armed);
    dev.head[0].layer[0] = &windows[0];
    CHECK(!impQueries && impSkips == skips + 4);
    answer.bIsPossible = TRUE;
    answer.numTilingAssignments = 1;
    answer.tilingAssignments[0].numTiles = 2;
    impStatus = NV_ERR_NOT_SUPPORTED;
    nvHsRetainedImp(&disp, armed);
    impStatus = NV_OK;
    answer.bIsPossible = FALSE;
    nvHsRetainedImp(&disp, armed);
    answer.bIsPossible = TRUE;
    answer.numTilingAssignments = 0;
    nvHsRetainedImp(&disp, armed);
    answer.numTilingAssignments = 1;
    answer.tileList[1].head = 1;
    nvHsRetainedImp(&disp, armed);
    answer.tileList[1].head = 0;
    answer.tileList[0].headDscSlices = 2;
    nvHsRetainedImp(&disp, armed);
    answer.tileList[0].headDscSlices = 0;
    CHECK(impQueries == 5 && impLogs == 5 && !impFits);
    /* Gnomon reported a registered console, two-tap head scaling,
     * and no matching software layer. Capacity is independent of binding. */
    measuredImp = TRUE;
    ARMED(HEAD_SET_CONTROL_OUTPUT_SCALER(0)) = 0x11;
    dev.gpus[0].headState[0].layer[0].pSurfaceEvo[NVKMS_LEFT] = NULL;
    dev.deviceId.rmDeviceId = 3;
    dev.vtFbInfo.width = 1024;
    dev.vtFbInfo.height = 768;
    dev.vtFbInfo.pitch = 4096;
    dev.vtFbInfo.depth = 32;
    LogBootArmedRaster(&dev, armed, TRUE);
    LogBootArmedRaster(&dev, armed, TRUE);
    CHECK(impQueries == 6 && impLogs == 6 && impFits == 1);
    CHECK(!kicks && core.pb.buffer == coreWords && !idleQueries);
}
#endif

#include "nvidia-binding.h"

#ifdef CONTINUITY
/* Run the real retained HAL methods into in-memory command buffers.
 * The active head and IMP answer are synthetic. No ioctls or devices. */
static void liveWindow(void)
{
    hsPrepareBinding();
    NVProposedModeSetHwStateOneDisp *next = &proposed.disp[0];
    NVFlipEvoHwState *flip = &proposed.sd[0].head[0].flip;
    NVEvoModesetUpdateState *m = &work.modesetUpdateState;
    NVEvoUpdateState *u = &m->updateState;
    static NVSurfaceEvoRec replacement;
    replacement = *console;
    replacement.widthInPixels = 2560;
    replacement.heightInPixels = 1440;
    replacement.planes[0].pitch = 2560 * 4;
    replacement.planes[0].surfaceDesc.memOffset = 0x100900000ULL;
    replacement.planes[0].rmObjectSizeInBytes = 2560 * 4 * 1440;
    flip->layer[0].pSurfaceEvo[0] = &replacement;
    flip->layer[0].sizeIn = flip->layer[0].sizeOut = (struct NvKmsSize){2560, 1440};
    flip->dirty.layer[1] = TRUE;
    CHECK(AssignUsageBounds(&dev, 0, flip));
    dev.gpus[0].headState[0].usage = flip->usage;
    next->head[0].timings.viewPort.in.width = 2560;
    next->head[0].timings.viewPort.in.height = 1440;
    next->apiHead[0].timings = next->head[0].timings;
    next->apiHead[0].changed = TRUE;
    next->apiHead[0].activeRmId = 8192;
    next->head[0].pDpLibModesetState = (void *)&dev;
    next->head[0].multiTileConfig = (NVHwHeadMultiTileConfigRec){.tilesMask = 4};
    connector.or.protocol = NV0073_CTRL_SPECIFIC_OR_PROTOCOL_SOR_DP_A;
    disp.headState[0].timings.pixelClock = 0;
    dev.deviceId.rmDeviceId = 0;
    dev.numHwTiles = 4;
    dev.numHwPhywins = 8;
    for (unsigned i = 0; i < 4; i++) {
        dev.capabilities.hwPhywin[i].supportMultiTile = TRUE;
        dev.capabilities.hwTile[i].usable = dev.capabilities.hwTile[i].supportMultiTile = TRUE;
    }
    dev.modesetOwnerOrSubOwnerChanged = dev.coreInitMethodsPending = TRUE;
    disp.vbiosDpyConfig[0] = disp.apiHeadState[0].activeDpys;
    ARMED(SOR_SET_CONTROL(1)) = 0x801;
    ARMED(HEAD_SET_DISPLAY_ID(0, 0)) = 8192;
    ARMED(HEAD_SET_CONTROL_OUTPUT_RESOURCE(0)) = 0x58;
    ARMED(HEAD_SET_VIEWPORT_SIZE_IN(0)) = 1024 | (768u << 16);
    ARMED(HEAD_SET_VIEWPORT_SIZE_OUT(0)) = 2560 | (1440u << 16);
    ARMED(HEAD_SET_PIXEL_CLOCK_FREQUENCY(0)) = 241500000;
    ARMED(HEAD_SET_RASTER_SIZE(0)) = 2720 | (1481u << 16);
    ARMED(HEAD_SET_RASTER_BLANK_START(0)) = 2671 | (1477u << 16);
    ARMED(HEAD_SET_RASTER_BLANK_END(0)) = 111 | (37u << 16);
    ARMED(HEAD_SET_RASTER_SYNC_END(0)) = 31 | (4u << 16);
    ARMED(HEAD_SET_CONTROL_OUTPUT_SCALER(0)) = 0x11;
    memset(m, 0, sizeof(*m));
    core.pb.buffer = coreWords;
    CHECK(HsLiveRoute(&disp, next));
    CHECK(HsLiveImage(&dev, flip));
    CHECK(HsLiveArmed(&dev));
    /* Give the replay the measured physical output resource. Only an
     * inactive packet generator with matching SDR signaling may persist. */
    {
        NVProposedModeSetStateOneApiHead api = next->apiHead[0];
        NVEvoUpdateState state = { 0 };
        api.attributes.color.range = NV_KMS_DPY_ATTRIBUTE_COLOR_RANGE_FULL;
        api.attributes.color.colorimetry = NVKMS_OUTPUT_COLORIMETRY_DEFAULT;
        ARMED(HEAD_SET_CONTROL_OUTPUT_RESOURCE(0)) = 0xfc000058u;
        CHECK(!nvHsPreserveVsc(&disp, &api, 0, &state));
        state.hsLiveCore = TRUE;
        CHECK(nvHsPreserveVsc(&disp, &api, 0, &state));
        CHECK(!nvHsPreserveVsc(&disp, &api, 1, &state));
        dev.coreChannelDma.dmaArmedSize = NVCA7D_HEAD_SET_VSC_SDP_CTRL(0);
        CHECK(!nvHsPreserveVsc(&disp, &api, 0, &state));
        dev.coreChannelDma.dmaArmedSize = sizeof(armed);
        /* Measured at the first commit of 2911a2a. The generator is
         * disabled with VSYNC location and SU override configured. */
        ARMED(HEAD_SET_VSC_SDP_CTRL(0)) = 0x02000040;
        CHECK(nvHsPreserveVsc(&disp, &api, 0, &state));
        ARMED(HEAD_SET_VSC_SDP_CTRL(0)) = 0x02000041;
        CHECK(!nvHsPreserveVsc(&disp, &api, 0, &state));
        ARMED(HEAD_SET_VSC_SDP_CTRL(0)) = 0x02000042;
        CHECK(!nvHsPreserveVsc(&disp, &api, 0, &state));
        ARMED(HEAD_SET_VSC_SDP_CTRL(0)) = 1;
        CHECK(!nvHsPreserveVsc(&disp, &api, 0, &state));
        ARMED(HEAD_SET_VSC_SDP_CTRL(0)) = 0;
        api.hdrInfoFrameOverride = TRUE;
        CHECK(!nvHsPreserveVsc(&disp, &api, 0, &state));
        api.hdrInfoFrameOverride = FALSE;
        api.attributes.color.colorimetry = NVKMS_OUTPUT_COLORIMETRY_BT2100;
        CHECK(!nvHsPreserveVsc(&disp, &api, 0, &state));
        api.attributes.color.colorimetry = NVKMS_OUTPUT_COLORIMETRY_BT709;
        CHECK(nvHsPreserveVsc(&disp, &api, 0, &state));
        api.attributes.color.range = NV_KMS_DPY_ATTRIBUTE_COLOR_RANGE_LIMITED;
        CHECK(!nvHsPreserveVsc(&disp, &api, 0, &state));
        api.attributes.color.range = NV_KMS_DPY_ATTRIBUTE_COLOR_RANGE_FULL;
        ARMED(HEAD_SET_CONTROL_OUTPUT_RESOURCE(0)) = 0x58;
        CHECK(!nvHsPreserveVsc(&disp, &api, 0, &state));
    }
    CHECK(!HsLiveId(&dev, 2048));
    CHECK(!HsLiveId(&dev, 0));
    activeId = 8192;
    CHECK(HsLiveId(&dev, 0));
    staleId = TRUE;
    CHECK(!HsLiveId(&dev, 0));
    staleId = FALSE;
    ARMED(HEAD_SET_RASTER_SIZE_FRACTION(0)) = 1u << 22;
    CHECK(HsLiveArmed(&dev));
#define REJECT(field, value)                                                                                 \
    do {                                                                                                     \
        __typeof__(field) saved = (field);                                                                   \
        (field) = (value);                                                                                   \
        CHECK(!nvHsLiveCorePrepare(&disp, &proposed));                                                       \
        (field) = saved;                                                                                     \
        CHECK(!kicks && !windowKicks && core.pb.buffer == coreWords &&                                       \
              next->head[0].multiTileConfig.tilesMask == 4);                                                 \
    } while (0)
    REJECT(ARMED(WINDOW_SET_PHYSICAL(0)), 1);
    REJECT(ARMED(WINDOW_SET_CONTROL(0)), 1);
    REJECT(ARMED(WINDOW_SET_CONTROL(1)), 0);
    REJECT(ARMED(SOR_SET_CONTROL(1)), 0);
    REJECT(ARMED(HEAD_SET_DISPLAY_ID(0, 0)), 2048);
    REJECT(ARMED(HEAD_SET_RASTER_SIZE_FRACTION(0)), 1);
    REJECT(ARMED(HEAD_SET_RASTER_SIZE(0)), 1);
    REJECT(ARMED(HEAD_SET_TILE_MASK(0)), 1);
    REJECT(dev.coreChannelDma.dmaArmedSize, 32);
    REJECT(next->apiHead[0].hwHeadsMask, 8);
    REJECT(flip->layer[0].pSurfaceEvo[0], NULL);
    REJECT(flip->layer[1].pSurfaceEvo[0], console);
    REJECT(replacement.rmRefCnt, 0);
    REJECT(flip->layer[0].tearing, TRUE);
    REJECT(busyClass, core.hwclass);
    REJECT(failedClass, core.hwclass);
    flip->layer[0].syncObject.u.semaphores.acquireSurface =
        flip->layer[0].syncObject.u.semaphores.releaseSurface;
    flip->layer[0].syncObject.u.semaphores.acquireValue = 42;
    CHECK(!nvHsLiveCorePrepare(&disp, &proposed));
    nvKmsResetSemaphore(0, releaseWords, 42);
    CHECK(HsLiveImage(&dev, flip));
    REJECT(impStatus, NV_ERR_NOT_SUPPORTED);
    REJECT(answer.bIsPossible, FALSE);
    REJECT(answer.tilingAssignments[0].numTiles, 1);
    CHECK(nvHsLiveCorePrepare(&disp, &proposed));
    CHECK(next->head[0].multiTileConfig.phywinsMask[1] == 12);
    CHECK(disp.headState[0].multiTileConfig.phywinsMask[1] == 0);
    dev.coreInitMethodsPending = FALSE;
    u->hsLiveCore = TRUE;
    hal.InitWindowMapping(&disp, m);
    CHECK(m->windowMappingChanged && u->subdev[0].noCoreInterlockMask == 0x1fc);
    disp.headState[0].timings = next->head[0].timings;
    disp.headState[0].multiTileConfig = next->head[0].multiTileConfig;
    hal.SetMultiTileConfig(&disp, 0, &next->head[0].timings, &next->apiHead[0].dscInfo,
                           &next->head[0].multiTileConfig, m);
    nvEvoAttachConnector(&connector, 0, TRUE, next->head[0].pDpLibModesetState, m);
    CHECK(nvDpyIdIsInDpyIdList(dpy.id, m->connectorIds));
    CHECK(m->pDpLibModesetState[0] == next->head[0].pDpLibModesetState);
    EvoSetViewportInOutC9(&dev, 0, &next->head[0].timings.viewPort, &next->head[0].timings.viewPort,
                          &next->head[0].timings.viewPort, u);
    const NvU32 *start = core.pb.buffer;
    CHECK(nvSetUsageBoundsEvo(&dev, 0, 0, &flip->usage, u));
    CHECK(FETCH(single(start, &core, NVCA7D_WINDOW_SET_WINDOW_USAGE_BOUNDS(0))) == 2582);
    CHECK(CORE(WINDOW_SET_WINDOW_FORMAT_USAGE_BOUNDS(0)) == 4);
    replayFlipEvoOneHead(&dev, 0, 0, NULL, flip, FALSE, u);
    CHECK(dev.gpus[0].headState[0].layer[0].pSurfaceEvo[0] == &replacement);
    hal.SetNotifier(&dev, TRUE, TRUE, 0, u);
    hal.Update(&dev, u, TRUE);
    CHECK(kicks == 1 && windowKicks == 1);
    CHECK(CORE(SET_WINDOW_INTERLOCK_FLAGS) == 1);
    CHECK(single(winWords[0], &windows[0], NVCA7E_SET_INTERLOCK_FLAGS) == 1);
    CHECK(single(winWords[0], &windows[0], NVCA7E_SET_SIZE) == (2560 | (1440u << 16)));
    CHECK(CORE(WINDOW_SET_PHYSICAL(1)) == 12);
    ABSENT(WINDOW_SET_CONTROL(0));
    ABSENT(SOR_SET_CONTROL(1));
    ABSENT(HEAD_SET_DISPLAY_ID(0, 0));
    ABSENT(HEAD_SET_TILE_MASK(0));
    ABSENT(WINDOW_SET_PHYSICAL(0));
    for (int w = 1; w < 8; w++)
        CHECK(windows[w].pb.buffer == winWords[w]);
}
#endif

int hsCoreControls(void)
{
#ifdef LAB
    fixture(FALSE);
    disp.vbiosDpyConfig[0] = disp.apiHeadState[0].activeDpys;
    ARMED(WINDOW_SET_CONTROL(0)) = 1;
    ARMED(WINDOW_SET_WINDOW_USAGE_BOUNDS(0)) = 2560;
    ARMED(WINDOW_SET_WINDOW_FORMAT_USAGE_BOUNDS(0)) = 0x20;
    dev.deviceId.rmDeviceId = 1;
    LogBootArmedRaster(&dev, armed, FALSE);
    LogBootArmedRaster(&dev, armed, TRUE);
    dev.deviceId.rmDeviceId = 2;
    dev.coreChannelDma.dmaArmedSize = NVCA7D_HEAD_SET_PIXEL_CLOCK_FREQUENCY_HI(0);
    LogBootArmedRaster(&dev, armed, TRUE);
    CHECK(!windowLogs && !viewportLogs);
    dev.fbConsoleSurfaceHandle = 1;
    dev.vtFbInfo.width = 1024;
    dev.vtFbInfo.height = 768;
    dev.vtFbInfo.pitch = 4096;
    dev.vtFbInfo.depth = 32;
    ARMED(HEAD_SET_VIEWPORT_SIZE_IN(0)) = 1024 | (768u << 16);
    ARMED(HEAD_SET_VIEWPORT_SIZE_OUT(0)) = 2560 | (1440u << 16);
    dev.deviceId.rmDeviceId = 0;
    dev.coreChannelDma.dmaArmedSize = sizeof(armed);
    LogBootArmedRaster(&dev, armed, TRUE);
    LogBootArmedRaster(&dev, armed, TRUE);
    CHECK(windowLogs == WINDOWS && viewportLogs == 1);
    retainedImp();
#endif
    bindingControls();
    dispatch();
    ownerChange();
    inherited();
    recordedMapping(1024, 768, TRUE, FALSE);
    recordedMapping(2560, 1440, TRUE, FALSE);
    fixture(FALSE);
    ARMED(WINDOW_SET_CONTROL(0)) = 1;
    hal.InitWindowMapping(&disp, &work.modesetUpdateState);
    CHECK(work.modesetUpdateState.windowMappingChanged);
    CHECK(work.modesetUpdateState.updateState.subdev[0].noCoreInterlockMask ==
          windows[0].channelMask);
    puts("core synthetic owner mismatch: window_mapping_changed=1 window0 excluded from interlock");
#ifdef CONTINUITY
    liveWindow();
#endif
    return 0;
}
