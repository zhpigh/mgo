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
            // Disjoint source roots: primary app sources + single-file synced Direction C1 service
            // (zero overlapping parent directories, zero duplicate class errors).
            java.srcDirs("src/main/java", layout.buildDirectory.dir("generated/source/selfbridge"))
            jniLibs.srcDirs("src/main/jniLibs")
        }
    }
}

val syncSelfBridge by tasks.registering(Copy::class) {
    from(rootProject.file("MgoSelfBridgeService.kt"))
    into(layout.buildDirectory.dir("generated/source/selfbridge/dev/mgo/selfbridge"))
}

tasks.named("preBuild") {
    dependsOn(syncSelfBridge)
}

// Zero Flutter / React Native / Jetpack Compose bloat: pure Android platform APIs only
// (Activity + SurfaceView + MediaCodec + AccessibilityService + libmgo_mobile_ffi.so).
dependencies {
}
