/*
 * Offline CA7D experiment, included only by nvidia-import.c. No RM calls,
 * mapping, writes to driver state or substitutes for NVKMS validation.
 * Restrict the experiment to API/hardware head 0, one static SST root,
 * tile 0, windows 0 and 1, progressive unscaled RGB8, enhanced 8b/10b.
 */
#include <class/clca7d.h>
#include <ctrl/ctrl0073/ctrl0073dp.h>
#include <ctrl/ctrl0073/ctrl0073specific.h>
#include <ctrl/ctrl0073/ctrl0073system.h>
#include <displayport.h>

struct BootSample {
    /* One serialized observation. Unknown is never an affirmative result.
     * The epoch covers ownership, core allocation, HPD and link changes. */
    NvU64 epoch;
    NvBool idle, armedComplete, activeOk, orOk, linkOk, sinkOk, wireOk;
    NvBool fixedRgbSst, topologyStable, modeValidated, resourcesValidated;
    /* A firmware group or a guessed assessment cannot certify these. */
    NvBool nativeGroupReady, windowStateReady;
    NV0073_CTRL_SYSTEM_GET_ACTIVE_PARAMS active;
    NV0073_CTRL_SPECIFIC_OR_GET_INFO_PARAMS output;
    NV0073_CTRL_DP_GET_LINK_CONFIG_PARAMS tx;
    const NvU32 *armed;
    size_t bytes;
    struct NvKmsKapiDisplayModeTimings wire;
    struct {
        NvU32 displayId;
        NvU8 bandwidth, laneCountSet, coding, power, mst, fec, training;
        NvU8 laneStatus[2], align, sinkStatus;
    } sink;
    /* Independently confirmed maximum, distinct from the applied rate. */
    NvU8 firmwareMaxLanes, firmwareMaxBW, policyMaxLanes, policyMaxBW;
};

struct BootRoute {
    NVHwModeTimingsEvo timings;
    NVHwHeadMultiTileConfigRec resources;
    struct NvKmsKapiHeadModeSetConfig kapi;
    NvU32 hwHeadsMask, sor;
    NV0073_CTRL_DP_GET_LINK_CONFIG_PARAMS transport;
};

static NvBool sameRaster(const struct NvKmsKapiDisplayModeTimings *a,
                         const struct NvKmsKapiDisplayModeTimings *b)
{
    return a->refreshRate == b->refreshRate && a->pixelClockHz == b->pixelClockHz &&
           a->hVisible == b->hVisible && a->vVisible == b->vVisible &&
           a->hSyncStart == b->hSyncStart && a->vSyncStart == b->vSyncStart &&
           a->hSyncEnd == b->hSyncEnd && a->vSyncEnd == b->vSyncEnd &&
           a->hTotal == b->hTotal && a->vTotal == b->vTotal &&
           a->flags.hSyncPos == b->flags.hSyncPos &&
           a->flags.hSyncNeg == b->flags.hSyncNeg &&
           a->flags.vSyncPos == b->flags.vSyncPos &&
           a->flags.vSyncNeg == b->flags.vSyncNeg &&
           !a->flags.interlaced && !b->flags.interlaced &&
           !a->flags.doubleScan && !b->flags.doubleScan &&
           !a->hSkew && !b->hSkew;
}

/* Compare raw words against the independent timing, including the EVO
 * minus-one convention. Check ordering before doing unsigned subtraction. */
static NvBool matchAxis(NvU32 visible, NvU32 start, NvU32 end, NvU32 total,
                        NvU32 size, NvU32 syncEnd, NvU32 blankEnd, NvU32 blankStart)
{
    return visible && visible < start && start < end && end < total &&
           total == size && total <= 0x8000 &&
           end - start - 1 == syncEnd && total - start - 1 == blankEnd &&
           blankEnd + visible == blankStart;
}

#define ARMED(method) nvDmaLoadPioMethod(s->armed, NVCA7D_##method)

