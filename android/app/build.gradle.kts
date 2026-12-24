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
// Stable versions look like 0.4.8; beta builds add -beta.1, -beta.2, and so on.
val versionMatch = Regex("""^(\d+)\.(\d+)\.(\d+)(?:-beta\.(\d+))?$""").matchEntire(cargoVersion)
    ?: error("Expected major.minor.patch or major.minor.patch-beta.N in ../Cargo.toml: $cargoVersion")
val versionMajor = versionMatch.groupValues[1].toInt()
val versionMinor = versionMatch.groupValues[2].toInt()
val versionPatch = versionMatch.groupValues[3].toInt()
val betaNumber = versionMatch.groupValues[4].toIntOrNull()
// Android versionCode scheme from 0.4.8 on: base * 100 + rank, where base is
// minor * 1000 + major * 100 + patch (0.4.8 -> 4008). Beta builds use rank
// 1..89 (0.4.8-beta.1 -> 400801), so beta.2 > beta.1 and every beta stays
// below the stable rank 90. Stable builds use 90 + build counter, so stable
// 0.4.8 (400890) is newer than all 0.4.8 betas and older than 0.4.9-beta.1
// (400901). Old codes 407 and 408 are far below this range, so existing
// installs accept the new build as an update.
val versionBase = versionMinor * 1000 + versionMajor * 100 + versionPatch
val versionRs = File(rootProject.projectDir, "../src/version.rs").readText()
val buildCounter = Regex("""(?m)^pub const BUILD: u32 = (\d+);""")
    .find(versionRs)
    ?.groupValues
    ?.get(1)
    ?.toIntOrNull()
    ?: 0
val androidVersionCode = if (betaNumber != null) {
    require(betaNumber in 1..89) { "Beta number must be between 1 and 89 in ../Cargo.toml: $cargoVersion" }
    versionBase * 100 + betaNumber
} else {
    require(buildCounter in 0..9) { "Build counter must be between 0 and 9 in src/version.rs: $buildCounter" }
    versionBase * 100 + 90 + buildCounter
}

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
