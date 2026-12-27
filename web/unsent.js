// Does this board hold words the hub does not have? The phone app asks it of the page it has
// loaded before it changes to another hub (#2724), and reads the answer as `true`, `false` or
// "cannot say" and nothing else. It reads the page as a stranger, so any hub's board answers;
// test/unsent.browser.test.ts holds it to the board of this repository. The caller takes `null`, and
// no answer in time, as "maybe there are".
(() => {
  try {
    if (document.contentType !== 'text/html') return null;
    // What is typed into a terminal is in the program on the computer already: xterm's own field,
    // and Android's (`data-pane-field`). A pane's message field is an ordinary textarea, found here
    // while it is shown and in the cards' drafts in storage after it is left.
    const fields = document.querySelectorAll('textarea:not(.xterm-helper-textarea), input[type="text"]:not([data-pane-field]), input:not([type]):not([data-pane-field])');
    const typed = [...fields].some(field => {
      const label = field.getAttribute('aria-label') ?? field.labels?.[0]?.textContent ?? '';
      // A search or a filter is no words for the hub.
      return !/^(filter|find|search)/i.test(label.trim()) && !!field.value.trim();
    });
    const kept = key => Object.values(JSON.parse(localStorage.getItem(key) ?? '{}'));
    return (
      typed ||
      // A pane's words not confirmed as sent: the page holds them in memory alone.
      !!document.querySelector('[data-unsent]') ||
      // `base`: a goal's reword, unsent also where its first field was emptied.
      kept('agent-fleet-inbox-cards').some(card => !!(card.draft?.trim() || card.files?.length || card.note || card.base)) ||
      kept('agent-fleet-inbox-presses').length > 0
    );
  } catch {
    return null;
  }
})();
