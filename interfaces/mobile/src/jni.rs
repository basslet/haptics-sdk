// SPDX-License-Identifier: MIT

//! [`crate::haptics_render`] for Kotlin: `HapticsSdk.render` in `kotlin/`

use jni::EnvUnowned;
use jni::errors::LogErrorAndDefault;
use jni::objects::JObject;
use jni::objects::JString;

/// Null when the clip cannot be rendered. `with_env` catches a panic, which would end the app.
#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_basslet_hapticssdk_HapticsSdk_render<'local>(
    mut env: EnvUnowned<'local>,
    _object: JObject<'local>,
    haptic: JString<'local>,
    target: JString<'local>,
) -> JString<'local> {
    env.with_env(|env| -> jni::errors::Result<_> {
        let (haptic, target) = (haptic.try_to_string(env)?, target.try_to_string(env)?);
        match crate::render(&haptic, &target) {
            Some(text) => env.new_string(text),
            None => Ok(JString::default()),
        }
    })
    .resolve::<LogErrorAndDefault>()
}
