// SPDX-License-Identifier: MIT

//! Emphasis written into the envelopes, for players that have no transients

use crate::Breakpoint;
use crate::HapticData;
use crate::interpolate_breakpoints;
use crate::v1::Emphasis;

// The numbers of a hit were chosen by a maintainer by feel on a Pixel 10, haptics-studio#193.
// Times are whole microseconds, so that points that belong together share their time.

/// Length of a hit by its emphasis frequency: dull, standard and sharp
const DULL_US: i64 = 30_000;
const STANDARD_US: i64 = 20_000;
const SHARP_US: i64 = 15_000;
/// The silence before a hit, its edge included
const SILENCE_US: i64 = 10_000;
/// How long the step into or out of the silence or a hit takes
const EDGE_US: i64 = 1_000;
/// A hit has the strength `WEAKEST + (1 - WEAKEST) * emphasis amplitude`
const WEAKEST: f32 = 0.75;
/// Every hit sweeps down over its length. 0.99, because a Pixel 10 with Android 16 plays nothing
/// of an envelope that reaches 1.0 (haptics-studio#179).
const SWEEP_FROM: f32 = 0.99;
const SWEEP_TO: f32 = 0.5;

struct Hit {
    /// Where the clip has it
    time: i64,
    /// Where it plays, which is earlier close to the end
    start: i64,
    length: i64,
    strength: f32,
}

/// A point to write into both curves
struct Point {
    at: i64,
    /// Amplitude and frequency, or None for what the clip's own curves have at that time
    value: Option<[f32; 2]>,
}

/// Writes each emphasis of a clip into its amplitude and frequency curve, and removes the emphasis
///
/// Call this before rendering an envelope for a player that cannot play transients, such as
/// Android's envelope effects. Not for a player that plays emphasis itself, which would lose it.
/// This stands in for transients inside an Android envelope, and can be left out once Android plays
/// them.
///
/// An emphasis of strength above 0 becomes a short hit after a short silence, with a frequency
/// sweep. The clip keeps its first and last time, so a hit close to the end starts earlier. Hits
/// close to each other are shortened, and those that start within 1 ms become the stronger one.
/// Outside the hits both curves stay as they are; where the clip has no frequency curve, the one
/// that is added has the frequency 0. A clip without emphasis above 0 only loses its emphasis
/// marks, so a second call changes nothing.
pub fn write_emphasis_into_envelopes(mut clip: HapticData) -> HapticData {
    let envelopes = &mut clip.signals.continuous.envelopes;
    let amplitude = &mut envelopes.amplitude;
    let (Some(first), Some(last)) = (amplitude.first(), amplitude.last()) else {
        return clip;
    };
    let ends = [first.time, last.time];
    let [first, end] = ends.map(microseconds);

    let mut hits = hits(
        amplitude.iter().filter_map(|p| Some((p.time, p.emphasis?))),
        first,
        end,
    );
    shorten(&mut hits, end);
    let stretches = stretches(&hits, first, end);
    let seconds = |at: i64| match at {
        _ if at == first => ends[0],
        _ if at == end => ends[1],
        _ => (at as f64 / 1e6) as f32,
    };

    *amplitude = rewrite(amplitude, &stretches, 0, seconds);
    amplitude.iter_mut().for_each(|p| p.emphasis = None);
    if !hits.is_empty() {
        let frequency = envelopes.frequency.as_deref().unwrap_or_default();
        envelopes.frequency = Some(rewrite(frequency, &stretches, 1, seconds));
    }
    clip
}

fn microseconds(seconds: f32) -> i64 {
    // The limit keeps sums of times that were not validated from overflowing
    (f64::from(seconds) * 1e6).round().clamp(-1e15, 1e15) as i64
}

fn length(frequency: f32) -> i64 {
    let (from, to, part) = if frequency <= 0.5 {
        (DULL_US, STANDARD_US, frequency * 2.0)
    } else {
        (STANDARD_US, SHARP_US, frequency * 2.0 - 1.0)
    };
    from + (f64::from(part.clamp(0.0, 1.0)) * (to - from) as f64).round() as i64
}

