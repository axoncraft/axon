# Add project specific ProGuard rules here.
# You can control the set of applied configuration files using the
# proguardFiles setting in build.gradle.
#
# For more details, see
#   http://developer.android.com/guide/developing/tools/proguard.html

# If your project uses WebView with JS, uncomment the following
# and specify the fully qualified class name to the JavaScript interface
# class:
#-keepclassmembers class fqcn.of.javascript.interface.for.webview {
#   public *;
#}

# Uncomment this to preserve the line number information for
# debugging stack traces.
#-keepattributes SourceFile,LineNumberTable

# If you keep the line number information, uncomment this to
# hide the original source file name.
#-renamesourcefileattribute SourceFile

-keep, includedescriptorclasses class org.rustls.platformverifier.** { *; }

# Kotlin 桥接类全部由 Rust 经 JNI 按名字反射调用；开启 R8 后必须整类保留，
# 否则方法被重命名，Keystore / 深链 / 通知 / 分享 / 原生 UI 全部静默失效
# （典型症状：冷启动后系统凭据库被判为不可用，云端凭据只能留在内存里）。
-keep class com.axon.mobile.AxonKeyStore { *; }
-keep class com.axon.mobile.AxonNotifier { *; }
-keep class com.axon.mobile.AxonDeepLinkBridge { *; }
-keep class com.axon.mobile.AxonNativeUi { *; }
-keep class com.axon.mobile.AxonShareBridge { *; }
-keep class com.axon.mobile.AxonApplication { *; }
-keep class com.axon.mobile.AxonPushNativeBridge { *; }
-keep class com.axon.mobile.AxonPushController { *; }
-keep class com.axon.mobile.AxonPushService { *; }
-keep class com.axon.mobile.AxonPushWorker { *; }
-keep class com.axon.mobile.AxonBootReceiver { *; }
-keep class com.axon.mobile.MainActivity { *; }

# WorkManager 的 Room 数据库实现在运行时按类名反射实例化
# （Class.getDeclaredConstructor 找无参构造）。release 开启 R8 优化后，
# 未被静态引用的 WorkDatabase_Impl 构造会被裁掉，冷启动时
# androidx.startup.InitializationProvider 直接抛：
#   NoSuchMethodException: androidx.work.impl.WorkDatabase_Impl.<init> []
# 下面几条规则同时保住 Room 生成类与其反射入口。
-keep class androidx.work.impl.WorkDatabase_Impl { *; }
-keep class * extends androidx.room.RoomDatabase
-keep @androidx.room.Entity class *
-keep class * extends androidx.work.ListenableWorker { *; }
-dontwarn androidx.room.paging.**
