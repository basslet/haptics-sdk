/*
 * Copyright (c) Meta Platforms, Inc. and affiliates.
 *
 * This source code is licensed under the MIT license found in the
 * LICENSE file in the root directory of this source tree.
 */

use std::time::Duration;

use haptic_data::HapticData;
use haptic_data::interpolate_breakpoints;
use haptic_data::v1::AmplitudeBreakpoint;
use haptic_data::v1::FrequencyBreakpoint;
use serde::Deserialize;
use serde::Serialize;
use typeshare::typeshare;

use crate::android_waveform::ANDROID_ACF;
use crate::error::Error;

/// A single PWLE control point for the Android VibrationEffect.BasicEnvelopeBuilder API
///
/// Each control point defines an amplitude, frequency, and the duration from the previous control
/// point to this one. The vibrator linearly interpolates between consecutive control points.
pub struct PwleControlPoint {
    /// The amplitude of the vibration at this control point, in the range [0.0, 1.0]. An amplitude
    /// below 1/255 is exactly 0.0.
    pub amplitude: f32,
    /// The frequency of the vibration at this control point, in the range [0.0, 1.0]
    pub frequency: f32,
    /// The duration from the previous control point to this one
    pub duration: Duration,
}

/// A transient (emphasis) event extracted from the haptic data
///
/// Instead of being emulated as amplitude curve spikes in the control points, transients are
/// output separately so the player can render them using vibration primitives (e.g.
/// `VibrationEffect.Composition.PRIMITIVE_CLICK`).
pub struct PwleTransient {
    /// The intensity of the transient, in the range [0.0, 1.0]
    pub amplitude: f32,
    /// The absolute time of the transient within the clip
    pub time: Duration,
}

impl PwleTransient {
    /// The absolute time of the transient in whole milliseconds, rounded to the nearest one
    pub fn time_ms(&self) -> u64 {
        duration_to_rounded_millis(self.time)
    }
}

/// The result of rendering haptic data into PWLE format
///
/// Contains the continuous envelope as control points (for `BasicEnvelopeBuilder`) and the
/// transient events as a separate list (for `VibrationEffect.Composition` primitives).
pub struct PwleOutput {
    /// The continuous envelope control points
    pub control_points: Vec<PwleControlPoint>,
    /// The transient (emphasis) events, sorted by time
    pub transients: Vec<PwleTransient>,
}

impl PwleOutput {
    /// The duration of each control point from the previous one, in whole milliseconds
    ///
    /// The rounding is done on the cumulative timeline instead of on each duration, so that the
    /// rounding errors don't accumulate and the control points stay aligned with the transients.
    pub fn control_point_durations_ms(&self) -> Vec<u64> {
        let mut elapsed = Duration::ZERO;
        let mut previous_ms = 0;
        self.control_points
            .iter()
            .map(|point| {
                elapsed += point.duration;
                let elapsed_ms = duration_to_rounded_millis(elapsed);
                let duration_ms = elapsed_ms - previous_ms;
                previous_ms = elapsed_ms;
                duration_ms
            })
            .collect()
    }
}

fn duration_to_rounded_millis(duration: Duration) -> u64 {
    (duration.as_secs_f64() * 1000.0).round() as u64
}

fn duration_from_secs(seconds: f32) -> std::result::Result<Duration, Error> {
    Duration::try_from_secs_f32(seconds)
        .map_err(|_| Error::InvalidHapticData(format!("Invalid time in seconds: {seconds}")))
}

/// Settings for rendering haptic data into PWLE control points
#[derive(Clone, Copy, Deserialize, Serialize)]
#[typeshare]
pub struct PwleRenderSettings {
    /// The gain to apply to the amplitude values. An envelope amplitude that is below 1/255 after the
    /// gain becomes 0.0.
    pub gain: f32,
}

impl Default for PwleRenderSettings {
    fn default() -> Self {
        Self {
            gain: ANDROID_ACF.continuous.gain,
        }
    }
}