static NvBool readTiming(const struct BootSample *s, NVHwModeTimingsEvo *t)
{
    const struct NvKmsKapiDisplayModeTimings *m = &s->wire;
    const NvU32 output = ARMED(HEAD_SET_CONTROL_OUTPUT_RESOURCE(0));
    const NvU32 clock = ARMED(HEAD_SET_PIXEL_CLOCK_FREQUENCY(0));
    const NvU32 size = ARMED(HEAD_SET_RASTER_SIZE(0));
    const NvU32 sync = ARMED(HEAD_SET_RASTER_SYNC_END(0));
    const NvU32 start = ARMED(HEAD_SET_RASTER_BLANK_START(0));
    const NvU32 end = ARMED(HEAD_SET_RASTER_BLANK_END(0));

    if (!clock || clock % 1000 || clock != m->pixelClockHz ||
        ARMED(HEAD_SET_PIXEL_CLOCK_FREQUENCY_HI(0)) ||
        DRF_VAL(CA7D, _HEAD_SET_PIXEL_CLOCK_FREQUENCY, _ADJ1000DIV1001, clock) ||
        ARMED(HEAD_SET_RASTER_SIZE_FRACTION(0)) || ARMED(HEAD_SET_CONTROL(0)) ||
        DRF_VAL(CA7D, _HEAD_SET_DSC_CONTROL, _ENABLE, ARMED(HEAD_SET_DSC_CONTROL(0))) ||
        DRF_VAL(CA7D, _HEAD_SET_PROCAMP, _COLOR_SPACE, ARMED(HEAD_SET_PROCAMP(0))) ||
        DRF_VAL(CA7D, _HEAD_SET_CONTROL_OUTPUT_RESOURCE, _COLOR_SPACE_OVERRIDE, output) ||
        DRF_VAL(CA7D, _HEAD_SET_CONTROL_OUTPUT_RESOURCE, _PIXEL_DEPTH, output) !=
            NVCA7D_HEAD_SET_CONTROL_OUTPUT_RESOURCE_PIXEL_DEPTH_BPP_24_444 ||
        m->flags.hSyncPos == m->flags.hSyncNeg || m->flags.vSyncPos == m->flags.vSyncNeg ||
        DRF_VAL(CA7D, _HEAD_SET_CONTROL_OUTPUT_RESOURCE, _HSYNC_POLARITY, output) != m->flags.hSyncNeg ||
        DRF_VAL(CA7D, _HEAD_SET_CONTROL_OUTPUT_RESOURCE, _VSYNC_POLARITY, output) != m->flags.vSyncNeg ||
        ((sync | start | end) & 0x80008000U)) {
        return FALSE;
    }

    t->rasterSize = (struct NvKmsPoint){size & 0xffff, size >> 16};
    t->rasterSyncEnd = (struct NvKmsPoint){sync & 0xffff, sync >> 16};
    t->rasterBlankEnd = (struct NvKmsPoint){end & 0xffff, end >> 16};
    t->rasterBlankStart = (struct NvKmsPoint){start & 0xffff, start >> 16};
    if (!matchAxis(m->hVisible, m->hSyncStart, m->hSyncEnd, m->hTotal,
                   t->rasterSize.x, t->rasterSyncEnd.x, t->rasterBlankEnd.x, t->rasterBlankStart.x) ||
        !matchAxis(m->vVisible, m->vSyncStart, m->vSyncEnd, m->vTotal,
                   t->rasterSize.y, t->rasterSyncEnd.y, t->rasterBlankEnd.y, t->rasterBlankStart.y)) {
        return FALSE;
    }

    /* DRM passes whole-Hz refresh multiplied by 1000 to KAPI. It is
     * redundant metadata, never a replacement for exact clock and edges. */
    const NvU32 pixels = m->hTotal * m->vTotal;
    if (m->refreshRate != ((clock + (NvU64)pixels / 2) / pixels) * 1000) {
        return FALSE;
    }
    const NvU32 viewport = m->hVisible | (m->vVisible << 16);
    if (ARMED(HEAD_SET_VIEWPORT_POINT_IN(0)) || ARMED(HEAD_SET_VIEWPORT_POINT_OUT_ADJUST(0)) ||
        ARMED(HEAD_SET_VIEWPORT_SIZE_IN(0)) != viewport ||
        ARMED(HEAD_SET_VIEWPORT_SIZE_OUT(0)) != viewport ||
        ARMED(TILE_SET_TILE_SIZE(0)) != m->hVisible << 16) {
        return FALSE;
    }
    t->pixelClock = clock / 1000;
    t->hSyncPol = m->flags.hSyncNeg;
    t->vSyncPol = m->flags.vSyncNeg;
    t->viewPort.in.width = t->viewPort.out.width = m->hVisible;
    t->viewPort.in.height = t->viewPort.out.height = m->vVisible;
    return TRUE;
}

