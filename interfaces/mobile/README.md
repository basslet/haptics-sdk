| | |
| :--- | :--- |
| **Haptics Studio** | [Overview](https://github.com/basslet/haptics-studio) · [Design & Integration](https://github.com/basslet/haptics-studio/blob/main/docs/design-and-integration/README.md) · [Source Code](https://github.com/basslet/haptics-studio/blob/main/docs/building.md) · [Architecture](https://github.com/basslet/haptics-studio/blob/main/docs/architecture.md) |
| **Haptics SDK** | [Overview](../../README.md) · [Getting Started](../../docs/getting-started.md) · [Documentation](../../docs/README.md) |
| **Haptics Skills** | [Overview](https://github.com/basslet/haptics-skills) · [Guidelines](https://github.com/basslet/haptics-skills/blob/main/1%20Design%20Guidelines/README.md) · [Examples](https://github.com/basslet/haptics-skills/blob/main/2%20Design%20Examples/README.md) · [Code](https://github.com/basslet/haptics-skills/blob/main/3%20Integration%20%26%20Code%20Snippets/README.md) · [Knowledge](https://github.com/basslet/haptics-skills/blob/main/4%20Knowledge%20Base/README.md) · [Skills](https://github.com/basslet/haptics-skills/blob/main/5%20Skills/README.md) |
| **General** | [Code of Conduct](../../CODE_OF_CONDUCT.md) · [Contributing](../../CONTRIBUTING.md) · [License](../../LICENSE) · [Security](../../SECURITY.md) |

# Phone Interface

A phone app links this library and renders `.haptic` clips itself. It has two C functions, described in [`include/haptics_sdk.h`](include/haptics_sdk.h):

```c
char *haptics_render(const char *haptic, const char *target);
void haptics_free(char *text);
```

`haptic` is the text of a `.haptic` file. The result is JSON:

| `target` | For | JSON |
| :--- | :--- | :--- |
| `"ahap"` | Core Haptics on an iPhone | Two AHAP patterns, `continuous` and `transients` |
| `"waveform"` | [`createWaveform`](https://developer.android.com/reference/android/os/VibrationEffect#createWaveform(long[],%20int[],%20int)) on Android 8 and later | `amplitudes` from 0 to 255 and `timings` in ms |
| `"envelope"` | [`WaveformEnvelopeBuilder`](https://developer.android.com/reference/android/os/VibrationEffect.WaveformEnvelopeBuilder) on Android 16 and later | `control_points`, each with `amplitude` and `frequency` from 0 to 1 and `duration_ms` since the point before, in whole milliseconds. The envelope starts and ends at 0. Only the first point has 0 ms, and an app can always skip it, but sets its frequency as the initial one (`setInitialFrequencyHz`); a clip shorter than 0.5 ms has no other. Android envelopes have no emphasis, so it is written into the points as short hits |

The two for Android are there with the feature `android`. An envelope still has to be fitted to the phone: its range of frequencies, and its shortest and longest point.

A clip that is not valid, or longer than an hour, gives `NULL`; a damaged clip does not end the app. Memory grows with the text, as measured with clips of 2 to 4 MB up to nine times its size for `ahap` and 15 times for `envelope`. For `waveform` it grows with the length of the clip instead, to 12 MB for an hour. So limit what you take from others.

It renders and does not play: engines, loops and sound are the app's.

## Build for an iPhone

```bash
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
cargo build --release --package haptics_sdk_mobile --target aarch64-apple-ios
```

For the simulator, build and link `aarch64-apple-ios-sim` the same way.

Link `target/aarch64-apple-ios/release/libhaptics_sdk.a` (`-lhaptics_sdk`) and add `interfaces/mobile/include` to the import paths; Swift then says `import HapticsSDK`. The [iPhone app of Haptics Studio](https://github.com/basslet/haptics-studio/tree/main/companion/ios) does this in a build step.

## Build for Android

You need the [Android NDK](https://developer.android.com/ndk/downloads); 30.0.16248370 is the one tried. The build also needs libclang on the computer: macOS has it with Xcode, a Linux system in a package such as `libclang-dev`.

```bash
rustup target add aarch64-linux-android
ANDROID_NDK_HOME=<folder of the NDK> interfaces/mobile/build_android.sh <output folder> arm64-v8a
```

It also takes `armeabi-v7a` for 32-bit phones, with the Rust target `armv7-linux-androideabi`. That is untried.

Add the output folder to the app's `jniLibs` and `interfaces/mobile/kotlin` to its Kotlin sources. Kotlin then calls `HapticsSdk.render(haptic, "envelope")`.

Unit tests of the app that run on a computer can use the real library too: build it there and name its folder in `java.library.path`.

```bash
cargo rustc --release --package haptics_sdk_mobile --features android --lib --crate-type cdylib
```

## Test

```bash
cargo test --package haptics_sdk_mobile --all-features
```