/// The frequency at a given time, on the line to the breakpoint `next` from the one before it
fn interpolate_frequency(breakpoints: &[FrequencyBreakpoint], next: usize, time: f32) -> f32 {
    let previous = next.checked_sub(1).map(|index| &breakpoints[index]);
    match (previous, breakpoints.get(next)) {
        (Some(a), Some(b)) if a.time <= time && time <= b.time => {
            interpolate_breakpoints(a, b, time).frequency
        }
        (Some(only), _) | (None, Some(only)) => only.frequency,
        (None, None) => 0.0,
    }
}

struct TimedPoint {
    time: f32,
    amplitude: f32,
    frequency: f32,
}

/// The two curves as one list of points, at the times of the breakpoints of both
///
/// A frequency breakpoint outside the amplitude envelope adds none, nor does one whose time goes
/// back. Where both curves have breakpoints at the same time, they are paired in their order.
fn combined_points(
    amp_envelope: &[AmplitudeBreakpoint],
    freq_envelope: &[FrequencyBreakpoint],
    gain: f32,
) -> Vec<TimedPoint> {
    let timed_point = |time: f32, amplitude: f32, frequency: f32| {
        let mut amplitude = (amplitude * gain).clamp(0.0, 1.0);
        if amplitude < 1.0 / 255.0 {
            amplitude = 0.0;
        }
        TimedPoint {
            time,
            amplitude,
            frequency,
        }
    };

    let mut points: Vec<TimedPoint> = Vec::new();
    // The first frequency breakpoint that has no control point yet
    let mut next_freq = 0;

    for (index, bp) in amp_envelope.iter().enumerate() {
        let previous = index.checked_sub(1).map(|index| &amp_envelope[index]);

        while let Some(freq) = freq_envelope.get(next_freq)
            && freq.time < bp.time
        {
            if let Some(previous) = previous
                && points.last().is_some_and(|last| last.time <= freq.time)
            {
                let amplitude = interpolate_breakpoints(previous, bp, freq.time).amplitude;
                points.push(timed_point(freq.time, amplitude, freq.frequency));
            }
            next_freq += 1;
        }

        let frequency = match freq_envelope.get(next_freq) {
            Some(freq) if freq.time == bp.time => {
                next_freq += 1;
                freq.frequency
            }
            _ => interpolate_frequency(freq_envelope, next_freq, bp.time),
        };
        points.push(timed_point(bp.time, bp.amplitude, frequency));
    }
    points
}

/// Renders haptic data into PWLE control points and transients
///
/// Outputs a PWLE control point at the time of each amplitude breakpoint, and of each frequency
/// breakpoint within the amplitude envelope, with the other value interpolated. Transient
/// (emphasis) events are collected separately rather than being emulated as amplitude curve spikes.
///
/// A control point amplitude below 1/255 becomes exactly 0.0, however short the silence, because the
/// system turns the motor off only at exactly 0, and after an envelope the motor is busy for only
/// about 20 ms.
pub fn render_pwle(
    haptic_data: &HapticData,
    render_settings: PwleRenderSettings,
) -> std::result::Result<PwleOutput, Error> {
    let envelopes = &haptic_data.signals.continuous.envelopes;
    let amp_envelope = &envelopes.amplitude;
    let freq_envelope = envelopes.frequency.as_deref().unwrap_or_default();

    if amp_envelope.len() < 2 {
        return Err(Error::InvalidHapticData(
            "Not enough amplitude points".to_string(),
        ));
    }

    let gain = render_settings.gain;
    let mut points = combined_points(amp_envelope, freq_envelope, gain);
    let mut transients: Vec<PwleTransient> = Vec::new();

    for bp in amp_envelope {
        if let Some(emphasis) = &bp.emphasis {
            transients.push(PwleTransient {
                amplitude: (emphasis.amplitude * gain).clamp(0.0, 1.0),
                time: duration_from_secs(bp.time)?,
            });
        }
    }

    // Ensure the envelope ends at 0 amplitude as required by the PWLE spec
    if let Some(last) = points.last()
        && last.amplitude > 0.0
    {
        points.push(TimedPoint {
            time: last.time,
            amplitude: 0.0,
            frequency: last.frequency,
        });
    }

    // Convert timed points to PWLE control points with durations
    let control_points = points
        .iter()
        .enumerate()
        .map(|(i, point)| {
            let duration = match i.checked_sub(1) {
                None => Ok(Duration::ZERO),
                Some(prev) => duration_from_secs((point.time - points[prev].time).max(0.0)),
            };
            duration.map(|duration| PwleControlPoint {
                amplitude: point.amplitude,
                frequency: point.frequency,
                duration,
            })
        })
        .collect::<std::result::Result<Vec<_>, Error>>()?;

    Ok(PwleOutput {
        control_points,
        transients,
    })
}

