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

-keepclasseswithmembernames,includedescriptorclasses class * {
    native <methods>;
}

-keepclassmembers class com.aspi.splits_coach.MainActivity$AndroidNotificationBridge {
    @android.webkit.JavascriptInterface <methods>;
}
-keepclassmembers class com.aspi.splits_coach.MainActivity {
    native <methods>;
}
-keep class com.aspi.splits_coach.MorningReadinessWorker { *; }
-keep class com.aspi.splits_coach.MorningBootReceiver { *; }
-keepclassmembers class com.aspi.splits_coach.MainActivity$AndroidNotificationBridge {
    @android.webkit.JavascriptInterface <methods>;
}
# Keep WorkManager Room DB, Workers, and App Startup Initializers under R8 full mode
-keep class * extends androidx.room.RoomDatabase { public <init>(); }
-keep class androidx.work.impl.WorkDatabase_Impl { *; }
-keep class * extends androidx.work.ListenableWorker { public <init>(android.content.Context, androidx.work.WorkerParameters); }
-keep class * implements androidx.startup.Initializer { public <init>(); }
