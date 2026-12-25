// Added to wry's RustWebView. The keyboard is told the field takes no suggestions, as terminal
// apps do, so it commits each key instead of composing a word that xterm.js has to guess at.
override fun onCreateInputConnection(outAttrs: android.view.inputmethod.EditorInfo): android.view.inputmethod.InputConnection? {
    val connection = super.onCreateInputConnection(outAttrs)
    outAttrs.inputType = android.text.InputType.TYPE_CLASS_TEXT or
        android.text.InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD or
        android.text.InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
    return connection
}
