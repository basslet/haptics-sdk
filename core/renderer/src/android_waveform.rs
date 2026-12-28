// Copyright (c) Meta Platforms, Inc. and affiliates.
//
// This source code is licensed under the MIT license found in the
// LICENSE file in the root directory of this source tree.

use std::cmp::max;
use std::cmp::min;
use std::time::Duration;

use haptic_data::HapticData;
use haptic_data::v1::AmplitudeBreakpoint;
use itertools::Itertools;
use serde::Deserialize;
use serde::Serialize;
use typeshare::typeshare;

use crate::Acf;
use crate::ContinuousOscillatorSettings;
use crate::EmphasisFrequencySettings;
use crate::EmphasisOscillatorSettings;
use crate::EmphasisShape;
use crate::RenderMode;
use crate::StreamingEvent;
use crate::StreamingEventReader;
use crate::StreamingEventType;
use crate::StreamingRenderer;
use crate::error::Error;

/// The rendered Android waveform, in exactly the format expected by the Android API
/// VibrationEffect::createWaveform()
///
/// See <https://developer.android.com/reference/android/os/VibrationEffect#createWaveform(long[],%20int[],%20int)>
/// for more details.
///
/// Silence is written as 1, not 0, because 0 turns the motor off, and the motor then stays busy for
/// a while, in which it loses the start of what comes next. A silence of 80 ms or more is written
/// as 0, because the motor audibly hums at 1.
pub struct Waveform {
    /// The amplitude of each sample, in the range [0, 255]. Anything below 2/255, silence included,
    /// is 0 where such samples follow each other for 80 ms or longer in total, and 1 otherwise. The
    /// start and the end of the waveform are not joined: a silence that continues from the end into
    /// the start when the waveform is repeated counts as two.
    pub amplitudes: Vec<i32>,
    /// The duration of each amplitude value, in milliseconds
    pub timings_ms: Vec<i64>,
}

/// Settings for rendering haptic data into an Android waveform
///
/// No setting changes how silence is written, see [Waveform].
#[derive(Clone, Copy, Deserialize, Serialize)]
#[typeshare]
pub struct WaveformRenderSettings {
    /// The gain, overriding the gain in the ACF
    pub gain: f32,
    /// The duration of each sample
    pub sample_duration: Duration,
    /// The minimum and maximum duration of an emphasis. The actual duration of the emphasis depends
    /// on the emphasis frequency: At frequency 0.0, the minimum duration is used, and at frequency
    /// 1.0, the maximum duration is used. Between those values there is linear interpolation.
    /// These values override the corresponding values in the ACF.
    pub min_emphasis_duration: Duration,
    /// See min_emphasis_duration
    pub max_emphasis_duration: Duration,
    /// The ducking of the continous envelope [0.0 - 1.0], overriding the value from the ACF
    pub emphasis_ducking: f32,
}

impl Default for WaveformRenderSettings {
    fn default() -> Self {
        Self {
            gain: ANDROID_ACF.continuous.gain,
            sample_duration: Duration::from_millis(10),
            min_emphasis_duration: Duration::from_secs_f32(
                ANDROID_ACF.emphasis.frequency_min.duration_ms / 1000.0,
            ),
            max_emphasis_duration: Duration::from_secs_f32(
                ANDROID_ACF.emphasis.frequency_max.duration_ms / 1000.0,
            ),
            emphasis_ducking: ANDROID_ACF.continuous.emphasis_ducking,
        }
    }
}

/// This is a hardcoded constant instead of
/// json5::from_str(include_str!("../acfs/AndroidWaveform.acf")), to avoid the json5 dependency.
/// The json5 dependency adds more than 100kb extra to the Twilight Android APK size.
pub(crate) const ANDROID_ACF: Acf = Acf {
    continuous: ContinuousOscillatorSettings {
        gain: 1.0,
        emphasis_ducking: 0.5,
        frequency_min: 55.0,
        frequency_max: 200.0,
    },
    emphasis: EmphasisOscillatorSettings {
        gain: 1.0,
        fade_out_percent: 0.0,
        frequency_min: EmphasisFrequencySettings {
            output_frequency: 55.0,
            duration_ms: 36.4,
            shape: EmphasisShape::Sine,
        },
        frequency_max: EmphasisFrequencySettings {
            output_frequency: 165.0,
            duration_ms: 12.1,
            shape: EmphasisShape::Square,
        },
    },
};

/// The shortest silence in which the motor is turned off. At an amplitude of 1 it audibly hums, but
/// once turned off it stays busy for about 65 ms (62 to 77 measured), in which the start of the next
/// vibration is lost.
const MOTOR_OFF_FROM_MS: i64 = 80;

