// Offline NVIDIA 615.78.08 SST replay. See design/nvidia-transport.md.
// Expand //@file@first@last ranges from the disposable tree before compiling.
// Each range includes both matching lines. Full methods and selected blocks
// run on fixture objects. There is no display driver or kernel entry point.
#include "nvidia-ownership.h"
#include <cstdio>
#include <cstdlib>
#include <initializer_list>
#include "dp_evoadapter.h"
#include "nvlimits.h"
#include "displayport/dpcd.h"
#ifdef LAB
#include "hs_link_evidence.h"
#endif
#include "../common/displayport/src/dp_linkconfig.cpp"
#include "../common/displayport/src/dp_list.cpp"

NvU32 bSupportInternalUhbrOnFpga;
void dpFree(void *) { std::abort(); } // All list members live on the stack.

#define CHECK(test) do { if (!(test)) { \
    std::fprintf(stderr, "%s:%d: %s\n", __FILE__, __LINE__, #test); \
    std::exit(1); \
} } while (false)

#undef DP_PRINTF
#define DP_PRINTF(...) ((void)0)
#undef DP_ASSERT
#define DP_ASSERT(test) CHECK(test)
#define nvAssert(test) CHECK(test)
#define nvEvoLog(...) ((void)0)

namespace DisplayPort {
struct GroupImpl;
using Group = GroupImpl;
struct DeviceImpl {
    Group *activeGroup = nullptr;
    bool skip = false;
    bool skipRedundantLt() { return skip; }
    bool forceMaxLinkConfig() { return false; }
};
using Device = DeviceImpl;

struct GroupImpl : ListElement {
    bool headAttached = false, headInFirmware = false, bIsHeadShutdownNeeded = false;
    unsigned headIndex = 0, streamIndex = 0;
    ModesetInfo lastModesetInfo;
    DSC_MODE dscModeActive = DSC_MODE_NONE, dscModeRequest = DSC_MODE_NONE;
    DP_SINGLE_HEAD_MULTI_STREAM_MODE singleHeadMultiStreamMode = DP_SINGLE_HEAD_MULTI_STREAM_MODE_NONE;
    Device *member = nullptr;
    Device *enumDevices(Device *prev) { return prev ? nullptr : member; }
    bool isHeadAttached() { return headAttached; }
    void setHeadAttached(bool);
    void insert(Device *dev) { CHECK(!member && !headInFirmware); member = dev; }
    void remove(Device *dev) {
        CHECK(!isHeadAttached() && !headInFirmware && dev == member && !dev->activeGroup);
        member = nullptr;
    }
};
//@dp_groupimpl.cpp@^void GroupImpl::setHeadAttached@^}
//@dp_connector.h@^    struct DpModesetParams@^    };
//@dp_connector.h@^    struct DpPreModesetParams@^    };

// Supply the actual default UEFI provider unless a case supplies a maximum.
struct Provider : EvoInterface {
    NvU8 maxRate = 0;
    bool getMaxLinkConfigFromUefi(NvU8 &rate, NvU8 &lanes) override {
        if (!maxRate) return EvoInterface::getMaxLinkConfigFromUefi(rate, lanes);
        rate = maxRate;
        lanes = 4;
        return true;
    }
    NvU32 rmControl0073(NvU32, void *, NvU32) override { std::abort(); }
    NvU32 rmControl5070(NvU32, void *, NvU32) override { std::abort(); }
    NvU32 getSubdeviceIndex() override { return 0; }
    NvU32 getDisplayId() override { return 8192; }
    NvU32 getSorIndex() override { std::abort(); }
    NvU32 getLinkIndex() override { std::abort(); }
};

struct Port {
    Provider mock;
    Provider *provider = &mock;
    enum Power { PowerStateD0, PowerStateD3 } power = PowerStateD0;
    unsigned lanes = 4, d3 = 0, currentReads = 0;
    bool locked = true, fec = false;
    bool getMaxLinkConfigFromUefi(NvU8 &linkRate, NvU8 &laneCount) {
//@dp_evoadapter.cpp@^    if .provider->getMaxLinkConfigFromUefi@^}
    bool isInternalPanelDynamicMuxCapable() { return false; }
    bool isEDP() { return false; }
    bool skipPowerdownEdpPanelWhenHeadDetach() { return false; }
    bool getEdpPowerData(bool *, void *) { std::abort(); }
    void disableAlternateScramblerReset() { std::abort(); }
    bool getSupportsMultistream() { return false; }
    bool getEnhancedFraming() { return true; }
    void setDirtyLinkStatus(bool) {}
    void refreshLinkStatus() {}
    bool isInternalDpTunnelingSupported() { return false; }
    bool isDpInTunnelingSupported() { return false; }
    bool isDpTunnelingHwBugWarEnabled() { return false; }
    bool isDpcdOffline() { return false; }
    bool getInterlaneAlignDone() { return true; }
    bool getLaneStatusSymbolLock(unsigned) { return locked; }
    bool getLaneStatusClockRecoveryDone(unsigned) { return true; }
    bool getLaneStatusChannelEqualizationDone(unsigned) { return true; }
    bool isLinkStatusValid(unsigned n) { return n == lanes && locked; }
    Power getPowerState() { return power; }
    void setPowerState(Power p) { CHECK(p == PowerStateD3); ++d3; power = p; }
};

struct ConnectorImpl : Port {
    Port *main = this, *hal = this;
    Device sink;
    List activeGroups, inactiveGroups;
    Group firmware, native;
    Group *firmwareGroup = &firmware, *perHeadAttachedGroup[NV_MAX_HEADS] = {};
    NvU32 inTransitionHeadMask = 0;
    bool connectorActive = true, bIsDiscoveryDetectActive = false, isDiscoveryDetectComplete = true;
    bool previousPlugged = true, bClientForcedConnected = false;
    bool linkGuessed = false, bIsUefiSystem = false, isLinkQuiesced = false;
    bool bFECEnable = false, bSkipLt = false, bPConConnected = false;
    bool bKeepOptLinkAlive = false, bForceMaxLinkConfig = false;
    bool isHDCPAuthTriggered = false, linkAwaitingTransition = false;
    bool policyModesetOrderMitigation = false, modesetOrderMitigation = false;
    bool bForceHeadShutdownFromRegkey = false, bForceHeadShutdownPerMonitor = false;
    bool bForceHeadShutdownOnModeTransition = false;
    LinkPolicy linkPolicy;
    LinkConfiguration activeLinkConfig, preferredLinkConfig, highestAssessedLC;
    LinkConfiguration maximum{nullptr, 4, dp2LinkRate_5_40Gbps, true, false};
    LinkConfiguration selected = maximum;
    NvU64 currentRate = dp2LinkRate_5_40Gbps;
    unsigned detaches = 0, attaches = 0, assessments = 0, flushes = 0;
    unsigned zero = 0, skips = 0, training = 0;
    bool rejectSkip = false, flushOk = true;
    bool inherited = false, dp2 = false;
    bool attachOk = false, bFromResumeToNAB = false;
    unsigned completions = 0;
    // Single SST head. Keep a separate queue slot from the active list.
    struct Transition {
        Group *value = nullptr;
        void insertFront(Group *g) { CHECK(!value); value = g; }
        bool isEmpty() { return !value; }
        Group *pop() { CHECK(value); Group *g = value; value = nullptr; return g; }
    } intransitionGroups;
    unsigned diagnostics = 0;
    unsigned hsPolicyCount = 0;

