// SPDX-License-Identifier: MIT

#ifndef HAPTICS_SDK_H
#define HAPTICS_SDK_H

#ifdef __cplusplus
extern "C" {
#endif

/**
 * Renders a clip for the haptics of a phone. Can be called on any thread. Both texts are UTF-8 and
 * end with a zero byte; nothing after it is read.
 *
 * @param haptic the text of a .haptic file, of a clip of at most an hour
 * @param target "ahap": JSON with the two AHAP patterns for Core Haptics, `continuous` and
 *        `transients`, which is null for a clip without emphasis. Play each on an engine of its
 *        own, so that the curves of the continuous pattern do not reach the transients.
 *        "waveform" and "envelope", in a library built with the feature `android`: see README.md.
 * @return the rendering, to be freed with haptics_free, or NULL for a clip that is not valid. Do
 *         not change it before it is freed.
 */
char *haptics_render(const char *haptic, const char *target);

/** Frees what haptics_render returned. NULL is allowed. */
void haptics_free(char *text);

#ifdef __cplusplus
}
#endif

#endif
