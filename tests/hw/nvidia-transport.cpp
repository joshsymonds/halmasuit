// Offline NVIDIA 615.78.08 SST replay. See design/nvidia-transport.md.
// Expand //@file@first@last ranges from the disposable tree before compiling.
// Each range includes both matching lines. Full methods and selected blocks
// run on fixture objects. There is no display driver or kernel entry point.
#include <cstdio>
#include <cstdlib>
#include <initializer_list>
#include "dp_evoadapter.h"
#include "nvlimits.h"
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
    void remove(Device *) { std::abort(); }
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
    unsigned diagnostics = 0;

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
        // Only the RGB, non-DSC branch is in scope. Stop at the training decision.
        target->lastModesetInfo = modesetParams.modesetInfo;
        bool bLinkTrainingStatus = false;
        if (dp2) {
//@dp_connectorimpl2x.cpp@^    bLinkTrainingStatus = trainLinkOptimized@;
        } else {
            LinkConfiguration maxLinkConfig = getMaxLinkConfig();
//@dp_connectorimpl.cpp@^    bLinkTrainingStatus = trainLinkOptimized@;
        }
        return bLinkTrainingStatus;
    }
    // Stop before attach completion. A native flag alone cannot prove success.
    void notifyAttachEnd(bool) { std::abort(); }
    Group *pending = nullptr;
    void notifyDetachBegin(Group *target) {
//@dp_connectorimpl.cpp@^    if .!target.$@^        target = firmwareGroup;
        CHECK(target == firmwareGroup && target->isHeadAttached());
        pending = target;
    }
    void afterDeleteStream(Group *group) { CHECK(group == &firmware); ++detaches; }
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
} // namespace

int main() {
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