static NvBool matchHead(const NVDispEvoRec *disp, const struct BootSample *s)
{
    const NVDevEvoRec *dev = disp->pDevEvo;
    const NVDispHeadStateEvoRec *head = &disp->headState[0];
    const NVConnectorEvoRec *c = head->pConnectorEvo;
    const NvU32 id = s->active.displayId;
    const NvU32 sor = s->output.index;
    if (!c || !nvConnectorUsesDPLib(c) || c->pDispEvo != disp ||
        dev->numSubDevices != 1 || dev->nDispEvo != 1 || disp->displayOwner ||
        dev->pDispEvo[0] != disp || !dev->pSubDevices[0] ||
        dev->pSubDevices[0]->pCoreDma != s->armed ||
        !dev->numHeads || !dev->numApiHeads || nvGetActiveHeadMask(disp) != 1 ||
        s->active.subDeviceInstance || s->active.head || s->active.flags ||
        nvPopCount32(id) != 1 || id != head->activeRmId || id != nvDpyIdToNvU32(c->displayId) ||
        id != nvDpyIdListToNvU32(disp->vbiosDpyConfig[0]) ||
        id != nvDpyIdListToNvU32(disp->apiHeadState[0].activeDpys) ||
        disp->apiHeadState[0].hwHeadsMask != 1 || ARMED(HEAD_SET_DISPLAY_ID(0, 0)) != id ||
        s->output.subDeviceInstance || s->output.displayId != id || s->output.bIsDispDynamic ||
        !s->output.bIsLitByVbios || s->output.rootPortId != id ||
        s->output.type != NV0073_CTRL_SPECIFIC_OR_TYPE_SOR ||
        s->output.ditherType != NV0073_CTRL_SPECIFIC_OR_DITHER_TYPE_OFF ||
        sor >= ARRAY_LEN(c->or.ownerHeadMask) || c->or.primary != sor || c->or.secondaryMask ||
        c->or.ownerHeadMask[sor] != 1 || c->or.type != s->output.type ||
        c->or.protocol != s->output.protocol ||
        (c->or.protocol != NV0073_CTRL_SPECIFIC_OR_PROTOCOL_SOR_DP_A &&
         c->or.protocol != NV0073_CTRL_SPECIFIC_OR_PROTOCOL_SOR_DP_B) ||
        ARMED(SOR_SET_CONTROL(sor)) != (1U | DRF_NUM(CA7D, _SOR_SET_CONTROL, _PROTOCOL, c->or.protocol))) {
        return FALSE;
    }
    for (NvU32 i = 0; i < ARRAY_LEN(c->or.ownerHeadMask); ++i) {
        if (i != sor && c->or.ownerHeadMask[i]) {
            return FALSE;
        }
    }
    for (NvU32 i = 1; i < ARRAY_LEN(disp->apiHeadState); ++i) {
        if (nvApiHeadIsActive(disp, i) || disp->apiHeadState[i].hwHeadsMask ||
            disp->headState[i].activeRmId || !nvDpyIdListIsEmpty(disp->vbiosDpyConfig[i])) {
            return FALSE;
        }
    }
    if (dev->head[0].numLayers != 2 || dev->apiHead[0].numLayers != 2 || dev->numWindows < 2 ||
        ARMED(HEAD_SET_TILE_MASK(0)) != 1 || head->multiTileConfig.tilesMask != 1) {
        return FALSE;
    }
    for (NvU32 win = 0; win < 2; ++win) {
        const NVEvoChannel *layer = dev->head[0].layer[win];
        if (!layer || layer != dev->window[win] || layer->channelMask != NVBIT64(1 + win) ||
            dev->headForWindow[win] != 0 ||
            DRF_VAL(CA7D, _WINDOW_SET_CONTROL, _OWNER, ARMED(WINDOW_SET_CONTROL(win))) != 0 ||
            ARMED(WINDOW_SET_PHYSICAL(win)) != NVBIT(win) ||
            head->multiTileConfig.phywinsMask[win] != NVBIT(win)) {
            return FALSE;
        }
    }
    return TRUE;
}
#undef ARMED