    Device *enumDevices(Device *prev) { return prev ? nullptr : &sink; }
    enum { DP_TRANSPORT_MODE_SINGLE_STREAM, DP_TRANSPORT_MODE_MULTI_STREAM } linkState{};
    bool bSkipResetLinkStateDuringPlug = false;
    bool linkUseMultistream() { return linkState == DP_TRANSPORT_MODE_MULTI_STREAM; }
    bool getDownspreadDisabled() { return false; }
    void getCurrentLinkConfig(unsigned &count, NvU64 &rate) {
        ++currentReads;
        count = lanes;
        rate = currentRate;
    }
    void getCurrentLinkConfigWithFEC(unsigned &count, NvU64 &rate, bool &enabled) {
        getCurrentLinkConfig(count, rate);
        enabled = fec;
    }
    void allocateMaxDpTunnelBw() {}
    void cancelHdcpCallbacks() {}
    bool needToEnableFEC(const DpPreModesetParams &) { return false; }
    LinkConfiguration getMaxLinkConfig() { return maximum; }
    bool getValidLowestLinkConfig(LinkConfiguration &, LinkConfiguration &out,
                                  ModesetInfo, void * = nullptr) {
        out = selected;
        return true;
    }
    bool willLinkSupportModeSST(LinkConfiguration, ModesetInfo, void * = nullptr) {
        std::abort();
    }
    bool trainLinkOptimizedSingleHeadMultipleSST(Group *) { std::abort(); }
    bool bKeepLinkAliveSST = false, bKeepLinkAliveMST = false, bKeepLinkAliveForPCON = false;
    bool bDelayAfterD3 = false;
    unsigned pendingRemoteHdcpDetections = 0;
    struct Timer { void sleep(unsigned) { std::abort(); } } clock, *timer = &clock;
    bool isNoActiveStreamAndPowerdown();

