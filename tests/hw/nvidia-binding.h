/* Offline binding experiment included in nvidia-core.c. Only fixture
 * descriptors enter the HAL. Never inspect a live scanout address. */
static NVSurfaceEvoPtr acquireConsole(void)
{
    NVSurfaceEvoPtr s = nvEvoGetSurfaceFromHandle(
        &dev, nvGetSurfaceHandlesFromOpenDevConst(dev.pNvKmsOpenDev),
        dev.fbConsoleSurfaceHandle, FALSE, TRUE);
    /* Leave room for the temporary hold and the subsequent live flip. */
    if (!s || nvEvoSurfaceRefCntsTooLarge(s) ||
        s->rmRefCnt == NV_U64_MAX - 1 || s->structRefCnt == NV_U64_MAX - 1) return NULL;
    nvEvoIncrementSurfaceRefCnts(s);
    return s;
}

/* Distinct storage for a release on the outgoing flip. All addresses
 * and payloads here are for the userspace replay only. */
static NVSurfaceEvoRec release;
enum { SLOT_BYTES = 4096 };
static NvU32 releaseWords[SLOT_BYTES / sizeof(NvU32)], sequence;

static void checkBindingWords(NvBool paired)
{
#define WIN(method) single(winWords[0], &windows[0], NVCA7E_##method)
    CHECK(kicks == 1 && windowKicks == 1 && CORE(UPDATE) == 1);
    CHECK(CORE(SET_WINDOW_INTERLOCK_FLAGS) == (NvU32)paired);
    CHECK(!CORE(SET_INTERLOCK_FLAGS));
    CHECK(WIN(SET_INTERLOCK_FLAGS) == (NvU32)paired);
    /* Both window submissions include window 0 itself. Only the core
     * interlock bit distinguishes the split path on the window side. */
    CHECK(WIN(SET_WINDOW_INTERLOCK_FLAGS) == 1);
    CHECK(WIN(UPDATE) == 1);
    CHECK(DRF_VAL(CA7D, _SET_NOTIFIER_CONTROL, _NOTIFY, CORE(SET_NOTIFIER_CONTROL)));
    CHECK(WIN(SET_SURFACE_ADDRESS_HI_NOTIFIER) == 0);
    const NvU32 eventWord = WIN(SET_SURFACE_ADDRESS_LO_NOTIFIER);
    CHECK(FLD_TEST_DRF(CA7E, _SET_SURFACE_ADDRESS_LO_NOTIFIER, _ENABLE, _ENABLE, eventWord));
    CHECK(DRF_VAL(CA7E, _SET_SURFACE_ADDRESS_LO_NOTIFIER, _ADDRESS_LO, eventWord) == (0x800000 >> 4));
    CHECK(FLD_TEST_DRF(CA7E, _SET_NOTIFIER_CONTROL, _MODE, _WRITE, WIN(SET_NOTIFIER_CONTROL)));
    const NvU32 sema = WIN(SET_SURFACE_ADDRESS_LO_SEMAPHORE);
    CHECK(!WIN(SET_SURFACE_ADDRESS_HI_SEMAPHORE));
    CHECK(FLD_TEST_DRF(CA7E, _SET_SURFACE_ADDRESS_LO_SEMAPHORE, _ENABLE, _ENABLE, sema));
    CHECK(DRF_VAL(CA7E, _SET_SURFACE_ADDRESS_LO_SEMAPHORE, _ADDRESS_LO, sema) == (0x900000 >> 4));
    CHECK(FLD_TEST_DRF(CA7E, _SET_SEMAPHORE_CONTROL, _SKIP_ACQ, _TRUE, WIN(SET_SEMAPHORE_CONTROL)));
    CHECK(FLD_TEST_DRF(CA7E, _SET_SEMAPHORE_CONTROL, _REL_MODE, _WRITE, WIN(SET_SEMAPHORE_CONTROL)));
    CHECK(FLD_TEST_DRF(CA7E, _SET_SURFACE_ADDRESS_LO_ACQ_SEMAPHORE, _ENABLE, _DISABLE,
                       WIN(SET_SURFACE_ADDRESS_LO_ACQ_SEMAPHORE)));
    CHECK(WIN(SET_SEMAPHORE_RELEASE) == sequence);
    CHECK(WIN(SET_SIZE) == (1024 | (768u << 16)));
    CHECK(WIN(SET_SIZE_IN) == WIN(SET_SIZE) && WIN(SET_SIZE_OUT) == WIN(SET_SIZE));
    CHECK(WIN(SET_PLANAR_STORAGE(0)) == 4096 / 64);
    CHECK(FLD_TEST_DRF(CA7E, _SET_PARAMS, _FORMAT, _X8R8G8B8, WIN(SET_PARAMS)));
    CHECK(FLD_TEST_DRF(CA7E, _SET_PRESENT_CONTROL, _BEGIN_MODE, _NON_TEARING,
                       WIN(SET_PRESENT_CONTROL)));
    const NvU32 lo = WIN(SET_SURFACE_ADDRESS_LO_ISO(0));
    CHECK(WIN(SET_SURFACE_ADDRESS_HI_ISO(0)) == 1);
    CHECK(DRF_VAL(CA7E, _SET_SURFACE_ADDRESS_LO_ISO, _ADDRESS_LO, lo) == (0x400000 >> 4));
    CHECK(FLD_TEST_DRF(CA7E, _SET_SURFACE_ADDRESS_LO_ISO, _ENABLE, _ENABLE, lo));
    CHECK(FLD_TEST_DRF(CA7E, _SET_SURFACE_ADDRESS_LO_ISO, _TARGET, _PHYSICAL_NVM, lo));
    CHECK(FLD_TEST_DRF(CA7E, _SET_SURFACE_ADDRESS_LO_ISO, _KIND, _PITCH, lo));
    for (unsigned i = 1; i < NVKMS_MAX_EYES * NVKMS_MAX_PLANES_PER_SURFACE; ++i) {
        CHECK(!WIN(SET_SURFACE_ADDRESS_LO_ISO(i)) && !WIN(SET_SURFACE_ADDRESS_HI_ISO(i)));
    }
    for (unsigned w = 1; w < WINDOWS; ++w) CHECK(windows[w].pb.buffer == winWords[w]);
    ABSENT(SOR_SET_CONTROL(SOR));
    ABSENT(HEAD_SET_DISPLAY_ID(0, 0));
    ABSENT(HEAD_SET_TILE_MASK(0));
    ABSENT(WINDOW_SET_PHYSICAL(0));
    ABSENT(HEAD_SET_RASTER_SIZE(0));
#undef WIN
}

