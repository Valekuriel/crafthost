//! Small Java bridge for the Android build.
//!
//! The UI is the same egui app as on the desktop. Only the few calls that need
//! the Android framework go through static helpers on `MainActivity`: the
//! private app data folder, opening a browser link, and handing a verified APK
//! to the Android package installer. `ndk_context` exposes the Application
//! context, which is enough for all three with `FLAG_ACTIVITY_NEW_TASK`.

use std::path::{Path, PathBuf};

use jni::objects::{JObject, JString};
use jni::{jni_sig, jni_str, JValue};

fn with_context<R>(
    task: impl FnOnce(&mut jni::Env, &JObject) -> Result<R, String>,
) -> Result<R, String> {
    let context = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(context.vm().cast()) };
    let outcome = vm.attach_current_thread(|env| -> jni::errors::Result<Result<R, String>> {
        let app_context = unsafe { JObject::from_raw(env, context.context().cast()) };
        let result = task(env, &app_context);
        // The context reference is owned by Android; never delete it on drop.
        std::mem::forget(app_context);
        Ok(result)
    });
    match outcome {
        Ok(result) => result,
        Err(error) => Err(format!("Android bridge failed: {error}")),
    }
}

/// Height of the system status bar in egui points.
pub fn safe_top_points() -> Result<f32, String> {
    with_context(|env, context| {
        let value = env
            .call_static_method(
                jni_str!("com/crafthost/android/MainActivity"),
                jni_str!("safeTopPoints"),
                jni_sig!("(Landroid/content/Context;)F"),
                &[JValue::Object(context)],
            )
            .map_err(|error| format!("Android status bar inset failed: {error}"))?;
        value
            .f()
            .map_err(|error| format!("Android status bar inset failed: {error}"))
    })
}

/// True when Android asks for reduced motion (animator scale 0) or reports a
/// low-RAM device. The winter snow stays off then.
pub fn prefers_reduced_motion() -> Result<bool, String> {
    with_context(|env, context| {
        let value = env
            .call_static_method(
                jni_str!("com/crafthost/android/MainActivity"),
                jni_str!("prefersReducedMotion"),
                jni_sig!("(Landroid/content/Context;)Z"),
                &[JValue::Object(context)],
            )
            .map_err(|error| format!("Android motion setting failed: {error}"))?;
        value
            .z()
            .map_err(|error| format!("Android motion setting failed: {error}"))
    })
}

/// Private app data folder inside the app sandbox.
pub fn data_dir() -> Result<String, String> {
    with_context(|env, context| {
        let result = env
            .call_static_method(
                jni_str!("com/crafthost/android/MainActivity"),
                jni_str!("dataDir"),
                jni_sig!("(Landroid/content/Context;)Ljava/lang/String;"),
                &[JValue::Object(context)],
            )
            .map_err(|error| format!("Android data folder failed: {error}"))?;
        let object = result
            .l()
            .map_err(|error| format!("Android data folder failed: {error}"))?;
        let text = env
            .cast_local::<JString>(object)
            .map_err(|error| format!("Android data folder failed: {error}"))?;
        Ok(text.to_string())
    })
}

/// Hand a verified APK to the Android package installer.
pub fn install_apk(path: &Path) -> Result<(), String> {
    with_context(|env, context| {
        let path_text = env
            .new_string(path.to_string_lossy())
            .map_err(|error| format!("Could not pass the APK path: {error}"))?;
        env.call_static_method(
            jni_str!("com/crafthost/android/MainActivity"),
            jni_str!("installApk"),
            jni_sig!("(Landroid/content/Context;Ljava/lang/String;)V"),
            &[JValue::Object(context), JValue::from(&path_text)],
        )
        .map_err(|error| format!("Could not open the Android installer: {error}"))?;
        Ok(())
    })
}

/// Progress and result reported by the Android PackageInstaller session.
pub struct AndroidInstallStatus {
    pub state: String,
    pub progress: u8,
    pub message: String,
}

/// Poll the Android install state. `None` means no install was started yet.
pub fn install_status() -> Result<Option<AndroidInstallStatus>, String> {
    with_context(|env, _context| {
        let result = env
            .call_static_method(
                jni_str!("com/crafthost/android/MainActivity"),
                jni_str!("installStatus"),
                jni_sig!("()Ljava/lang/String;"),
                &[],
            )
            .map_err(|error| format!("Android install status failed: {error}"))?;
        let object = result
            .l()
            .map_err(|error| format!("Android install status failed: {error}"))?;
        if object.as_raw().is_null() {
            return Ok(None);
        }
        let text = env
            .cast_local::<JString>(object)
            .map_err(|error| format!("Android install status failed: {error}"))?;
        let raw = text.to_string();
        let mut parts = raw.splitn(3, '\n');
        let state = parts.next().unwrap_or_default().to_string();
        let progress = parts
            .next()
            .and_then(|value| value.parse::<u8>().ok())
            .unwrap_or(0)
            .min(100);
        let message = parts.next().unwrap_or_default().to_string();
        Ok(Some(AndroidInstallStatus {
            state,
            progress,
            message,
        }))
    })
}

