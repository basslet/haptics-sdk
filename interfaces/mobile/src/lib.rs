// SPDX-License-Identifier: MIT

//! The Haptics SDK for phone apps: one C function that renders a clip.
//! `include/haptics_sdk.h` describes it for the caller.

#![deny(missing_docs)]
#![deny(warnings)]

#[cfg(feature = "android")]
mod jni;

use std::ffi::CStr;
use std::ffi::CString;
use std::ffi::c_char;
use std::panic::UnwindSafe;
use std::panic::catch_unwind;
use std::ptr::null_mut;

use haptic_data::ahap::Ahap;
use haptic_data::ahap::SplitAhap;
use haptic_data::from_json;
use haptic_data::v1::ValidationMode;
#[cfg(feature = "android")]
use haptic_renderer::PwleRenderSettings;
#[cfg(feature = "android")]
use haptic_renderer::WaveformRenderSettings;

#[cfg(panic = "abort")]
compile_error!("haptics_render needs panic=unwind to return null");

/// A rendering grows with the length of the clip, so a damaged time must not fill the memory.
const LONGEST_SECONDS: f32 = 3600.0;

/// Renders a clip, the text of a `.haptic` file. Null when that is not possible.
///
/// # Safety
/// Both arguments are null or point to text that ends with a zero byte.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn haptics_render(
    haptic: *const c_char,
    target: *const c_char,
) -> *mut c_char {
    guarded(move || {
        if haptic.is_null() || target.is_null() {
            return None;
        }
        let haptic = unsafe { CStr::from_ptr(haptic) }.to_str().ok()?;
        let target = unsafe { CStr::from_ptr(target) }.to_str().ok()?;
        render(haptic, target)
    })
}

fn render(haptic: &str, target: &str) -> Option<String> {
    let data = from_json(haptic, ValidationMode::LegacyCompatibility).ok()?;
    let envelopes = &data.signals.continuous.envelopes;
    let amplitude_end = envelopes.amplitude.last().map(|point| point.time);
    let frequency_end = envelopes
        .frequency
        .iter()
        .flatten()
        .last()
        .map(|point| point.time);
    if amplitude_end > Some(LONGEST_SECONDS) || frequency_end > Some(LONGEST_SECONDS) {
        return None;
    }
    match target {
        "ahap" => {
            let ahap = SplitAhap::from(Ahap::from(data));
            let continuous = serde_json::to_string(&ahap.continuous).ok()?;
            let transients = serde_json::to_string(&ahap.transients).ok()?;
            Some(format!(
                r#"{{"continuous":{continuous},"transients":{transients}}}"#
            ))
        }
        #[cfg(feature = "android")]
        "waveform" => {
            let waveform =
                haptic_renderer::render_waveform(&data, WaveformRenderSettings::default()).ok()?;
            let amplitudes = serde_json::to_string(&waveform.amplitudes).ok()?;
            let timings = serde_json::to_string(&waveform.timings_ms).ok()?;
            Some(format!(
                r#"{{"amplitudes":{amplitudes},"timings":{timings}}}"#
            ))
        }
        #[cfg(feature = "android")]
        "envelope" => {
            let data = haptic_data::write_emphasis_into_envelopes(data);
            let envelope =
                haptic_renderer::render_pwle(&data, PwleRenderSettings::default()).ok()?;
            let durations = envelope.control_point_durations_ms();
            // Text at once: a JSON object for each point took nine times the memory.
            let mut text = String::from(r#"{"control_points":["#);
            for (index, (point, ms)) in envelope.control_points.iter().zip(durations).enumerate() {
                let comma = if index == 0 { "" } else { "," };
                let (amplitude, frequency) = (point.amplitude, point.frequency);
                text += &format!(
                    r#"{comma}{{"amplitude":{amplitude},"frequency":{frequency},"duration_ms":{ms}}}"#
                );
            }
            Some(text + "]}")
        }
        _ => None,
    }
}

/// The text for the caller, or null; a panic would end the app.
fn guarded(render: impl FnOnce() -> Option<String> + UnwindSafe) -> *mut c_char {
    let text = catch_unwind(render).ok().flatten();
    text.and_then(|text| CString::new(text).ok())
        .map_or(null_mut(), CString::into_raw)
}

/// Frees what [`haptics_render`] returned.
///
/// # Safety
/// `text` is null or came from [`haptics_render`] and was not freed before.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn haptics_free(text: *mut c_char) {
    if !text.is_null() {
        drop(unsafe { CString::from_raw(text) });
    }
}

#[cfg(test)]
mod tests {
    use std::ptr::null;

    use haptic_data::test_utils::load_test_file_as_string;
    use serde_json::Value;
    use serde_json::from_value;

    use super::*;

    fn rendered(haptic: &str, target: &str) -> Option<Value> {
        let (haptic, target) = (CString::new(haptic).unwrap(), CString::new(target).unwrap());
        let text = unsafe { haptics_render(haptic.as_ptr(), target.as_ptr()) };
        if text.is_null() {
            return None;
        }
        let json = serde_json::from_slice(unsafe { CStr::from_ptr(text) }.to_bytes()).unwrap();
        unsafe { haptics_free(text) };
        Some(json)
    }

