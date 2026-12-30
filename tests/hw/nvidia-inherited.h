// Userspace only, included by the instrumented transport replay.
// All RM, AUX, completion and topology events below are simulated.
// Scope a candidate to the first firmware handoff on this fixture. A
// successful DP budget says nothing about the maximum assessed rate.
struct FirstStream {
    Fixture &f;
    const HsProposal plan;
    bool invalidated = false;
    bool spent = false;

    explicit FirstStream(Fixture &fixture) : f(fixture), plan(hsPrepareBinding()) {
        f.configure(plan);
        f.dp2 = true;
        f.currentRate = dp2LinkRate_2_70Gbps;
        f.selected.setLaneRate(dp2LinkRate_5_40Gbps, 2);
        f.boot(false);
        CHECK(f.linkGuessed && !f.activeLinkConfig.lanes && !f.currentReads);
        CHECK(!hsSurfaceMatches());
    }

    FirstStream(const FirstStream &) = delete;
    FirstStream &operator=(const FirstStream &) = delete;

    bool route() const {
        const ModesetInfo m = f.mode();
        return !invalidated && firmwareOnly(f) && f.bridge.headMask == plan.headMask &&
               f.sor.mask == plan.headMask && f.firmware.headIndex == 0 &&
               f.firmware.streamIndex == 1 && f.request.dpyIdList &&
               f.bridge.pGroup[0] == &f.native && f.ref.device == &f.sink &&
               f.connectorActive && f.previousPlugged && !f.bIsDiscoveryDetectActive &&
               f.isDiscoveryDetectComplete && !f.isLinkQuiesced && !f.linkAwaitingTransition &&
               f.intransitionGroups.isEmpty() && !f.linkUseMultistream() &&
               !f.isLinkInD3() && !f.fec && !f.bFECEnable && !f.isHDCPAuthTriggered &&
               f.linkGuessed && !f.isLinkActive() && f.lanes == 4 &&
               f.currentRate == dp2LinkRate_2_70Gbps && f.locked &&
               m.pixelClockHz == plan.pixelKHz * 1000ULL &&
               m.rasterWidth == plan.hTotal && m.rasterHeight == plan.vTotal &&
               m.rasterBlankStartX == plan.blankStart && m.rasterBlankEndX == plan.blankEnd &&
               m.surfaceWidth == plan.blankStart - plan.blankEnd &&
               m.surfaceHeight == plan.visibleHeight && m.depth == 30 && m.bitsPerComponent == 10 &&
               m.colorFormat == dpColorFormat_RGB && !m.twoChannelAudioHz && !m.eightChannelAudioHz &&
               !m.bEnableDsc && m.mode == DSC_MODE_NONE && !m.bEnablePassThroughForPCON;
    }

    struct Observation {
        Fault fault = Fault::None;
        statusReplay::DPCDHALImpl sink;
        bool sampled = false;
        bool check(FirstStream &stream) {
            if (sampled || !stream.route()) return false;
            sampled = true;
            EvidenceIO io;
            io.fault = fault;
            HsLinkEvidence e;
            const auto m = stream.f.mode();
            const auto candidate = io.request(m, stream.f.selected, 0);
            e.remember(candidate, m.rasterHeight);
            e.sample(&io, &io);
            return e.consistent() && e.coding[0] == 0x10 && e.queried &&
                   e.status == NVOS_STATUS_SUCCESS && e.request.watermark.bIsModePossible &&
                   sink.clean() && stream.route();
        }
    };

    bool begin(Observation &before) {
        if (spent) return false;
        spent = true;
        return before.check(*this);
    }
};

enum class Change { None, Reconnect, Timing, Clock, Route, D3, Fec, Unplug, Mst, Busy };

void disturb(FirstStream &s, Change change) {
    Fixture &f = s.f;
    auto &m = f.request.modesetParams.modesetInfo;
    switch (change) {
    case Change::None: break;
    case Change::Reconnect: s.invalidated = true; break; // Same connector mask, new sink episode.
    case Change::Timing: ++m.rasterBlankStartX; ++m.rasterBlankEndX; break;
    case Change::Clock: ++m.pixelClockHz; break; // Same rounded kHz.
    case Change::Route: f.sor.mask = 8; break;
    case Change::D3: f.power = Port::PowerStateD3; break;
    case Change::Fec: f.fec = true; break;
    case Change::Unplug: f.previousPlugged = false; break;
    case Change::Mst: f.linkState = Connector::DP_TRANSPORT_MODE_MULTI_STREAM; break;
    case Change::Busy: f.linkAwaitingTransition = true; break;
    }
}

struct Scenario {
    Change change = Change::None;
    Fault fault = Fault::None;
    NvU8 alignment = 1;
    bool ack = true;
    bool missingConsole = false;
    unsigned approvedFetch = 1046;
    HsBindingTrial binding = HS_PAIRED;
};