static NvBool matchLink(const struct BootSample *s)
{
    const NV0073_CTRL_DP_GET_LINK_CONFIG_PARAMS *tx = &s->tx;
    if (tx->subDeviceInstance || tx->displayId != s->active.displayId ||
        tx->displayId != s->sink.displayId || tx->dp2LinkBW || tx->bFECEnabled ||
        !IS_STANDARD_LINKBW(tx->linkBW) || tx->linkBW != s->sink.bandwidth ||
        (tx->laneCount != 1 && tx->laneCount != 2 && tx->laneCount != 4) ||
        (tx->laneCount | 0x80) != s->sink.laneCountSet ||
        s->sink.coding != 1 || s->sink.power != NVT_DPCD_POWER_STATE_NORMAL ||
        s->sink.mst || s->sink.fec || s->sink.training ||
        s->sink.align != NVT_DPCD_INTERLANE_ALIGN_DONE || s->sink.sinkStatus != 1 ||
        s->firmwareMaxLanes != s->policyMaxLanes || s->firmwareMaxBW != s->policyMaxBW ||
        tx->laneCount != s->policyMaxLanes || tx->linkBW != s->policyMaxBW) {
        return FALSE;
    }
    /* Require clock recovery, equalization and symbol lock on every lane. */
    for (NvU32 i = 0; i < tx->laneCount; ++i) {
        if (((s->sink.laneStatus[i / 2] >> (4 * (i % 2))) & 0xf) != 7) {
            return FALSE;
        }
    }
    /* Necessary payload bound only. Normal bandwidth validation still required. */
    return (NvU64)s->wire.pixelClockHz * 24 <
           LINK_RATE_270MHZ_TO_10MHZ((NvU64)tx->linkBW) * 8000000 * tx->laneCount;
}

/* Build a detached candidate only. Failure leaves the caller's state intact. */
static NvBool stageBootRoute(const NVDispEvoRec *disp, const struct NvKmsPerOpenDev *client,
                             const struct BootSample *s,
                             NvU64 currentEpoch, const struct NvKmsKapiHeadModeSetConfig *target,
                             struct BootRoute *out)
{
    struct BootRoute route = {0};
    const NVDevEvoRec *dev = disp->pDevEvo;
    if (!client || !dev || !dev->core || dev->modesetOwner != client ||
        dev->coreInitMethodsPending || !InheritPreviousModesetState(dev, client) ||
        !s->nativeGroupReady || !s->windowStateReady ||
        !currentEpoch || s->epoch != currentEpoch || !s->idle || !s->armedComplete ||
        !s->activeOk || !s->orOk || !s->linkOk || !s->sinkOk || !s->wireOk ||
        !s->fixedRgbSst || !s->topologyStable || !s->modeValidated || !s->resourcesValidated ||
        dev->coreChannelDma.coreChannelClass != NVCA7D_CORE_CHANNEL_DMA ||
        s->bytes > dev->coreChannelDma.dmaArmedSize ||
        !s->armed || s->bytes < NVCA7D_TILE_SET_TILE_SIZE(0) + sizeof(NvU32) ||
        !target->bActive || target->numDisplays != 1 || target->displays[0] != s->active.displayId ||
        target->vrrEnabled || target->hdrInfoFrame.enabled || target->olut.enabled ||
        target->olutFpNormScale != NVKMS_OLUT_FP_NORM_SCALE_DEFAULT ||
        target->dithering.state || target->dithering.mode ||
        target->colorimetry != NVKMS_OUTPUT_COLORIMETRY_DEFAULT ||
        target->hdmiVsifMetadata.payloadSize || target->postcompColorPassthrough ||
        !sameRaster(&s->wire, &target->mode.timings) || !matchHead(disp, s) ||
        !readTiming(s, &route.timings) || !matchLink(s)) {
        return FALSE;
    }

    route.timings.protocol = s->output.protocol == NV0073_CTRL_SPECIFIC_OR_PROTOCOL_SOR_DP_A ?
        NVKMS_PROTOCOL_SOR_DP_A : NVKMS_PROTOCOL_SOR_DP_B;
    route.kapi.bActive = TRUE;
    route.kapi.numDisplays = 1;
    route.kapi.olutFpNormScale = NVKMS_OLUT_FP_NORM_SCALE_DEFAULT;
    route.kapi.displays[0] = s->active.displayId;
    route.kapi.mode.timings = s->wire;
    route.hwHeadsMask = disp->apiHeadState[0].hwHeadsMask;
    route.sor = s->output.index;
    const NVHwHeadMultiTileConfigRec *mapping = &disp->headState[0].multiTileConfig;
    route.resources.tilesMask = mapping->tilesMask;
    route.resources.phywinsMask[0] = mapping->phywinsMask[0];
    route.resources.phywinsMask[1] = mapping->phywinsMask[1];
    route.transport = s->tx;
    *out = route;
    return TRUE;
}
