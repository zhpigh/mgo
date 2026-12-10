plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "dev.mgo.app"
    compileSdk = 35

    defaultConfig {
        applicationId = "dev.mgo.app"
        minSdk = 26
        targetSdk = 35
        versionCode = 1
        versionName = "2.0.0"

        ndk {
            abiFilters += listOf("arm64-v8a")
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = true
            isShrinkResources = true
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    sourceSets {
        getByName("main") {
            // Wire the existing Direction C1 AccessibilityService directly without duplication.
            java.srcDirs("src/main/java", "..")
            jniLibs.srcDirs("src/main/jniLibs")
        }
    }
}

// Zero Flutter / React Native / Jetpack Compose bloat: pure Android platform APIs only
// (Activity + SurfaceView + MediaCodec + AccessibilityService + libmgo_mobile_ffi.so).
dependencies {
}
