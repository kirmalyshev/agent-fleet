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
/** The list of hubs, as last read. */
let known = [];
/** Whether the list offers to forget. */
let editing = false;
/** What each hub answered on this visit of the list, or is being asked. */
let answers = new Map();

function failed(trouble) {
  if (trouble?.kind === 'damaged') return show('damaged');
  say(trouble?.message ?? String(trouble));
}

const element = (tag, text, className) => {
  const made = document.createElement(tag);
  made.textContent = text;
  if (className) made.className = className;
  return made;
};

/** A hub's row: its name and address, then `notes`. The address stays: two hubs may have one name. */
function row(hub, ...notes) {
  const go = element('button', '', 'row');
  const lines = [element('span', hub.name ?? hub.address, 'name'), element('span', hub.name ? hub.address : 'no name', 'dim'), ...notes];
  // With spaces between, for whoever reads the row as one text.
  go.append(...lines.flatMap(line => [line, ' ']));
  go.onclick = () => open(hub);
  return go;
}

const STATE = {away: 'Not answering', refused: 'Does not let this phone in'};

/** Asks a hub once whether it answers, and writes it on its row. Only for a row on the screen. */
async function check(id, note) {
  if (!answers.has(id)) answers.set(id, invoke('check', {id}).catch(() => 'away'));
  const answer = await answers.get(id);
  note.textContent = STATE[answer] ?? '';
  note.className = STATE[answer] ? 'warn' : '';
}

function list() {
  const kept = known.find(hub => hub.open);
  $('back').hidden = !kept;
  if (kept) {
    $('back').textContent = `‹ Back to ${kept.name ?? kept.address}`;
    $('back').onclick = () => open(kept);
  }
  $('edit').hidden = !known.length;
  $('edit').textContent = editing ? 'Done' : 'Edit';
  $('add').hidden = !known.length || editing;
  $('list').replaceChildren(
    ...known.map(hub => {
      const item = document.createElement('li');
      const note = element('span', hub.open ? '' : 'Checking…', 'dim');
      const go = row(hub, ...(hub.open ? [element('span', '✓ Open now', 'now')] : []), note);
      if (hub.open) item.className = 'open';
      else check(hub.id, note);
      const remove = element('button', 'Forget', 'forget');
      remove.hidden = !editing;
      remove.onclick = async () => {
        if (remove.textContent === 'Forget') return void (remove.textContent = 'Forget: sure?');
        await invoke('forget', {id: hub.id}).then(home, failed);
      };
      item.append(go, remove);
      return item;
    }),
  );
}

async function home() {
  waiting = null;
  clearTimeout(retry);
  await invoke('cancel').catch(() => {});
  show('home');
  try {
    known = await invoke('hubs');
  } catch (trouble) {
    return failed(trouble);
  }
  editing = false;
  answers = new Map();
  // With no hub yet, pairing is all there is to do.
  $('form').hidden = known.length > 0;
  list();
}

/** Opens the board; a hub that is away is tried again, less and less often. */
async function open(hub, delay = 1000) {
  const name = hub.name ?? hub.address;
  const another = waiting?.id !== hub.id;
  waiting = hub;
  clearTimeout(retry);
  $('reopen').hidden = true;
  // The board behind the list is gone back to as it was; else it is opened as any other.
  if (hub.open) {
    const went = await invoke('back', {id: hub.id}).catch(() => 'no');
    if (went === 'went' || waiting?.id !== hub.id) return;
    hub.open = false;
    if (went === 'lost') return lost(hub);
  }
  if ($('wait').hidden) show('wait');
  // A retry keeps the words of the failure before it on the screen.
  if (another) {
    $('wait-why').textContent = '';
    $('wait-title').textContent = `Connecting to ${name}`;
    $('wait-address').textContent = hub.name ? hub.address : '';
    const others = known.filter(other => other.id !== hub.id);
    $('others-box').hidden = !others.length;
    $('others').replaceChildren(
      ...others.map(other => {
        const item = document.createElement('li');
        item.append(row(other));
        return item;
      }),
    );
  }
  try {
    await invoke('open', {id: hub.id});
  } catch (trouble) {
    // Stale: a later call is under way, and a retry here would take over from it.
    if (waiting?.id !== hub.id || trouble?.kind === 'stale') return;
    if (trouble?.kind === 'damaged') return show('damaged');
    const refused = trouble?.kind === 'refused';
    $('wait-title').textContent = refused ? name : `${name} is not answering`;
    $('wait-why').textContent = (refused ? `${trouble.message}. If it was removed there, forget it here and pair again.` : `${trouble?.message ?? trouble}. Trying again.`);
    retry = setTimeout(() => open(hub, Math.min(delay * 2, 15000)), delay);
  }
}

/** Said before the board is loaded anew, which clears what it kept: the person goes on. */
function lost(hub) {
  const name = hub.name ?? hub.address;
  // Nothing opens it by itself.
  waiting = null;
  show('wait');
  $('wait-title').textContent = `The connection to ${name} was lost`;
  $('wait-address').textContent = hub.name ? hub.address : '';
  $('wait-why').textContent = 'The phone closed it. What was typed there and not sent is lost.';
  $('others-box').hidden = true;
  $('reopen').textContent = `Open ${name}`;
  $('reopen').hidden = false;
  $('reopen').onclick = () => open(hub);
}

// Back to the app, or a network again: try at once.
const again = () => {
  if (waiting && document.visibilityState === 'visible') open(waiting);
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
      known = await invoke('hubs');
      await open(paired);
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
$('edit').onclick = () => {
  editing = !editing;
  list();
};
$('add').onclick = () => {
  $('form').hidden = false;
  $('add').hidden = true;
  $('form').scrollIntoView();
};
$('start-over').onclick = () =>
  invoke('start_over').then(home, trouble => say(`${trouble?.message ?? trouble}. Clear the app's data in the system's settings, then pair again.`));
$('device').value = /Android/.test(navigator.userAgent) ? 'Android phone' : 'iPhone';

/** The app says where to go after `#`; alone, one paired hub opens at once. */
async function start() {
  const then = location.hash.slice(1);
  await home();
  if (then.startsWith('open=')) {
    const hub = known.find(h => h.id === then.slice(5));
    if (hub) await open(hub);
  } else if (!then && known.length === 1) {
    await open(known[0]);
  }
}
addEventListener('hashchange', start);
start();