#[cfg(test)]
mod tests {
    use assert_approx_eq::assert_approx_eq;
    use haptic_data::test_utils::TestClip;
    use haptic_data::test_utils::amp_bp;
    use haptic_data::test_utils::emphasis_bp;
    use haptic_data::test_utils::freq_bp;

    use super::*;

    fn assert_duration_approx_eq(actual: Duration, expected_ms: f32) {
        assert_approx_eq!(actual.as_secs_f32() * 1000.0, expected_ms, 0.01);
    }

    #[test]
    fn simple_ramp() {
        let clip = TestClip {
            amplitude: &[amp_bp(0.0, 0.0), amp_bp(0.05, 1.0)],
            frequency: &[],
        };

        let output = render_pwle(&clip.into(), PwleRenderSettings::default()).unwrap();
        let points = &output.control_points;

        assert_eq!(points.len(), 3);
        assert_approx_eq!(points[0].amplitude, 0.0);
        assert_approx_eq!(points[0].frequency, 0.0);
        assert_duration_approx_eq(points[0].duration, 0.0);

        assert_approx_eq!(points[1].amplitude, 1.0);
        assert_approx_eq!(points[1].frequency, 0.0);
        assert_duration_approx_eq(points[1].duration, 50.0);

        // Trailing zero required by PWLE spec
        assert_approx_eq!(points[2].amplitude, 0.0);
        assert_duration_approx_eq(points[2].duration, 0.0);

        assert!(output.transients.is_empty());
    }

    #[test]
    fn with_frequency_envelope() {
        let clip = TestClip {
            amplitude: &[amp_bp(0.0, 0.0), amp_bp(0.5, 0.5), amp_bp(1.0, 1.0)],
            frequency: &[freq_bp(0.0, 0.0), freq_bp(1.0, 1.0)],
        };

        let output = render_pwle(&clip.into(), PwleRenderSettings::default()).unwrap();
        let points = &output.control_points;

        assert_eq!(points.len(), 4);

        assert_approx_eq!(points[0].amplitude, 0.0);
        assert_approx_eq!(points[0].frequency, 0.0);

        assert_approx_eq!(points[1].amplitude, 0.5);
        assert_approx_eq!(points[1].frequency, 0.5);
        assert_duration_approx_eq(points[1].duration, 500.0);

        assert_approx_eq!(points[2].amplitude, 1.0);
        assert_approx_eq!(points[2].frequency, 1.0);
        assert_duration_approx_eq(points[2].duration, 500.0);

        // Trailing zero required by PWLE spec
        assert_approx_eq!(points[3].amplitude, 0.0);
        assert_duration_approx_eq(points[3].duration, 0.0);

        assert!(output.transients.is_empty());
    }

    fn rendered(
        amplitude: &[AmplitudeBreakpoint],
        frequency: &[FrequencyBreakpoint],
    ) -> PwleOutput {
        let clip = TestClip {
            amplitude,
            frequency,
        };
        render_pwle(&clip.into(), PwleRenderSettings::default()).unwrap()
    }

    /// Duration in ms, amplitude and frequency of each control point
    fn control_points(output: &PwleOutput) -> Vec<(u64, f32, f32)> {
        let durations = output.control_point_durations_ms();
        let points = output.control_points.iter();
        points
            .zip(durations)
            .map(|(point, ms)| (ms, point.amplitude, point.frequency))
            .collect()
    }

