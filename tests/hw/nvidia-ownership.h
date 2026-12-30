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