    // Record calls at the DPLib boundary, including RM skip intent. A failed
    // skip must go through flush before the mock accepts an ordinary train.
    bool enableFlush() { ++flushes; return flushOk; }
    void disableFlush() {}
    bool train(LinkConfiguration config, bool force) {
        CHECK(!force);
        if (!config.lanes) ++zero;
        else if (bSkipLt) {
            ++skips;
            if (rejectSkip) return false;
        } else {
            CHECK(flushes && flushOk && !bSkipLt);
            ++training;
        }
        activeLinkConfig = config;
        return true;
    }
    void powerdownLink(bool bPowerdownPanel = false) {
        bool bPanelPwrSts = true;
//@dp_connectorimpl.cpp@^    LinkConfiguration powerOff = getMaxLinkConfig@^    powerOff.setChannelCoding
//@dp_connectorimpl.cpp@^    if .!this->bFECEnable &&@^}

    // Active static SST root, no DDC partner. Plug/discovery have succeeded.
    void boot(bool uefi) {
        bIsUefiSystem = uefi;
        inactiveGroups.insertBack(&native);
        Group *result = nullptr;
        const unsigned firmwareHead = 0;
        const bool bFirmwareLinkUseMultistream = false;
//@dp_connectorimpl.cpp@^    activeLinkConfig.lanes = 0;@lanes = 0;
//@dp_connectorimpl.cpp@^        .*firmwareGroup.*setHeadAttached.true@^        bSkipResetLinkStateDuringPlug = true;
        CHECK(result == &firmware && !linkUseMultistream());
        LinkConfiguration _maxLinkConfig = getMaxLinkConfig();
//@dp_connectorimpl.cpp@^    if .isLinkQuiesced [|][|]$@^    }
        std::abort();
    }

    // Record reassessment and stop before training on an unknown result.
    void assessLink() { ++assessments; }
    bool notifyAttachBegin(Group *target, const DpModesetParams &modesetParams) {
        ++attaches;
        const bool bEnableDsc = modesetParams.modesetInfo.bEnableDsc;
        CHECK(target == &native && target->member == &sink && !bEnableDsc);
        // In this section DPLib diagnoses a guessed link before reassessing.
#undef DP_ASSERT
#define DP_ASSERT(test) do { if (!(test)) ++diagnostics; } while (false)
        if (dp2) {
//@dp_connectorimpl2x.cpp@^    if .firmwareGroup && .*headInFirmware@^    activeGroups.insertBack.targetImpl
        } else {
//@dp_connectorimpl.cpp@^    if .firmwareGroup && .*headInFirmware@^    activeGroups.insertBack.targetImpl
        }
#undef DP_ASSERT
#define DP_ASSERT(test) CHECK(test)
        inherited = target->isHeadAttached();
        if (assessments) return false;
        // Exercise the RGB, non-DSC training decision and transition queue only.
        target->lastModesetInfo = modesetParams.modesetInfo;
        bool bLinkTrainingStatus = false;
        if (dp2) {
//@dp_connectorimpl2x.cpp@^    bLinkTrainingStatus = trainLinkOptimized@;
        } else {
            LinkConfiguration maxLinkConfig = getMaxLinkConfig();
//@dp_connectorimpl.cpp@^    bLinkTrainingStatus = trainLinkOptimized@;
        }
        // Each driver puts the target on the transition queue. The
        // stream programming between these blocks is outside the replay.
        GroupImpl *targetImpl = target;
        if (dp2) {
//@dp_connectorimpl2x.cpp@^    intransitionGroups.insertFront.targetImpl@;
        } else {
//@dp_connectorimpl.cpp@^    intransitionGroups.insertFront.targetImpl@;
        }
        attachOk = bLinkTrainingStatus;
        return bLinkTrainingStatus;
    }
    void notifyAttachEnd(bool modesetCancelled);
    Group *pending = nullptr;
    void notifyDetachBegin(Group *target) {
//@dp_connectorimpl.cpp@^    if .!target.$@^        target = firmwareGroup;
        CHECK((target == firmwareGroup || target == &native) && target->isHeadAttached());
        pending = target;
    }
    void afterDeleteStream(Group *group) { CHECK(group == pending); ++detaches; }
//@dp_connectorimpl.h@virtual void notifyDetachEnd@;
    void dpPreModeset(const DpPreModesetParams &);
    void dpPostModeset();
    bool isHeadShutDownNeeded(Group *, unsigned, ModesetInfo);
    bool isLinkLost();
    bool isLinkActive();
    bool isLinkInD3();
    bool avoidHeadShutdownForLinkConfig(const LinkConfiguration &);
    bool isLinkTrainingNeededForModeset(ModesetInfo);
    bool trainLinkOptimized(LinkConfiguration);
};

// 8b/10b uses the base completion path even on ConnectorImpl2x.
// Stop at the attachment bookkeeping, before DFP cache and stream callbacks.
#undef NV_DPTRACE_INFO
#define NV_DPTRACE_INFO(...) ((void)0)
//@dp_connectorimpl.cpp@^void ConnectorImpl::notifyAttachEnd[(]bool modesetCancelled@^    currentModesetDeviceGroup->setHeadAttached.true
    ++completions;
}

void ConnectorImpl::notifyDetachEnd(bool bKeepOdAlive, bool bKeepLinkOn) {
    Group *currentModesetDeviceGroup = pending;
//@dp_connectorimpl.cpp@^    afterDeleteStream.currentModesetDeviceGroup@^    currentModesetDeviceGroup->headInFirmware = false;
//@dp_connectorimpl.cpp@^    activeGroups.remove.currentModesetDeviceGroup@^    }
}
//@dp_connectorimpl.cpp@^bool ConnectorImpl::isNoActiveStreamAndPowerdown@^}
//@dp_connectorimpl.cpp@^// Head shutdown will be needed@^}
//@dp_connectorimpl.cpp@^void ConnectorImpl::dpPreModeset@^}
//@dp_connectorimpl.cpp@^void ConnectorImpl::dpPostModeset@^}
//@dp_connectorimpl.cpp@^bool ConnectorImpl::isLinkLost@^}
//@dp_connectorimpl.cpp@^bool ConnectorImpl::isLinkActive@^}
//@dp_connectorimpl.cpp@^bool ConnectorImpl::isLinkInD3@^}
//@dp_connectorimpl.cpp@^bool ConnectorImpl::avoidHeadShutdownForLinkConfig@^}
//@dp_connectorimpl.cpp@^bool ConnectorImpl::isLinkTrainingNeededForModeset@^}
//@dp_connectorimpl.cpp@^bool ConnectorImpl::trainLinkOptimized[(]@^}
using Connector = ConnectorImpl;
} // namespace DisplayPort

// One synthetic NVKMS display, SOR and sink. The two masks are independent
// inputs. Drive the actual NVKMS edge detection and per-head operations.
namespace {
struct NVDevEvoRec { unsigned numHeads = 1; };
struct DeviceRef { Device *device; };
struct NVDpyEvoRec { struct { DeviceRef *pDpLibDevice; } dp; };
struct NVDispEvoRec { NVDevEvoRec *pDevEvo; NVDpyEvoRec *dpy; };
struct NVConnectorEvoRec { NVDispEvoRec *pDispEvo; unsigned mask; };
struct NVDPLibModesetStateRec { bool dpyIdList; DpModesetParams modesetParams; };
struct NVEvoModesetUpdateState { NVDPLibModesetStateRec *pDpLibModesetState[1]; };
struct Bridge {
    Connector *connector;
    NVConnectorEvoRec *pConnectorEvo;
    bool headInFirmware;
    unsigned headMask;
    Group *pGroup[1];
    bool dpyIdList[1];
};
using NVDPLibConnectorPtr = Bridge *;
#define nvConnectorGetAttachedHeadMaskEvo(c) ((c)->mask)
#define FOR_ALL_EVO_DPYS(d, mask, disp) for ((d) = (mask) ? (disp)->dpy : nullptr; (d); (d) = nullptr)
#define nvEmptyDpyIdList() false
//@nvdp-connector.cpp@^void DPAttachBeginOneHead@^}
//@nvdp-connector.cpp@^static void DPAttachEndOneHead@^}
//@nvdp-connector.cpp@^static void DPDetachBeginOneHead@^}
//@nvdp-connector.cpp@^static void DPDetachEndOneHead@^}
//@nvdp-connector.cpp@^void nvDPPreSetMode@^}
//@nvdp-connector.cpp@^void nvDPPostSetMode@^    }
    // Omit the display information refresh after the edge processing.
}

struct Fixture : Connector {
    NVDevEvoRec gpu;
    DeviceRef ref{&sink};
    NVDpyEvoRec dpy{{&ref}};
    NVDispEvoRec display{&gpu, &dpy};
    NVConnectorEvoRec sor{&display, 1};
    Bridge bridge{this, &sor, true, 1, {&native}, {false}};
    NVDPLibModesetStateRec request{true, DpModesetParams(0,
        ModesetInfo(0, 0, 241500000, 2720, 1481, 2560, 1440, 24, 2560, 0,
                    false, DSC_MODE_NONE, false, dpColorFormat_RGB), dpColorFormat_RGB)};
    NVEvoModesetUpdateState update{{&request}};

