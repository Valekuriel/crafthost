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

/// Pick one document and return the private app copy. `extensions` is a
/// comma-separated list such as `zip` or `png,jpg`. Returns `None` on cancel.
pub fn pick_file(extensions: &str) -> Result<Option<PathBuf>, String> {
    with_context(|env, context| {
        let extensions_text = env
            .new_string(extensions)
            .map_err(|error| format!("Could not open the Android file picker: {error}"))?;
        let result = env
            .call_static_method(
                jni_str!("com/crafthost/android/MainActivity"),
                jni_str!("pickFile"),
                jni_sig!("(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;"),
                &[JValue::Object(context), JValue::from(&extensions_text)],
            )
            .map_err(|error| format!("Could not open the Android file picker: {error}"))?;
        let object = result
            .l()
            .map_err(|error| format!("Android file picker failed: {error}"))?;
        if object.as_raw().is_null() {
            return Ok(None);
        }
        let text = env
            .cast_local::<JString>(object)
            .map_err(|error| format!("Android file picker failed: {error}"))?;
        Ok(Some(PathBuf::from(text.to_string())))
    })
}

/// Pick a folder. `for_new_server` creates an empty destination folder inside
/// the app sandbox; otherwise the selected tree is copied into it.
pub fn pick_folder(for_new_server: bool) -> Result<Option<PathBuf>, String> {
    with_context(|env, context| {
        let result = env
            .call_static_method(
                jni_str!("com/crafthost/android/MainActivity"),
                jni_str!("pickFolder"),
                jni_sig!("(Landroid/content/Context;Z)Ljava/lang/String;"),
                &[JValue::Object(context), JValue::Bool(for_new_server)],
            )
            .map_err(|error| format!("Could not open the Android folder picker: {error}"))?;
        let object = result
            .l()
            .map_err(|error| format!("Android folder picker failed: {error}"))?;
        if object.as_raw().is_null() {
            return Ok(None);
        }
        let text = env
            .cast_local::<JString>(object)
            .map_err(|error| format!("Android folder picker failed: {error}"))?;
        Ok(Some(PathBuf::from(text.to_string())))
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
