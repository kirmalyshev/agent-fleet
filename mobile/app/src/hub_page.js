// Put on the board's page by the app. It can call nothing of the app's: its one way back is a
// navigation the app catches.
(() => {
  if (location.hostname !== '127.0.0.1') return;
  addEventListener('DOMContentLoaded', () => {
    // The forwarder's own word while the hub is away: try again, so it comes back by itself.
    if (document.contentType === 'text/plain' && document.body.textContent === 'hub not reachable') {
      setTimeout(() => location.reload(), 3000);
    }
    const button = document.createElement('button');
    button.textContent = 'Hubs';
    button.setAttribute('aria-label', 'Hubs');
    Object.assign(button.style, {position: 'fixed', top: '2px', left: '50%', transform: 'translateX(-50%)', zIndex: '2147483647', font: '12px sans-serif', padding: '2px 10px', borderRadius: '10px', border: '1px solid #888', background: '#222', color: '#eee', opacity: '0.7'});
    button.addEventListener('click', () => location.assign('/__app/hubs'));
    document.body.append(button);
  });
})();
