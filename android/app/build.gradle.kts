import java.io.File

plugins {
    id("com.android.application")
}

// The root Cargo.toml is the one source for the release version. Read it here
// instead of keeping a second Android version that can fall behind.
val cargoToml = File(rootProject.projectDir, "../Cargo.toml").readText()
val cargoVersion = Regex("""(?m)^version = "([^"]+)"""")
    .find(cargoToml)
    ?.groupValues
    ?.get(1)
    ?: error("Could not read the Crafthost version from ../Cargo.toml")
val versionParts = cargoVersion.split(".").map {
    it.toIntOrNull() ?: error("Invalid version in ../Cargo.toml: $cargoVersion")
}
require(versionParts.size == 3) { "Expected major.minor.patch in ../Cargo.toml: $cargoVersion" }
// Android versionCode scheme: minor * 100 + major * 10 + patch, so 0.4.5
// becomes 405 (4 * 100 + 0 * 10 + 5). It follows 0.4.4 (404) without a jump.
// Release build counter lives in src/version.rs (e.g. 0.4.7+2 -> 2). It is
// added to the version code so a same-version update installs over the old APK.
val versionRs = File(rootProject.projectDir, "../src/version.rs").readText()
val buildCounter = Regex("""(?m)^pub const BUILD: u32 = (\d+);""")
    .find(versionRs)
    ?.groupValues
    ?.get(1)
    ?.toIntOrNull()
    ?: 0
val androidVersionCode =
    versionParts[1] * 100 + versionParts[0] * 10 + versionParts[2] + buildCounter

android {
    namespace = "com.crafthost.android"
    compileSdk = 37

    defaultConfig {
        applicationId = "com.crafthost.android"
        minSdk = 26
        // 28 keeps exec permission for the managed Java runtime in the app's
        // private folder (Android 10+ blocks exec there for targetSdk >= 29).
        targetSdk = 28
        versionCode = androidVersionCode
        versionName = cargoVersion
    }

    // Side-loaded app, not a Play Store upload: SDK 28 is intentional for the
    // managed Java runtime, so the Play-target lint is not a release blocker.
    lint {
        disable += "ExpiredTargetSdkVersion"
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = signingConfigs.getByName("debug")
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
}
