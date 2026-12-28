// SPDX-License-Identifier: MIT

package io.github.basslet.hapticssdk

/** Renders `.haptic` clips. */
object HapticsSdk {
  init {
    System.loadLibrary("haptics_sdk")
  }

  /**
   * [haptic] is the text of a `.haptic` file, [target] is `waveform` or `envelope`. Returns JSON:
   * - `waveform`: `amplitudes` from 0 to 255 and `timings` in ms, for
   *   `VibrationEffect.createWaveform`
   * - `envelope`: `control_points`, each with `amplitude` and `frequency` from 0 to 1 and
   *   `duration_ms` since the point before. Emphasis is written into it as short hits.
   *
   * `null` for a clip that is not valid or longer than an hour. Not for the main thread: a long clip
   * takes a while.
   */
  external fun render(haptic: String, target: String): String?
}
