/* Userspace only. Simulate a second, same-raster window flip while the
 * first image, its notifier and its release semaphore are all held.
 * No core retry, forced idle or hardware completion is performed here. */
struct Replacement {
    NVSurfaceEvoRec image, notification;
    NvU32 words[SLOT_BYTES / sizeof(NvU32)];
    NVFlipEvoHwState request, current;
    NVSurfaceEvoPtr outgoing;
    NvU32 token;
    NvBool queued, invalidated, retired;
};

static NvBool channelsReady(void)
{
    NvBool coreIdle = FALSE, windowIdle = FALSE;
    return nvEvoIsChannelIdleC3(&dev, &core, 0, &coreIdle) && coreIdle &&
           nvEvoIsChannelIdleC3(&dev, &windows[0], 0, &windowIdle) && windowIdle;
}

static NvU32 outgoingPayload(void)
{
    struct nvKmsParsedSemaphore parsed = {0};
    nvKmsParseSemaphore(0, releaseWords, &parsed);
    return parsed.payload;
}

static NvBool sameRoute(const struct Replacement *r)
{
    return !r->invalidated && r->token == sequence && console == r->outgoing &&
           dev.fbConsoleSurfaceHandle && dev.head[0].layer[0] == &windows[0] &&
           connector.or.ownerHeadMask[SOR] == 1 && disp.headState[0].activeRmId == ROOT_ID &&
           ARMED(WINDOW_SET_CONTROL(0)) == 0 && ARMED(WINDOW_SET_PHYSICAL(0)) == 3 &&
           ARMED(HEAD_SET_TILE_MASK(0)) == 3;
}

static void checkReplacementWords(const NvU32 *start)
{
#define NEXT(method) single(start, &windows[0], NVCA7E_##method)
    CHECK(kicks == 1 && windowKicks == 2 && NEXT(UPDATE) == 1);
    CHECK(NEXT(SET_SURFACE_ADDRESS_HI_ISO(0)) == 2);
    const NvU32 iso = NEXT(SET_SURFACE_ADDRESS_LO_ISO(0));
    CHECK(FLD_TEST_DRF(CA7E, _SET_SURFACE_ADDRESS_LO_ISO, _ENABLE, _ENABLE, iso));
    CHECK(DRF_VAL(CA7E, _SET_SURFACE_ADDRESS_LO_ISO, _ADDRESS_LO, iso) == (0x400000 >> 4));
    CHECK(NEXT(SET_SURFACE_ADDRESS_HI_NOTIFIER) == 0);
    const NvU32 note = NEXT(SET_SURFACE_ADDRESS_LO_NOTIFIER);
    CHECK(FLD_TEST_DRF(CA7E, _SET_SURFACE_ADDRESS_LO_NOTIFIER, _ENABLE, _ENABLE, note));
    CHECK(DRF_VAL(CA7E, _SET_SURFACE_ADDRESS_LO_NOTIFIER, _ADDRESS_LO, note) == (0xa00000 >> 4));
    CHECK(FLD_TEST_DRF(CA7E, _SET_SURFACE_ADDRESS_LO_SEMAPHORE, _ENABLE, _DISABLE,
                       NEXT(SET_SURFACE_ADDRESS_LO_SEMAPHORE)));
    CHECK(!NEXT(SET_SEMAPHORE_RELEASE));
    CHECK(FLD_TEST_DRF(CA7E, _SET_PRESENT_CONTROL, _BEGIN_MODE, _NON_TEARING,
                       NEXT(SET_PRESENT_CONTROL)));
    CHECK(!NEXT(SET_INTERLOCK_FLAGS));
    CHECK(NEXT(SET_SIZE) == (1024 | (768u << 16)));
    CHECK(NEXT(SET_PLANAR_STORAGE(0)) == 4096 / 64);
    CHECK(FLD_TEST_DRF(CA7E, _SET_PARAMS, _FORMAT, _X8R8G8B8, NEXT(SET_PARAMS)));
    ABSENT(SOR_SET_CONTROL(SOR));
    ABSENT(HEAD_SET_RASTER_SIZE(0));
#undef NEXT
}

