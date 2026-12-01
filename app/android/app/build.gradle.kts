import java.util.Properties

plugins {
    id("com.android.application")
    // The Flutter Gradle Plugin must be applied after the Android and Kotlin Gradle plugins.
    id("dev.flutter.flutter-gradle-plugin")
}

// Release signing, in this order: android/key.properties (storeFile, storePassword, keyAlias,
// keyPassword), or the BRAGI_ANDROID_KEYSTORE, BRAGI_ANDROID_KEYSTORE_PASSWORD, BRAGI_ANDROID_KEY_ALIAS
// and BRAGI_ANDROID_KEY_PASSWORD environment variables. Neither is ever in git. With neither, a release
// build is signed with the debug key and is only good for local testing; a store or F-Droid upload
// must be built with a real key (docs/RELEASES.md, "Android signing").
val keyProps = Properties().apply {
    val f = rootProject.file("key.properties")
    if (f.exists()) {
        f.inputStream().use { load(it) }
    } else if (System.getenv("BRAGI_ANDROID_KEYSTORE") != null) {
        setProperty("storeFile", System.getenv("BRAGI_ANDROID_KEYSTORE"))
        setProperty("storePassword", System.getenv("BRAGI_ANDROID_KEYSTORE_PASSWORD") ?: "")
        setProperty("keyAlias", System.getenv("BRAGI_ANDROID_KEY_ALIAS") ?: "upload")
        setProperty("keyPassword", System.getenv("BRAGI_ANDROID_KEY_PASSWORD") ?: "")
    }
}

android {
    namespace = "org.weirdbrains.bragi"
    compileSdk = flutter.compileSdkVersion
    ndkVersion = flutter.ndkVersion

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    defaultConfig {
        applicationId = "org.weirdbrains.bragi"
        minSdk = flutter.minSdkVersion
        targetSdk = flutter.targetSdkVersion
        // Uses the version code from pubspec.yaml. When using split APKs, 1000 * ABI_VERSION
        // is added automatically by Flutter. (https://developer.android.com/studio/build/configure-apk-splits#configure-APK-versions)
        // You can force using the value of versionCode by specifying the `-P force-version-code-ignoring-abi=true`
        // flag during build.
        versionCode = flutter.versionCode
        versionName = flutter.versionName
    }

    // Native libraries are compressed inside the APK and extracted on install (as Morph).
    packaging {
        jniLibs {
            useLegacyPackaging = true
        }
    }

    signingConfigs {
        if (keyProps.containsKey("storeFile")) {
            create("release") {
                storeFile = rootProject.file(keyProps.getProperty("storeFile"))
                storePassword = keyProps.getProperty("storePassword")
                keyAlias = keyProps.getProperty("keyAlias")
                keyPassword = keyProps.getProperty("keyPassword")
            }
        }
    }

    buildTypes {
        release {
            signingConfig = signingConfigs.findByName("release") ?: signingConfigs.getByName("debug")
        }
    }
}

kotlin {
    compilerOptions {
        jvmTarget = org.jetbrains.kotlin.gradle.dsl.JvmTarget.JVM_17
    }
}

flutter {
    source = "../.."
}
