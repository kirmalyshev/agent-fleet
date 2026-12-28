// Does this board hold typed words in the page alone? The phone app asks it before it leaves a
// board it will load anew (#2724): what is in storage is there again, the rest is not. `true`,
// `false`, or `null` (cannot say). test/unsentMemory.browser.test.ts holds it to this board.
(() => {
  try {
    // The forwarder's plain word while a hub is away: nothing was typed into it.
    if (document.contentType !== 'text/html') return false;
    const fields = document.querySelectorAll('textarea:not(.xterm-helper-textarea), input[type="text"]:not([data-pane-field]), input:not([type]):not([data-pane-field])');
    const stored = Object.values(localStorage).join('\n');
    const typed = [...fields].some(field => {
      const label = field.getAttribute('aria-label') ?? field.labels?.[0]?.textContent ?? '';
      // Whatever the key it is kept under, as JSON writes it.
      return !/^(filter|find|search)/i.test(label.trim()) && !!field.value.trim() && !stored.includes(JSON.stringify(field.value).slice(1, -1));
    });
    // Words a card holds while its field is away.
    return typed || !!document.querySelector('[data-unsent]');
  } catch {
    return null;
  }
})();
