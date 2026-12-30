/* Userspace replay only. The C and C++ fixtures share one staged core.
 * No device, firmware interface, or real notifier is linked. */
#pragma once
#ifdef __cplusplus
extern "C" {
#endif

struct HsProposal {
    unsigned root, sor, headMask, tiles, physical, fetch;
    unsigned pixelKHz, hTotal, vTotal, blankStart, blankEnd, visibleHeight;
};
enum HsBindingTrial {
    HS_SPLIT, HS_PAIRED, HS_CORE_TIMEOUT, HS_WINDOW_PENDING,
    HS_REGISTRATION_CHANGED, HS_LINK_LOST
};
enum HsRecoveryTrial {
    HS_CORE_BUSY, HS_WINDOW_BUSY, HS_QUERY_FAILED, HS_EARLY_RELEASE, HS_INVALID_ROUTE,
    HS_CHANGED_ROUTE, HS_CHANGED_HANDLE, HS_LATE_BUSY, HS_LATE_ERROR,
    HS_MISSING_PRESENT, HS_TORN_TIMESTAMP, HS_WRONG_STATUS, HS_MISSING_RELEASE,
    HS_STALE_RELEASE, HS_RELEASE_FIRST, HS_PRESENT_FIRST
};
enum HsRecoveryResult { HS_NO_REPLACEMENT, HS_STILL_HELD, HS_DISPLACED };
enum HsRecoveryResult hsReplayRecovery(enum HsRecoveryTrial test);
struct HsProposal hsPrepareBinding(void);
int hsCanBind(void);
int hsCaptureBinding(enum HsBindingTrial test);
void hsPublishBinding(void);
void hsCheckQuarantine(void);
void hsDiscardQuiescentBinding(void);

int hsCoreControls(void);
struct HsProposal hsPrepareCore(void);
unsigned hsCapturedUpdates(void);
void hsDropSurface(void);
void hsReplaceSurface(void);
int hsSurfaceMatches(void);
void hsCaptureUpdate(void);
int hsReplayCompletion(int finished);

#ifdef __cplusplus
}
#endif
