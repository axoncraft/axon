import java.util.Properties
import org.gradle.api.file.RegularFileProperty
import org.gradle.api.provider.ValueSource
import org.gradle.api.provider.ValueSourceParameters
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

abstract class RustlsPlatformVerifierVersion : ValueSource<String, RustlsPlatformVerifierVersion.Params> {
    interface Params : ValueSourceParameters {
        val lockFile: RegularFileProperty
    }

    companion object {
        const val CRATE_NAME = "rustls-platform-verifier-android"
    }

    override fun obtain(): String {
        val lock = parameters.lockFile.get().asFile
        val lines = lock.readLines()
        val idx = lines.indexOfFirst { it.trim() == "name = \"$CRATE_NAME\"" }
        val version = if (idx < 0) {
            null
        } else {
            lines.drop(idx + 1)
                .firstOrNull { it.trimStart().startsWith("version = ") }
                ?.substringAfter('"', "")
                ?.substringBefore('"', "")
                ?.takeIf { it.isNotEmpty() }
        }
        return version ?: error("$CRATE_NAME not found in ${lock.absolutePath}")
    }
}

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("rust")
}

val tauriProperties = Properties().apply {
    val propFile = file("tauri.properties")
    if (propFile.exists()) {
        propFile.inputStream().use { load(it) }
    }
}

// ── 发布签名 ──
// 密钥与口令一律不入库，只读不写。来源按优先级探测：
//   1) 环境变量（CI）：ANDROID_KEYSTORE_PATH + ANDROID_KEYSTORE_PASSWORD + ANDROID_KEY_ALIAS + ANDROID_KEY_PASSWORD
//   2) ~/.android/axon-release.properties（容器内即 /root/.android/axon-release.properties，随 keystore 卷走）
//   3) app/keystore.properties 或 android 根 keystore.properties（开发机本地）
// 文件字段与 Android Studio 一致：storeFile / storePassword / keyAlias / keyPassword。
val signingProps = Properties()
listOf(
    file("keystore.properties"),
    rootProject.file("keystore.properties"),
    File(System.getProperty("user.home"), ".android/axon-release.properties"),
).firstOrNull { it.isFile }?.inputStream()?.use { signingProps.load(it) }

fun signingValue(envName: String, propKey: String): String? =
    System.getenv(envName)?.takeIf { it.isNotBlank() }
        ?: signingProps.getProperty(propKey)?.takeIf { it.isNotBlank() }

val releaseKeyStore: File? = signingValue("ANDROID_KEYSTORE_PATH", "storeFile")
    ?.let { file(it).takeIf(File::isFile) }
val releaseStorePassword = signingValue("ANDROID_KEYSTORE_PASSWORD", "storePassword")
val releaseKeyAlias = signingValue("ANDROID_KEY_ALIAS", "keyAlias")
val releaseKeyPassword = signingValue("ANDROID_KEY_PASSWORD", "keyPassword")
val hasReleaseSigning = listOf(releaseKeyStore, releaseStorePassword, releaseKeyAlias, releaseKeyPassword)
    .all { it != null }

android {
    compileSdk = 36
    namespace = "com.axon.mobile"
    defaultConfig {
        manifestPlaceholders["usesCleartextTraffic"] = "true"
        applicationId = "com.axon.mobile"
        minSdk = 26
        targetSdk = 35
        versionCode = tauriProperties.getProperty("tauri.android.versionCode", "1").toInt()
        versionName = tauriProperties.getProperty("tauri.android.versionName", "1.0")
    }
    signingConfigs {
        if (hasReleaseSigning) {
            create("release") {
                storeFile = releaseKeyStore
                storePassword = releaseStorePassword
                keyAlias = releaseKeyAlias
                keyPassword = releaseKeyPassword
                // minSdk 26 不再需要 v1；v2 + v3 覆盖现行 Android 安装器。
                enableV1Signing = false
                enableV2Signing = true
                enableV3Signing = true
            }
        }
    }
    buildTypes {
        getByName("debug") {
            manifestPlaceholders["usesCleartextTraffic"] = "true"
            isDebuggable = true
            isJniDebuggable = true
            isMinifyEnabled = false
            packaging {
                jniLibs.keepDebugSymbols.add("*/arm64-v8a/*.so")
                jniLibs.keepDebugSymbols.add("*/armeabi-v7a/*.so")
                jniLibs.keepDebugSymbols.add("*/x86/*.so")
                jniLibs.keepDebugSymbols.add("*/x86_64/*.so")
            }
        }
        getByName("release") {
            if (hasReleaseSigning) {
                signingConfig = signingConfigs.getByName("release")
            }
            optimization {
               enable = true
            }
            proguardFiles(
                *fileTree(".") {
                  include("**/*.pro")
                  exclude("build/**")
                }.files.toTypedArray()
            )
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_1_8
        targetCompatibility = JavaVersion.VERSION_1_8
    }
    buildFeatures {
        buildConfig = true
    }
}

kotlin {
    compilerOptions {
        jvmTarget = JvmTarget.JVM_1_8
    }
}

rust {
    rootDirRel = "../../../"
}

val cargoLockFile = listOf("../../../Cargo.lock", "../../../../../Cargo.lock")
    .map { layout.projectDirectory.file(it) }
    .firstOrNull { it.asFile.exists() }
    ?: error("Cargo.lock not found for rustls-platform-verifier-android")

val rustlsPlatformVerifierVersion = providers.of(RustlsPlatformVerifierVersion::class.java) {
    parameters.lockFile.set(cargoLockFile)
}

configurations.configureEach {
    resolutionStrategy.eachDependency {
        if (requested.group == "org.rustls" && requested.name == "rustls-platform-verifier") {
            useVersion(rustlsPlatformVerifierVersion.get())
            because("native component version must match ${RustlsPlatformVerifierVersion.CRATE_NAME} in Cargo.lock")
        }
    }
}

dependencies {
    implementation("org.rustls", "rustls-platform-verifier")
    implementation("androidx.webkit:webkit:1.14.0")
    implementation("androidx.appcompat:appcompat:1.7.1")
    implementation("androidx.activity:activity-ktx:1.10.1")
    implementation("com.google.android.material:material:1.12.0")
    implementation("androidx.lifecycle:lifecycle-process:2.10.0")
    implementation("androidx.work:work-runtime-ktx:2.10.5")
    testImplementation("junit:junit:4.13.2")
    androidTestImplementation("androidx.test.ext:junit:1.1.4")
    androidTestImplementation("androidx.test.espresso:espresso-core:3.5.0")
}

apply(from = file("tauri.build.gradle.kts"))

// 缺签名就跑 release：直接失败。装不上的 unsigned 包比没有包更糟（0.0.9 的教训），
// 这条与 CI 的密钥门禁口径一致：绝不静默降级。
gradle.taskGraph.whenReady {
    if (!hasReleaseSigning && allTasks.any { it.name.contains("Release") }) {
        throw GradleException(
            "release 构建缺少签名材料，拒绝产出 unsigned APK。请提供以下任一来源后重试：\n" +
                "  1) 环境变量 ANDROID_KEYSTORE_PATH / ANDROID_KEYSTORE_PASSWORD / ANDROID_KEY_ALIAS / ANDROID_KEY_PASSWORD\n" +
                "  2) ~/.android/axon-release.properties（容器内 /root/.android/axon-release.properties）\n" +
                "  3) app/keystore.properties 或 android 根 keystore.properties\n" +
                "字段：storeFile / storePassword / keyAlias / keyPassword。",
        )
    }
}
