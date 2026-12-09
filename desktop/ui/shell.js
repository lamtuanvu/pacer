// Deterministic browser previews: ?state=starting, ?state=permission&path=/Volumes/Drive or
// ?state=foreign&path=~/.pacer&port=5000&appPort=4317.
const query = new URLSearchParams(location.search);
const pages = {
  sessionExpired: ['Sign in to pacer', 'Your app session ended. Reconnecting to the local service…'],
  welcome: ['Your planner plans. Your other agents do the work.', ''],
  consent: ["Here's what pacer will change", ''],
  existing: ['You already have pacer', ''],
  relink: ["pacer's terminal command was removed", 'Recreate it so you and your agents can run pacer from the terminal.'],
  incomplete: ['This copy of pacer is incomplete', "The app runs pacer through a command-line tool that should come inside it, and it's missing. Download pacer again and replace this app. Your settings are kept."],
  stuck: ['pacer could not finish signing in', 'The desktop app could not connect and sign in to the local pacer service. Retrying automatically in the background.'],
  install: ['pacer needs its command-line tool', "The pacer app runs its background service through the pacer command-line tool, which isn't installed. Install it and this window continues on its own."],
  foreign: ['Another pacer is running', 'The background service belongs to the pacer folder {path}, and this app uses a different one.'],
  foreignPort: ['Another pacer is running', 'The background service for the pacer folder {path} runs on port {port}, and this app uses port {appPort}.'],
  oldService: ['Update pacer', 'This service uses an older protocol. Install a newer version of pacer.'],
  outdatedService: ['Your service needs an update', "The running service is older than this app. Update it for the current controls."],
  unverifiedService: ['Check the service version', "The desktop could not verify the running service's release. Its protocol may differ from this app's version."],
  oldApp: ['Update the pacer app', 'This service uses a newer protocol. Install a newer desktop app.'],
  protocol: ['Unable to connect', 'The local service returned an incompatible response. Install a compatible version of pacer.'],
  takeover: ["Use the app's service", ''],
};
// The tray popover has no room for the decision; it points to the window.
const compactMessages = {
  takeover: "Open the pacer window to review using the app's service.",
};
// Keep recovery markup local to this shell; no IPC capability is needed.
const relink = document.createElement('section');
relink.id = 'relink';
relink.hidden = true;
const relinkActions = document.createElement('div');
relinkActions.className = 'actions';
for (const [id, text, href, primary] of [
  ['recreate-link', 'Recreate it', 'tauri://localhost/action/relink', true],
  ['skip-relink', 'Not now', 'tauri://localhost/index.html?state=starting', false],
]) {
  const action = document.createElement('a');
  action.id = id;
  action.textContent = text;
  action.href = href;
  action.className = primary ? 'button primary' : 'button';
  relinkActions.append(action);
}
relink.append(relinkActions);
document.querySelector('main').append(relink);
// "Try again" shares the update's action row, so the page has one group of actions.
const retry = document.createElement('a');
retry.id = 'retry-service';
retry.textContent = 'Try again';
retry.href = 'tauri://localhost/action/retry-service';
retry.className = 'button primary';
retry.hidden = true;
document.querySelector('#download-latest').before(retry);
const pathChoice = document.querySelector('#path');
const pathRow = document.querySelector('#path-row');
let consentRc = null;
function updateConsentLink() {
  const addPath = !pathRow.hidden && pathChoice.checked;
  document.querySelector('#agree').href = `tauri://localhost/action/consent?path=${addPath ? '1' : '0'}`;
}
pathChoice.addEventListener('change', updateConsentLink);
function renderShell(detail) {
  const permission = detail.page === 'permission' || detail.prompt;
  for (const page of ['welcome', 'consent', 'existing', 'incomplete', 'relink', 'foreign', 'outdated-service']) {
    document.querySelector(`#${page}`).hidden = permission || (page === 'outdated-service'
      ? !['outdatedService', 'unverifiedService'].includes(detail.page) : detail.page !== page);
  }
  document.querySelector('#service-fallback').hidden = permission || compact || !['unavailable', 'startFailed', 'oldService', 'oldApp', 'protocol', 'stuck', 'sessionExpired'].includes(detail.page);
  document.querySelector('#takeover').hidden = permission || compact || detail.page !== 'takeover';
  document.querySelector('#live-service-version').textContent = detail.installed || 'Unknown';
  document.querySelector('#desktop-release-version').textContent = detail.version || 'Unknown';
  document.querySelector('#service-update-guide').hidden = compact || !['outdatedService', 'unverifiedService'].includes(detail.page);
  const showPath = !permission && detail.page === 'consent' && detail.onPath === false && Boolean(detail.rc);
  const nextRc = showPath ? detail.rc : null;
  if (!showPath || consentRc !== nextRc) pathChoice.checked = false;
  consentRc = nextRc;
  pathRow.hidden = !showPath;
  document.querySelector('#rc').textContent = detail.rc || '';
  updateConsentLink();
  document.querySelector('#existing-path').textContent = detail.path || '';
  document.querySelector('#installed-version').textContent = detail.installed || '';
  document.querySelector('#app-version').textContent = detail.version || '';
  // Same folder, different port: say so instead of claiming the folders differ.
  const copy = detail.page === 'foreign' && detail.port ? 'foreignPort' : detail.page;
  const [title, pageMessage] = pages[copy] || ['Starting pacer…', ''];
  const message = compact && compactMessages[detail.page] ? compactMessages[detail.page] : pageMessage;
  document.querySelector('h1').textContent = permission ? '' : title;
  const target = String(detail.path || '').split('/').filter(Boolean).pop() || 'your external drive';
  const status = document.querySelector('#message');
  status.textContent = permission
    ? `macOS needs your permission for pacer to read ${target}. Click Allow in the macOS dialog.`
    : message.replace('{path}', () => detail.path || 'another folder').replace('{port}', () => detail.port).replace('{appPort}', () => detail.appPort) + (detail.page === 'stuck' ? ' Logs: ~/Library/Logs/pacer/desktop.log (Linux: ~/.local/state/pacer/desktop.log).' : '');
  // The last error is technical detail (UI-12): collapsed, in the code style, never in the running text.
  const errorDetails = document.querySelector('#error-details');
  errorDetails.hidden = permission || compact || detail.page !== 'stuck' || !detail.error;
  document.querySelector('#error-detail').textContent = errorDetails.hidden ? '' : detail.error;
  status.hidden = !status.textContent;
  document.querySelector('#privacy').hidden = !permission;
  document.querySelector('#install-help').hidden = permission || detail.page !== 'install';
  // Actions run only from the main window, so the tray popover shows none.
  retry.hidden = permission || detail.page !== 'stuck' || compact;
  // The starting page spins; permission and error pages ask for something.
  document.querySelector('#spinner').hidden = permission || Boolean(pages[detail.page]);
  shownPage = permission ? null : detail.page;
  renderUpdateSection();
}
// The app's own updater (ADR 0034) needs no service. These pages are shown while the service is
// down, unusable or not this app's, so each offers the latest version (logic::SERVICE_FAILURE_PAGES).
const updatePages = ['stuck', 'unavailable', 'startFailed', 'sessionExpired', 'protocol', 'oldService', 'oldApp', 'outdatedService', 'unverifiedService', 'foreign', 'incomplete', 'install'];
const updateFailures = {
  network: "pacer couldn't reach the update server. Check your connection, then try again.",
  signature: "The download didn't pass its signature check, so it was not installed. Try again, or download the latest version.",
  permission: "pacer can't replace itself in the folder it is installed in. Download the latest version and install it by hand.",
  other: "The update couldn't finish. Try again, or download the latest version.",
};
const updatePlaces = {
  translocated: "pacer is running from the folder it was downloaded to, where macOS doesn't let it update itself. Quit pacer, move it to your Applications folder and open it again, or download the latest version.",
  readOnly: "pacer is running from a read-only disk, so it can't update itself. Move it to your Applications folder, or download the latest version.",
};
let shownPage = null;
let appUpdate = null;
function updateStatus(state) {
  const version = state.version || 'the update';
  switch (state.phase) {
    case 'unsupported': return updatePlaces[state.location] || "This build can't update itself. Download the latest version to update.";
    case 'idle': return `This is pacer ${state.current}. Install the latest version to check for a newer one and install it.`;
    case 'checking': return 'Checking for a newer version of pacer…';
    case 'upToDate': return `pacer ${state.current} is the latest version.`;
    case 'available': return `pacer ${version} is available. Installing it restarts the app.`;
    case 'downloading': {
      const share = state.total > 0 ? ` ${Math.min(100, Math.floor(state.received / state.total * 100))}%` : '';
      return `Downloading pacer ${version}…${share}`;
    }
    case 'installing': return `Installing pacer ${version}. pacer restarts in a moment.`;
    case 'failed': return updateFailures[state.failure?.kind] || updateFailures.other;
    default: return '';
  }
}
function renderUpdateSection() {
  const section = document.querySelector('#app-update');
  // The tray popover shows it too: before the app first reaches the service, the tray has only
  // this shell, and the native side runs these two actions from it as well.
  section.hidden = !updatePages.includes(shownPage);
  const state = appUpdate;
  const phase = state?.phase;
  // A folder the app cannot write to, or a step already running, leaves only the download.
  const install = (!state || !(phase === 'unsupported' || phase === 'downloading' || phase === 'installing'
    || (phase === 'failed' && state.failure?.kind === 'permission')));
  const installLatest = document.querySelector('#install-latest');
  installLatest.hidden = !install;
  // One primary per page (UI-14): the install takes over from the page's own action only once
  // a newer version is known, or to retry an update that failed.
  const installPrimary = install && !section.hidden && shownPage !== 'incomplete'
    && (phase === 'available' || phase === 'failed');
  installLatest.className = installPrimary ? 'button primary' : 'button';
  for (const id of ['#retry-service', '#continue-old-service']) {
    document.querySelector(id).className = installPrimary ? 'button' : 'button primary';
  }
  // The page for an incomplete copy has its own download button.
  document.querySelector('#download-latest').hidden = shownPage === 'incomplete';
  const status = document.querySelector('#app-update-status');
  status.textContent = state ? updateStatus(state) : '';
  status.hidden = !status.textContent;
}
function renderAppUpdate(state) {
  appUpdate = state && typeof state === 'object' ? state : null;
  renderUpdateSection();
}
// Paths and labels break only at their separators; each segment stays whole,
// so a hyphen or hash inside a name never splits it.
function segment(text) {
  const part = document.createElement('span');
  part.className = 'path-part';
  part.textContent = text;
  return part;
}
function setPath(element, value) {
  const parts = [];
  for (const [index, part] of known(value).split('/').entries()) {
    if (index > 0) parts.push('/', document.createElement('wbr'));
    if (part) parts.push(segment(part));
  }
  element.replaceChildren(...parts);
}
function setLabel(element, value) {
  const names = known(value).split('.');
  const parts = [];
  for (const [index, name] of names.entries()) {
    if (index > 0) parts.push(document.createElement('wbr'));
    parts.push(segment(index < names.length - 1 ? `${name}.` : name));
  }
  element.replaceChildren(...parts);
}
function known(value) {
  return value === null || value === undefined || value === '' ? 'Unknown' : String(value);
}
// The native shell injects a single-use token, kept across re-renders of the
// same service; the actions exist only while it is present. Confirm ignores clicks for a second after a new token arrives or
// the window regains focus, so a click aimed at something else cannot land on it.
// The hold shows as aria-disabled; the button stays focusable and keeps its name.
let takeoverToken = null;
let confirmReadyAt = 0;
let confirmTimer = null;
const takeoverConfirm = document.querySelector('#takeover-confirm');
function holdConfirm() {
  confirmReadyAt = Date.now() + 1000;
  takeoverConfirm.setAttribute('aria-disabled', 'true');
  clearTimeout(confirmTimer);
  confirmTimer = setTimeout(() => takeoverConfirm.removeAttribute('aria-disabled'), 1000);
}
window.addEventListener('focus', holdConfirm);
const takeoverActions = document.querySelector('#takeover-actions');
const takeoverStatusLine = document.querySelector('#takeover-progress');
const takeoverChoice = document.querySelector('#takeover-relink');
function takeoverAction(action, parameters) {
  if (!takeoverToken) return;
  const token = takeoverToken;
  takeoverToken = null;
  location.href = `tauri://localhost/action/${action}?${parameters ? parameters + '&' : ''}token=${token}`;
}
function startTakeover() {
  if (!takeoverToken || Date.now() < confirmReadyAt) return;
  takeoverActions.hidden = true;
  takeoverChoice.disabled = true;
  takeoverStatusLine.textContent = "Switching to the app's service…";
  takeoverStatusLine.focus?.();
  takeoverAction('takeover-confirm', `relink=${takeoverChoice.checked ? '1' : '0'}`);
}
takeoverConfirm.addEventListener('click', startTakeover);
document.querySelector('#takeover-dismiss').addEventListener('click', () => takeoverAction('takeover-dismiss'));
function renderTakeover(data) {
  if (data.token && data.token !== takeoverToken) holdConfirm();
  takeoverToken = data.token || null;
  const inspection = data.inspection || {};
  for (const [id, key] of [['#takeover-current', 'currentPath'], ['#takeover-replacement', 'replacementPath'], ['#takeover-home', 'dataHome']]) {
    setPath(document.querySelector(id), inspection[key]);
  }
  setLabel(document.querySelector('#takeover-label'), inspection.label);
  document.querySelector('#takeover-version').textContent = known(inspection.currentVersion);
  document.querySelector('#takeover-port').textContent = known(inspection.port);
  document.querySelector('#takeover-tasks').textContent = known(inspection.work?.tasks);
  document.querySelector('#takeover-terminals').textContent = known(inspection.work?.terminals);
  const wasOffered = !takeoverActions.hidden;
  takeoverActions.hidden = !takeoverToken;
  takeoverChoice.disabled = !takeoverToken;
  if (takeoverToken) takeoverStatusLine.textContent = '';
  // Keep keyboard focus on the page when the focused action disappears.
  if (wasOffered && takeoverActions.hidden) takeoverStatusLine.focus?.();
}
const compact = query.get('compact') === '1';
window.renderShell = renderShell;
window.renderAppUpdate = renderAppUpdate;

window.renderTakeover = renderTakeover;
renderShell({
  page: query.get('state'), prompt: query.get('prompt') === '1', path: query.get('path'),
  port: query.get('port'), appPort: query.get('appPort'),
  rc: query.get('rc'), onPath: query.has('onPath') ? query.get('onPath') !== 'false' : undefined,
  installed: query.get('installed'), version: query.get('version'),
});
if (compact) document.body.classList.add('compact');
