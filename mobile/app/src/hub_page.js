// Put on the board's page by the app. It can call nothing of the app's.
(() => {
  if (location.hostname !== '127.0.0.1') return;
  addEventListener('DOMContentLoaded', () => {
    // The forwarder's own word while the hub is away: try again, so it comes back by itself.
    if (document.contentType === 'text/plain' && document.body.textContent === 'hub not reachable') {
      setTimeout(() => location.reload(), 3000);
    }
  });
})();