/* These objects outlive either notification. A reset of the simulated
 * device is permitted only after the final hold is dropped. */
static NVSurfaceEvoPtr pending;
static NVSurfaceEvoRec event;
static NvU32 eventWords[SLOT_BYTES / sizeof(NvU32)];

static NvBool windowFinished(const NvU32 *words)
{
    struct nvKmsParsedNotifier parsed = {0};
    nvKmsParseNotifier(0, words, &parsed);
    return parsed.status == NVKMS_NOTIFIER_STATUS_FINISHED && parsed.timeStampValid;
}

/* This is the unregister decision, not a request to blank hardware.
 * An extra reference on its own cannot prevent ClearSurfaceUsageApply. */
static NvBool wouldBlank(NVSurfaceEvoPtr s)
{
    struct ClearSurfaceUsageCache usage = {0};
    ClearSurfaceUsageCollect(&dev, s, &usage);
    return usage.apiHead[0].layer[NVKMS_MAIN_LAYER].flipToNull;
}

/* A release-only semaphore is referenced by the flip, but the stock
 * usage mask only recognizes it when acquire names the same surface.
 * Keep an independent reference regardless of that mask. */
static void checkReleaseTracking(void)
{
    const NVFlipSyncObjectEvoHwState *sync = &dev.gpus[0].headState[0].layer[0].syncObject;
    CHECK(!sync->usingSyncpt && !sync->u.semaphores.acquireSurface.pSurfaceEvo);
    CHECK(sync->u.semaphores.releaseSurface.pSurfaceEvo == &release);
    CHECK(sync->u.semaphores.releaseValue == sequence);
    CHECK(nvCollectSurfaceUsageMaskOneApiHead(&disp, 0, &release) == 0);
    CHECK(release.rmRefCnt == 2 && release.structRefCnt == 2);
}