    void configure(const HsProposal &plan) {
        CHECK(plan.root == mock.getDisplayId() && plan.sor == 1 && plan.headMask == sor.mask);
        CHECK(plan.tiles == 3 && plan.physical == 3 && plan.fetch == 1046);
        CHECK(plan.pixelKHz == 241500 && plan.hTotal == 2720 && plan.vTotal == 1481);
        CHECK(plan.blankStart == 2671 && plan.blankEnd == 111 && plan.visibleHeight == 1440);
        request.modesetParams.modesetInfo = ModesetInfo(
            0, 0, plan.pixelKHz * 1000ULL, plan.hTotal, plan.vTotal,
            plan.blankStart - plan.blankEnd, plan.visibleHeight, 30,
            plan.blankStart, plan.blankEnd, false, DSC_MODE_NONE, false, dpColorFormat_RGB);
        request.modesetParams.modesetInfo.bitsPerComponent = 10;
    }
    ModesetInfo mode() { return request.modesetParams.modesetInfo; }
    void matched(NvU64 rate) {
        currentRate = rate;
        selected.setLaneRate(rate, 4);
        mock.maxRate = linkBW_5_40Gbps;
        boot(true);
        CHECK(!linkGuessed && currentReads == 1 && activeLinkConfig == selected);
    }
    void dispatch(unsigned mask) {
        sor.mask = mask;
        nvDPPreSetMode(&bridge, &update);
        // No hardware update. The caller supplies the post-update mask.
        nvDPPostSetMode(&bridge, &update);
        CHECK(bridge.headMask == mask && inTransitionHeadMask == 0);
    }
};

void stock() {
    Fixture f;
    f.boot(false);
    CHECK(f.linkGuessed && !f.isLinkActive() && !f.currentReads);
    CHECK(f.isHeadShutDownNeeded(&f.native, 0, f.mode()));
    CHECK(f.isLinkTrainingNeededForModeset(f.mode()));
    f.dispatch(0);
    CHECK(!f.bridge.headInFirmware && !f.firmware.isHeadAttached());
    CHECK(f.detaches == 1 && f.d3 == 1 && f.zero == 1 && f.activeGroups.isEmpty());
    CHECK(!f.sink.activeGroup && !f.native.member);
    f.sor.mask = 1;
    nvDPPreSetMode(&f.bridge, &f.update);
    CHECK(f.attaches == 1 && !f.inherited && f.assessments == 1 && f.diagnostics == 1);
    CHECK(f.native.member == &f.sink && !f.sink.activeGroup);
    std::puts("sst stock: detached, D3, zero lanes, new attach requests assessment");
}

void sameHead(NvU64 rate) {
    Fixture f;
    f.matched(rate);
    CHECK(!f.isHeadShutDownNeeded(&f.native, 0, f.mode()));
    CHECK(!f.isLinkTrainingNeededForModeset(f.mode()));
    f.dispatch(1);
    CHECK(!f.detaches && !f.attaches && !f.zero && !f.training);
    CHECK(f.bridge.headInFirmware && f.firmware.headInFirmware && f.firmware.headAttached);
    CHECK(!f.native.member && !f.sink.activeGroup && !f.perHeadAttachedGroup[0]);
    // Now exercise a real falling edge even with both keep-alive policies.
    f.bKeepLinkAliveSST = f.bKeepOptLinkAlive = true;
    f.dispatch(0);
    CHECK(f.detaches == 1 && f.d3 == 1 && f.zero == 1);
    CHECK(f.isNoActiveStreamAndPowerdown() && f.zero == 1 && f.d3 == 1);
    std::puts("sst match: 1->1 no attach, still firmware; 1->0 D3 despite keep-alive policies");
}

void keepLink(NvU64 rate) {
    Fixture f;
    f.matched(rate);
    f.notifyDetachBegin(nullptr);
    f.notifyDetachEnd(false, true); // hypothetical caller, unavailable through dpPostModeset
    CHECK(f.detaches == 1 && !f.firmware.headAttached && f.activeGroups.isEmpty());
    CHECK(!f.zero && !f.d3 && f.isLinkActive() && !f.sink.activeGroup);
    f.native.insert(&f.sink);
    CHECK(f.notifyAttachBegin(&f.native, f.request.modesetParams));
    CHECK(!f.diagnostics && !f.inherited && !f.sink.activeGroup);
    CHECK(f.skips == 1 && !f.training && !f.flushes);
    std::puts("sst keep-link: no D3, stream removed, skip requested on reattach");
}

void missingEvidence() {
    for (NvU8 rate : {0, int(linkBW_2_70Gbps)}) {
        Fixture f;
        f.mock.maxRate = rate;
        f.boot(true);
        CHECK(f.linkGuessed && !f.currentReads && !f.isLinkActive());
    }
    Fixture f;
    f.lanes = 0;
    f.mock.maxRate = linkBW_5_40Gbps;
    f.boot(true);
    CHECK(!f.linkGuessed && f.currentReads == 1 && !f.isLinkActive());
    CHECK(f.isHeadShutDownNeeded(&f.native, 0, f.mode()));
    CHECK(f.isLinkTrainingNeededForModeset(f.mode()));
    std::puts("sst UEFI: default/mismatched max guessed, missing current lanes require training");
}

void guessedTransfer() {
    Fixture f;
    f.boot(false);
    f.native.insert(&f.sink);
    CHECK(!f.notifyAttachBegin(&f.native, f.request.modesetParams));
    // Two diagnostics, firmware still active without UEFI and link guessed.
    CHECK(f.diagnostics == 2 && f.assessments == 1 && f.inherited);
    CHECK(f.sink.activeGroup == &f.native && f.bridge.headInFirmware);
    std::puts("sst direct non-UEFI: two diagnostics, reassessment reached after group mutation");
}

enum class Case { Match, LocalSkip, D3, Unlocked, Rate, Fec, Retry, RefuseFlush };

void direct(Case test, bool dp2) {
    Fixture f;
    f.dp2 = dp2;
    f.mock.maxRate = linkBW_5_40Gbps;
    f.fec = test == Case::Fec;
    f.boot(true);
    CHECK(!f.linkGuessed && f.isLinkActive());
    f.sink.skip = test == Case::LocalSkip;
    if (test == Case::D3) f.power = Port::PowerStateD3;
    if (test == Case::Rate) f.selected.setLaneRate(dp2LinkRate_2_70Gbps, 4);
    f.locked = test != Case::Unlocked;
    f.rejectSkip = test == Case::Retry;
    f.flushOk = test != Case::RefuseFlush;
    if (!f.flushOk) f.locked = false;
    if (test == Case::D3 || test == Case::Fec) {
        CHECK(!f.isLinkTrainingNeededForModeset(f.mode()));
    }
    // Deliberately bypass the wrapper to isolate the library capability.
    f.native.insert(&f.sink);
    bool ok = f.notifyAttachBegin(&f.native, f.request.modesetParams);
    CHECK(ok == f.flushOk && !f.diagnostics && !f.assessments && !f.detaches);
    CHECK(f.inherited && f.activeGroups.contains(&f.native));
    CHECK(f.inactiveGroups.contains(&f.firmware) && !f.firmware.headInFirmware);
    CHECK(f.native.headAttached && f.sink.activeGroup == &f.native);
    CHECK(f.bridge.headInFirmware && !f.perHeadAttachedGroup[0]);
    if (test == Case::Match) {
        // Even the isolated NVKMS attach-end helper only sets the mask.
        DPAttachEndOneHead(&f.bridge, 0);
        CHECK(f.bridge.headInFirmware && !f.bridge.dpyIdList[0]);
    }
    CHECK(f.skips == unsigned(test == Case::Match || test == Case::Retry));
    CHECK(f.flushes == unsigned(test != Case::Match && test != Case::LocalSkip));
    CHECK(f.training == unsigned(f.flushes && f.flushOk) && !f.bSkipLt);
}
// Supply the missing same-mask edge explicitly. Do not change the
// observed SOR mask, which must stay at one throughout the attempt.
void beginTransfer(Fixture &f) {
    DpPreModesetParams pre{};
    CHECK(f.bridge.headInFirmware && f.bridge.headMask == 1 && f.sor.mask == 1);
    DPAttachBeginOneHead(&f.bridge, 0, &f.request, &pre);
    f.dpPreModeset(pre);
}

// Isolation control: DPLib records the new per-head group even when
// notifyAttachBegin fails. The ordinary post path has no success argument.
void failedBegin() {
    Fixture f;
    f.configure(hsPrepareCore());
    f.dp2 = true;
    f.matched(dp2LinkRate_2_70Gbps);
    f.rejectSkip = true;
    f.flushOk = false;
    beginTransfer(f);
    CHECK(f.attaches == 1 && f.skips == 1 && f.flushes == 1 && !f.attachOk);
    CHECK(f.inTransitionHeadMask == 1 && f.perHeadAttachedGroup[0] == &f.native);
    CHECK(f.bridge.headInFirmware && f.bridge.dpyIdList[0] && !f.firmware.headInFirmware);
    CHECK(f.native.headAttached && f.sink.activeGroup == &f.native);
    CHECK(!hsCapturedUpdates() && !f.detaches && !f.training);
    nvDPPostSetMode(&f.bridge, &f.update);
    CHECK(f.completions == 1 && !f.inTransitionHeadMask && f.native.headAttached);
    CHECK(!f.attachOk && f.bridge.headInFirmware && !hsCapturedUpdates());
    std::puts("transfer negative: refused RM skip + refused flush, post still attaches; split ownership");
}

// Proposed software-only alternative for an *already running* SST stream.
// No attach/training callbacks here: no change to the stream is permitted.
// The model grants a pinned surface and an external RM decision. Neither
// can be inferred from the mere presence of the console surface handle.
enum class Result { Stock, PendingRecovery, Adopted };
enum class Trial {
    NormalLinux, Reselected, NoSurface, WrongSurface, NoBudget, NoAllocation, Lost,
    Sleep, Unplugged, Stale, Timeout, LostAfterUpdate, UnplugAfterUpdate,
    ChangedAfterUpdate, SurfaceGone, Rebound, Confirmed
};

bool firmwareOnly(Fixture &f) {
    return f.bridge.headInFirmware && f.firmware.headInFirmware &&
           f.firmware.isHeadAttached() && !f.native.isHeadAttached() &&
           f.activeGroups.contains(&f.firmware) && f.inactiveGroups.contains(&f.native) &&
           !f.activeGroups.contains(&f.native) && !f.inactiveGroups.contains(&f.firmware) &&
           !f.perHeadAttachedGroup[0] && !f.inTransitionHeadMask &&
           !f.bridge.dpyIdList[0] && !f.native.member && !f.sink.activeGroup;
}

bool validStream(Fixture &f) {
    return firmwareOnly(f) && f.bridge.headMask == 1 && f.sor.mask == 1 &&
           f.connectorActive && f.previousPlugged && !f.bIsDiscoveryDetectActive &&
           f.isDiscoveryDetectComplete && !f.linkGuessed && !f.isLinkQuiesced &&
           !f.linkUseMultistream() && !f.fec && !f.bFECEnable &&
           f.activeLinkConfig.lanes == 4 && f.activeLinkConfig.peakRate == dp2LinkRate_2_70Gbps &&
           f.activeLinkConfig == f.selected && f.isLinkActive() &&
           !f.isLinkInD3() && !f.isLinkLost() && f.isLinkStatusValid(4) &&
           !f.isHeadShutDownNeeded(&f.native, 0, f.mode()) &&
           !f.isLinkTrainingNeededForModeset(f.mode());
}

bool eligible(Fixture &f) {
    return hsSurfaceMatches() && validStream(f);
}

// Replace only the ownership bookkeeping, after the modeled completion
// boundary. Use the NVKMS helpers for display membership and mask updates.
// All operations on the one preallocated member are serialized here.
void adopt(Fixture &f) {
    DpPreModesetParams pre{};
    DPAttachBeginOneHead(&f.bridge, 0, &f.request, &pre);
    CHECK(pre.headMask == 1 && pre.head[0].pTarget == &f.native);
    f.native.headIndex = f.firmware.headIndex;
    f.native.streamIndex = f.firmware.streamIndex;
    f.native.lastModesetInfo = pre.head[0].pModesetParams->modesetInfo;
    f.activeGroups.remove(&f.firmware);
    f.inactiveGroups.remove(&f.native);
    f.firmware.setHeadAttached(false);
    f.firmware.headInFirmware = false;
    f.inactiveGroups.insertBack(&f.firmware);
    f.activeGroups.insertBack(&f.native);
    f.native.setHeadAttached(true);
    f.perHeadAttachedGroup[0] = &f.native;
    f.bridge.headInFirmware = false;
    DPAttachEndOneHead(&f.bridge, 0);
}

Result transfer(Fixture &f, Trial t) {
    const HsProposal plan = hsPrepareCore();
    f.configure(plan);
    f.dp2 = true;
    if (t == Trial::NormalLinux) f.boot(false);
    else f.matched(dp2LinkRate_2_70Gbps);

    // Recorded stock link selection is a different, equal-bandwidth link.
    if (t == Trial::Reselected) f.selected.setLaneRate(dp2LinkRate_5_40Gbps, 2);
    if (t == Trial::Lost) f.locked = false;
    if (t == Trial::Sleep) f.power = Port::PowerStateD3;
    if (t == Trial::Unplugged) f.previousPlugged = false;
    if (!eligible(f)) return Result::Stock;

    // Simulated approvals and changes at the commit boundary.
    const unsigned approvedFetch = t == Trial::NoBudget ? 1024 : plan.fetch;
    if (t == Trial::WrongSurface) hsReplaceSurface();
    if (t == Trial::NoSurface) hsDropSurface();
    if (t == Trial::NoAllocation || approvedFetch < plan.fetch)
        return Result::Stock;
    if (t == Trial::Stale) f.sor.mask = 8;
    if (!eligible(f)) return Result::Stock;
    hsCaptureUpdate();

    // Capture is not a completion. Once submitted, a timeout cannot
    // safely be treated as a request which never touched hardware.
    if (t == Trial::Rebound) hsReplaceSurface();
    if (t == Trial::SurfaceGone) hsDropSurface();
    if (t == Trial::LostAfterUpdate) f.locked = false;
    if (t == Trial::UnplugAfterUpdate) f.previousPlugged = false;
    if (t == Trial::ChangedAfterUpdate) f.sor.mask = 8;
    if (!hsReplayCompletion(t != Trial::Timeout) || !eligible(f))
        return Result::PendingRecovery;
    adopt(f);
    return Result::Adopted;
}

void verifyTransfer(Fixture &f, Result expected) {
    CHECK(hsCapturedUpdates() == unsigned(expected != Result::Stock));
    CHECK(!f.attaches && !f.detaches && !f.skips && !f.training && !f.assessments);
    CHECK(!f.diagnostics && !f.zero && !f.d3 && !f.flushes && !f.completions);
    if (expected != Result::Adopted) {
        CHECK(firmwareOnly(f));
        // A pre-submit refusal must still admit the ordinary teardown.
        if (expected == Result::Stock) {
            f.dispatch(0);
            CHECK(!f.bridge.headInFirmware && !f.bridge.headMask);
            CHECK(f.detaches == 1);
            if (f.linkAwaitingTransition) CHECK(f.assessments == 1 && !f.zero && !f.d3);
            else CHECK(!f.assessments && f.zero == 1);
        }
        return;
    }
    CHECK(f.activeGroups.contains(&f.native) && f.inactiveGroups.contains(&f.firmware));
    CHECK(!f.firmware.headAttached && !f.firmware.headInFirmware && !f.bridge.headInFirmware);
    CHECK(f.bridge.dpyIdList[0] && f.native.member == &f.sink && f.native.isHeadAttached());
    CHECK(f.native.headIndex == 0 && f.native.streamIndex == 1);
    CHECK(f.native.lastModesetInfo.pixelClockHz == 241500000 && f.native.lastModesetInfo.depth == 30);
    CHECK(f.sink.activeGroup == &f.native && f.perHeadAttachedGroup[0] == &f.native);
    f.dispatch(1);
    CHECK(!f.attaches && !f.detaches && f.native.member == &f.sink);
    // A subsequent full modeset must be able to detach the *native*
    // group exactly once. This endpoint is deliberately destructive.
    f.dispatch(0);
    CHECK(f.detaches == 1 && f.d3 == 1 && f.zero == 1 && f.activeGroups.isEmpty());
    CHECK(!f.bridge.headMask && !f.bridge.dpyIdList[0] && !f.native.member);
    CHECK(!f.native.headAttached && !f.perHeadAttachedGroup[0] && !f.sink.activeGroup);
}

void coordinated(Trial t, Result expected) {
    Fixture f;
    CHECK(transfer(f, t) == expected);
    verifyTransfer(f, expected);
}

void finishBinding(Fixture &f, Result result) {
    if (result == Result::Adopted) hsPublishBinding();
    if (result == Result::PendingRecovery) hsCheckQuarantine();
    verifyTransfer(f, result);
    if (result == Result::PendingRecovery) hsDiscardQuiescentBinding();
}

// Direct 8b/10b SST only. Exercise the driver's legacy 0x202–204 parser
// against a scripted AUX reply. No new reads on the physical connector.
namespace statusReplay {
struct DPCDHALImpl {
    struct {
        struct {
            struct { bool clockRecoveryDone, channelEqualizationDone, symbolLocked; } laneStatus[4];
            bool interlaneAlignDone, downstmPortChng, linkStatusUpdated, linkStatusDirtied;
        } laneStatusIntr;
    } interrupts{};
    struct { NvS32 phyRepeaterCount = 0; } caps;
    struct {
        NvU8 lanes = 0x77, flags = 1;
        bool ack = true;
        unsigned reads = 0;
        bool read(unsigned address, NvU8 *bytes, int count) {
            CHECK(address == 0x202 && count == 3);
            ++reads;
            bytes[0] = 0x77;
            bytes[1] = lanes;
            bytes[2] = flags;
            return ack;
        }
    } bus;
    enum MainLinkChannelCoding { ChannelCoding8B10B, ChannelCoding128B132B };
    MainLinkChannelCoding getMainLinkChannelCoding() { return ChannelCoding8B10B; }
    void readLTTPRLinkStatus(NvS32, NvU8 *) { std::abort(); }
    bool bIsIgnoreDiaNonLttprCrDoneStatus = false, bIsIgnoreDiaLttprInterlaneAlignStatus = false;
    bool isInternalDpTunnelingSupported() { return false; }
    bool isDpInTunnelingSupported() { return false; }
    void setDirtyLinkStatus(bool dirty) { interrupts.laneStatusIntr.linkStatusDirtied = dirty; }
    void resetIntrLaneStatus();
    void fetchLinkStatusLegacy();
    void refreshLinkStatus();
    bool isLinkStatusValid(unsigned);

