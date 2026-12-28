# Called from the app's Rust by name, which R8 does not see.
-keepclassmembers class io.github.kirmalyshev.agentfleet.phone.MainActivity {
  public void showHub(java.lang.String);
  public void askBeforeLeaving(java.lang.String);
}
-keepclasseswithmembernames class io.github.kirmalyshev.agentfleet.phone.MainActivity { native <methods>; }
