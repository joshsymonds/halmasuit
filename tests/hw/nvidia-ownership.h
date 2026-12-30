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