    bool clean() {
        const unsigned before = bus.reads;
        const bool valid = isLinkStatusValid(4);
        const auto &status = interrupts.laneStatusIntr;
        // DPLib ignores the read return value. Require independent success
        // even when a failed operation left plausible data in the buffer.
        return bus.reads == before + 1 && bus.ack && valid && !status.linkStatusUpdated &&
               !status.downstmPortChng && bus.flags == 1;
    }
};
//@dp_configcaps.cpp@^void DPCDHALImpl::resetIntrLaneStatus@^}
//@dp_configcaps.cpp@^void DPCDHALImpl::fetchLinkStatusLegacy@^}
//@dp_configcaps.cpp@^void DPCDHALImpl::refreshLinkStatus@^}
//@dp_configcaps.cpp@^bool DPCDHALImpl::isLinkStatusValid@^}
} // namespace statusReplay

void statusControls() {
    statusReplay::DPCDHALImpl rx;
    CHECK(rx.clean());
    rx.bus.flags = 0;
    CHECK(!rx.clean() && !rx.interrupts.laneStatusIntr.interlaneAlignDone);
    for (NvU8 flags : {3, 0x41, 0x81}) {
        rx.bus.flags = flags;
        CHECK(rx.isLinkStatusValid(4) && !rx.clean());
    }
    rx.bus.flags = 1;
    rx.bus.lanes = 0x37;
    CHECK(!rx.clean());
    rx.bus.lanes = 0x77;
    rx.bus.ack = false;
    CHECK(rx.isLinkStatusValid(4) && !rx.clean());
    std::puts("sst status: require a successful fresh read, four locked lanes, alignment and no change flags");
}

#ifdef LAB
enum class Fault { None, WrongPort, Missing, VTotal, Audio, Fec, TxError, Changed, Short,
                   Nak, Training, Coding, Unlocked, ImpError, Denied };

struct EvidenceIO {
    Fault fault;
    unsigned reads = 0, calls = 0, probes = 0;
    unsigned getSubdeviceIndex() { return 3; }
    unsigned getDisplayId() { return fault == Fault::WrongPort ? 2048 : 8192; }