/// Sets every run of 1s that lasts [MOTOR_OFF_FROM_MS] or longer to 0
fn switch_off_in_silence(amplitudes: &mut [i32], timings_ms: &[i64]) {
    let mut start = 0;
    for run in amplitudes.chunk_by_mut(|a, b| *a == 1 && *b == 1) {
        let end = start + run.len();
        if run[0] == 1 && timings_ms[start..end].iter().sum::<i64>() >= MOTOR_OFF_FROM_MS {
            run.fill(0);
        }
        start = end;
    }
}

/// [ANDROID_ACF] with the render settings applied
fn acf_for(render_settings: &WaveformRenderSettings) -> Acf {
    let mut acf = ANDROID_ACF.clone();
    acf.continuous.gain = render_settings.gain;
    acf.emphasis.gain = render_settings.gain;
    acf.emphasis.frequency_min.duration_ms =
        render_settings.min_emphasis_duration.as_secs_f32() * 1000.0;
    acf.emphasis.frequency_max.duration_ms =
        render_settings.max_emphasis_duration.as_secs_f32() * 1000.0;
    acf.continuous.emphasis_ducking = render_settings.emphasis_ducking;
    acf
}

/// The last emphasis, if no sample comes after it, as an event that starts its length earlier
///
/// But a sample after the emphasis before it, because the renderer plays one at a time. If no
/// sample is left for it then, there is none.
fn late_emphasis(
    amp_envelope: &[AmplitudeBreakpoint],
    settings: &EmphasisOscillatorSettings,
    sample_duration: f32,
    sample_count: f32,
) -> Option<StreamingEvent> {
    let last_sample_time = sample_duration * (sample_count - 1.0);
    let mut emphases = amp_envelope.iter().rev().filter_map(|point| {
        let emphasis = point.emphasis.filter(|emphasis| emphasis.amplitude > 0.0)?;
        Some((point.time, emphasis))
    });
    let (time, emphasis) = emphases.next().filter(|last| last.0 > last_sample_time)?;
    let earliest = match emphases.find(|before| before.0 <= last_sample_time) {
        // The sample after the one it starts on, compared as the renderer does
        Some(before) => (0..sample_count as u32)
            .map(|sample| sample_duration * sample as f32)
            .filter(|sample_time| *sample_time >= before.0)
            .nth(1)?,
        None => 0.0,
    };
    let shortest = settings.frequency_min.duration_ms;
    let longest = settings.frequency_max.duration_ms;
    let length_ms = shortest + emphasis.frequency * (longest - shortest);
    let start = (time - length_ms / 1000.0).max(earliest);
    (start <= last_sample_time).then_some(StreamingEvent {
        time: start,
        event: StreamingEventType::Emphasis {
            amplitude: emphasis.amplitude,
            frequency: emphasis.frequency,
        },
    })
}

/// Renders haptic data into an Android waveform
pub fn render_waveform(
    haptic_data: &HapticData,
    render_settings: WaveformRenderSettings,
) -> std::result::Result<Waveform, Error> {
    let sample_duration = render_settings.sample_duration.as_secs_f32();
    let sample_rate = 1.0 / sample_duration;

    let acf = acf_for(&render_settings);

    let amp_envelope = &haptic_data.signals.continuous.envelopes.amplitude;
    let clip_duration = match (amp_envelope.first(), amp_envelope.last()) {
        (Some(first), Some(last)) => last.time - first.time,
        _ => {
            // Shouldn't get here due to previous validation
            return Err(Error::InvalidHapticData(
                "Not enough amplitude points".to_string(),
            ));
        }
    };
    let sample_count = (clip_duration * sample_rate).ceil();

    let mut amplitudes: Vec<i32> = Vec::with_capacity(sample_count as usize);
    let mut timings_ms: Vec<i64> = Vec::with_capacity(sample_count as usize);
    let late = late_emphasis(amp_envelope, &acf.emphasis, sample_duration, sample_count);
    let mut events = StreamingEventReader::new(haptic_data)
        .merge_by(late, |a, b| a.time <= b.time)
        .peekable();
    let mut renderer = StreamingRenderer::new(acf, sample_rate, RenderMode::AmpCurve);

    let mut samples_processed = 0.0;
    while samples_processed < sample_count {
        let current_time = sample_duration * samples_processed;
        let remaining_time = clip_duration - current_time;

        let sample_f32 = renderer.process(current_time, &mut events);
        // 0 is left to switch_off_in_silence, as it turns the motor off.
        let sample_i32 = max((sample_f32 * 255.0) as i32, 1);
        // Prevent values higher than 255, which will make Android reject the waveform. This can
        // happen due to renderer bug where on a clip with an amplitude envelope at 1.0, a emphasis
        // event at the wrong place can cause the engine to produce PCM sample outside of the range [-1, 1].
        let sample_i32 = min(sample_i32, 255);
        let sample_duration_ms = min(
            (sample_duration * 1000.0) as i64,
            (remaining_time * 1000.0).round() as i64,
        );
        amplitudes.push(sample_i32);
        timings_ms.push(sample_duration_ms);

        samples_processed += 1.0;
    }

    switch_off_in_silence(&mut amplitudes, &timings_ms);

    Ok(Waveform {
        amplitudes,
        timings_ms,
    })
}

