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

`haptic` is the text of a `.haptic` file. The only `target` is `"ahap"`, for Core Haptics on an iPhone: JSON with two AHAP patterns, `continuous` and `transients`. A clip that is not valid, or longer than an hour, gives `NULL`; a damaged clip does not end the app. Memory grows with the text, up to about nine times its size as measured, so limit what you take from others.

It renders and does not play: engines, loops and sound are the app's.

## Build for an iPhone

```bash
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
cargo build --release --package haptics_sdk_mobile --target aarch64-apple-ios
```

For the simulator, build and link `aarch64-apple-ios-sim` the same way.

Link `target/aarch64-apple-ios/release/libhaptics_sdk.a` (`-lhaptics_sdk`) and add `interfaces/mobile/include` to the import paths; Swift then says `import HapticsSDK`. The [iPhone app of Haptics Studio](https://github.com/basslet/haptics-studio/tree/main/companion/ios) does this in a build step.

## Test

```bash
cargo test --package haptics_sdk_mobile
```