    bool bDisableEffBppSST8b10b = true;

    HsLinkEvidence::Request request(const ModesetInfo &modesetInfo,
                                    const LinkConfiguration &linkConfig, unsigned headIndex) {
        auto *provider = this;
        HsLinkEvidence::Request impParams = {};
//@dp_connectorimpl2x.cpp@^    impParams.subDeviceInstance @^    impParams.linkConfig.bDisableEffBppSST8b10b
        return impParams;
    }

    NvU32 rmControl0073(NvU32 command, void *data, unsigned size) {
        if (command == NV0073_CTRL_CMD_DP_GET_LINK_CONFIG) {
            CHECK(size == sizeof(HsLinkEvidence::Link));
            auto &l = *static_cast<HsLinkEvidence::Link *>(data);
            CHECK(l.displayId == 8192 && l.subDeviceInstance == 3);
            ++calls;
            l.laneCount = fault == Fault::Changed && calls == 2 ? 2 : 4;
            l.linkBW = 10;
            l.bFECEnabled = fault == Fault::Fec;
            return fault == Fault::TxError ? 1 : NVOS_STATUS_SUCCESS;
        }
        CHECK(command == NV0073_CTRL_CMD_CALCULATE_DP_IMP && size == sizeof(HsLinkEvidence::Request));
        auto &q = *static_cast<HsLinkEvidence::Request *>(data);
        CHECK(q.headIndex == 0 && q.displayId == 8192 && q.subDeviceInstance == 3);
        CHECK(q.linkConfig.laneCount == 4 && q.linkConfig.linkRate10M == 270);
        CHECK(q.linkConfig.bEnhancedFraming && !q.linkConfig.bDp2xChannelCoding);
        CHECK(!q.linkConfig.bFECEnabled && !q.linkConfig.bMultiStreamTopology);
        CHECK(q.linkConfig.bDisableEffBppSST8b10b && !q.watermark.bIsModePossible);
        CHECK(q.modesetInfo.rasterBlankStartX == 2671 && q.modesetInfo.rasterBlankEndX == 111);
        ++probes;
        q.watermark.bIsModePossible = fault != Fault::Denied;
        return fault == Fault::ImpError ? 1 : NVOS_STATUS_SUCCESS;
    }