    // https://github.com/basslet/haptics-sdk/issues/53
    #[test]
    fn a_frequency_change_between_two_amplitude_points_is_kept() {
        let output = rendered(
            &[amp_bp(0.0, 1.0), amp_bp(1.0, 1.0)],
            &[freq_bp(0.0, 0.0), freq_bp(0.5, 1.0), freq_bp(1.0, 0.0)],
        );
        assert_eq!(
            control_points(&output),
            [
                (0, 1.0, 0.0),
                (500, 1.0, 1.0),
                (500, 1.0, 0.0),
                (0, 0.0, 0.0)
            ]
        );
    }

    #[test]
    fn a_frequency_point_takes_its_amplitude_from_the_line_it_is_on() {
        let output = rendered(
            &[amp_bp(0.0, 0.0), amp_bp(1.0, 1.0), amp_bp(2.0, 0.0)],
            &[freq_bp(0.25, 0.5), freq_bp(1.5, 1.0)],
        );
        assert_eq!(
            control_points(&output),
            [
                (0, 0.0, 0.5),
                (250, 0.25, 0.5),
                (750, 1.0, 0.8),
                (500, 0.5, 1.0),
                (500, 0.0, 1.0)
            ]
        );
    }

    #[test]
    fn a_jump_keeps_the_order_of_its_two_points() {
        let steady = [amp_bp(0.0, 1.0), amp_bp(1.0, 0.0)];
        let jump = [freq_bp(0.0, 0.0), freq_bp(0.5, 0.25), freq_bp(0.5, 1.0)];
        assert_eq!(
            control_points(&rendered(&steady, &jump)),
            [
                (0, 1.0, 0.0),
                (500, 0.5, 0.25),
                (0, 0.5, 1.0),
                (500, 0.0, 1.0)
            ]
        );

        // With one amplitude point at that time, and with a jump of the amplitude there
        let peak = [amp_bp(0.0, 0.0), amp_bp(0.5, 1.0), amp_bp(1.0, 0.0)];
        assert_eq!(
            control_points(&rendered(&peak, &jump)),
            [
                (0, 0.0, 0.0),
                (500, 1.0, 0.25),
                (0, 1.0, 1.0),
                (500, 0.0, 1.0)
            ]
        );
        let drop = [
            amp_bp(0.0, 1.0),
            amp_bp(0.5, 1.0),
            amp_bp(0.5, 0.5),
            amp_bp(1.0, 0.0),
        ];
        assert_eq!(
            control_points(&rendered(&drop, &jump)),
            [
                (0, 1.0, 0.0),
                (500, 1.0, 0.25),
                (0, 0.5, 1.0),
                (500, 0.0, 1.0)
            ]
        );
    }

    #[test]
    fn frequency_points_outside_the_clip_add_no_point() {
        let output = rendered(
            &[amp_bp(1.0, 0.5), amp_bp(2.0, 0.0)],
            &[freq_bp(0.0, 0.0), freq_bp(4.0, 1.0)],
        );
        assert_eq!(control_points(&output), [(0, 0.5, 0.25), (1000, 0.0, 0.5)]);
    }

    #[test]
    fn a_frequency_point_gets_the_gain_and_the_silence_below_1_of_255() {
        let clip = TestClip {
            amplitude: &[amp_bp(0.0, 1.0), amp_bp(1.0, 0.0)],
            frequency: &[freq_bp(0.5, 0.0), freq_bp(0.995, 1.0)],
        };
        let output = render_pwle(&clip.into(), PwleRenderSettings { gain: 0.5 }).unwrap();
        let amplitudes: Vec<f32> = output.control_points.iter().map(|p| p.amplitude).collect();
        assert_eq!(amplitudes, [0.5, 0.25, 0.0, 0.0]);
    }

