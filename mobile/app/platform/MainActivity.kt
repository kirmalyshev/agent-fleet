package io.github.kirmalyshev.agentfleet.phone

import android.os.Bundle
import android.view.View
import android.webkit.ServiceWorkerController
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)
    // Android has no call that unregisters a service worker, and a hub's page could leave one:
    // none reaches the network, so none carries a cookie anywhere.
    ServiceWorkerController.getInstance().serviceWorkerWebSettings.blockNetworkLoads = true
    // The web view is not resized for the keyboard or the system bars by itself, so the
    // board's key row and title would lie under them.
    ViewCompat.setOnApplyWindowInsetsListener(findViewById<View>(android.R.id.content)) { view, insets ->
      val taken = insets.getInsets(
        WindowInsetsCompat.Type.systemBars() or
          WindowInsetsCompat.Type.displayCutout() or
          WindowInsetsCompat.Type.ime()
      )
      view.setPadding(taken.left, taken.top, taken.right, taken.bottom)
      WindowInsetsCompat.CONSUMED
    }
  }
}