    AuxBus::status transaction(AuxBus::Action action, AuxBus::Type type, int address,
                               NvU8 *bytes, unsigned count, unsigned *done) {
        CHECK(action == AuxBus::read && type == AuxBus::native && calls == 1);
        ++reads;
        *done = count;
        if (address == 0x100) {
            CHECK(reads == 1 && count == 3);
            bytes[0] = 10;
            bytes[1] = 0x84;
            bytes[2] = fault == Fault::Training;
        } else if (address == 0x107) {
            CHECK(reads == 2 && count == 2);
            bytes[0] = 0x10;
            bytes[1] = fault == Fault::Coding ? 2 : 1;
            if (fault == Fault::Nak) return AuxBus::nack;
        } else {
            CHECK(reads == 3 && address == 0x202 && count == 2);
            bytes[0] = 0x77;
            bytes[1] = fault == Fault::Unlocked ? 0x37 : 0x77;
            if (fault == Fault::Short) --*done;
        }
        return AuxBus::success;
    }
};

void evidence(Fault fault) {
    EvidenceIO io;
    io.fault = fault;
    HsLinkEvidence e;
    HsLinkEvidence::Request q = {};
    q.displayId = 8192;
    q.subDeviceInstance = 3;
    q.headIndex = 2;
    q.linkConfig.laneCount = 2;
    q.linkConfig.linkRate10M = 540;
    q.linkConfig.bDisableEffBppSST8b10b = true;
    auto &m = q.modesetInfo;
    m.rasterWidth = 2720;
    m.surfaceWidth = 2560;
    m.surfaceHeight = 1440;
    m.pixelFrequencyKHz = 241500;
    m.depth = 30;
    m.bitsPerComponent = 10;
    m.rasterBlankStartX = 2671;
    m.rasterBlankEndX = 111;
    m.twoChannelAudioHz = fault == Fault::Audio ? 48000 : 0;
    if (fault != Fault::Missing) e.remember(q, fault == Fault::VTotal ? 1500 : 1481);
    e.sample(&io, &io);
    e.sample(&io, &io);
    const bool query = fault == Fault::None || fault == Fault::ImpError || fault == Fault::Denied;
    CHECK(e.queried == query && io.probes == unsigned(query));
    CHECK((e.status == NVOS_STATUS_SUCCESS) == (query && fault != Fault::ImpError));
    CHECK(bool(e.request.watermark.bIsModePossible) == (fault == Fault::None));
    CHECK(q.headIndex == 2 && q.linkConfig.linkRate10M == 540 && !q.watermark.bIsModePossible);
    if (fault == Fault::WrongPort) CHECK(!io.calls && !io.reads);
    else if (fault == Fault::TxError || fault == Fault::Fec) CHECK(io.calls == 1 && !io.reads);
    else CHECK(io.calls == 2 && io.reads == (fault == Fault::Nak ? 2U : 3U));
}

// Use the default DP2 link comparison explicitly, independently of
// the base dispatch in the other transport fixtures.
struct ConnectorImpl2x : Fixture {
    bool bUseLegacyHeadShutdownPolicy = false;
    bool avoidHeadShutdownForLinkConfig(const LinkConfiguration &);
};
//@dp_connectorimpl2x.cpp@^bool ConnectorImpl2x::avoidHeadShutdownForLinkConfig@^}

#include "nvidia-inherited.h"
#endif

void propertyReads() {
    Fixture f;
    f.configure(hsPrepareBinding());
    f.dp2 = true;
    f.currentRate = dp2LinkRate_2_70Gbps;
    f.boot(false);
    unsigned lanes = 0;
    NvU64 rate = 0;
    for (int i = 0; i < 2; ++i) f.getCurrentLinkConfig(lanes, rate);
    CHECK(lanes == 4 && rate == dp2LinkRate_2_70Gbps && f.currentReads == 2);
    CHECK(f.linkGuessed && !f.activeLinkConfig.lanes);
    // Counterfactual in the disposable fixture only. Even populating the
    // cached tuple does not satisfy NVIDIA's independent training guard.
    f.selected.setLaneRate(rate, lanes);
    f.activeLinkConfig = f.selected;
    CHECK(f.isLinkTrainingNeededForModeset(f.mode()) && !validStream(f));
    verifyTransfer(f, Result::Stock);
    std::puts("sst Linux: property reads leave the link guessed, equal cached tuple still requires training");
}

void recoveryControls() {
    for (HsBindingTrial missed : {HS_CORE_TIMEOUT, HS_WINDOW_PENDING}) {
        for (HsRecoveryTrial trial : {HS_CORE_BUSY, HS_WINDOW_BUSY, HS_QUERY_FAILED,
                                      HS_EARLY_RELEASE, HS_INVALID_ROUTE, HS_CHANGED_ROUTE,
                                      HS_CHANGED_HANDLE, HS_LATE_BUSY, HS_LATE_ERROR,
                                      HS_MISSING_PRESENT, HS_TORN_TIMESTAMP, HS_WRONG_STATUS,
                                      HS_MISSING_RELEASE, HS_STALE_RELEASE,
                                      HS_RELEASE_FIRST, HS_PRESENT_FIRST}) {
            Fixture f;
            f.configure(hsPrepareBinding());
            f.dp2 = true;
            f.currentRate = dp2LinkRate_2_70Gbps;
            f.boot(false);
            CHECK(!hsCaptureBinding(missed));
            const auto outcome = hsReplayRecovery(trial);
            switch (trial) {
            case HS_CORE_BUSY: case HS_WINDOW_BUSY: case HS_QUERY_FAILED:
            case HS_EARLY_RELEASE: case HS_INVALID_ROUTE:
                CHECK(outcome == HS_NO_REPLACEMENT);
                break;
            case HS_RELEASE_FIRST: case HS_PRESENT_FIRST:
                CHECK(outcome == HS_DISPLACED);
                break;
            default:
                CHECK(outcome == HS_STILL_HELD);
            }
            // Displacing a buffer cannot by itself transfer DP ownership.
            CHECK(f.linkGuessed && !f.isLinkActive());
            verifyTransfer(f, Result::PendingRecovery);
        }
    }
    std::puts("recovery: two missed completions, 10 refused, 18 held, 4 displaced, no ownership change");
}

void refuseGuessedBinding() {
    Fixture f;
    f.configure(hsPrepareBinding());
    f.dp2 = true;
    f.boot(false);
    CHECK(!validStream(f) && !hsSurfaceMatches());
    verifyTransfer(f, Result::Stock);
}

void bindConsole(HsBindingTrial trial) {
    Fixture f;
    f.configure(hsPrepareBinding());
    f.dp2 = true;
    f.matched(dp2LinkRate_2_70Gbps);
    // Only the link is assumed known here. There is no previous binding.
    CHECK(validStream(f) && !hsSurfaceMatches());
    const bool completed = hsCaptureBinding(trial);
    if (trial == HS_LINK_LOST) f.locked = false;
    const bool publish = completed && eligible(f);
    CHECK(publish == (trial == HS_PAIRED));
    if (publish) adopt(f);
    else CHECK(firmwareOnly(f));
    finishBinding(f, publish ? Result::Adopted : Result::PendingRecovery);
}

} // namespace

