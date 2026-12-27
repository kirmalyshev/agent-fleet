# The QR scanner's ML Kit finds its parts by reflection, which R8 does not see: without these
# a release build dies with a NullPointerException as soon as the scanner is opened.
-keep class com.google.mlkit.** { *; }
-keep class com.google.android.gms.internal.mlkit_** { *; }
-keep class * implements com.google.firebase.components.ComponentRegistrar { *; }