Result tryStream(FirstStream &stream, const Scenario &test, bool late) {
    Fixture &f = stream.f;
    FirstStream::Observation before, after;
    auto &affected = late ? after : before;
    affected.fault = test.fault;
    affected.sink.bus.flags = test.alignment;
    affected.sink.bus.ack = test.ack;
    if (!late) disturb(stream, test.change);
    if (test.missingConsole) hsDropSurface();
    if (!stream.begin(before) || test.binding == HS_SPLIT ||
        test.approvedFetch < stream.plan.fetch || !hsCanBind()) return Result::Stock;
    CHECK(before.sink.bus.reads == 1 && !before.check(stream));
    const bool complete = hsCaptureBinding(test.binding);
    if (late) disturb(stream, test.change);
    if (!complete || !hsSurfaceMatches() || !after.check(stream)) return Result::PendingRecovery;

    // Publish only the *current* tuple with the native ownership change.
    // Do not overwrite the selected link, highestAssessedLC or linkGuessed.
    CHECK(after.sink.bus.reads == 1);
    f.activeLinkConfig = LinkConfiguration(&f.linkPolicy, 4, dp2LinkRate_2_70Gbps, true, false);
    adopt(f);
    return Result::Adopted;
}

void replayStream(const Scenario &test, bool late, Result expected) {
    ConnectorImpl2x f;
    FirstStream stream(f);
    const auto ceiling = f.highestAssessedLC;
    CHECK(tryStream(stream, test, late) == expected);
    FirstStream::Observation retry;
    CHECK(!stream.begin(retry) && !retry.sampled);
    CHECK(f.linkGuessed && f.highestAssessedLC == ceiling && !f.bIsUefiSystem);
    CHECK(f.selected.lanes == 2 && f.selected.peakRate == dp2LinkRate_5_40Gbps);
    if (expected == Result::Adopted) {
        CHECK(f.isLinkActive() && f.activeLinkConfig.lanes == 4 && !f.isLinkLost());
        CHECK(f.activeLinkConfig.peakRate == dp2LinkRate_2_70Gbps);
        CHECK(f.avoidHeadShutdownForLinkConfig(f.activeLinkConfig));
        CHECK(!f.avoidHeadShutdownForLinkConfig(f.selected));
        CHECK(f.isLinkTrainingNeededForModeset(f.mode()));
        auto &next = f.request.modesetParams.modesetInfo;
        next.pixelClockHz = 488400000;
        next.rasterWidth = 2750;
        next.rasterHeight = 1480;
        next.rasterBlankStartX = 2701;
        next.rasterBlankEndX = 141;
        f.selected.setLaneRate(dp2LinkRate_5_40Gbps, 4);
        CHECK(!f.avoidHeadShutdownForLinkConfig(f.selected));
        CHECK(f.isLinkTrainingNeededForModeset(next));
    } else {
        CHECK(!f.isLinkActive() && firmwareOnly(f));
    }
    finishBinding(f, expected);
    if (expected == Result::Adopted) {
        // verifyTransfer drove a real falling edge. The next rising edge
        // must request regular assessment before any attempt to train.
        f.sor.mask = 1;
        nvDPPreSetMode(&f.bridge, &f.update);
        CHECK(f.attaches == 1 && f.assessments == 1 && !f.skips && !f.training);
    }
}

void rejectStream(const Scenario &test) {
    replayStream(test, false, Result::Stock);
    replayStream(test, true, Result::PendingRecovery);
}

void inheritedStream() {
    replayStream(Scenario{}, false, Result::Adopted);
    Scenario split;
    split.binding = HS_SPLIT;
    replayStream(split, false, Result::Stock);
    Scenario missing;
    missing.missingConsole = true;
    replayStream(missing, false, Result::Stock);
    Scenario insufficient;
    insufficient.approvedFetch = 1024;
    replayStream(insufficient, false, Result::Stock);
    for (Change change : {Change::Reconnect, Change::Timing, Change::Clock, Change::Route,
                          Change::D3, Change::Fec, Change::Unplug, Change::Mst, Change::Busy}) {
        Scenario s;
        s.change = change;
        rejectStream(s);
    }
    for (Fault fault : {Fault::TxError, Fault::Changed, Fault::Short, Fault::Nak,
                        Fault::Unlocked, Fault::ImpError, Fault::Denied}) {
        Scenario s;
        s.fault = fault;
        rejectStream(s);
    }
    for (NvU8 flags : {0, 3, 0x41, 0x81}) {
        Scenario s;
        s.alignment = flags;
        rejectStream(s);
    }
    Scenario failedRead;
    failedRead.ack = false;
    rejectStream(failedRead);
    for (HsBindingTrial binding : {HS_CORE_TIMEOUT, HS_WINDOW_PENDING, HS_REGISTRATION_CHANGED}) {
        Scenario s;
        s.binding = binding;
        replayStream(s, true, Result::PendingRecovery);
    }
}
