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
use haptic_dsp::lerp;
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
    /// The duration from the previous control point to this one: 0 for the first, and one or more
    /// whole milliseconds for every other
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
    pub fn control_point_durations_ms(&self) -> Vec<u64> {
        let durations = self.control_points.iter().map(|point| point.duration);
        durations.map(|it| it.as_millis() as u64).collect()
    }
}

fn duration_to_rounded_millis(duration: Duration) -> u64 {
    (duration.as_secs_f64() * 1000.0).round() as u64
}

fn duration_from_secs(seconds: f64) -> std::result::Result<Duration, Error> {
    Duration::try_from_secs_f64(seconds)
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

fn zero_if_silent(amplitude: f32) -> f32 {
    if amplitude < 1.0 / 255.0 {
        0.0
    } else {
        amplitude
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
/// back. An amplitude breakpoint whose time goes back is at the time of the one before it. Where both
/// curves have breakpoints at the same time, they are paired in their order.
fn combined_points(
    amp_envelope: &[AmplitudeBreakpoint],
    freq_envelope: &[FrequencyBreakpoint],
    gain: f32,
) -> Vec<TimedPoint> {
    let timed_point = |time: f32, amplitude: f32, frequency: f32| {
        let amplitude = zero_if_silent((amplitude * gain).clamp(0.0, 1.0));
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
        let time = points.last().map_or(bp.time, |last| bp.time.max(last.time));
        points.push(timed_point(time, bp.amplitude, frequency));
    }
    points
}

/// The points at the times an Android envelope takes: at most one in each whole millisecond
///
/// A point alone in its millisecond keeps its values. Several points in one, a jump included, become
/// one point with the values the curves have at exactly that millisecond, which for a jump on it are
/// those before the jump. The milliseconds before and after such a point get one too, unless they
/// have one: otherwise a steep edge after a long silence would become a slow rise.
fn one_point_per_ms(points: &[TimedPoint]) -> std::result::Result<Vec<PwleControlPoint>, Error> {
    let (Some(first), Some(last)) = (points.first(), points.last()) else {
        return Ok(Vec::new());
    };
    let to_ms = |point: &TimedPoint| {
        duration_from_secs(f64::from(point.time) - f64::from(first.time))
            .map(duration_to_rounded_millis)
    };
    // As f32, so that a point on a whole millisecond has this time, or one f32 step beside it in a
    // clip that starts after 0, where the start is rounded too
    let to_time = |ms: u64| ((f64::from(first.time) + ms as f64 / 1000.0) as f32).min(last.time);
    let last_ms = to_ms(last)?;

    let mut control_points = Vec::new();
    let mut previous: Option<u64> = None;
    let mut groups = points
        .chunk_by(|a, b| to_ms(a).ok() == to_ms(b).ok())
        .peekable();
    while let Some(group) = groups.next() {
        let ms = to_ms(&group[0])?;
        let next_ms = groups.peek().map(|next| to_ms(&next[0])).transpose()?;
        let to_write = match group {
            [_] => ms..=ms,
            _ => ms.saturating_sub(1)..=ms.saturating_add(1).min(last_ms),
        };
        for ms in to_write {
            if previous.is_some_and(|previous| ms <= previous) || next_ms == Some(ms) {
                continue;
            }
            let (amplitude, frequency) = match group {
                [alone] => (alone.amplitude, alone.frequency),
                _ => values_at(points, to_time(ms)),
            };
            control_points.push(PwleControlPoint {
                amplitude,
                frequency,
                duration: Duration::from_millis(ms - previous.unwrap_or(0)),
            });
            previous = Some(ms);
        }
    }
    Ok(control_points)
}

/// Amplitude and frequency at a time from the first to the last point; at a jump, those before it
///
/// Where no point is at the time, one that is an f32 step before it counts as being at it.
fn values_at(points: &[TimedPoint], time: f32) -> (f32, f32) {
    let next_at = |time: f32| points.partition_point(|point| point.time < time);
    for at in [time, time.next_down()] {
        let point = &points[next_at(at)];
        if point.time == at {
            return (point.amplitude, point.frequency);
        }
    }
    let next = next_at(time);
    let (a, b) = (&points[next - 1], &points[next]);
    let part = (time - a.time) / (b.time - a.time);
    (
        zero_if_silent(lerp(a.amplitude, b.amplitude, part)),
        lerp(a.frequency, b.frequency, part),
    )
}

/// Renders haptic data into PWLE control points and transients
///
/// Outputs a PWLE control point at the time of each amplitude breakpoint, and of each frequency
/// breakpoint within the amplitude envelope, with the other value interpolated. The times are whole
/// milliseconds after the first breakpoint, with one point in each at most, so breakpoints closer
/// than that are combined and a peak shorter than 1 ms can disappear. The first and the last point
/// are always 0.0: a clip that starts or ends above it rises from it within its first millisecond and
/// falls to it within its last one. Transient (emphasis) events are collected separately rather than
/// being emulated as amplitude curve spikes.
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
                time: duration_from_secs(bp.time.into())?,
            });
        }
    }

    // Ensure the envelope ends at 0 amplitude as required by the PWLE spec. It starts at 0 too, as
    // Android does by itself, so that an app can always skip the first point.
    let zero_at = |point: &TimedPoint| TimedPoint {
        amplitude: 0.0,
        ..*point
    };
    if let Some(start) = points.first().filter(|first| first.amplitude > 0.0) {
        points.insert(0, zero_at(start));
    }
    if let Some(end) = points.last().filter(|last| last.amplitude > 0.0) {
        points.push(zero_at(end));
    }

    let mut control_points = one_point_per_ms(&points)?;
    // The clip has no millisecond after its last one, so a jump to 0 there is a millisecond earlier
    if let Some(last) = control_points.last_mut() {
        last.amplitude = 0.0;
    }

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

        // Trailing zero required by PWLE spec
        assert_eq!(
            envelope(&output.control_points),
            [(0, 0.0, 0.0), (49, 0.98, 0.0), (50, 0.0, 0.0)]
        );

        assert!(output.transients.is_empty());
    }

    #[test]
    fn with_frequency_envelope() {
        let clip = TestClip {
            amplitude: &[amp_bp(0.0, 0.0), amp_bp(0.5, 0.5), amp_bp(1.0, 1.0)],
            frequency: &[freq_bp(0.0, 0.0), freq_bp(1.0, 1.0)],
        };

        let output = render_pwle(&clip.into(), PwleRenderSettings::default()).unwrap();

        // Trailing zero required by PWLE spec
        assert_eq!(
            envelope(&output.control_points),
            [
                (0, 0.0, 0.0),
                (500, 0.5, 0.5),
                (999, 0.999, 0.999),
                (1000, 0.0, 1.0)
            ]
        );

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

    /// Time in ms, amplitude and frequency of each control point, both to a thousandth
    fn envelope(control_points: &[PwleControlPoint]) -> Vec<(u64, f32, f32)> {
        let thousandths = |value: f32| (value * 1000.0).round() / 1000.0;
        let mut time = Duration::ZERO;
        control_points
            .iter()
            .map(|point| {
                time += point.duration;
                (
                    duration_to_rounded_millis(time),
                    thousandths(point.amplitude),
                    thousandths(point.frequency),
                )
            })
            .collect()
    }

    /// Time in ms and amplitude of each control point of a clip without a frequency curve
    fn amplitudes(amplitude: &[AmplitudeBreakpoint]) -> Vec<(u64, f32)> {
        let points = envelope(&rendered(amplitude, &[]).control_points);
        points.iter().map(|point| (point.0, point.1)).collect()
    }

    // The example of https://github.com/basslet/haptics-sdk/issues/62
    #[test]
    fn points_that_share_a_millisecond_become_one_on_the_curves() {
        let points = combined_points(
            &[amp_bp(0.0, 0.0), amp_bp(0.0009, 0.5), amp_bp(0.002, 1.0)],
            &[
                freq_bp(0.0, 1.0),
                freq_bp(0.0011, 0.8),
                freq_bp(0.0015, 1.0),
                freq_bp(0.0022, 0.3),
            ],
            1.0,
        );
        assert_eq!(
            envelope(&one_point_per_ms(&points).unwrap()),
            [(0, 0.0, 1.0), (1, 0.545, 0.818), (2, 1.0, 0.5)]
        );
    }

    #[test]
    fn a_steep_edge_after_a_long_silence_stays_steep() {
        assert_eq!(
            amplitudes(&[
                amp_bp(0.0, 0.0),
                amp_bp(0.4998, 0.0),
                amp_bp(0.5002, 1.0),
                amp_bp(0.6, 1.0),
                amp_bp(0.7, 0.0),
            ]),
            [
                (0, 0.0),
                (499, 0.0),
                (500, 0.5),
                (501, 1.0),
                (600, 1.0),
                (700, 0.0)
            ]
        );
    }

    // None of these times is a whole millisecond as an f32
    #[test]
    fn a_jump_has_its_first_value_on_its_millisecond_and_the_second_on_the_next() {
        for ms in [489, 491, 123_457] {
            let at = ms as f32 / 1000.0;
            assert_eq!(
                amplitudes(&[
                    amp_bp(0.0, 0.25),
                    amp_bp(at, 0.25),
                    amp_bp(at, 1.0),
                    amp_bp(at + 1.0, 1.0),
                    amp_bp(at + 2.0, 0.0),
                ]),
                [
                    (0, 0.0),
                    (1, 0.25),
                    (ms - 1, 0.25),
                    (ms, 0.25),
                    (ms + 1, 1.0),
                    (ms + 1000, 1.0),
                    (ms + 2000, 0.0)
                ]
            );
        }
    }

    #[test]
    fn two_crowded_milliseconds_side_by_side_get_one_point_each() {
        assert_eq!(
            amplitudes(&[
                amp_bp(0.0, 0.0),
                amp_bp(0.0099, 0.2),
                amp_bp(0.0101, 0.4),
                amp_bp(0.0108, 0.6),
                amp_bp(0.0112, 0.8),
                amp_bp(0.02, 0.0),
            ]),
            [
                (0, 0.0),
                (9, 0.182),
                (10, 0.3),
                (11, 0.7),
                (12, 0.727),
                (20, 0.0)
            ]
        );
    }

    #[test]
    fn a_crowded_first_or_last_millisecond_adds_nothing_outside_the_clip() {
        assert_eq!(
            amplitudes(&[
                amp_bp(0.0, 1.0),
                amp_bp(0.0003, 0.5),
                amp_bp(0.0096, 0.5),
                amp_bp(0.0103, 0.0),
            ]),
            [(0, 0.0), (1, 0.5), (9, 0.5), (10, 0.0)]
        );
    }

    #[test]
    fn every_envelope_starts_and_ends_at_zero() {
        let clips: [&[AmplitudeBreakpoint]; 7] = [
            &[amp_bp(0.0, 0.0), amp_bp(0.01, 0.0)],
            &[amp_bp(0.0, 0.5), amp_bp(0.01, 0.8)],
            // A jump at the start, and two points in the first and in the last millisecond
            &[amp_bp(0.0, 0.5), amp_bp(0.0, 1.0), amp_bp(0.01, 1.0)],
            &[
                amp_bp(0.0, 0.5),
                amp_bp(0.0003, 1.0),
                amp_bp(0.0098, 1.0),
                amp_bp(0.01, 0.5),
            ],
            // Later than 0, 1 ms long, and shorter than that
            &[amp_bp(0.1, 0.5), amp_bp(0.11, 0.8)],
            &[amp_bp(0.0, 0.5), amp_bp(0.001, 0.8)],
            &[amp_bp(0.0, 0.5), amp_bp(0.0004, 0.8)],
        ];
        for clip in clips {
            let output = rendered(clip, &[freq_bp(0.0, 0.25)]);
            let (first, last) = (&output.control_points[0], output.control_points.last());
            assert_eq!(
                (first.duration, first.amplitude, first.frequency),
                (Duration::ZERO, 0.0, 0.25)
            );
            assert_eq!(last.map(|last| last.amplitude), Some(0.0));
        }
    }

    #[test]
    fn a_clip_that_starts_above_zero_has_its_strength_after_a_millisecond() {
        assert_eq!(
            amplitudes(&[amp_bp(0.0, 0.5), amp_bp(0.01, 1.0), amp_bp(0.02, 0.0)]),
            [(0, 0.0), (1, 0.55), (10, 1.0), (20, 0.0)]
        );
    }

    #[test]
    fn the_last_millisecond_is_zero_and_the_one_before_keeps_the_strength() {
        let ends_at_half = [amp_bp(0.0, 0.5), amp_bp(0.01, 0.5)];
        let expected = [(0, 0.0), (1, 0.5), (9, 0.5), (10, 0.0)];
        assert_eq!(amplitudes(&ends_at_half), expected);

        let jumps_to_zero = [amp_bp(0.0, 0.5), amp_bp(0.01, 0.5), amp_bp(0.01, 0.0)];
        assert_eq!(amplitudes(&jumps_to_zero), expected);
    }

    #[test]
    fn a_clip_shorter_than_a_millisecond_is_not_made_longer() {
        assert_eq!(
            amplitudes(&[amp_bp(0.0, 0.5), amp_bp(0.0004, 1.0)]),
            [(0, 0.0)]
        );
        assert_eq!(
            amplitudes(&[amp_bp(0.0, 0.5), amp_bp(0.0007, 1.0)]),
            [(0, 0.0), (1, 0.0)]
        );
    }

    #[test]
    fn a_clip_that_starts_later_keeps_its_length() {
        assert_eq!(
            amplitudes(&[
                amp_bp(0.1004, 0.5),
                amp_bp(0.5004, 0.5),
                amp_bp(0.5004, 1.0),
                amp_bp(1.1, 1.0),
                amp_bp(1.1008, 0.0),
            ]),
            [
                (0, 0.0),
                (1, 0.5),
                (399, 0.5),
                (400, 0.5),
                (401, 1.0),
                (999, 1.0),
                (1000, 0.0)
            ]
        );
    }

    // As f32, 0.799 + 0.256 is one step after 1.055
    #[test]
    fn a_jump_is_on_its_millisecond_in_a_clip_that_starts_later() {
        assert_eq!(
            amplitudes(&[
                amp_bp(0.799, 0.0),
                amp_bp(1.055, 0.0),
                amp_bp(1.055, 1.0),
                amp_bp(1.555, 0.0),
            ]),
            [(0, 0.0), (255, 0.0), (256, 0.0), (257, 0.998), (756, 0.0)]
        );
    }

    #[test]
    fn a_point_on_a_millisecond_counts_before_one_an_f32_step_earlier() {
        assert_eq!(
            amplitudes(&[
                amp_bp(0.0, 0.0),
                amp_bp(100.5_f32.next_down(), 0.0),
                amp_bp(100.5, 1.0),
                amp_bp(101.0, 0.0),
            ])[2],
            (100_500, 1.0)
        );
    }

    // 10014.50014 ms long, which a subtraction as f32 makes 10014.4997
    #[test]
    fn the_length_of_a_clip_that_starts_later_is_rounded_once() {
        let points = amplitudes(&[amp_bp(0.829, 0.0), amp_bp(10.8435, 1.0)]);
        assert_eq!(points.last(), Some(&(10_015, 0.0)));
    }

    #[test]
    fn a_hit_at_the_start_has_its_strength_after_a_millisecond() {
        let clip = TestClip {
            amplitude: &[emphasis_bp(0.0, 0.4, 1.0, 0.5), amp_bp(0.1, 0.0)],
            frequency: &[],
        };
        let clip = haptic_data::write_emphasis_into_envelopes(clip.into());
        let output = render_pwle(&clip, PwleRenderSettings::default()).unwrap();
        let points = envelope(&output.control_points);
        assert_eq!(points[0], (0, 0.0, 0.99));
        assert_eq!((points[1].0, points[1].1), (1, 1.0));
        assert_eq!(points[2], (20, 1.0, 0.5));
    }

    #[test]
    fn a_point_read_off_the_curves_is_silent_below_1_of_255() {
        assert_eq!(
            amplitudes(&[
                amp_bp(0.0, 0.0),
                amp_bp(0.0098, 0.0),
                amp_bp(0.0102, 0.007),
                amp_bp(0.02, 0.0),
            ])[2],
            (10, 0.0)
        );
    }

    // https://github.com/basslet/haptics-sdk/issues/53
    #[test]
    fn a_frequency_change_between_two_amplitude_points_is_kept() {
        let output = rendered(
            &[amp_bp(0.0, 1.0), amp_bp(1.0, 1.0)],
            &[freq_bp(0.0, 0.0), freq_bp(0.5, 1.0), freq_bp(1.0, 0.0)],
        );
        assert_eq!(
            envelope(&output.control_points),
            [
                (0, 0.0, 0.0),
                (1, 1.0, 0.002),
                (500, 1.0, 1.0),
                (999, 1.0, 0.002),
                (1000, 0.0, 0.0)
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
            envelope(&output.control_points),
            [
                (0, 0.0, 0.5),
                (250, 0.25, 0.5),
                (1000, 1.0, 0.8),
                (1500, 0.5, 1.0),
                (2000, 0.0, 1.0)
            ]
        );
    }

    #[test]
    fn a_jump_keeps_the_order_of_its_two_points() {
        let steady = [amp_bp(0.0, 1.0), amp_bp(1.0, 0.0)];
        let jump = [freq_bp(0.0, 0.25), freq_bp(0.5, 0.25), freq_bp(0.5, 1.0)];
        assert_eq!(
            envelope(&rendered(&steady, &jump).control_points),
            [
                (0, 0.0, 0.25),
                (1, 0.999, 0.25),
                (499, 0.501, 0.25),
                (500, 0.5, 0.25),
                (501, 0.499, 1.0),
                (1000, 0.0, 1.0)
            ]
        );

        // With one amplitude point at that time, and with a jump of the amplitude there
        let peak = [amp_bp(0.0, 0.0), amp_bp(0.5, 1.0), amp_bp(1.0, 0.0)];
        assert_eq!(
            envelope(&rendered(&peak, &jump).control_points),
            [
                (0, 0.0, 0.25),
                (499, 0.998, 0.25),
                (500, 1.0, 0.25),
                (501, 0.998, 1.0),
                (1000, 0.0, 1.0)
            ]
        );
        let drop = [
            amp_bp(0.0, 1.0),
            amp_bp(0.5, 1.0),
            amp_bp(0.5, 0.5),
            amp_bp(1.0, 0.0),
        ];
        assert_eq!(
            envelope(&rendered(&drop, &jump).control_points),
            [
                (0, 0.0, 0.25),
                (1, 1.0, 0.25),
                (499, 1.0, 0.25),
                (500, 1.0, 0.25),
                (501, 0.499, 1.0),
                (1000, 0.0, 1.0)
            ]
        );
    }

    #[test]
    fn frequency_points_outside_the_clip_add_no_point() {
        let output = rendered(
            &[amp_bp(1.0, 0.5), amp_bp(2.0, 0.0)],
            &[freq_bp(0.0, 0.0), freq_bp(4.0, 1.0)],
        );
        assert_eq!(
            envelope(&output.control_points),
            [(0, 0.0, 0.25), (1, 0.499, 0.25), (1000, 0.0, 0.5)]
        );
    }

    #[test]
    fn a_frequency_point_gets_the_gain_and_the_silence_below_1_of_255() {
        let clip = TestClip {
            amplitude: &[amp_bp(0.0, 1.0), amp_bp(1.0, 0.0)],
            frequency: &[freq_bp(0.5, 0.0), freq_bp(0.995, 1.0)],
        };
        let output = render_pwle(&clip.into(), PwleRenderSettings { gain: 0.5 }).unwrap();
        let amplitudes: Vec<f32> = output.control_points.iter().map(|p| p.amplitude).collect();
        assert_eq!(amplitudes, [0.0, 0.4995, 0.25, 0.0, 0.0]);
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
        assert_eq!(output.control_point_durations_ms(), [0, 1, 748, 1, 1, 249]);

        let amplitude = [amp_bp(0.0, 1.0), amp_bp(1.0, 1.0), amp_bp(0.5, 0.0)];
        let frequency = [freq_bp(0.75, 0.0), freq_bp(2.0, 1.0)];
        let output = rendered(&amplitude, &frequency);
        assert_eq!(output.control_point_durations_ms(), [0, 1, 749, 249, 1]);
        let points = combined_points(&amplitude, &frequency, 1.0);
        assert_eq!((points[3].time, points[3].frequency), (1.0, 0.0));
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
        assert_eq!(output.control_points.len(), 6);
        assert_eq!(output.transients.len(), 1);
        assert_duration_approx_eq(output.transients[0].time, 500.0);
    }

    #[test]
    fn gain_scales_amplitude() {
        let clip = TestClip {
            amplitude: &[
                amp_bp(0.0, 0.0),
                amp_bp(0.25, 0.5),
                amp_bp(0.5, 1.0),
                amp_bp(1.0, 0.0),
            ],
            frequency: &[],
        };

        let output = render_pwle(&clip.into(), PwleRenderSettings { gain: 0.5 }).unwrap();
        let points = &output.control_points;

        assert_eq!(points.len(), 4);
        assert_approx_eq!(points[1].amplitude, 0.25);
        assert_approx_eq!(points[2].amplitude, 0.5);
        // Trailing zero required by PWLE spec
        assert_approx_eq!(points[3].amplitude, 0.0);
    }

    #[test]
    fn gain_clamps_amplitude() {
        let clip = TestClip {
            amplitude: &[
                amp_bp(0.0, 0.0),
                amp_bp(0.25, 0.5),
                amp_bp(0.5, 1.0),
                amp_bp(1.0, 0.0),
            ],
            frequency: &[],
        };

        let output = render_pwle(&clip.into(), PwleRenderSettings { gain: 1.5 }).unwrap();
        let points = &output.control_points;

        assert_eq!(points.len(), 4);
        assert_approx_eq!(points[1].amplitude, 0.75);
        assert_approx_eq!(points[2].amplitude, 1.0);
        // Trailing zero required by PWLE spec
        assert_approx_eq!(points[3].amplitude, 0.0);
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

        // 3 continuous breakpoints + a zero at the start and at the end = 5 control points
        // (no extra points inserted for emphasis)
        assert_eq!(points.len(), 5);
        assert_approx_eq!(points[0].amplitude, 0.0);
        assert_approx_eq!(points[1].amplitude, 0.5);
        assert_approx_eq!(points[2].amplitude, 0.5);
        assert_approx_eq!(points[3].amplitude, 0.5);
        assert_approx_eq!(points[4].amplitude, 0.0);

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

        assert_eq!(output.control_points.len(), 3);
        assert_eq!(output.control_points[2].amplitude, 0.0);
    }
}