/// The hits in the order of their starts, each early enough to fit before the end
///
/// One that follows another goes back no further than half of the time from that one to the end, so
/// that both are played. Those within an edge of each other are one, with the stronger strength and
/// its length.
fn hits(emphases: impl Iterator<Item = (f32, Emphasis)>, first: i64, end: i64) -> Vec<Hit> {
    let mut hits: Vec<Hit> = Vec::new();
    for (time, emphasis) in emphases.filter(|(_, e)| e.amplitude > 0.0) {
        let mut time = microseconds(time);
        let mut length = length(emphasis.frequency);
        let mut strength = WEAKEST + (1.0 - WEAKEST) * emphasis.amplitude.min(1.0);
        loop {
            let half = hits.last().map_or(first, |last| (last.start + end) / 2);
            let start = time.min((end - length - EDGE_US).max(half)).max(first);
            let Some(last) =
                hits.pop_if(|last| time - last.time <= EDGE_US || start - last.start <= EDGE_US)
            else {
                hits.push(Hit {
                    time,
                    start,
                    length,
                    strength,
                });
                break;
            };
            time = time.min(last.time);
            if last.strength > strength {
                (strength, length) = (last.strength, last.length);
            }
        }
    }
    hits
}

/// Cuts a hit short where the next one is close: first the hit, down to half of the time between
/// their starts, and the silence has what is left. In a clip shorter than a hit, it fits the clip.
fn shorten(hits: &mut [Hit], end: i64) {
    let mut next: Option<i64> = None;
    for hit in hits.iter_mut().rev() {
        let room = end - hit.start;
        hit.length = hit.length.min((room - EDGE_US).max(room / 2)).max(0);
        if let Some(next) = next {
            let apart = next - hit.start;
            hit.length = hit
                .length
                .min((apart - SILENCE_US - EDGE_US).max(apart / 2));
        }
        next = Some(hit.start);
    }
}

/// The points to write, in stretches that replace what the clip has from their first to their last
fn stretches(hits: &[Hit], first: i64, end: i64) -> Vec<Vec<Point>> {
    let own = |at| Point { at, value: None };
    let set = |at, amplitude, frequency| Point {
        at,
        value: Some([amplitude, frequency]),
    };
    let mut stretches: Vec<Vec<Point>> = Vec::new();
    // The earliest time at which the next silence can start
    let mut free = first;
    for hit in hits {
        let silence = (hit.start - SILENCE_US).max(free);
        let quiet_to = hit.start - EDGE_US;
        let opening = (silence - EDGE_US).max(first);
        match stretches.last_mut() {
            // Far enough from the hit before for the clip's own curves to come back
            Some(stretch) if opening >= free => {
                stretch.push(own(free));
                stretches.push(vec![own(opening)]);
            }
            Some(_) => {}
            None if hit.start > first && (silence > first || silence > quiet_to) => {
                stretches.push(vec![own(opening)]);
            }
            None => stretches.push(Vec::new()),
        }
        let Some(stretch) = stretches.last_mut() else {
            continue;
        };
        if silence < quiet_to {
            stretch.push(set(silence, 0.0, SWEEP_FROM));
        }
        if silence <= quiet_to {
            stretch.push(set(quiet_to, 0.0, SWEEP_FROM));
        }
        stretch.push(set(hit.start, hit.strength, SWEEP_FROM));
        stretch.push(set(hit.start + hit.length, hit.strength, SWEEP_TO));
        free = hit.start + hit.length + EDGE_US;
    }
    if let (Some(stretch), Some(hit)) = (stretches.last_mut(), hits.last())
        && free.min(end) > hit.start + hit.length
    {
        stretch.push(own(free.min(end)));
    }
    stretches
}

/// Whether a stretch replaces what the clip has at a time
///
/// In seconds, as the written points: from 16 s on, times of different microseconds can be one.
fn replaces(stretch: &[Point], at: f32, seconds: impl Fn(i64) -> f32) -> bool {
    let (Some(from), Some(to)) = (stretch.first(), stretch.last()) else {
        return false;
    };
    let ends = [seconds(from.at), seconds(to.at)];
    (ends[0] < at && at < ends[1])
        || (at == ends[0] && from.value.is_some())
        || (at == ends[1] && to.value.is_some())
}