#[cfg(test)]
mod tests {
    use haptic_data::test_utils::TestClip;
    use haptic_data::test_utils::amp_bp;
    use haptic_data::test_utils::emphasis_bp;

    use super::*;

    // Check that for a 3s clip and a sample duration of 1s, 3 samples of 1s duration each are
    // produced (and not 4, which would be an off-by-one error)
    #[test]
    fn long_sample_duration() {
        let clip = TestClip {
            amplitude: &[amp_bp(0.0, 0.0), amp_bp(3.0, 1.0)],
            frequency: &[],
        };

        let waveform = render_waveform(
            &clip.into(),
            WaveformRenderSettings {
                gain: 1.0,
                sample_duration: Duration::from_millis(1000),
                ..Default::default()
            },
        )
        .unwrap();

        let expected_timings = vec![1000, 1000, 1000];
        let expected_amplitudes = vec![0, 127, 255];
        assert_eq!(expected_timings, waveform.timings_ms);
        assert_eq!(expected_amplitudes, waveform.amplitudes);
    }

    // Clip duration is 3.5s, and sample duration is 1s. Last sample should only be 500ms long.
    #[test]
    fn clip_duration_not_multiple_of_sample_duration() {
        let clip = TestClip {
            amplitude: &[amp_bp(0.0, 0.0), amp_bp(3.5, 1.0)],
            frequency: &[],
        };

        let waveform = render_waveform(
            &clip.into(),
            WaveformRenderSettings {
                gain: 1.0,
                sample_duration: Duration::from_millis(1000),
                ..Default::default()
            },
        )
        .unwrap();

        let expected_timings = vec![1000, 1000, 1000, 500];
        let expected_amplitudes = vec![0, 101, 204, 255];
        assert_eq!(expected_timings, waveform.timings_ms);
        assert_eq!(expected_amplitudes, waveform.amplitudes);
    }

    // Checks that amplitude values never exceed 255, even with gain 1.0 and emphasis
    #[test]
    fn max_amplitude() {
        let clip = TestClip {
            amplitude: &[emphasis_bp(0.0, 1.0, 1.0, 1.0), amp_bp(0.05, 1.0)],
            frequency: &[],
        };

        let waveform = render_waveform(
            &clip.into(),
            WaveformRenderSettings {
                gain: 1.0,
                sample_duration: Duration::from_millis(5),
                ..Default::default()
            },
        )
        .unwrap();

        assert!(waveform.amplitudes.iter().all(|&amp| amp <= 255));

        let expected_timings = vec![5, 5, 5, 5, 5, 5, 5, 5, 5, 5];
        let expected_amplitudes = vec![255, 255, 255, 255, 255, 255, 255, 255, 255, 255];
        assert_eq!(expected_timings, waveform.timings_ms);
        assert_eq!(expected_amplitudes, waveform.amplitudes);
    }

    // Verifies that setting a gain scales both the continuous and emphasis amplitudes
    #[test]
    fn gain_scales_amplitude() {
        let clip = TestClip {
            amplitude: &[
                amp_bp(0.0, 1.0),
                emphasis_bp(0.5, 1.0, 1.0, 1.0),
                amp_bp(1.0, 1.0),
            ],
            frequency: &[],
        };

        let waveform = render_waveform(
            &clip.into(),
            WaveformRenderSettings {
                gain: 0.1,
                sample_duration: Duration::from_millis(10),
                ..Default::default()
            },
        )
        .unwrap();

        // We should see a maximum of 0.2 (continuous and emphasis added together)
        let max_allowed = (0.2 * 255.0) as i32;
        assert!(waveform.amplitudes.iter().all(|&amp| amp <= max_allowed));
    }

    // Also an emphasis that no sample comes after, though it is not quite on the last instant
    #[test]
    fn an_emphasis_on_the_last_instant_is_played() {
        for time in [0.2, 0.19999] {
            let clip = TestClip {
                amplitude: &[amp_bp(0.0, 0.2), emphasis_bp(time, 0.2, 1.0, 0.0)],
                frequency: &[],
            };
            let waveform =
                render_waveform(&clip.into(), WaveformRenderSettings::default()).unwrap();
            // 36 ms long, so it takes the last 3 samples of 10 ms
            assert_eq!(waveform.amplitudes[..17], [51; 17], "{time}");
            assert_eq!(waveform.amplitudes[17..], [255; 3], "{time}");
        }
    }