    // The Node binding takes a clip without validating it
    #[test]
    fn times_out_of_order_do_not_make_the_envelope_longer() {
        let backwards = [
            freq_bp(0.75, 0.0),
            freq_bp(0.75, 1.0),
            freq_bp(0.125, 0.0),
            freq_bp(0.0, 1.0),
        ];
        let output = rendered(&[amp_bp(0.0, 1.0), amp_bp(1.0, 0.0)], &backwards);
        assert_eq!(output.control_point_durations_ms(), [0, 750, 0, 250]);

        let amplitude = [amp_bp(0.0, 1.0), amp_bp(1.0, 1.0), amp_bp(0.5, 0.0)];
        let output = rendered(&amplitude, &[freq_bp(0.75, 0.0), freq_bp(2.0, 1.0)]);
        assert_eq!(output.control_point_durations_ms(), [0, 750, 250, 0]);
        assert_eq!(output.control_points[3].frequency, 0.0);
    }

    #[test]
    fn an_emphasis_is_counted_once_where_a_frequency_point_falls_on_it() {
        let output = rendered(
            &[
                amp_bp(0.0, 0.5),
                emphasis_bp(0.5, 0.5, 1.0, 0.0),
                amp_bp(1.0, 0.0),
            ],
            &[freq_bp(0.25, 0.0), freq_bp(0.5, 1.0), freq_bp(0.75, 0.0)],
        );
        assert_eq!(output.control_points.len(), 5);
        assert_eq!(output.transients.len(), 1);
        assert_duration_approx_eq(output.transients[0].time, 500.0);
    }

    #[test]
    fn gain_scales_amplitude() {
        let clip = TestClip {
            amplitude: &[amp_bp(0.0, 0.5), amp_bp(1.0, 1.0)],
            frequency: &[],
        };

        let output = render_pwle(&clip.into(), PwleRenderSettings { gain: 0.5 }).unwrap();
        let points = &output.control_points;

        assert_eq!(points.len(), 3);
        assert_approx_eq!(points[0].amplitude, 0.25);
        assert_approx_eq!(points[1].amplitude, 0.5);
        // Trailing zero required by PWLE spec
        assert_approx_eq!(points[2].amplitude, 0.0);
    }

    #[test]
    fn gain_clamps_amplitude() {
        let clip = TestClip {
            amplitude: &[amp_bp(0.0, 0.5), amp_bp(1.0, 1.0)],
            frequency: &[],
        };

        let output = render_pwle(&clip.into(), PwleRenderSettings { gain: 1.5 }).unwrap();
        let points = &output.control_points;

        assert_eq!(points.len(), 3);
        assert_approx_eq!(points[0].amplitude, 0.75);
        assert_approx_eq!(points[1].amplitude, 1.0);
        // Trailing zero required by PWLE spec
        assert_approx_eq!(points[2].amplitude, 0.0);
    }

    #[test]
    fn emphasis_produces_separate_transients() {
        let clip = TestClip {
            amplitude: &[
                amp_bp(0.0, 0.5),
                emphasis_bp(0.5, 0.5, 1.0, 0.0),
                amp_bp(1.0, 0.5),
            ],
            frequency: &[],
        };

        let output = render_pwle(&clip.into(), PwleRenderSettings::default()).unwrap();
        let points = &output.control_points;

        // 3 continuous breakpoints + 1 trailing zero = 4 control points
        // (no extra points inserted for emphasis)
        assert_eq!(points.len(), 4);
        assert_approx_eq!(points[0].amplitude, 0.5);
        assert_approx_eq!(points[1].amplitude, 0.5);
        assert_approx_eq!(points[2].amplitude, 0.5);
        assert_approx_eq!(points[3].amplitude, 0.0);

        // Transient is collected separately
        assert_eq!(output.transients.len(), 1);
        assert_approx_eq!(output.transients[0].amplitude, 1.0);
        assert_duration_approx_eq(output.transients[0].time, 500.0);
    }