    fn ahap(value: &Value) -> Ahap {
        from_value(value.clone()).unwrap()
    }

    fn reference(file: &str) -> Ahap {
        serde_json::from_str(&load_test_file_as_string(file)).unwrap()
    }

    #[test]
    fn a_clip_becomes_two_ahap_patterns() {
        let json = rendered(&load_test_file_as_string("valid_v1.haptic"), "ahap").unwrap();
        assert_eq!(
            ahap(&json["continuous"]),
            reference("valid_v1_continuous.ahap")
        );
        assert_eq!(
            ahap(&json["transients"]),
            reference("valid_v1_transients.ahap")
        );
    }

    #[test]
    fn a_clip_without_emphasis_has_no_transients() {
        let json = rendered(&load_test_file_as_string("3_points.haptic"), "ahap").unwrap();
        assert_eq!(
            ahap(&json["continuous"]),
            reference("3_points_continuous.ahap")
        );
        assert_eq!(json.get("transients"), Some(&Value::Null));
    }

    fn lasting(seconds: &str) -> String {
        format!(
            r#"{{"version":{{"major":1,"minor":0,"patch":0}},"signals":{{"continuous":{{"envelopes":
            {{"amplitude":[{{"time":0,"amplitude":1}},{{"time":{seconds},"amplitude":1}}]}}}}}}}}"#
        )
    }

    /// A clip of 1 s at a steady 0.4 with one emphasis in the middle
    #[cfg(feature = "android")]
    const ONE_HIT: &str = r#"{"version":{"major":1,"minor":0,"patch":0},"signals":{"continuous":
        {"envelopes":{"amplitude":[{"time":0,"amplitude":0.4},
        {"time":0.5,"amplitude":0.4,"emphasis":{"amplitude":1,"frequency":0.5}},
        {"time":1,"amplitude":0.4}],"frequency":[{"time":0,"frequency":0.2}]}}}}"#;

    #[cfg(feature = "android")]
    #[test]
    fn a_clip_becomes_a_waveform_with_its_emphasis() {
        let json = rendered(ONE_HIT, "waveform").unwrap();
        let amplitudes: Vec<i32> = from_value(json["amplitudes"].clone()).unwrap();
        let timings: Vec<i64> = from_value(json["timings"].clone()).unwrap();
        assert_eq!(timings, [10; 100]);
        assert_eq!(amplitudes[49..53], [102, 255, 255, 102]);
    }

    #[cfg(feature = "android")]
    #[test]
    fn a_clip_becomes_an_envelope_with_its_emphasis() {
        let json = rendered(ONE_HIT, "envelope").unwrap();
        let mut ms = 0;
        let points = json["control_points"].as_array().unwrap().iter().map(|p| {
            ms += p["duration_ms"].as_i64().unwrap();
            let value = |key: &str| (p[key].as_f64().unwrap() * 100.0).round() as i64;
            (ms, value("amplitude"), value("frequency"))
        });
        assert_eq!(
            points.collect::<Vec<_>>(),
            [
                // The renderer starts and ends an envelope at 0
                (0, 0, 20),
                (1, 40, 20),
                (489, 40, 20),
                (490, 0, 99),
                (499, 0, 99),
                (500, 100, 99),
                (520, 100, 50),
                (521, 40, 20),
                (999, 40, 20),
                (1000, 0, 20)
            ]
        );
    }

    #[test]
    fn what_cannot_be_rendered_is_null() {
        let clip = load_test_file_as_string("valid_v1.haptic");
        let invalid = load_test_file_as_string("invalid_zero_duration.haptic");
        for haptic in ["", "{", "null", &invalid] {
            assert_eq!(rendered(haptic, "ahap"), None, "{haptic}");
        }
        assert_eq!(rendered(&clip, "something else"), None);
        let text = CString::new(clip).unwrap();
        unsafe {
            assert!(haptics_render(null(), text.as_ptr()).is_null());
            assert!(haptics_render(text.as_ptr(), null()).is_null());
            assert!(haptics_render(c"\xff".as_ptr(), c"ahap".as_ptr()).is_null());
            haptics_free(null_mut());
        }
    }

    // A pattern has an event for each 30 s, so a time of 1e38 s would fill the memory.
    #[test]
    fn a_clip_is_an_hour_at_most() {
        assert!(rendered(&lasting("3600"), "ahap").is_some());
        for seconds in ["3601", "1e38"] {
            assert_eq!(rendered(&lasting(seconds), "ahap"), None, "{seconds}");
        }
    }

    // JSON has no infinity: a time too large for f32 would be written as null.
    #[test]
    fn a_frequency_point_is_within_the_hour_too() {
        let ending = |seconds: &str| {
            lasting("1").replace(
                r#""amplitude":[{"#,
                &format!(r#""frequency":[{{"time":{seconds},"frequency":1}}],"amplitude":[{{"#),
            )
        };
        assert!(rendered(&ending("3600"), "ahap").is_some());
        for seconds in ["3601", "1e39"] {
            assert_eq!(rendered(&ending(seconds), "ahap"), None, "{seconds}");
        }
    }

    #[test]
    fn a_panic_does_not_reach_the_app() {
        assert!(guarded(|| panic!("in a test")).is_null());
    }
}