int main() {
    CHECK(hsCoreControls() == 0);
    failedBegin();
    propertyReads();
    recoveryControls();
    statusControls();
#ifdef LAB
    inheritedStream();
    for (Fault fault : {Fault::None, Fault::WrongPort, Fault::Missing, Fault::VTotal, Fault::Audio,
                        Fault::Fec, Fault::TxError, Fault::Changed, Fault::Short, Fault::Nak,
                        Fault::Training, Fault::Coding, Fault::Unlocked, Fault::ImpError, Fault::Denied})
        evidence(fault);
#endif
    for (Trial trial : {Trial::NormalLinux, Trial::Reselected, Trial::NoSurface,
                        Trial::WrongSurface, Trial::NoBudget,
                        Trial::NoAllocation, Trial::Lost, Trial::Sleep, Trial::Unplugged, Trial::Stale})
        coordinated(trial, Result::Stock);
    for (Trial trial : {Trial::Timeout, Trial::LostAfterUpdate, Trial::UnplugAfterUpdate,
                        Trial::ChangedAfterUpdate, Trial::SurfaceGone, Trial::Rebound})
        coordinated(trial, Result::PendingRecovery);
    std::puts("transfer timeout: stock wait synthesized FINISHED; ownership withheld");
    coordinated(Trial::Confirmed, Result::Adopted);
    std::puts("transfer deferred: assumed approval/completion, 1 captured UPDATE, 0 LT, native detach once");
    refuseGuessedBinding();
    for (HsBindingTrial trial : {HS_CORE_TIMEOUT, HS_WINDOW_PENDING, HS_REGISTRATION_CHANGED,
                                 HS_LINK_LOST, HS_PAIRED})
        bindConsole(trial);
    std::puts("console binding: split 0/0 vs paired 1/1 interlocks, X8R8G8B8 pitch 4096, unchanged route");
    std::puts("console lifetime: two completions, four recovery cases, replacement releases old flip");
    stock();
    for (NvU64 rate : {dp2LinkRate_2_70Gbps, dp2LinkRate_5_40Gbps}) {
        std::printf("sst matched current and selected rate: %llu\n", (unsigned long long)rate);
        sameHead(rate);
        keepLink(rate);
    }
    missingEvidence();
    guessedTransfer();
    for (bool dp2 : {false, true}) {
        for (Case test : {Case::Match, Case::LocalSkip, Case::D3, Case::Unlocked,
                          Case::Rate, Case::Fec, Case::Retry, Case::RefuseFlush})
            direct(test, dp2);
    }
    std::puts("sst direct base/2x: DPLib transfer only; local/RM skip, flush, retry and refusal checked");
}