/// Start the Android document picker for one file. `extensions` is a
/// comma-separated list such as `zip` or `png,jpg`. The call returns at once;
/// the picked private copy is read later through [`take_pick_result`].
pub fn request_pick_file(extensions: &str, id: i32) -> Result<bool, String> {
    with_context(|env, context| {
        let extensions_text = env
            .new_string(extensions)
            .map_err(|error| format!("Could not open the Android file picker: {error}"))?;
        env.call_static_method(
            jni_str!("com/crafthost/android/MainActivity"),
            jni_str!("requestPickFile"),
            jni_sig!("(Landroid/content/Context;Ljava/lang/String;I)Z"),
            &[
                JValue::Object(context),
                JValue::from(&extensions_text),
                JValue::Int(id),
            ],
        )
        .map_err(|error| format!("Could not open the Android file picker: {error}"))?
        .z()
        .map_err(|error| format!("Could not open the Android file picker: {error}"))
    })
}

/// Start the Android folder picker. `for_new_server` creates an empty
/// destination folder inside the app sandbox; otherwise the selected tree is
/// copied into the app sandbox. The result is polled through
/// [`take_pick_result`].
pub fn request_pick_folder(for_new_server: bool, id: i32) -> Result<bool, String> {
    with_context(|env, context| {
        env.call_static_method(
            jni_str!("com/crafthost/android/MainActivity"),
            jni_str!("requestPickFolder"),
            jni_sig!("(Landroid/content/Context;ZI)Z"),
            &[
                JValue::Object(context),
                JValue::Bool(for_new_server),
                JValue::Int(id),
            ],
        )
        .map_err(|error| format!("Could not open the Android folder picker: {error}"))?
        .z()
        .map_err(|error| format!("Could not open the Android folder picker: {error}"))
    })
}

/// Read one finished pick from the Java side. `None` means the picker is still
/// open; `Some((id, None))` means it was cancelled or failed.
pub fn take_pick_result() -> Result<Option<(i32, Option<PathBuf>)>, String> {
    with_context(|env, _context| {
        let result = env
            .call_static_method(
                jni_str!("com/crafthost/android/MainActivity"),
                jni_str!("takePickerResult"),
                jni_sig!("()Ljava/lang/String;"),
                &[],
            )
            .map_err(|error| format!("Android picker result failed: {error}"))?;
        let object = result
            .l()
            .map_err(|error| format!("Android picker result failed: {error}"))?;
        if object.as_raw().is_null() {
            return Ok(None);
        }
        let text = env
            .cast_local::<JString>(object)
            .map_err(|error| format!("Android picker result failed: {error}"))?;
        let raw = text.to_string();
        let (id_text, path_text) = raw
            .split_once('\n')
            .ok_or_else(|| "Android picker result was malformed".to_string())?;
        let id = id_text
            .parse::<i32>()
            .map_err(|error| format!("Android picker result was malformed: {error}"))?;
        let path = (!path_text.is_empty()).then(|| PathBuf::from(path_text));
        Ok(Some((id, path)))
    })
}

/// Save the Discord bot token encrypted with an Android Keystore key.
pub fn discord_token_save(token: &str) -> Result<(), String> {
    with_context(|env, context| {
        let text = env
            .new_string(token)
            .map_err(|error| format!("Could not pass the Discord token: {error}"))?;
        let result = env
            .call_static_method(
                jni_str!("com/crafthost/android/SecretVault"),
                jni_str!("save"),
                jni_sig!("(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;"),
                &[JValue::Object(context), JValue::from(&text)],
            )
            .map_err(|error| format!("Android token vault failed: {error}"))?;
        let object = result
            .l()
            .map_err(|error| format!("Android token vault failed: {error}"))?;
        if object.as_raw().is_null() {
            return Ok(());
        }
        let message = env
            .cast_local::<JString>(object)
            .map_err(|error| format!("Android token vault failed: {error}"))?
            .to_string();
        Err(message)
    })
}

/// Load the saved Discord bot token. `None` means no token is saved.
pub fn discord_token_load() -> Result<Option<String>, String> {
    with_context(|env, context| {
        let result = env
            .call_static_method(
                jni_str!("com/crafthost/android/SecretVault"),
                jni_str!("load"),
                jni_sig!("(Landroid/content/Context;)Ljava/lang/String;"),
                &[JValue::Object(context)],
            )
            .map_err(|error| format!("Android token vault failed: {error}"))?;
        let object = result
            .l()
            .map_err(|error| format!("Android token vault failed: {error}"))?;
        if object.as_raw().is_null() {
            return Ok(None);
        }
        let token = env
            .cast_local::<JString>(object)
            .map_err(|error| format!("Android token vault failed: {error}"))?
            .to_string();
        Ok(Some(token))
    })
}

/// Remove the saved Discord bot token from the Android vault.
pub fn discord_token_clear() -> Result<(), String> {
    with_context(|env, context| {
        env.call_static_method(
            jni_str!("com/crafthost/android/SecretVault"),
            jni_str!("clear"),
            jni_sig!("(Landroid/content/Context;)V"),
            &[JValue::Object(context)],
        )
        .map_err(|error| format!("Android token vault failed: {error}"))?;
        Ok(())
    })
}

/// Open a link in the default Android browser.
pub fn open_url(url: &str) -> Result<(), String> {
    with_context(|env, context| {
        let url_text = env
            .new_string(url)
            .map_err(|error| format!("Could not pass the link: {error}"))?;
        env.call_static_method(
            jni_str!("com/crafthost/android/MainActivity"),
            jni_str!("openUrl"),
            jni_sig!("(Landroid/content/Context;Ljava/lang/String;)V"),
            &[JValue::Object(context), JValue::from(&url_text)],
        )
        .map_err(|error| format!("Could not open the link: {error}"))?;
        Ok(())
    })
}