static NvBool queueReplacement(struct Replacement *r)
{
    if (r->queued || !sameRoute(r) || !hsSurfaceMatches() ||
        outgoingPayload() || !channelsReady()) return FALSE;

    r->image = *r->outgoing;
    r->image.rmRefCnt = r->image.structRefCnt = 1;
    r->image.planes[0].surfaceDesc.memOffset = 0x200400000ULL;
    registerSlot(NEXT_EVENT, &r->notification, r->words, 0xa00000);
    nvKmsResetNotifier(0, r->words);
    nvInitFlipEvoHwState(&dev, 0, 0, &r->request);
    NVFlipChannelEvoHwState *layer = &r->request.layer[0];
    CHECK(layer->pSurfaceEvo[NVKMS_LEFT] == r->outgoing);
    CHECK(layer->completionNotifier.surface.pSurfaceEvo == &event);
    CHECK(layer->syncObject.u.semaphores.releaseSurface.pSurfaceEvo == &release);
    layer->pSurfaceEvo[NVKMS_LEFT] = &r->image;
    CHECK(assignNotifier(layer, NEXT_EVENT));
    memset(&layer->syncObject, 0, sizeof(layer->syncObject));
    r->request.dirty.layer[0] = TRUE;
    nvUpdateSurfacesFlipRefCount(&dev, 0, &r->request, TRUE);
    CHECK(r->image.rmRefCnt == 2 && r->notification.rmRefCnt == 2);
    NVEvoUpdateState update = {0};
    const NvU32 *start = windows[0].pb.buffer;
    replayFlipEvoOneHead(&dev, 0, 0, NULL, &r->request, FALSE, &update);
    CHECK(update.subdev[0].channelMask == windows[0].channelMask);
    r->queued = TRUE;
    hal.Update(&dev, &update, TRUE);
    checkReplacementWords(start);

    nvInitFlipEvoHwState(&dev, 0, 0, &r->current);
    CHECK(r->current.layer[0].pSurfaceEvo[NVKMS_LEFT] == &r->image);
    CHECK(r->current.layer[0].completionNotifier.surface.pSurfaceEvo == &r->notification);
    CHECK(wouldBlank(&r->image) && wouldBlank(&r->notification));
    /* Software has already changed, before either simulated signal. */
    CHECK(!wouldBlank(r->outgoing) && !wouldBlank(&event) && !wouldBlank(&release));
    return TRUE;
}

/* This tests a proposed contract. It assumes the old release is
 * delivered on displacement. A fresh BEGUN follows the driver's
 * IsPreviousFlipDone convention. Neither input is sufficient alone. */
static NvBool displaced(const struct Replacement *r)
{
    struct nvKmsParsedNotifier parsed = {0};
    if (!r->queued || !sameRoute(r) || outgoingPayload() != r->token)
        return FALSE;
    const NVFlipChannelEvoHwState *layer = &dev.gpus[0].headState[0].layer[0];
    if (layer->pSurfaceEvo[NVKMS_LEFT] != &r->image ||
        layer->completionNotifier.surface.pSurfaceEvo != &r->notification)
        return FALSE;
    nvKmsParseNotifier(0, r->words, &parsed);
    return parsed.status == NVKMS_NOTIFIER_STATUS_BEGUN && parsed.timeStampValid &&
           channelsReady();
}

static void checkBothHeld(const struct Replacement *r)
{
    CHECK(r->outgoing->rmRefCnt == 2 && r->outgoing->structRefCnt == 2);
    CHECK(event.rmRefCnt == 2 && event.structRefCnt == 2);
    CHECK(release.rmRefCnt == 2 && release.structRefCnt == 2);
    CHECK(r->image.rmRefCnt == 2 && r->image.structRefCnt == 2);
    CHECK(r->notification.rmRefCnt == 2 && r->notification.structRefCnt == 2);
}

/* Final teardown of an inert fixture, never a live fallback. */
static void discardReplacement(struct Replacement *r)
{
    memset(&dev.gpus[0].headState[0].layer[0], 0, sizeof(r->current.layer[0]));
    nvUpdateSurfacesFlipRefCount(&dev, 0, &r->current, FALSE);
    CHECK(r->image.rmRefCnt == 1 && r->image.structRefCnt == 1);
    CHECK(r->notification.rmRefCnt == 1 && r->notification.structRefCnt == 1);
}

/* There are two ways to own the outgoing references. Normal publication
 * took flip references. A failed handoff kept only temporary holds. */
static void dropTemporaryHolds(void)
{
    CHECK(pending);
    NVSurfaceEvoPtr held = pending;
    pending = NULL;
    nvEvoDecrementSurfaceRefCnts(&dev, &event);
    nvEvoDecrementSurfaceRefCnts(&dev, &release);
    nvEvoDecrementSurfaceRefCnts(&dev, held);
    CHECK(release.rmRefCnt == 1 && release.structRefCnt == 1);
    CHECK(event.rmRefCnt == 1 && event.structRefCnt == 1);
    CHECK(held->rmRefCnt == 1 && held->structRefCnt == 1);
}

