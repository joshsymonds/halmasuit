/*
 * Userspace only. Include the pinned translation unit so we exercise its
 * static predicates and actual types. The linker discards hardware paths.
 * The fixture models the first request of 20261227T000823Z. No EDID,
 * bandwidth, SOR assignment, mode validation or link training is simulated.
 */
#include "src/nvkms-modeset.c"
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static NVDevEvoRec dev;
static NVDispEvoRec disp;
static NVConnectorEvoRec connector;
static NVDpyEvoRec dpy;
static NVProposedModeSetHwStateOneDisp proposed;
static char reasons[256];

void nvEvoLog(NVEvoLogType type, const char *format, ...)
{
    char message[256];
    va_list args;
    va_start(args, format);
    vsnprintf(message, sizeof(message), format, args);
    va_end(args);
    const char *reason = strstr(message, " reason=");
    if (!reason || strlen(reasons) + strlen(reason) >= sizeof(reasons)) {
        abort();
    }
    strcat(reasons, reason);
}

static void check(const char *label, const char *expected)
{
    reasons[0] = 0;
    NvBool incompatible =
        IsProposedModeSetStateOneApiHeadIncompatible(&disp, 0, &proposed);
    printf("%s mask=%u incompatible=%d\n", label, proposed.apiHead[0].hwHeadsMask,
           incompatible);
    if (incompatible != (expected[0] != 0)) {
        exit(1);
    }
#ifdef LAB
    fprintf(stderr, "%s%s\n", label, reasons);
    if (strcmp(expected, reasons) != 0) {
        exit(1);
    }
#endif
}

int main(void)
{
    NVDispApiHeadStateEvoRec *old = &disp.apiHeadState[0];
    NVProposedModeSetStateOneApiHead *next = &proposed.apiHead[0];
    /* Opaque, distinct identities. Only pointer equality / presence is tested. */
    const struct NvKmsPerOpenDev *external = (const void *)&disp;
    dev.pNvKmsOpenDev = (void *)&dev;
    dev.modesetOwnerOrSubOwnerChanged = TRUE;
    if (InheritPreviousModesetState(&dev, external)) {
        return 1;
    }
    dev.modesetOwnerOrSubOwnerChanged = FALSE;
    if (!InheritPreviousModesetState(&dev, external) ||
        InheritPreviousModesetState(&dev, dev.pNvKmsOpenDev)) {
        return 1;
    }
    dev.modesetOwnerOrSubOwnerChanged = TRUE;
    dev.numHeads = dev.numApiHeads = 4;
    disp.pDevEvo = &dev;
    nvListInit(&disp.dpyList);
    nvListAdd(&dpy.dpyListEntry, &disp.dpyList);
    dpy.id = connector.displayId = nvNvU32ToDpyId(0x2000);
    dpy.pConnectorEvo = &connector;
    connector.pDpLibConnector = (void *)&connector;
    old->activeDpys = disp.validDisplays = nvAddDpyIdToEmptyDpyIdList(dpy.id);
    old->hwHeadsMask = 1;
    next->changed = TRUE;
    next->dpyIdList = old->activeDpys;

    /* Assume equal layer capacities, all free, single-head generic path.
     * Raster edges are from the d45741a first-core trace. */
    dev.apiHead[0].numLayers = 1;
    for (unsigned i = 0; i < dev.numHeads; i++) {
        dev.head[i].numLayers = 1;
    }
    NvU32 head = GetFreeHeads(&dev, 0, &dpy, 15);
    if (head != 3) {
        return 1;
    }
    next->hwHeadsMask = NVBIT(head);
    next->timings = (NVHwModeTimingsEvo){
        .rasterSize = {2750, 1480}, .rasterSyncEnd = {31, 7},
        .rasterBlankStart = {2701, 1453}, .rasterBlankEnd = {141, 13},
        .pixelClock = 488400, .vSyncPol = TRUE, .protocol = NVKMS_PROTOCOL_SOR_DP_A,
    };
    /* The log establishes overlap, not which window. Model one shared bit. */
    disp.headState[0].multiTileConfig.phywinsMask[0] = 1;
    proposed.head[head].multiTileConfig.phywinsMask[0] = 1;
    check("observed_conflicts", " reason=dplib reason=hw_remap reason=phywin_reassigned");
    proposed.head[head].multiTileConfig.phywinsMask[0] = 0;
    check("dual_first_primary_120", " reason=dplib reason=hw_remap");

    /* ARMED cache in hardware coordinates, even granting a perfect match. */
    next->timings = (NVHwModeTimingsEvo){
        .rasterSize = {2720, 1481}, .rasterSyncEnd = {31, 4},
        .rasterBlankStart = {2671, 1477}, .rasterBlankEnd = {111, 37},
        .pixelClock = 241500, .vSyncPol = TRUE, .protocol = NVKMS_PROTOCOL_SOR_DP_A,
    };
    next->hwHeadsMask = NVBIT(GetFreeHeads(&dev, 0, &dpy, 15));
    check("matched_primary", " reason=dplib reason=hw_remap");
    /* Best case sensitivity test, only head zero available. */
    next->hwHeadsMask = NVBIT(GetFreeHeads(&dev, 0, &dpy, 1));
    proposed.head[0].multiTileConfig.phywinsMask[0] = 1;
    check("matched_same_head", " reason=dplib");
    disp.headState[0].multiTileConfig.phywinsMask[0] = 0;
    proposed.head[0].multiTileConfig.phywinsMask[0] = 0;
    connector.pDpLibConnector = NULL;
    check("non_dp_control", "");
    next->hwHeadsMask = 0;
    check("disabled_not_remapped", "");
    next->hwHeadsMask = 8;
    check("remap_only", " reason=hw_remap");

    /* Synthetic overlapping conflicts exercise formerly hidden branches. */
    old->hwHeadsMask = next->hwHeadsMask = 3;
    check("paired", " reason=old_2heads1or reason=new_2heads1or");
    old->hwHeadsMask = next->hwHeadsMask = 1;
    proposed.apiHead[1] = *next;
    static NVConnectorEvoRec partner;
    static NVDpyEvoRec other;
    other.id = partner.displayId = nvNvU32ToDpyId(0x800);
    other.pConnectorEvo = &partner;
    nvListAdd(&other.dpyListEntry, &disp.dpyList);
    disp.validDisplays = nvAddDpyIdToDpyIdList(other.id, disp.validDisplays);
    connector.ddcPartnerDpyIdsList = nvAddDpyIdToEmptyDpyIdList(other.id);
    proposed.apiHead[2].changed = TRUE;
    proposed.apiHead[2].dpyIdList = connector.ddcPartnerDpyIdsList;
    proposed.apiHead[2].hwHeadsMask = 4;
    disp.headState[0].multiTileConfig.tilesMask = 1;
    proposed.head[1].multiTileConfig.tilesMask = 1;
    disp.headState[0].multiTileConfig.phywinsMask[0] = 1;
    proposed.head[1].multiTileConfig.phywinsMask[0] = 1;
    check("resource_conflicts", " reason=hw_reassigned reason=dpy_reassigned"
          " reason=ddc_partner"
          " reason=tile_reassigned reason=phywin_reassigned");
    return 0;
}