/// The value of a curve at a time, held before its first and after its last point
fn value_at<B: Breakpoint>(curve: &[B], time: f32) -> f32 {
    let next = curve.partition_point(|p| p.time() <= time);
    let previous = next.checked_sub(1).map(|index| &curve[index]);
    match (previous, curve.get(next)) {
        (Some(a), Some(b)) if a.time() <= time && time <= b.time() => {
            interpolate_breakpoints(a, b, time).value()
        }
        (Some(only), _) | (None, Some(only)) => only.value(),
        (None, None) => 0.0,
    }
}

/// One curve with the stretches written into it; `axis` is the curve's place in [Point::value]
fn rewrite<B: Breakpoint>(
    curve: &[B],
    stretches: &[Vec<Point>],
    axis: usize,
    seconds: impl Fn(i64) -> f32,
) -> Vec<B> {
    let is_kept = |p: &&B| {
        let at = p.time();
        let next = stretches.partition_point(|s| s.last().is_some_and(|to| seconds(to.at) < at));
        // Two stretches can meet at one time
        let mut near = stretches[next..].iter().take(2);
        !near.any(|stretch| replaces(stretch, at, &seconds))
    };
    let mut written: Vec<B> = curve.iter().filter(is_kept).cloned().collect();
    let kept = written.len();
    for point in stretches.iter().flatten() {
        let time = seconds(point.at);
        let is_there = |p: &B| p.time() == time;
        let value = match point.value {
            Some(value) => value[axis],
            // The clip already has its own point there, or two of them for a jump
            None if written.last().is_some_and(is_there) => continue,
            None => {
                let next = written[..kept].partition_point(|p| p.time() < time);
                if written[..kept].get(next).is_some_and(is_there) {
                    continue;
                }
                value_at(curve, time)
            }
        };
        written.push(B::from_time_value(time, value));
    }
    // Stable, so that the two points of a jump keep their order
    written.sort_by(|a, b| a.time().total_cmp(&b.time()));
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::TestClip;
    use crate::test_utils::amp_bp;
    use crate::test_utils::emphasis_bp;
    use crate::test_utils::freq_bp;
    use crate::v1::AmplitudeBreakpoint;
    use crate::v1::FrequencyBreakpoint;
    use crate::v1::ValidationMode;

    /// Time in ms and value of each point, both to a hundredth
    type Curve = Vec<(f64, f64)>;

    fn hundredths(value: f64) -> f64 {
        (value * 100.0).round() / 100.0
    }

    fn written(amplitude: &[AmplitudeBreakpoint], frequency: &[FrequencyBreakpoint]) -> HapticData {
        let clip: HapticData = TestClip {
            amplitude,
            frequency,
        }
        .into();
        let clip = clip.validate(ValidationMode::Strict).unwrap();
        let out = write_emphasis_into_envelopes(clip);
        let out = out.validate(ValidationMode::Strict).unwrap();
        assert_eq!(write_emphasis_into_envelopes(out.clone()), out);
        out
    }

    fn amplitudes(clip: &HapticData) -> Curve {
        let points = &clip.signals.continuous.envelopes.amplitude;
        assert!(points.iter().all(|p| p.emphasis.is_none()));
        let ms = |t: f32| hundredths(t as f64 * 1000.0);
        points
            .iter()
            .map(|p| (ms(p.time), hundredths(p.amplitude as f64)))
            .collect()
    }

    fn frequencies(clip: &HapticData) -> Curve {
        let points = clip.signals.continuous.envelopes.frequency.as_deref();
        let ms = |t: f32| hundredths(t as f64 * 1000.0);
        points
            .unwrap_or_default()
            .iter()
            .map(|p| (ms(p.time), hundredths(p.frequency as f64)))
            .collect()
    }

    /// A clip of 1 s at a steady 0.4 with one emphasis of full strength
    fn steady(time: f32, frequency: f32) -> HapticData {
        let mut amplitude = [
            amp_bp(0.0, 0.4),
            emphasis_bp(time, 0.4, 1.0, frequency),
            amp_bp(1.0, 0.4),
        ];
        amplitude.sort_by(|a, b| a.time.total_cmp(&b.time));
        let mut amplitude = amplitude.to_vec();
        // An emphasis on the first or last instant takes the place of the point there
        amplitude.dedup_by(|a, b| {
            let same = a.time == b.time;
            if same && a.emphasis.is_some() {
                *b = *a;
            }
            same
        });
        written(&amplitude, &[freq_bp(0.0, 0.2), freq_bp(1.0, 0.2)])
    }

    #[test]
    fn one_hit_in_a_steady_signal() {
        let out = steady(0.5, 0.5);
        assert_eq!(
            amplitudes(&out),
            [
                (0.0, 0.4),
                (489.0, 0.4),
                (490.0, 0.0),
                (499.0, 0.0),
                (500.0, 1.0),
                (520.0, 1.0),
                (521.0, 0.4),
                (1000.0, 0.4)
            ]
        );
        assert_eq!(
            frequencies(&out),
            [
                (0.0, 0.2),
                (489.0, 0.2),
                (490.0, 0.99),
                (499.0, 0.99),
                (500.0, 0.99),
                (520.0, 0.5),
                (521.0, 0.2),
                (1000.0, 0.2)
            ]
        );
    }

    #[test]
    fn a_dull_hit_is_longer_than_a_sharp_one() {
        for (frequency, end) in [
            (0.0, 530.0),
            (0.25, 525.0),
            (0.5, 520.0),
            (0.75, 517.5),
            (1.0, 515.0),
        ] {
            let amplitude = amplitudes(&steady(0.5, frequency));
            assert_eq!(amplitude[5], (end, 1.0), "frequency {frequency}");
            assert_eq!(amplitude[6], (end + 1.0, 0.4));
        }
    }

    /// The points of the amplitude curve that are above the steady 0.1 of `two_hits`
    fn peaks(out: &HapticData) -> Curve {
        let mut peaks = amplitudes(out);
        peaks.retain(|p| p.1 > 0.1);
        peaks
    }

    fn two_hits(first: (f32, f32), second: (f32, f32)) -> HapticData {
        written(
            &[
                amp_bp(0.0, 0.1),
                emphasis_bp(first.0, 0.1, first.1, 0.5),
                emphasis_bp(second.0, 0.1, second.1, 0.5),
                amp_bp(1.0, 0.1),
            ],
            &[],
        )
    }

    #[test]
    fn a_softer_hit_stays_softer() {
        assert_eq!(
            peaks(&two_hits((0.2, 0.2), (0.6, 0.6))),
            [(200.0, 0.8), (220.0, 0.8), (600.0, 0.9), (620.0, 0.9)]
        );
    }

    #[test]
    fn after_the_hit_the_clips_own_curves_go_on() {
        let out = written(
            &[
                amp_bp(0.0, 0.0),
                emphasis_bp(0.5, 0.5, 0.6, 0.5),
                amp_bp(1.0, 1.0),
            ],
            &[freq_bp(0.0, 0.0), freq_bp(1.0, 1.0)],
        );
        let amplitude = amplitudes(&out);
        assert_eq!(amplitude[1], (489.0, 0.49));
        assert_eq!(amplitude[6], (521.0, 0.52));
        assert_eq!(frequencies(&out)[6], (521.0, 0.52));
    }

    #[test]
    fn points_outside_a_hit_stay_exactly_jumps_included() {
        let amplitude = [
            amp_bp(0.0, 0.1),
            amp_bp(0.1, 0.2),
            amp_bp(0.1, 0.3),
            emphasis_bp(0.5, 0.3, 1.0, 0.5),
            amp_bp(0.505, 0.9),
            amp_bp(1.0, 0.1234567),
        ];
        let out = written(&amplitude, &[]);
        let points = &out.signals.continuous.envelopes.amplitude;
        assert_eq!(points[..3], amplitude[..3]);
        assert_eq!(points.last(), amplitude.last());
        assert!(!points.iter().any(|p| p.time == 0.505));
    }

    #[test]
    fn a_hit_at_the_start_has_the_silence_there_is_room_for() {
        let at_once = steady(0.0, 0.5);
        assert_eq!(
            amplitudes(&at_once),
            [(0.0, 1.0), (20.0, 1.0), (21.0, 0.4), (1000.0, 0.4)]
        );
        assert_eq!(
            amplitudes(&steady(0.005, 0.5))[..4],
            [(0.0, 0.0), (4.0, 0.0), (5.0, 1.0), (25.0, 1.0)]
        );
    }

    #[test]
    fn a_hit_at_the_end_starts_earlier() {
        for time in [0.99, 1.0] {
            let out = steady(time, 0.5);
            assert_eq!(
                amplitudes(&out)[2..],
                [
                    (969.0, 0.0),
                    (978.0, 0.0),
                    (979.0, 1.0),
                    (999.0, 1.0),
                    (1000.0, 0.4)
                ],
                "{time}"
            );
        }
    }

    #[test]
    fn close_hits_shorten_the_silence_before_the_hit_is_cut_below_half() {
        // 25 ms apart: the first hit keeps 14 ms, so that the silence stays whole
        assert_eq!(
            amplitudes(&two_hits((0.5, 1.0), (0.525, 0.6)))[4..],
            [
                (500.0, 1.0),
                (514.0, 1.0),
                (515.0, 0.0),
                (524.0, 0.0),
                (525.0, 0.9),
                (545.0, 0.9),
                (546.0, 0.1),
                (1000.0, 0.1)
            ]
        );
        // 16 ms apart: half for the first hit, the rest for the silence
        assert_eq!(
            amplitudes(&two_hits((0.5, 1.0), (0.516, 0.6)))[4..9],
            [
                (500.0, 1.0),
                (508.0, 1.0),
                (509.0, 0.0),
                (515.0, 0.0),
                (516.0, 0.9)
            ]
        );
        // 4 ms apart: room for one point of silence
        assert_eq!(
            amplitudes(&two_hits((0.5, 1.0), (0.504, 0.6)))[4..8],
            [(500.0, 1.0), (502.0, 1.0), (503.0, 0.0), (504.0, 0.9)]
        );
        // 3 ms apart: no room for silence
        assert_eq!(
            peaks(&two_hits((0.5, 0.6), (0.503, 1.0))),
            [(500.0, 0.9), (501.5, 0.9), (503.0, 1.0), (523.0, 1.0)]
        );
    }

    #[test]
    fn hits_at_the_same_time_are_one_with_the_stronger_strength_and_its_length() {
        for (first, second) in [((0.5, 1.0), (0.5, 0.2)), ((0.5, 0.2), (0.501, 1.0))] {
            let found = peaks(&two_hits(first, second));
            assert_eq!(found, [(500.0, 1.0), (520.0, 1.0)]);
        }
    }

    #[test]
    fn two_hits_at_the_end_are_both_kept() {
        // The second goes no further back than half of the time from the first to the end
        assert_eq!(
            peaks(&two_hits((0.976, 0.2), (1.0, 1.0))),
            [(976.0, 0.8), (982.0, 0.8), (988.0, 1.0), (999.0, 1.0)]
        );
        // The first had to move itself
        assert_eq!(
            peaks(&two_hits((0.99, 0.2), (1.0, 1.0))),
            [(979.0, 0.8), (984.25, 0.8), (989.5, 1.0), (999.0, 1.0)]
        );
    }

    // From 16 s on, two times can be the same in seconds and differ in microseconds
    #[test]
    fn the_ramp_before_a_jump_at_the_edge_of_a_silence_stays_late_in_a_long_clip() {
        for ms in (17_000..60_000).step_by(37) {
            let jump = ms as f32 / 1000.0;
            let amplitude = [
                amp_bp(0.0, 0.0),
                amp_bp(jump, 1.0),
                amp_bp(jump, 0.0),
                emphasis_bp((ms + 11) as f32 / 1000.0, 0.0, 1.0, 0.5),
                amp_bp(70.0, 0.0),
            ];
            let out = written(&amplitude, &[]);
            let points = &out.signals.continuous.envelopes.amplitude;
            assert!((points[1].time - jump).abs() < 1e-5, "{jump}");
            assert!((points[1].amplitude - 1.0).abs() < 1e-5, "{jump}");
        }
    }

    #[test]
    fn an_emphasis_of_strength_0_adds_nothing() {
        let amplitude = [
            amp_bp(0.0, 0.0),
            emphasis_bp(0.5, 0.0, 0.0, 0.5),
            amp_bp(1.0, 0.0),
        ];
        let out = written(&amplitude, &[]);
        assert_eq!(amplitudes(&out), [(0.0, 0.0), (500.0, 0.0), (1000.0, 0.0)]);
        assert_eq!(out.signals.continuous.envelopes.frequency, None);
    }

    #[test]
    fn without_a_frequency_curve_the_frequency_is_0_outside_the_hits() {
        let amplitude = [
            amp_bp(0.0, 0.4),
            emphasis_bp(0.5, 0.4, 1.0, 0.5),
            amp_bp(1.0, 0.4),
        ];
        assert_eq!(
            frequencies(&written(&amplitude, &[])),
            [
                (489.0, 0.0),
                (490.0, 0.99),
                (499.0, 0.99),
                (500.0, 0.99),
                (520.0, 0.5),
                (521.0, 0.0)
            ]
        );
    }

    #[test]
    fn a_clip_shorter_than_a_hit_keeps_its_length() {
        let out = written(&[emphasis_bp(0.0, 0.5, 1.0, 0.0), amp_bp(0.01, 0.5)], &[]);
        assert_eq!(amplitudes(&out), [(0.0, 1.0), (9.0, 1.0), (10.0, 0.5)]);
    }

    // An app takes clips from others, and one that takes minutes would freeze it
    #[test]
    fn the_work_does_not_grow_with_the_square_of_the_hits() {
        let count = 20_000;
        let amplitude: Vec<_> = (0..count)
            .map(|i| emphasis_bp(i as f32 * 0.05, 0.2, 0.9, 0.5))
            .collect();
        let frequency: Vec<_> = (0..count).map(|i| freq_bp(i as f32 * 0.05, 0.5)).collect();
        let clip = TestClip {
            amplitude: &amplitude,
            frequency: &frequency,
        };
        let started = std::time::Instant::now();
        let out = write_emphasis_into_envelopes(clip.into());
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
        let points = &out.signals.continuous.envelopes.amplitude;
        assert!(points.iter().filter(|p| p.amplitude > 0.9).count() >= 2 * count);
    }

    #[test]
    fn a_clip_that_was_not_validated_does_not_panic() {
        let amplitude = [
            emphasis_bp(f32::NAN, 2.0, f32::INFINITY, f32::NAN),
            emphasis_bp(f32::INFINITY, -1.0, 1.0, 9.0),
            emphasis_bp(-5.0, 0.5, 1.0, -9.0),
            emphasis_bp(f32::NEG_INFINITY, 0.5, f32::NAN, 0.5),
            amp_bp(-7.0, 0.5),
        ];
        let frequency = [
            freq_bp(3.0, 0.5),
            freq_bp(f32::NAN, 9.0),
            freq_bp(-3.0, 0.5),
        ];
        for points in 0..=amplitude.len() {
            let clip = TestClip {
                amplitude: &amplitude[..points],
                frequency: &frequency,
            };
            write_emphasis_into_envelopes(clip.into());
        }
    }

    /// The curve at a time, held before and after its points
    fn at(curve: &[(f32, f32)], time: f32) -> f32 {
        let next = curve.iter().position(|p| p.0 > time).unwrap_or(curve.len());
        match (next.checked_sub(1).map(|i| curve[i]), curve.get(next)) {
            (Some(a), Some(&b)) => a.1 + (b.1 - a.1) * (time - a.0) / (b.0 - a.0),
            (Some(only), None) => only.1,
            (None, Some(only)) => only.1,
            (None, None) => 0.0,
        }
    }

    fn curves(clip: &HapticData) -> [Vec<(f32, f32)>; 2] {
        let envelopes = &clip.signals.continuous.envelopes;
        let amplitude = envelopes.amplitude.iter().map(|p| (p.time, p.amplitude));
        let frequency = envelopes.frequency.as_deref().unwrap_or_default();
        [
            amplitude.collect(),
            frequency.iter().map(|p| (p.time, p.frequency)).collect(),
        ]
    }

    #[test]
    fn many_generated_clips_keep_the_rules() {
        let mut state = 1u64;
        // A linear congruential generator: the same clips on every run
        let mut random = move |below: u64| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            (state >> 33) % below
        };
        for _ in 0..3000 {
            let mut time_ms = 0;
            let mut amplitude = vec![amp_bp(0.0, random(100) as f32 / 100.0)];
            for _ in 0..1 + random(8) {
                // Short and long steps, and now and then two points at one time
                time_ms += [0, 1 + random(8), 8 + random(40), 40 + random(300)][random(4) as usize];
                let time = time_ms as f32 / 1000.0;
                let level = random(100) as f32 / 100.0;
                let strength = level + (1.0 - level) * random(100) as f32 / 100.0;
                amplitude.push(match random(3) {
                    0 => amp_bp(time, level),
                    _ => emphasis_bp(time, level, strength, random(101) as f32 / 100.0),
                });
            }
            time_ms += 1 + random(200);
            let end = time_ms as f32 / 1000.0;
            amplitude.push(amp_bp(end, 0.5));
            let frequency: Vec<_> = (0..random(4))
                .map(|i| freq_bp(end * (i as f32 + 0.5) / 4.0, random(99) as f32 / 100.0))
                .collect();
            check(&amplitude, &frequency);
        }
    }

    /// Checks the rules for one clip
    fn check(amplitude: &[AmplitudeBreakpoint], frequency: &[FrequencyBreakpoint]) {
        let clip: HapticData = TestClip {
            amplitude,
            frequency,
        }
        .into();
        let out = written(amplitude, frequency);
        let points = &out.signals.continuous.envelopes.amplitude;
        assert_eq!(points[0].time, 0.0);
        assert_eq!(points.last().unwrap().time, amplitude.last().unwrap().time);

        let hits: Vec<(f32, f32)> = amplitude
            .iter()
            .filter_map(|p| Some((p.time, p.emphasis?.amplitude)))
            .filter(|hit| hit.1 > 0.0)
            .collect();
        // Each hit, or a stronger one that it became one with, is written, in order: a point at
        // the frequency a hit starts with, no later than the emphasis and at most its length early
        let [new, frequency] = curves(&out);
        let mut from = 0;
        for &(time, strength) in &hits {
            let peak = 0.75 + 0.25 * strength;
            let found = new[from..].iter().position(|p| {
                p.1 >= peak - 1e-6
                    && p.0 >= time - 0.0311
                    && p.0 <= time + 0.0011
                    && frequency.contains(&(p.0, 0.99))
            });
            from += found.unwrap_or_else(|| panic!("no peak at {time} in {new:?}"));
        }
        // Away from the hits both curves are the clip's own
        let (own, new) = (curves(&clip), curves(&out));
        for ms in 0..=(points.last().unwrap().time * 1000.0) as u32 {
            let time = ms as f32 / 1000.0;
            if hits.iter().any(|hit| (hit.0 - time).abs() < 0.07) {
                continue;
            }
            for (own, new) in own.iter().zip(&new) {
                // A jump has two values at its own time
                if own.iter().filter(|p| p.0 == time).count() < 2 {
                    let difference = at(own, time) - at(new, time);
                    assert!(difference.abs() < 1e-3, "{time} {own:?} {new:?}");
                }
            }
        }
    }
}
