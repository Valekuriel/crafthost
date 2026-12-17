plugins {
    id("com.android.application")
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
        versionCode = 401
        versionName = "0.4.1"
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
