// The app's own page: pair, pick a hub, and wait for one that is away. The board replaces it.
const invoke = (command, args) => window.__TAURI_INTERNALS__.invoke(command, args);
const $ = id => document.getElementById(id);
const say = text => ($('said').textContent = text);
const show = id => {
  for (const main of document.querySelectorAll('main')) main.hidden = main.id !== id;
  say('');
};
const titled = hub => (hub.name ? `${hub.name} (${hub.address})` : hub.address);

/** The hub being opened, until another screen is chosen. */
let waiting = null;
let retry;

function failed(trouble) {
  if (trouble?.kind === 'damaged') return show('damaged');
  say(trouble?.message ?? String(trouble));
}

async function home() {
  waiting = null;
  clearTimeout(retry);
  await invoke('cancel').catch(() => {});
  show('home');
  let hubs = [];
  try {
    hubs = await invoke('hubs');
  } catch (trouble) {
    return failed(trouble);
  }
  $('list').replaceChildren(
    ...hubs.map(hub => {
      const item = document.createElement('li');
      const go = document.createElement('button');
      go.textContent = titled(hub);
      go.onclick = () => open(hub.id, titled(hub));
      const remove = document.createElement('button');
      remove.textContent = 'Forget';
      remove.className = 'quiet';
      remove.onclick = async () => {
        if (remove.textContent === 'Forget') return void (remove.textContent = 'Forget: sure?');
        await invoke('forget', {id: hub.id}).then(home, failed);
      };
      item.append(go, remove);
      return item;
    }),
  );
}

/** Opens the board; a hub that is away is tried again, less and less often. */
async function open(id, title, delay = 1000) {
  waiting = {id, title};
  clearTimeout(retry);
  if ($('wait').hidden) show('wait');
  $('wait-title').textContent = `Connecting to ${title}`;
  try {
    await invoke('open', {id});
  } catch (trouble) {
    // Stale: a later call is under way, and a retry here would take over from it.
    if (waiting?.id !== id || trouble?.kind === 'stale') return;
    if (trouble?.kind === 'damaged') return show('damaged');
    $('wait-title').textContent = title;
    say(trouble?.kind === 'refused' ? `${trouble.message}. If it was removed there, forget it here and pair again.` : (trouble?.message ?? String(trouble)));
    retry = setTimeout(() => open(id, title, Math.min(delay * 2, 15000)), delay);
  }
}

// Back to the app, or a network again: try at once.
const again = () => {
  if (waiting && document.visibilityState === 'visible') open(waiting.id, waiting.title);
};
document.addEventListener('visibilitychange', again);
addEventListener('online', again);

async function confirm(link) {
  let hub;
  try {
    hub = await invoke('read_link', {link});
  } catch (trouble) {
    return failed(trouble);
  }
  show('confirm');
  $('who').textContent = titled(hub);
  // A pairing the person left may still be running.
  $('pair').disabled = false;
  $('pair').onclick = async () => {
    $('pair').disabled = true;
    say('Pairing');
    let left = false;
    try {
      const paired = await invoke('pair', {link, device: $('device').value});
      $('link').value = '';
      await open(paired.id, titled(paired));
    } catch (trouble) {
      // Left by "Cancel": the list, if it is what is shown, may have the hub by now.
      left = trouble?.kind === 'stale';
      if (left) return $('home').hidden || home();
      failed(trouble);
    } finally {
      // The button may be a later pairing's by now.
      if (!left) $('pair').disabled = false;
    }
  };
}

const scanning = on => {
  document.body.classList.toggle('scanning', on);
  document.documentElement.style.background = on ? 'transparent' : '';
  $('scanning').hidden = !on;
};
$('scan').onclick = async () => {
  try {
    let state = (await invoke('plugin:barcode-scanner|check_permissions')).camera;
    if (state !== 'granted') state = (await invoke('plugin:barcode-scanner|request_permissions')).camera;
    if (state !== 'granted') return say('The app may not use the camera: allow it in the settings, or paste the link.');
    scanning(true);
    const found = await invoke('plugin:barcode-scanner|scan', {formats: ['QR_CODE'], windowed: true});
    scanning(false);
    await confirm(found.content);
  } catch (error) {
    scanning(false);
    say(`Not scanned: ${error?.message ?? error}`);
  }
};
$('cancel-scan').onclick = () => {
  scanning(false);
  invoke('plugin:barcode-scanner|cancel').catch(() => {});
};
$('read').onclick = () => confirm($('link').value);
$('cancel-pair').onclick = home;
$('cancel-wait').onclick = home;
$('start-over').onclick = () =>
  invoke('start_over').then(home, trouble => say(`${trouble?.message ?? trouble}. Clear the app's data in the system's settings, then pair again.`));
$('device').value = /Android/.test(navigator.userAgent) ? 'Android phone' : 'iPhone';

/** The app says where to go after `#`; alone, one paired hub opens at once. */
async function start() {
  const then = location.hash.slice(1);
  await home();
  const items = [...document.querySelectorAll('#list li button:first-child')];
  if (then.startsWith('open=')) {
    const hubs = await invoke('hubs').catch(() => []);
    const hub = hubs.find(h => h.id === then.slice(5));
    if (hub) await open(hub.id, titled(hub));
  } else if (!then && items.length === 1) {
    items[0].click();
  }
}
addEventListener('hashchange', start);
start();