    #[test]
    fn gain_scales_transient_amplitude() {
        let clip = TestClip {
            amplitude: &[
                amp_bp(0.0, 0.5),
                emphasis_bp(0.5, 0.5, 0.8, 0.0),
                amp_bp(1.0, 0.5),
            ],
            frequency: &[],
        };

        let output = render_pwle(&clip.into(), PwleRenderSettings { gain: 0.5 }).unwrap();

        assert_eq!(output.transients.len(), 1);
        assert_approx_eq!(output.transients[0].amplitude, 0.4);
    }

    #[test]
    fn ends_at_zero_amplitude() {
        // If the envelope already ends at 0, no extra point is added
        let clip = TestClip {
            amplitude: &[amp_bp(0.0, 0.0), amp_bp(0.5, 1.0), amp_bp(1.0, 0.0)],
            frequency: &[],
        };

        let output = render_pwle(&clip.into(), PwleRenderSettings::default()).unwrap();
        let points = &output.control_points;

        assert_eq!(points.len(), 3);
        assert_approx_eq!(points[0].amplitude, 0.0);
        assert_approx_eq!(points[1].amplitude, 1.0);
        assert_approx_eq!(points[2].amplitude, 0.0);
    }

    #[test]
    fn durations_ms_do_not_accumulate_rounding_errors() {
        // Every segment lasts 1.4 ms, which would truncate to 1 ms and drift by 0.4 ms per segment
        let clip = TestClip {
            amplitude: &[
                amp_bp(0.0, 0.0),
                amp_bp(0.0014, 0.5),
                amp_bp(0.0028, 0.5),
                amp_bp(0.0042, 0.5),
                amp_bp(0.0056, 0.0),
            ],
            frequency: &[],
        };

        let output = render_pwle(&clip.into(), PwleRenderSettings::default()).unwrap();
        let durations_ms = output.control_point_durations_ms();

        assert_eq!(durations_ms.len(), output.control_points.len());
        assert_eq!(
            durations_ms.iter().sum::<u64>(),
            6,
            "total should be the rounded 5.6 ms, not the 4 ms of truncated segments"
        );
    }

    #[test]
    fn negative_emphasis_time_is_an_error() {
        let clip = TestClip {
            amplitude: &[
                amp_bp(0.0, 0.5),
                emphasis_bp(-0.5, 0.5, 1.0, 0.0),
                amp_bp(1.0, 0.5),
            ],
            frequency: &[],
        };

        let result = render_pwle(&clip.into(), PwleRenderSettings::default());
        assert!(result.is_err());
    }

    #[test]
    fn insufficient_amplitude_points() {
        let clip = TestClip {
            amplitude: &[amp_bp(0.0, 0.5)],
            frequency: &[],
        };

        let result = render_pwle(&clip.into(), PwleRenderSettings::default());
        assert!(result.is_err());
    }

    // The system turns the motor off only at exactly 0, so what is below 1/255 has to be 0
    #[test]
    fn amplitude_below_1_of_255_is_zero() {
        let step = 1.0 / 255.0;
        let clip = TestClip {
            amplitude: &[
                amp_bp(0.0, step * 0.99),
                amp_bp(0.001, step),
                amp_bp(0.002, 0.0),
            ],
            frequency: &[],
        };

        let output = render_pwle(&clip.into(), PwleRenderSettings::default()).unwrap();
        let amplitudes: Vec<f32> = output.control_points.iter().map(|p| p.amplitude).collect();

        assert_eq!(amplitudes, [0.0, step, 0.0]);
    }

    // The limit applies to the amplitude after gain, and no closing point follows a zero
    #[test]
    fn amplitude_below_1_of_255_after_gain_ends_the_envelope() {
        let clip = TestClip {
            amplitude: &[amp_bp(0.0, 0.5), amp_bp(1.0, 1.5 / 255.0)],
            frequency: &[],
        };

        let output = render_pwle(&clip.into(), PwleRenderSettings { gain: 0.5 }).unwrap();

        assert_eq!(output.control_points.len(), 2);
        assert_eq!(output.control_points[1].amplitude, 0.0);
    }
}