static NvBool retireOutgoing(struct Replacement *r, NVFlipEvoHwState *previous)
{
    if (r->retired || !displaced(r)) return FALSE;
    checkBothHeld(r);
    if (previous) {
        CHECK(!pending && previous->layer[0].pSurfaceEvo[NVKMS_LEFT] == r->outgoing);
        nvUpdateSurfacesFlipRefCount(&dev, 0, previous, FALSE);
    } else {
        CHECK(pending == r->outgoing);
        dropTemporaryHolds();
    }
    CHECK(r->image.rmRefCnt == 2 && r->notification.rmRefCnt == 2);
    CHECK(r->outgoing->rmRefCnt == 1 && r->outgoing->structRefCnt == 1);
    CHECK(release.rmRefCnt == 1 && event.rmRefCnt == 1);
    r->retired = TRUE;
    return TRUE;
}

static struct Replacement *prepareReplacement(NVSurfaceEvoPtr held)
{
    static struct Replacement r;
    memset(&r, 0, sizeof(r));
    r.token = sequence;
    r.outgoing = held;
    return &r;
}

static void replaceBinding(NVFlipEvoHwState *previous, NVSurfaceEvoPtr held)
{
    struct Replacement *r = prepareReplacement(held);
    CHECK(queueReplacement(r));
    CHECK(!retireOutgoing(r, previous));
    nvKmsSetNotifier(0, r->words, 0x101000080ULL);
    CHECK(!retireOutgoing(r, previous));
    checkBothHeld(r);
    nvKmsResetSemaphore(0, releaseWords, r->token);
    CHECK(retireOutgoing(r, previous));
    CHECK(!retireOutgoing(r, previous));
    discardReplacement(r);
}

/* Every scenario starts with a missed completion. Hold the original
 * notification slot separate from the new one, even after a late write. */
enum HsRecoveryResult hsReplayRecovery(enum HsRecoveryTrial test)
{
    CHECK(pending && kicks == 1 && windowKicks == 1);
    struct Replacement *r = prepareReplacement(pending);
    if (test == HS_EARLY_RELEASE) nvKmsResetSemaphore(0, releaseWords, r->token);
    if (test == HS_CORE_BUSY) busyClass = NVCA7D_CORE_CHANNEL_DMA;
    if (test == HS_WINDOW_BUSY) busyClass = NVCA7E_WINDOW_CHANNEL_DMA;
    if (test == HS_QUERY_FAILED) failedClass = NVCA7E_WINDOW_CHANNEL_DMA;
    if (test == HS_INVALID_ROUTE) r->invalidated = TRUE;
    if (!queueReplacement(r)) {
        CHECK(!r->queued && kicks == 1 && windowKicks == 1);
        hsCheckQuarantine();
        hsDiscardQuiescentBinding();
        return HS_NO_REPLACEMENT;
    }

    CHECK(!queueReplacement(r) && !retireOutgoing(r, NULL));
    CHECK(nvEvoIsCompNotifierCompleteC3(&disp, 0));
    eventWords[0] = DRF_DEF(_DISP, _NOTIFIER__0, _STATUS, _FINISHED);
    CHECK(windowFinished(eventWords) && !retireOutgoing(r, NULL));
    checkBothHeld(r);

    if (test == HS_CHANGED_ROUTE) connector.or.ownerHeadMask[SOR] = 0;
    if (test == HS_CHANGED_HANDLE) console = NULL;
    if (test == HS_LATE_BUSY) busyClass = NVCA7E_WINDOW_CHANNEL_DMA;
    if (test == HS_LATE_ERROR) failedClass = NVCA7D_CORE_CHANNEL_DMA;
    if (test == HS_RELEASE_FIRST) {
        nvKmsResetSemaphore(0, releaseWords, r->token);
        CHECK(!retireOutgoing(r, NULL));
        checkBothHeld(r);
    }
    if (test != HS_MISSING_PRESENT) {
        nvKmsSetNotifier(0, r->words, 0x101000080ULL);
        if (test == HS_TORN_TIMESTAMP) r->words[3] = 0;
        if (test == HS_WRONG_STATUS)
            r->words[0] = DRF_DEF(_DISP, _NOTIFIER__0, _STATUS, _FINISHED);
    }
    if (test != HS_RELEASE_FIRST) {
        CHECK(!retireOutgoing(r, NULL));
        checkBothHeld(r);
        if (test != HS_MISSING_RELEASE)
            nvKmsResetSemaphore(0, releaseWords, r->token - (test == HS_STALE_RELEASE));
    }
    const NvBool retired = retireOutgoing(r, NULL);
    CHECK(kicks == 1 && windowKicks == 2);
    if (retired) {
        CHECK(!pending && !retireOutgoing(r, NULL));
    } else {
        CHECK(pending == r->outgoing);
        checkBothHeld(r);
    }
    /* Only the inert fixture is now quiescent. This is deliberately
     * separate from the decision to retire the outgoing references. */
    discardReplacement(r);
    if (!retired) dropTemporaryHolds();
    return retired ? HS_DISPLACED : HS_STILL_HELD;
}