static void registerSlot(unsigned id, NVSurfaceEvoPtr slot, NvU32 *words, NvU64 address)
{
    CHECK(id >= FIRST_EVENT && id <= NEXT_EVENT && !nonIso[id]);
    *slot = (NVSurfaceEvoRec) {
        .rmRefCnt = 1, .structRefCnt = 1, .requireDisplayHardwareAccess = TRUE,
        .layout = NvKmsSurfaceMemoryLayoutPitch, .isoType = NVKMS_MEMORY_NISO,
        .format = NvKmsSurfaceMemoryFormatX8R8G8B8,
        .widthInPixels = 64, .heightInPixels = 16,
    };
    slot->planes[0].pitch = 256;
    slot->planes[0].rmObjectSizeInBytes = SLOT_BYTES;
    slot->planes[0].surfaceDesc.memAperture = NV0041_CTRL_CMD_GET_SURFACE_PHYS_ATTR_APERTURE_VIDMEM;
    slot->planes[0].surfaceDesc.memOffset = address;
    slot->cpuAddress[0] = words;
    nonIso[id] = slot;
}

static NvBool assignNotifier(NVFlipChannelEvoHwState *layer, unsigned id)
{
    const struct NvKmsCompletionNotifierDescription desc = {
        .surface = { .surfaceHandle = id, .format = NVKMS_NISO_FORMAT_FOUR_WORD_NVDISPLAY }
    };
    return nvAssignCompletionNotifierEvoHwState(&dev,
        nvGetSurfaceHandlesFromOpenDevConst(dev.pNvKmsOpenDev), &desc, &layer->completionNotifier);
}

static NvBool assignRelease(NVFlipChannelEvoHwState *layer)
{
    const struct NvKmsChannelSyncObjects sync = {
        .u.semaphores.release = {
            .surface = { .surfaceHandle = RELEASE_SLOT, .format = NVKMS_NISO_FORMAT_FOUR_WORD_NVDISPLAY },
            .value = sequence
        }
    };
    return nvAssignSemaphoreEvoHwState(&dev, nvGetSurfaceHandlesFromOpenDevConst(dev.pNvKmsOpenDev),
                                      0, &sync, &layer->syncObject);
}

#include "nvidia-recovery.h"

static NvBool bindingAllowed(void)
{
    const NVEvoUpdateState *u = &work.modesetUpdateState.updateState;
    return !(u->subdev[0].noCoreInterlockMask & windows[0].channelMask) &&
           !dev.gpus[0].headState[0].layer[0].pSurfaceEvo[NVKMS_LEFT] &&
           ARMED(WINDOW_SET_CONTROL(0)) == 0 && ARMED(WINDOW_SET_PHYSICAL(0)) == 3 &&
           ARMED(HEAD_SET_TILE_MASK(0)) == 3 &&
           ValidateUsageBounds(&dev, 0, &proposed.sd[0].head[0].flip.usage,
                               &dev.gpus[0].headState[0].usage);
}

struct HsProposal hsPrepareBinding(void)
{
    static NVEvoLutDataRec data;
    CHECK(!pending);
    static NVSurfaceEvoRec lut;
    const struct HsProposal plan = recordedMapping(1024, 768, FALSE, TRUE);
    CHECK(plan.fetch == 1046 && plan.tiles == 3 && plan.physical == 3);
    dev.lut.defaultLut = &lut;
    lut.cpuAddress[0] = &data;
    lut.planes[0].surfaceDesc.memAperture = NV0041_CTRL_CMD_GET_SURFACE_PHYS_ATTR_APERTURE_VIDMEM;
    lut.planes[0].surfaceDesc.memOffset = 0x200000;
    console->planes[0].surfaceDesc.memAperture = NV0041_CTRL_CMD_GET_SURFACE_PHYS_ATTR_APERTURE_VIDMEM;
    console->planes[0].surfaceDesc.memOffset = 0x100400000ULL;

    NVFlipEvoHwState *flip = &proposed.sd[0].head[0].flip;
    registerSlot(FIRST_EVENT, &event, eventWords, 0x800000);
    registerSlot(RELEASE_SLOT, &release, releaseWords, 0x900000);
    CHECK(++sequence != 0);
    nvKmsResetSemaphore(0, releaseWords, 0);
    CHECK(assignNotifier(&flip->layer[0], FIRST_EVENT));
    CHECK(assignRelease(&flip->layer[0]));
    CHECK(!flip->layer[0].syncObject.u.semaphores.acquireSurface.pSurfaceEvo);
    prepareConsole();
    CHECK(bindingAllowed());
    return plan;
}

