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
/** The hub the person said to switch to, unsent words or not. */
let agreed = null;
/** What each hub answered on this visit of the list, or is being asked. */
let answers = new Map();
/** The answers that have come. */
let heard = new Map();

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
  const asked = answers.get(id);
  const answer = await asked;
  if (answers.get(id) === asked) heard.set(id, answer);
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
      // The open hub too: its answer, if it has come by the press, spares a look at a dead board.
      check(hub.id, note);
      const remove = element('button', 'Forget', 'forget');
      remove.hidden = !editing;
      remove.onclick = async () => {
        if (remove.textContent === 'Forget') {
          remove.textContent = 'Forget: sure?';
          // One question, which also says it when the open hub's words go with it.
          if (hub.open && (await invoke('unsent').catch(() => 'maybe')) !== 'no') remove.textContent = 'Forget: unsent words are lost';
          return;
        }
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
  heard = new Map();
  agreed = null;
  // With no hub yet, pairing is all there is to do.
  $('form').hidden = known.length > 0;
  list();
}

const AWAY = 'The hub could not be reached. Trying again.';

/**
 * Another hub takes the kept board's place, and with it what that board kept: asked first, when
 * there are unsent words or the board did not say. `false`: the question is on the screen.
 */
async function mayLeave(hub) {
  const left = known.find(other => other.open);
  if (!left || left.id === hub.id || agreed === hub.id) return true;
  const words = await invoke('unsent').catch(() => 'maybe');
  if (words === 'no') return true;
  const name = left.name ?? left.address;
  waiting = null;
  clearTimeout(retry);
  show('ask');
  $('ask-words').textContent = words === 'yes' ? `Unsent words on ${name} will be lost.` : `${name} did not answer. Unsent words there may be lost.`;
  $('stay').onclick = home;
  $('switch').onclick = () => {
    agreed = hub.id;
    open(hub);
  };
  return false;
}

/** The waiting screen for `hub`, with the other hubs to go to. */
function waitFor(hub) {
  if ($('wait').hidden) show('wait');
  $('wait-why').textContent = '';
  $('wait-title').textContent = `Connecting to ${hub.name ?? hub.address}`;
  $('wait-address').textContent = [hub.name && hub.address, hub.atStart && 'open last time'].filter(Boolean).join(' · ');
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

/**
 * Opens the board; a hub that is away is tried again, less and less often. `told`: what the app
 * has just heard from the hub.
 */
async function open(hub, delay = 1000, told) {
  if (!(await mayLeave(hub))) return;
  const name = hub.name ?? hub.address;
  // A retry keeps the words of the failure before it on the screen.
  const another = waiting?.id !== hub.id;
  waiting = hub;
  clearTimeout(retry);
  const failing = (title, why) => {
    if (another || $('wait').hidden) waitFor(hub);
    $('wait-title').textContent = title;
    $('wait-why').textContent = why;
    retry = setTimeout(() => open(hub, Math.min(delay * 2, 15000)), delay);
  };
  // The board behind the list is gone back to as it was; else it is opened as any other.
  if (hub.open) {
    // While it is waited for, it is asked anew. From the list, what it said there, if it has:
    // the way back itself waits for nothing.
    const answer = told ?? (another ? heard.get(hub.id) : await invoke('check', {id: hub.id}).catch(() => 'away'));
    if (waiting?.id !== hub.id) return;
    // Away: the board stays kept, and is gone back to when the hub answers.
    if (answer === 'away') return failing(`${name} is not answering`, AWAY);
    if (answer !== 'refused') {
      const went = await invoke('back', {id: hub.id}).catch(() => 'no');
      if (went === 'went' || waiting?.id !== hub.id) return;
    }
    hub.open = false;
  }
  if (another || $('wait').hidden) waitFor(hub);
  try {
    await invoke('open', {id: hub.id});
  } catch (trouble) {
    // Stale: a later call is under way, and a retry here would take over from it.
    if (waiting?.id !== hub.id || trouble?.kind === 'stale') return;
    if (trouble?.kind === 'damaged') return show('damaged');
    if (trouble?.kind === 'refused') failing(name, `${trouble.message}. If it was removed there, forget it here and pair again.`);
    else failing(`${name} is not answering`, trouble?.kind === 'unreachable' ? AWAY : `${trouble?.message ?? trouble}. Trying again.`);
  }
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

/**
 * The app says where to go after `#`. At a start, with no board kept, it opens the hub that was open
 * last, and one paired hub opens at once.
 */
async function start() {
  const then = location.hash.slice(1);
  await home();
  if (then.startsWith('open=')) {
    const hub = known.find(h => h.id === then.slice(5));
    if (hub) await open(hub);
  } else if (then.startsWith('wait=')) {
    // The hub of the board just left does not answer.
    const hub = known.find(h => h.id === then.slice(5));
    if (hub) await open(hub, 1000, 'away');
  } else if (!then) {
    const last = !known.some(hub => hub.open) && known.find(hub => hub.last);
    if (last) last.atStart = true;
    const hub = last || (known.length === 1 && known[0]);
    if (hub) await open(hub);
  }
}
addEventListener('hashchange', start);
start();