    #[test]
    fn an_emphasis_on_the_last_instant_leaves_the_one_before() {
        let last_samples = |first, second| {
            let clip = TestClip {
                amplitude: &[amp_bp(0.0, 0.0), first, second],
                frequency: &[],
            };
            let waveform =
                render_waveform(&clip.into(), WaveformRenderSettings::default()).unwrap();
            waveform.amplitudes[17..].to_vec()
        };
        // The stronger one before it would be cut off at once
        let loud = last_samples(
            emphasis_bp(0.161, 0.0, 1.0, 0.0),
            emphasis_bp(0.2, 0.0, 0.3, 0.0),
        );
        assert_eq!(loud[0], 255);
        assert!(loud[2] < 100, "{loud:?}");
        // They would play in the wrong order
        let rising = last_samples(
            emphasis_bp(0.175, 0.0, 0.6, 0.0),
            emphasis_bp(0.2, 0.0, 1.0, 0.0),
        );
        assert!(rising[1] > 100 && rising[1] < 200, "{rising:?}");
        assert_eq!(rising[2], 255);
        // No sample is left for it
        let full = last_samples(
            emphasis_bp(0.185, 0.0, 0.6, 0.0),
            emphasis_bp(0.2, 0.0, 1.0, 0.0),
        );
        assert!(full[2] > 100 && full[2] < 200, "{full:?}");
    }

    // In f32, a time plus the length of a sample can lie just before or after the next sample
    #[test]
    fn rounding_loses_neither_the_last_emphasis_nor_the_one_before() {
        for (first, second) in [(0.19, 0.21), (0.3, 0.33)] {
            let clip = TestClip {
                amplitude: &[
                    amp_bp(0.0, 0.0),
                    emphasis_bp(first, 0.0, 0.5, 0.0),
                    emphasis_bp(second, 0.0, 1.0, 0.0),
                ],
                frequency: &[],
            };
            let waveform =
                render_waveform(&clip.into(), WaveformRenderSettings::default()).unwrap();
            for strength in [127, 255] {
                assert!(
                    waveform.amplitudes.contains(&strength),
                    "{first} {strength}"
                );
            }
        }
    }

    fn switched_off(amplitudes: &[i32], timings_ms: &[i64]) -> Vec<i32> {
        let mut amplitudes = amplitudes.to_vec();
        switch_off_in_silence(&mut amplitudes, timings_ms);
        amplitudes
    }

    #[test]
    fn silence_of_80_ms_switches_the_motor_off_and_79_ms_does_not() {
        assert_eq!(switched_off(&[9, 1, 9], &[10, 79, 10]), [9, 1, 9]);
        assert_eq!(switched_off(&[9, 1, 9], &[10, 80, 10]), [9, 0, 9]);
    }

    // The length of a run is the sum of its samples, the last of which may be shorter
    #[test]
    fn silence_is_measured_over_the_whole_run() {
        let mut timings = [10; 8];
        assert_eq!(switched_off(&[1; 8], &timings), [0; 8]);
        timings[7] = 9;
        assert_eq!(switched_off(&[1; 8], &timings), [1; 8]);
        // Two short runs don't add up across a sample that is felt
        assert_eq!(switched_off(&[1, 2, 1], &[40, 10, 40]), [1, 2, 1]);
    }

    // The start and the end are not joined, as for a clip that repeats
    #[test]
    fn silence_at_start_and_end() {
        assert_eq!(switched_off(&[1, 9, 1], &[80, 10, 80]), [0, 9, 0]);
        assert_eq!(switched_off(&[1, 9, 1], &[40, 10, 40]), [1, 9, 1]);
    }

    // Anything below 2 of 255 counts as silence, and keeps its number of samples and their lengths
    #[test]
    fn rendered_silence_switches_the_motor_off() {
        let render = |amplitude: f32, seconds: f32| {
            let clip = TestClip {
                amplitude: &[amp_bp(0.0, amplitude), amp_bp(seconds, amplitude)],
                frequency: &[],
            };
            render_waveform(&clip.into(), WaveformRenderSettings::default()).unwrap()
        };

        for (amplitude, expected) in [(0.0, 0), (1.5 / 255.0, 0), (2.5 / 255.0, 2)] {
            let waveform = render(amplitude, 0.2);
            assert_eq!(
                waveform.amplitudes,
                vec![expected; waveform.timings_ms.len()]
            );
            assert_eq!(waveform.timings_ms.iter().sum::<i64>(), 200);
        }

        // The limit itself, and just too short for it
        assert_eq!(render(0.0, 0.08).amplitudes, [0; 8]);
        assert_eq!(render(0.0, 0.07).amplitudes, [1; 7]);
    }
}
