package io.github.kirmalyshev.agentfleet.phone

import android.app.AlertDialog
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Typeface
import android.os.Bundle
import android.text.TextUtils
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.webkit.ServiceWorkerController
import android.webkit.WebView
import android.widget.FrameLayout
import android.widget.TextView
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : TauriActivity() {
  // The strip with the hub's name: the app's own view above the web view, out of a page's reach.
  private var strip: TextView? = null
  private var board: WebView? = null
  private var hub: String? = null
  private var keyboard = false

  private fun dp(n: Int) = (n * resources.displayMetrics.density).toInt()

  // Where wry puts the web view up.
  override fun setContentView(view: View?) {
    super.setContentView(view)
    if (view !is WebView) return
    val label = TextView(this)
    label.gravity = Gravity.CENTER
    label.typeface = Typeface.create(Typeface.MONOSPACE, Typeface.BOLD)
    label.textSize = 13f
    label.maxLines = 1
    label.ellipsize = TextUtils.TruncateAt.END
    label.setPadding(dp(16), 0, dp(16), 0)
    label.setOnClickListener { stripPressed() }
    colour(label, resources.configuration)
    (view.parent as ViewGroup).addView(
      label, FrameLayout.LayoutParams(FrameLayout.LayoutParams.MATCH_PARENT, dp(32), Gravity.TOP))
    strip = label
    board = view
    place()
  }

  private fun colour(label: TextView, config: Configuration) {
    val night = config.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
    label.setTextColor(Color.parseColor(if (night) "#ece8f4" else "#110f18"))
    label.setBackgroundColor(Color.parseColor(if (night) "#1f1b2a" else "#fdfcff"))
  }

  // Light or dark may change while the app is open, and the activity is not made anew for it.
  override fun onConfigurationChanged(newConfig: Configuration) {
    super.onConfigurationChanged(newConfig)
    strip?.let { colour(it, newConfig) }
    place()
  }

  // In the app's library: to the list of hubs.
  private external fun stripPressed()
  private external fun leaveBoard()

  private var asking: AlertDialog? = null

  // Before a board is left whose page alone holds typed words, or does not say.
  fun askBeforeLeaving(words: String) {
    if (asking?.isShowing == true) return
    asking = AlertDialog.Builder(this)
      .setMessage(words)
      .setNegativeButton("Stay", null)
      .setPositiveButton("Go") { _, _ -> leaveBoard() }
      .show()
  }

  /** The app's Rust calls this: the hub whose board is up, or `null` for the app's own pages. */
  fun showHub(name: String?) {
    hub = name
    place()
  }

  // While one types the strip goes: every line counts.
  private fun place() {
    val label = strip ?: return
    val view = board ?: return
    val shown = hub != null && !keyboard
    label.text = hub?.let { "$it ▾" }
    label.contentDescription = hub?.let { "$it, switch hub" }
    label.visibility = if (shown) View.VISIBLE else View.GONE
    val at = view.layoutParams as FrameLayout.LayoutParams
    at.topMargin = if (shown) dp(32) else 0
    view.layoutParams = at
    // One ground for the status bar and the strip, else the page's own colour.
    val night = resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK == Configuration.UI_MODE_NIGHT_YES
    val ground = if (shown) (if (night) "#1f1b2a" else "#fdfcff") else (if (night) "#110f18" else "#faf8fd")
    (view.parent as View).setBackgroundColor(Color.parseColor(ground))
  }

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
      keyboard = insets.isVisible(WindowInsetsCompat.Type.ime())
      place()
      WindowInsetsCompat.CONSUMED
    }
  }
}
