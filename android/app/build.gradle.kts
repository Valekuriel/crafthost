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
// Android versionCode scheme: minor * 100 + major * 10 + patch, so 0.4.4
// becomes 404 (4 * 100 + 0 * 10 + 4). It follows 0.4.3 (403) without a jump.
val androidVersionCode = versionParts[1] * 100 + versionParts[0] * 10 + versionParts[2]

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
