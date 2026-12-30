// Offline SST watermark decisions on the two recorded Gnomon rasters.
// No IOCTL, device access, connector discovery or training.
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <initializer_list>
#include "dp_evoadapter.h"
#include "../common/displayport/src/dp_linkconfig.cpp"
#include "../common/displayport/src/dp_watermark.cpp"

NvU32 bSupportInternalUhbrOnFpga;
void dpFree(void *) { std::abort(); }
void dpPrintf(DP_LOG_LEVEL, const char *, ...) {}

#define CHECK(test) do { if (!(test)) { \
    std::fprintf(stderr, "validation:%d failed: %s\n", __LINE__, #test); \
    std::exit(1); \
} } while (false)

#undef DP_ASSERT
#define DP_ASSERT(test) CHECK(test)
#define nvEvoLog(level, ...) logCandidate(__VA_ARGS__)

namespace DisplayPort {
struct DscParams;
struct ConnectorImpl {
    ConnectorImpl *main = this;
    bool fecCapable = false, increased = false;
    bool linkUseMultistream() { return false; }
    bool isFECSupported() { return fecCapable; }
    bool hasIncreasedWatermarkLimits() { return increased; }
    unsigned getRootDisplayId() { return 8192; }
    unsigned hsSstCount = 0;
    char trace[512]{};
    template<typename... T> void logCandidate(const char *format, T... args) {
        int n = std::snprintf(trace, sizeof(trace), format, args...);
        CHECK(n > 0 && (size_t)n < sizeof(trace));
    }
    bool hsSstResult(const LinkConfiguration &, const ModesetInfo &, const char *, bool);
    bool willLinkSupportModeSST(const LinkConfiguration &, const ModesetInfo &, const DscParams * = nullptr);
    LinkConfiguration allPossibleLinkCfgs[9];
    unsigned numPossibleLnkCfg = 0;
    bool getValidLowestLinkConfig(LinkConfiguration &, LinkConfiguration &, ModesetInfo, const DscParams *);
    // Includes the closing brace of populateAllDpConfigs.
    void sortCandidates() {
//@dp_connectorimpl.cpp@^    // Sort link configurations per bandwidth@^}

};
//@dp_connectorimpl.cpp@^bool ConnectorImpl::getValidLowestLinkConfig@^}
//@dp_connectorimpl.cpp@^bool ConnectorImpl::willLinkSupportModeSST@^// gets max values for DPCD HAL
}

int main() {
    using namespace DisplayPort;
    ConnectorImpl connector, selection;
    for (auto rate : {dp2LinkRate_5_40Gbps, dp2LinkRate_2_70Gbps, dp2LinkRate_1_62Gbps}) {
        for (unsigned lanes : {1u, 2u, 4u})
            selection.allPossibleLinkCfgs[selection.numPossibleLnkCfg++].setLaneRate(rate, lanes);
    }
    selection.sortCandidates();
    LinkConfiguration ceiling(nullptr, 4, dp2LinkRate_5_40Gbps, true, false);
    LinkConfiguration old(nullptr, 4, dp2LinkRate_2_70Gbps, true, false);
    LinkConfiguration twoLane(nullptr, 2, dp2LinkRate_5_40Gbps, true, false);
    CHECK(twoLane.getTotalDataRate() == old.getTotalDataRate() && twoLane < old && !(old < twoLane));
    ModesetInfo m;
    m.surfaceWidth = 2560;
    m.colorFormat = dpColorFormat_RGB;
    m.surfaceHeight = 1440;
    for (bool desktop : {false, true}) {
        m.pixelClockHz = desktop ? 488400000 : 241500000;
        m.rasterWidth = desktop ? 2750 : 2720;
        m.rasterHeight = desktop ? 1480 : 1481;
        m.rasterBlankStartX = desktop ? 2701 : 2671;
        m.rasterBlankEndX = desktop ? 141 : 111;
        // Keep real NVIDIA sorting and first-fit selection. The base
        // watermark implementation stands in for the DP2 RM decision.
        m.bitsPerComponent = 10;
        m.depth = 30;
        LinkConfiguration picked;
        CHECK(selection.getValidLowestLinkConfig(ceiling, picked, m, nullptr));
        CHECK(picked.lanes == (desktop ? 4u : 2u) && picked.peakRate == dp2LinkRate_5_40Gbps);
        std::printf("sst first fit: %llu kHz %u x %u\n",
                    (unsigned long long)(m.pixelClockHz / 1000), (unsigned)picked.lanes, (unsigned)picked.peakRate);
        CHECK(selection.getValidLowestLinkConfig(old, picked, m, nullptr) == !desktop);
        CHECK(picked.lanes == (desktop ? 0u : 4u));
        if (!desktop) CHECK(picked.peakRate == old.peakRate);
        for (auto rate : {dp2LinkRate_2_70Gbps, dp2LinkRate_5_40Gbps}) {
            LinkConfiguration link(nullptr, 4, rate, true, false);
            for (unsigned bpc : {8u, 10u}) {
                m.bitsPerComponent = bpc;
                m.depth = 3 * bpc;
                unsigned passed = 0;
                for (bool fec : {false, true}) {
                    connector.fecCapable = fec;
                    for (bool increased : {false, true}) {
                        connector.increased = increased;
                        bool ok = connector.willLinkSupportModeSST(link, m, nullptr);
#ifdef LAB
                        CHECK(std::strstr(connector.trace, "event=sst_check connector=8192 "));
                        CHECK(std::strstr(connector.trace, ok ? " ok=1 " : " ok=0 "));
#endif
                        passed += ok;
                    }
                }
                std::printf("sst watermark: %llu kHz, 4 x %u, RGB%u, %u/4 pass\n",
                            (unsigned long long)(m.pixelClockHz / 1000), (unsigned)rate, bpc, passed);
                CHECK(passed == (desktop && rate == dp2LinkRate_2_70Gbps ? 0u : 4u));
            }
        }
    }
#ifdef LAB
    CHECK(connector.hsSstCount == 32);
    LinkConfiguration link(nullptr, 4, dp2LinkRate_5_40Gbps, true, false);
    for (unsigned i = 0; i < 40; ++i) connector.willLinkSupportModeSST(link, m, nullptr);
    CHECK(connector.hsSstCount == 64);
    CHECK(std::strstr(connector.trace, " sample=64 "));
#endif
}