int hsCanBind(void)
{
    if (pending || !bindingAllowed() || !dev.fbConsoleSurfaceHandle) return FALSE;
    NVSurfaceEvoPtr held = acquireConsole();
    if (!held) return FALSE;
    const NvBool same = held == proposed.sd[0].head[0].flip.layer[0].pSurfaceEvo[NVKMS_LEFT];
    nvEvoDecrementSurfaceRefCnts(&dev, held);
    return same;
}

int hsCaptureBinding(enum HsBindingTrial test)
{
    const NvBool paired = test != HS_SPLIT;
    NVFlipEvoHwState *flip = &proposed.sd[0].head[0].flip;
    CHECK(bindingAllowed() && !pending);
    nvEvoInitCompNotifierC3(&disp, 0);
    nvKmsResetNotifier(0, eventWords);
    CHECK(!windowFinished(eventWords) && !nvEvoIsCompNotifierCompleteC3(&disp, 0));
    NVFlipEvoHwState *old = &work.sd[0].head[0].oldState;
    nvInitFlipEvoHwState(&dev, 0, 0, old);
    CHECK(!old->layer[0].pSurfaceEvo[NVKMS_LEFT]);
    NVSurfaceEvoPtr held = acquireConsole();
    CHECK(held && held == flip->layer[0].pSurfaceEvo[NVKMS_LEFT]);
    pending = held;
    nvEvoIncrementSurfaceRefCnts(&event);
    nvEvoIncrementSurfaceRefCnts(&release);
    CHECK(release.rmRefCnt == 2 && release.structRefCnt == 2);
    CHECK(event.rmRefCnt == 2 && event.structRefCnt == 2);
    CHECK(!wouldBlank(held) && !wouldBlank(&event));
    CHECK(held->rmRefCnt == 2 && held->structRefCnt == 2);
    stageShutdown();
    NVEvoUpdateState *update = &work.modesetUpdateState.updateState;
    NVEvoUpdateState split = {0};
    hal.SetNotifier(&dev, TRUE, TRUE, 0, update);
    if (!paired) hal.Update(&dev, update, TRUE);
    replayFlipEvoOneHead(&dev, 0, 0, NULL, flip, FALSE, paired ? update : &split);
    CHECK(!windowKicks && kicks == !paired);
    CHECK(wouldBlank(held) && wouldBlank(&event));
    checkReleaseTracking();
    CHECK(dev.gpus[0].headState[0].layer[0].pSurfaceEvo[NVKMS_LEFT] == held);
    hal.Update(&dev, paired ? update : &split, TRUE);
    checkBindingWords(paired);
    /* A missing core notification can leave a synthetic FINISHED word.
     * A separate window notifier can still be BEGUN. */
    const NvBool coreFinished = hsReplayCompletion(test != HS_CORE_TIMEOUT);
    nvKmsSetNotifier(0, eventWords, 0x100000080ULL);
    CHECK(!windowFinished(eventWords));
    if (test != HS_WINDOW_PENDING)
        eventWords[0] = DRF_DEF(_DISP, _NOTIFIER__0, _STATUS, _FINISHED);
    if (test == HS_REGISTRATION_CHANGED) console = NULL;
    const NvBool confirmed = coreFinished && windowFinished(eventWords) &&
        held == nvEvoGetSurfaceFromHandle(&dev, nvGetSurfaceHandlesFromOpenDevConst(
            dev.pNvKmsOpenDev), dev.fbConsoleSurfaceHandle, FALSE, TRUE);
    CHECK(confirmed == (test == HS_PAIRED || test == HS_SPLIT || test == HS_LINK_LOST));
    return confirmed;
}

/* Withhold publication on either missing completion, a changed
 * registration or invalid transport. A late notifier is not permission
 * to free a surface still named by the software layer. */
static void checkHeld(void)
{
    CHECK(pending && pending->rmRefCnt == 2 && pending->structRefCnt == 2);
    CHECK(release.rmRefCnt == 2 && release.structRefCnt == 2);
    CHECK(event.rmRefCnt == 2 && event.structRefCnt == 2);
    CHECK(dev.gpus[0].headState[0].layer[0].pSurfaceEvo[NVKMS_LEFT] == pending);
    CHECK(wouldBlank(pending) && wouldBlank(&event));
    checkReleaseTracking();
}

void hsCheckQuarantine(void)
{
    checkHeld();
    /* The core wait can have synthesized FINISHED. Simulate a late
     * window completion too. Both flags can now be set after failure. */
    CHECK(nvEvoIsCompNotifierCompleteC3(&disp, 0));
    eventWords[0] = DRF_DEF(_DISP, _NOTIFIER__0, _STATUS, _FINISHED);
    CHECK(windowFinished(eventWords));
    checkHeld();
}

/* End of this inert fixture only. Real quiescence is still unproven. */
void hsDiscardQuiescentBinding(void)
{
    checkHeld();
    NVFlipChannelEvoHwState *layer = &dev.gpus[0].headState[0].layer[0];
    memset(layer, 0, sizeof(*layer));
    dropTemporaryHolds();
}

void hsPublishBinding(void)
{
    checkHeld();
    NVSurfaceEvoPtr held = pending;
    pending = NULL;
    NVFlipEvoHwState *old = &work.sd[0].head[0].oldState;
    NVFlipEvoHwState *next = &work.sd[0].head[0].newState;
    nvInitFlipEvoHwState(&dev, 0, 0, next);
    nvUpdateSurfacesFlipRefCount(&dev, 0, next, TRUE);
    nvUpdateSurfacesFlipRefCount(&dev, 0, old, FALSE);
    CHECK(held->rmRefCnt == 3 && held->structRefCnt == 3);
    CHECK(release.rmRefCnt == 3 && release.structRefCnt == 3);
    CHECK(event.rmRefCnt == 3 && event.structRefCnt == 3);
    nvEvoDecrementSurfaceRefCnts(&dev, &event);
    nvEvoDecrementSurfaceRefCnts(&dev, &release);
    nvEvoDecrementSurfaceRefCnts(&dev, held);
    CHECK(held->rmRefCnt == 2 && held->structRefCnt == 2);
    CHECK(release.rmRefCnt == 2 && release.structRefCnt == 2);
    CHECK(event.rmRefCnt == 2 && event.structRefCnt == 2);
    CHECK(wouldBlank(held) && wouldBlank(&event));
    checkReleaseTracking();
    replaceBinding(next, held);
    CHECK(release.rmRefCnt == 1 && release.structRefCnt == 1);
    CHECK(event.rmRefCnt == 1 && event.structRefCnt == 1);
}

static void bindingControls(void)
{
    hsPrepareBinding();
    NVFlipChannelEvoHwState *layer = &proposed.sd[0].head[0].flip.layer[0];
    static NVEvoHAL coupled = { .caps.supportsIndependentAcqRelSemaphore = FALSE };
    dev.hal = &coupled;
    CHECK(!assignRelease(layer));
    dev.hal = &hal;
    release.planes[0].rmObjectSizeInBytes = 15;
    CHECK(!assignRelease(layer));
    release.planes[0].rmObjectSizeInBytes = SLOT_BYTES;
    CHECK(assignRelease(layer));
    event.requireDisplayHardwareAccess = FALSE;
    CHECK(!assignNotifier(layer, FIRST_EVENT));
    event.requireDisplayHardwareAccess = TRUE;
    CHECK(assignNotifier(layer, FIRST_EVENT));
    nvDisableCoreInterlockUpdateState(&dev, &work.modesetUpdateState.updateState, &windows[0]);
    CHECK(!bindingAllowed() && !kicks && !windowKicks);
    hsPrepareBinding();
    dev.gpus[0].headState[0].usage.layer[0].usable = FALSE;
    CHECK(!bindingAllowed() && !kicks && !windowKicks);
    hsPrepareBinding();
    console->rmRefCnt = 0;
    CHECK(!acquireConsole());
    console->rmRefCnt = 1;
    console->requireDisplayHardwareAccess = FALSE;
    CHECK(!acquireConsole());
    console->requireDisplayHardwareAccess = TRUE;
    console->planes[0].pitch++;
    CHECK(!acquireConsole());
    console->planes[0].pitch--;
    dev.caps.maxPitchValue = 15;
    CHECK(!acquireConsole());
    dev.caps.maxPitchValue = 16;
    console->structRefCnt = NV_U64_MAX - 1;
    CHECK(!acquireConsole());
    console->structRefCnt = 1;
    NVSurfaceEvoPtr released = acquireConsole();
    CHECK(released == console);
    nvEvoDecrementSurfaceRefCnts(&dev, released);
    CHECK(console->rmRefCnt == 1 && console->structRefCnt == 1 && !kicks && !windowKicks);
    /* The split control has no claim to continuous scanout. */
    hsPrepareBinding();
    CHECK(hsCaptureBinding(HS_SPLIT));
    hsPublishBinding();
}
