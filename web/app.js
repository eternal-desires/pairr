// The whole interface. No framework and no build step: views are functions that return elements.

// ---------------------------------------------------------------- helpers

const $ = (selector) => document.querySelector(selector);

/** h('a.card.movie', { href }, 'text', element) makes an element. Text is never read as HTML. */
function h(selector, props = {}, ...children) {
  const [tag, ...classes] = selector.split('.');
  const element = document.createElement(tag || 'div');
  if (classes.length) element.className = classes.join(' ');
  for (const [key, value] of Object.entries(props)) {
    if (value === undefined || value === null || value === false) continue;
    if (key.startsWith('on')) element.addEventListener(key.slice(2), value);
    else if (key in element && !key.startsWith('aria') && key !== 'list') element[key] = value;
    else element.setAttribute(key, value === true ? '' : value);
  }
  element.append(...children.flat(3).filter((c) => c !== undefined && c !== null && c !== false && c !== ''));
  return element;
}

const ICONS = {
  home: 'M4 11l8-7 8 7v9h-5v-6H9v6H4z',
  library: 'M4 4h4v16H4zM10 4h4v16h-4zM16.5 5l3.5-.8L23 19l-3.500.8z',
  downloads: 'M12 4v11m-5-5l5 5 5-5M5 20h14',
  requests: 'M5 4h14v12H9l-4 4z',
  settings: 'M4 7h9m5 0h2M4 17h2m5 0h9M15.500 4.500v5M8.500 14.500v5',
};

function icon(name) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('aria-hidden', 'true');
  const path = document.createElementNS('http://www.w3.org/2000/svg', 'path');
  path.setAttribute('d', ICONS[name]);
  svg.append(path);
  return svg;
}

class Refused extends Error {
  constructor(status, message) {
    super(message);
    this.status = status;
  }
}

async function api(method, path, body) {
  let response;
  try {
    response = await fetch('api' + path, {
      method,
      headers: { 'X-Pairr': '1', ...(body ? { 'Content-Type': 'application/json' } : {}) },
      body: body ? JSON.stringify(body) : undefined,
    });
  } catch {
    throw new Refused(0, "Pairr can't be reached. Check your connection.");
  }
  const data = await response.json().catch(() => ({}));
  if (response.ok) return data;
  if (response.status === 401 && me) {
    me = null;
    showLogin();
  }
  throw new Refused(response.status, data.error || `Something went wrong (${response.status}).`);
}

function toast(message) {
  const element = h('div', {}, message);
  const box = $('#toasts');
  box.append(element);
  // Whatever opened last is in front. Without this, an open dialog covers the message.
  if (box.matches(':popover-open')) box.hidePopover();
  box.showPopover();
  setTimeout(() => element.remove(), 4500);
}

/** Runs what a button does: blocks a second click, and shows what went wrong. */
function action(work) {
  return async (event) => {
    event?.preventDefault();
    const target = event?.currentTarget;
    const button = target instanceof HTMLFormElement ? event.submitter : target;
    if (button?.getAttribute('aria-busy') === 'true') return;
    button?.setAttribute('aria-busy', 'true');
    try {
      await work(event, target);
    } catch (error) {
      if (error.status !== 401) toast(error.message);
      if (!(error instanceof Refused)) console.error(error);
    } finally {
      button?.removeAttribute('aria-busy');
    }
  };
}

const plural = (count, word) => `${count} ${word}${count === 1 ? '' : 's'}`;
const percent = (progress) => `${Math.floor((progress || 0) * 100)}%`;

function size(bytes) {
  if (!bytes) return '';
  if (bytes >= 1e12) return `${(bytes / 1e12).toFixed(1)} TB`;
  return bytes >= 1e9 ? `${(bytes / 1e9).toFixed(1)} GB` : `${Math.round(bytes / 1e6)} MB`;
}

function duration(seconds) {
  if (seconds === null || seconds === undefined) return '';
  if (seconds < 60) return 'under a minute left';
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `${minutes} min left`;
  const hours = Math.floor(minutes / 60);
  return hours < 48 ? `${hours} h ${minutes % 60} min left` : `${Math.round(hours / 24)} days left`;
}

function age(hours) {
  if (hours < 48) return `${Math.max(1, Math.round(hours))} h old`;
  return hours < 24 * 730 ? `${Math.round(hours / 24)} days old` : `${Math.round(hours / 8766)} years old`;
}

/** A date from an API. Release dates are days without a time, so they must not shift with the time zone. */
function day(text, wholeDay = true) {
  const date = new Date(text);
  if (!text || Number.isNaN(date.getTime())) return '';
  const zone = wholeDay ? { timeZone: 'UTC' } : {};
  const near = Math.abs(date - Date.now()) < 300 * 864e5;
  return date.toLocaleDateString(undefined, { day: 'numeric', month: 'short', ...(near ? {} : { year: 'numeric' }), ...zone });
}

// ---------------------------------------------------------------- shared pieces

const STATES = {
  available: 'In library',
  partial: 'Partly in library',
  downloading: 'Downloading',
  wanted: 'Searching',
  unreleased: 'Not out yet',
  pending: 'Requested',
};
const stateText = (status) => (status.state === 'downloading' ? percent(status.progress) : STATES[status.state] || '');
const link = (item) => `#/${item.kind}/${item.id}`;
const kindLabel = (kind, ...more) => h(`span.kind.${kind}`, {}, [kind === 'movie' ? 'Movie' : 'Show', ...more.filter(Boolean)].join(', '));

function bar(kind, progress) {
  const fill = h('i');
  fill.style.transform = `scaleX(${progress || 0})`;
  const element = h(`div.bar.${kind}`, { role: 'progressbar', 'aria-valuemin': 0, 'aria-valuemax': 100, 'aria-valuenow': Math.floor((progress || 0) * 100), 'aria-label': 'Progress' }, fill);
  element.update = (next) => {
    fill.style.transform = `scaleX(${next || 0})`;
    element.setAttribute('aria-valuenow', Math.floor((next || 0) * 100));
  };
  return element;
}

function posterBox(item, ...extra) {
  const blank = () => h(`div.blank.${item.kind}`, {}, item.title);
  const picture = item.poster ? h('img', { src: item.poster, alt: '', loading: 'lazy', onerror: () => picture.replaceWith(blank()) }) : blank();
  return h('div.poster', {}, picture, extra);
}

function thumb(item, kind) {
  const blank = () => h(`div.thumb.${kind}`);
  const picture = item.poster ? h(`img.thumb.${kind}`, { src: item.poster, alt: '', loading: 'lazy', onerror: () => picture.replaceWith(blank()) }) : blank();
  return picture;
}

function card(item) {
  const { status } = item;
  const label = stateText(status);
  return h('a.card', { href: link(item) },
    posterBox(item,
      label && h(`span.tag.is-${status.state}`, {}, label),
      status.state === 'downloading' && bar(item.kind, status.progress)),
    h('h3', {}, item.title),
    kindLabel(item.kind, item.year || ''));
}

const empty = (title, text, ...more) => h('div.empty', {}, h('h2', {}, title), h('p', {}, text), more);
const loading = (text) => h('div.loading', {}, text);
const notices = (warnings) => (warnings || []).map((text) => h('p.notice', {}, text));

function choices(options, current, pick) {
  const buttons = options.map(([value, label]) => h('button', {
    type: 'button',
    'aria-pressed': String(value === current),
    onclick: () => {
      for (const [index, button] of buttons.entries()) button.setAttribute('aria-pressed', String(options[index][0] === value));
      pick(value);
    },
  }, label));
  return h('div.choices', { role: 'group' }, buttons);
}

function field(label, input, hint) {
  return h('label.field', {}, h('span', {}, label), input, hint && h('small', {}, hint));
}

/** Opens a dialog. The builder gets a function that closes it. */
function openDialog(title, build, look = '') {
  const dialog = h(`dialog${look}`, {
    onclose: async () => {
      // It fades out first. Without transitions there is nothing to wait for.
      await Promise.allSettled(dialog.getAnimations().map((a) => a.finished));
      dialog.remove();
    },
  });
  dialog.append(h('h2', {}, title), build(() => dialog.close(), dialog));
  document.body.append(dialog);
  dialog.showModal();
  return dialog;
}

const calm = matchMedia('(prefers-reduced-motion: reduce)');

/** Changes what a dialog shows, and lets its height follow instead of jumping. */
function morph(dialog, change) {
  const before = dialog.offsetHeight;
  change();
  const after = dialog.offsetHeight;
  if (calm.matches || !dialog.open || before === after) return;
  dialog.animate([{ height: `${before}px` }, { height: `${after}px` }], { duration: 320, easing: 'cubic-bezier(.2, .8, .2, 1)' });
}

const cancelButton = (close, label = 'Cancel') => h('button.btn', { type: 'button', onclick: close }, label);

// ---------------------------------------------------------------- pages

let me = null;

async function homePage(page) {
  if (!me.radarr && !me.sonarr) {
    return me.admin
      ? empty('Connect Radarr and Sonarr', 'Pairr searches and downloads through them. All it needs is their addresses and API keys.', h('div', {}, h('a.btn.primary', { href: '#/settings' }, 'Open settings')))
      : empty('Nothing here yet', "Pairr isn't connected to Radarr or Sonarr yet. An admin can do that in Settings.");
  }
  const active = h('section', { hidden: true });
  const recent = h('section', { hidden: true });
  const upcoming = h('section', { hidden: true });
  const suggestions = h('div.stack', {}, loading('Looking for something to watch'));
  const warnings = h('div', { hidden: true });
  const fill = (section, title, content, aside) => {
    section.hidden = false;
    section.replaceChildren(h('div.head', {}, h('h2', {}, title), aside), content);
  };
  const row = (title, items) => items.length > 0 && h('section', {}, h('h2', {}, title), h('div.row', {}, items.map(card)));

  const showQueue = async () => {
    const { items } = await api('GET', '/queue');
    if (!items.length) active.hidden = true;
    else fill(active, 'Downloading now', downloadList(items.slice(0, 4)), items.length > 4 && h('a.btn.plain.small', { href: '#/downloads' }, `All ${items.length}`));
  };
  const showHome = async () => {
    const home = await api('GET', '/home');
    warnings.hidden = !home.warnings.length;
    warnings.replaceChildren(...notices(home.warnings));
    if (home.recent.length) {
      recent.hidden = false;
      recent.replaceChildren(h('h2', {}, 'Recently added'), h('div.row', {}, home.recent.map(card)));
    }
    if (home.upcoming.length) {
      fill(upcoming, 'Coming up', h('ul.list.agenda.columns', {}, home.upcoming.map((entry) => h('li', {},
        h('span.mono', {}, day(entry.date, entry.day)),
        thumb(entry, entry.kind),
        h('div', {}, h('a.title', { href: link(entry) }, entry.title), h('div.meta', {}, entry.detail))))));
    }
  };
  const showSuggestions = async () => {
    const found = await api('GET', '/discover');
    suggestions.replaceChildren(...[
      row('Trending movies', found.trendingMovies),
      row('Trending shows', found.trendingShows),
      row('Because of your library', found.recommended),
      row('Popular movies', found.popular),
    ].filter(Boolean));
  };
  const quietly = (work) => work().catch((error) => error.status !== 401 && console.warn(error.message));
  await Promise.all([quietly(showQueue), quietly(showHome)]);
  // Suggestions come from the internet and can take a while, so the rest doesn't wait for them.
  quietly(showSuggestions).then(() => suggestions.querySelector('.loading')?.remove());
  page.every(6, () => quietly(showQueue));
  return h('div.stack', {}, warnings, active, recent, upcoming, suggestions);
}

async function searchPage(page, term) {
  if (!term) return empty('Search', 'Type the name of a movie or show at the top.');
  page.title = term;
  const found = await api('GET', `/search?q=${encodeURIComponent(term)}`);
  const list = h('div.grid');
  const fill = (kind) => list.replaceChildren(...found.results.filter((r) => kind === 'all' || r.kind === kind).map(card));
  fill('all');
  const count = (kind) => found.results.filter((r) => r.kind === kind).length;
  return h('div', {},
    notices(found.warnings),
    found.results.length === 0
      ? empty(`Nothing found for “${term}”`, 'Check the spelling, or try the original title.')
      : [
          h('div.head', {}, h('h1', {}, term),
            count('movie') > 0 && count('show') > 0 && choices([['all', 'All'], ['movie', `Movies ${count('movie')}`], ['show', `Shows ${count('show')}`]], 'all', fill)),
          list,
        ]);
}

const libraryView = { kind: 'all', state: 'all', sort: 'title', text: '' };

async function libraryPage() {
  const { items, warnings } = await api('GET', '/library');
  if (!items.length) return h('div', {}, notices(warnings), empty('The library is empty', 'Search for a movie or show to add the first one.'));
  const list = h('div.grid');
  const total = h('span.muted');
  const more = h('div');
  let shown = [];
  let rendered = 0;
  const renderMore = () => {
    list.append(...shown.slice(rendered, rendered + 120).map(card));
    rendered += 120;
  };
  new IntersectionObserver((entries) => entries[0].isIntersecting && rendered < shown.length && renderMore(), { rootMargin: '1200px' }).observe(more);
  const tests = {
    all: () => true,
    available: (state) => state === 'available',
    missing: (state) => ['partial', 'wanted', 'none', 'unreleased'].includes(state),
    downloading: (state) => state === 'downloading',
  };
  const update = (change) => {
    Object.assign(libraryView, change);
    const words = libraryView.text.toLowerCase();
    shown = items.filter((i) => (libraryView.kind === 'all' || i.kind === libraryView.kind) && tests[libraryView.state](i.status.state) && i.title.toLowerCase().includes(words));
    if (libraryView.sort === 'added') shown.sort((a, b) => b.added.localeCompare(a.added));
    total.textContent = plural(shown.length, 'title');
    rendered = 0;
    list.replaceChildren();
    renderMore();
  };
  const select = (key, label, options) => {
    const element = h('select', { 'aria-label': label, onchange: () => update({ [key]: element.value }) }, options.map(([value, text]) => h('option', { value, selected: value === libraryView[key] }, text)));
    return element;
  };
  update({});
  return h('div', {},
    notices(warnings),
    h('div.head', {}, h('h1', {}, 'Library'), total),
    h('div.head', {},
      choices([['all', 'All'], ['movie', 'Movies'], ['show', 'Shows']], libraryView.kind, (kind) => update({ kind })),
      h('div.actions', {},
        h('div', {}, h('input', { type: 'text', placeholder: 'Filter by title', 'aria-label': 'Filter by title', value: libraryView.text, oninput: (e) => update({ text: e.target.value }) })),
        h('div', {}, select('state', 'Show', [['all', 'Everything'], ['available', 'In library'], ['missing', 'Missing'], ['downloading', 'Downloading']])),
        h('div', {}, select('sort', 'Sort by', [['title', 'By title'], ['added', 'Newest first']])))),
    list, more);
}

// ---------------------------------------------------------------- one title

async function titlePage(page, kind, id) {
  const holder = h('div');
  let item;
  const load = async () => {
    item = await api('GET', `/${kind}/${id}`);
    page.title = item.title;
  };
  // A show from a TMDB list has a temporary address.
  const reload = async () => {
    await load();
    draw();
  };
  const draw = () => {
    const backdrop = h('div.backdrop');
    if (item.backdrop) backdrop.style.backgroundImage = `url("${encodeURI(item.backdrop)}")`;
    const facts = [
      item.year || '', item.certification, item.runtime ? `${item.runtime} min` : '',
      item.seasons ? plural(item.seasons.filter((s) => s.number > 0).length, 'season') : '',
      item.network || item.studio, item.genres.slice(0, 3).join(', '),
    ].filter(Boolean);
    holder.replaceChildren(backdrop, h('article.details', {},
      posterBox(item),
      h('div.info', {},
        kindLabel(kind),
        h('h1', {}, item.title),
        h('div.facts', {}, facts.map((fact) => h('span', {}, fact))),
        item.ratings.length > 0 && h('dl.ratings', {}, item.ratings.map((r) => h('div', {}, h('dt', {}, r.label), h('dd', {}, r.value)))),
        item.overview && h('p.overview', {}, item.overview),
        kind === 'movie' ? moviePanel(item, reload) : showPanel(item, reload),
        item.trailer && h('a.btn', { href: `https://www.youtube.com/watch?v=${encodeURIComponent(item.trailer)}`, target: '_blank', rel: 'noreferrer' }, 'Watch the trailer'))));
  };
  await reload();
  // Follows a download. Leaves the page alone otherwise, so that ticked boxes don't reset.
  page.every(5, async () => {
    if (!['downloading', 'wanted'].includes(item.status.state) || holder.querySelector('.panel input:checked, .panel select')) return;
    await reload().catch(() => {});
  });
  return holder;
}

/** Selects for the quality and the folder. What is changed goes into `picked`. */
function placeFields(options, picked, changed = () => {}) {
  const { folders } = options;
  // A title can be somewhere that isn't one of the folders any more.
  const all = folders.some((f) => f.path === options.rootFolder) || !options.rootFolder ? folders : [{ path: options.rootFolder }, ...folders];
  const profile = h('select', { onchange: () => { picked.profileId = Number(profile.value); changed(); } }, options.profiles.map((p) => h('option', { value: p.id, selected: p.id === options.profileId }, p.name)));
  const folder = h('select', { onchange: () => { picked.rootFolder = folder.value; changed(); } }, all.map((f) => h('option', { value: f.path, selected: f.path === options.rootFolder }, `${f.path}${f.free ? ` (${size(f.free)} free)` : ''}`)));
  return h('div.options', {}, field('Folder', folder), field('Quality', profile));
}

const serviceOf = (kind) => (kind === 'movie' ? 'Radarr' : 'Sonarr');

/** Where a title in the library is, and a button to change that. */
function whereabouts(item, reload) {
  return me.admin && item.path && h('div.where', {},
    h('span', {}, `Stored in ${item.path}`),
    h('button.btn.plain.small', { onclick: action(() => moveDialog(item, reload)) }, 'Change folder or quality'));
}

async function moveDialog(item, reload) {
  const service = serviceOf(item.kind);
  const options = await api('GET', `/options/${item.kind}?id=${item.id}`);
  const picked = {};
  openDialog(`Folder and quality of ${item.title}`, (close) => {
    const note = h('p.muted');
    const save = h('button.btn.primary');
    const update = () => {
      const moves = (picked.rootFolder ?? options.rootFolder) !== options.rootFolder;
      save.disabled = !moves && (picked.profileId ?? options.profileId) === options.profileId;
      save.textContent = moves ? 'Move' : 'Save';
      note.textContent = moves
        ? `${service} moves the files that are already there too. Between two drives, that can take a while.`
        : `It's in ${item.path} now. A new quality counts from the next download on.`;
    };
    update();
    return h('form', {
      onsubmit: action(async () => {
        const { moving } = await api('PUT', `/place/${item.kind}/${item.id}`, picked);
        close();
        toast(moving ? `${service} is moving it to ${picked.rootFolder}` : 'Saved');
        await reload();
      }),
    }, placeFields(options, picked, update), note, h('div.actions', {}, cancelButton(close), save));
  });
}

/** The line in the approval that says where the title goes. */
function placeLine(kind, id, dialog, picked) {
  const element = h('div.where', { hidden: true });
  const show = (options) => {
    const text = h('span');
    const label = () => {
      const quality = options.profiles.find((p) => p.id === (picked.profileId ?? options.profileId));
      text.textContent = `Goes to ${picked.rootFolder ?? options.rootFolder}${quality ? `, quality ${quality.name}` : ''}`;
    };
    label();
    element.hidden = false;
    if (options.inLibrary) {
      element.append(h('span', {}, `Already in ${options.rootFolder}`));
      return;
    }
    const fields = placeFields(options, picked, label);
    fields.hidden = true;
    const toggle = h('button.btn.plain.small', {
      type: 'button', 'aria-expanded': 'false',
      onclick: () => morph(dialog, () => {
        fields.hidden = !fields.hidden;
        toggle.setAttribute('aria-expanded', String(!fields.hidden));
        toggle.textContent = fields.hidden ? 'Change' : 'Done';
      }),
    }, 'Change');
    element.append(text, toggle, fields);
  };
  // If this fails, so does the search for releases, and that shows why.
  api('GET', `/options/${kind}?id=${id}`).then((options) => morph(dialog, () => show(options))).catch(() => {});
  return element;
}

/** Quality and folder, for admins adding something new. */
function placement(kind, id) {
  const picked = {};
  const element = h('div', { hidden: true });
  let loaded = false;
  const toggle = h('button.btn.plain', {
    type: 'button',
    onclick: action(async () => {
      if (!loaded) {
        element.replaceChildren(placeFields(await api('GET', `/options/${kind}?id=${id}`), picked));
        loaded = true;
      }
      element.hidden = !element.hidden;
    }),
  }, 'Folder and quality');
  return { picked, element, toggle };
}

async function startDownload(item, extra, reload) {
  const { started } = await api('POST', '/download', { kind: item.kind, id: item.id, ...extra });
  toast(started ? `Looking for ${item.title}` : 'Sent to an admin for approval');
  refreshCounts();
  await reload();
}

function approval(item, reload) {
  return item.requests.map((request) => {
    const what = request.seasons.length ? `, ${seasonList(request.seasons)}` : '';
    return h('div.actions', {},
      h('span', {}, `Requested by ${request.user}${what}`),
      me.admin && h('button.btn.small.primary', { onclick: () => approveDialog({ ...request, kind: item.kind, mediaId: item.id, title: item.title, year: item.year }, reload) }, 'Approve'),
      me.admin
        ? h('button.btn.small', { onclick: () => denyDialog({ id: request.id, title: item.title }, reload) }, 'Deny')
        : h('button.btn.small', { onclick: action(async () => { await api('DELETE', `/requests/${request.id}`); toast('Request withdrawn'); await reload(); }) }, 'Withdraw'));
  });
}

function moviePanel(item, reload) {
  const { state, progress } = item.status;
  const release = ['digital', 'disc'].map((key) => item.dates[key]).filter((d) => d && new Date(d) > new Date()).sort()[0];
  const place = placement('movie', item.id);
  const text = {
    none: '',
    pending: '',
    unreleased: `Not out yet${release ? `, expected ${day(release)}` : ''}. The download starts once it is.`,
    wanted: 'Looking for a release. The download starts as soon as there is one.',
    downloading: `Downloading, ${percent(progress)}`,
    available: ['In your library', item.quality, size(item.sizeOnDisk)].filter(Boolean).join(', '),
  }[state];
  const download = (label) => h('button.btn.primary', { onclick: action(() => startDownload(item, place.picked, reload)) }, label);
  const pick = h('button.btn', { onclick: () => releaseDialog(item, null, place.picked, reload) }, state === 'available' ? 'Replace with another release' : 'Choose a release');
  return h('div.panel', {},
    text && h(`p.state.is-${state}`, {}, text),
    state === 'downloading' && bar('movie', progress),
    approval(item, reload),
    h('div.actions', {},
      state === 'none' && download(me.canDownload ? 'Download' : 'Request'),
      state === 'wanted' && me.canDownload && download('Search again'),
      // With an open request, approving it is how to pick a release.
      me.admin && !item.requests.length && pick,
      me.admin && !item.inLibrary && state !== 'pending' && place.toggle),
    me.admin && place.element,
    whereabouts(item, reload));
}

function showPanel(item, reload) {
  const place = placement('show', item.id);
  const regular = item.seasons.filter((s) => s.number > 0);
  const open = (season) => !['available', 'downloading'].includes(season.status.state);
  const boxes = new Map();
  const button = h('button.btn.primary', { onclick: action(() => startDownload(item, { ...place.picked, seasons: chosen() }, reload)) });
  const chosen = () => [...boxes].filter(([, box]) => box.checked).map(([number]) => number);
  const verb = me.canDownload ? 'Download' : 'Request';
  const update = () => {
    const count = chosen().length;
    button.disabled = count === 0;
    button.textContent = count ? `${verb} ${plural(count, 'season')}` : 'Pick seasons to download';
  };
  const describe = (season) => {
    const { state } = season.status;
    if (state === 'partial' || (state === 'available' && season.files < season.episodes)) return `${season.files} of ${season.episodes} episodes`;
    return season.episodes ? plural(season.episodes, 'episode') : '';
  };
  const rows = [...regular, ...item.seasons.filter((s) => s.number === 0)].map((season) => {
    const { state } = season.status;
    const box = h('input', { type: 'checkbox', disabled: !open(season), checked: !item.inLibrary && !item.requests.length && season.number > 0, onchange: update });
    boxes.set(season.number, box);
    return h('li', {},
      h('label', {}, box, h('span', {}, season.number ? `Season ${season.number}` : 'Specials'), h('span.muted.mono', {}, describe(season))),
      h('div.actions.pick', {},
        h(`span.status.is-${state}`, {}, stateText(season.status)),
        me.admin && h('button.btn.plain.small', { onclick: () => releaseDialog(item, season.number, place.picked, reload), 'aria-label': `Choose a release for season ${season.number}` }, 'Choose a release')));
  });
  const all = h('button.btn.plain.small.all', {
    type: 'button',
    onclick: () => {
      const free = regular.filter(open).map((s) => boxes.get(s.number));
      const on = !free.every((box) => box.checked);
      for (const box of free) box.checked = on;
      update();
    },
  }, 'All or none');
  update();
  const anyOpen = item.seasons.some(open);
  return h('div.panel', {},
    item.status.state === 'downloading' && [h('p.state', {}, `Downloading, ${percent(item.status.progress)}`), bar('show', item.status.progress)],
    item.status.state === 'available' && h('p.state.is-available', {}, ['In your library', size(item.sizeOnDisk)].filter(Boolean).join(', ')),
    approval(item, reload),
    anyOpen && h('div.actions', {}, button, me.admin && !item.inLibrary && place.toggle),
    me.admin && place.element,
    rows.length
      ? h('div', {}, regular.filter(open).length > 1 && all, h('ul.seasons', {}, rows))
      : h('p.muted', {}, 'No seasons are announced yet.'),
    whereabouts(item, reload));
}

/** Searches the indexers. The server answers every now and then, so that no proxy in between gives up. */
async function findReleases(path, body, dialog) {
  let { again } = body;
  while (dialog.isConnected && dialog.open) {
    const { releases, searching } = await api('POST', path, { ...body, again });
    if (!searching) return releases;
    again = false;
  }
  return null;
}

/** Name, size and so on, and why Radarr or Sonarr would skip it. */
function releaseInfo(r) {
  const swarm = `${plural(r.seeders ?? 0, 'seeder')}${r.leechers ? `, ${plural(r.leechers, 'leecher')}` : ''}`;
  const facts = [r.quality, size(r.size), r.torrent ? swarm : 'Usenet', age(r.ageHours), r.indexer, r.languages.join(', '), r.formats.join(', '), r.score && `Score ${r.score}`];
  return h('div', {},
    h('div.name', {}, r.title),
    h('div.meta', {}, facts.filter(Boolean).map((text) => h('span', {}, text))),
    r.rejections.length > 0 && h('div.problem', {}, r.rejections.join('. ')));
}

const peers = (r) => (r.torrent ? (r.seeders ?? 0) + (r.leechers ?? 0) : -1);
/** Usenet has no seeders, so it comes after the torrents. */
const seeders = (r) => (r.torrent ? r.seeders ?? 0 : -1);
const SORTS = {
  best: ['Best match'],
  seeders: ['Most seeders', (a, b) => seeders(b) - seeders(a)],
  peers: ['Most peers', (a, b) => peers(b) - peers(a)],
  indexer: ['By indexer', (a, b) => a.indexer.localeCompare(b.indexer)],
  small: ['Smallest', (a, b) => a.size - b.size],
  large: ['Largest', (a, b) => b.size - a.size],
  new: ['Newest', (a, b) => a.ageHours - b.ageHours],
};

/** How a list of releases is sorted and filtered. This browser remembers the order. */
function releaseView() {
  let sort;
  try {
    sort = localStorage.getItem('pairr-sort');
  } catch {
    // Not every browser setting allows storage.
  }
  return { sort: SORTS[sort] ? sort : 'best', text: '', indexer: '', quality: '', seeders: 0, clean: false, open: false };
}

/**
 * A list of releases, with sorting and filters above it. The order they come in is that of Radarr or
 * Sonarr, whose first one that isn't marked is what they would take themselves.
 */
function releaseBrowser(releases, { view, kind, scroller, row, again, picked = () => false }) {
  const rows = h('ul.releases.pick');
  const total = h('span.total', { 'aria-live': 'polite' });
  const names = (key) => [...new Set(releases.map((r) => r[key]).filter(Boolean))].sort((a, b) => a.localeCompare(b));
  for (const key of ['indexer', 'quality']) {
    if (!names(key).includes(view[key])) view[key] = '';
  }
  const toggle = h('button.btn.small.more', { type: 'button', 'aria-expanded': String(view.open), onclick: () => {
    view.open = !view.open;
    toggle.setAttribute('aria-expanded', String(view.open));
  } });
  const clear = h('button.btn.plain.small', { type: 'button', onclick: () => {
    Object.assign(view, { text: '', indexer: '', quality: '', seeders: 0, clean: false });
    text.value = indexer.value = quality.value = least.value = '';
    clean.checked = false;
    change();
  } }, 'Clear filters');
  const fill = () => {
    const words = view.text.toLowerCase().split(/\s+/).filter(Boolean);
    const fits = releases.filter((r) => words.every((w) => `${r.title} ${r.quality} ${r.indexer} ${r.languages.join(' ')}`.toLowerCase().includes(w))
      && (!view.indexer || r.indexer === view.indexer) && (!view.quality || r.quality === view.quality)
      && (!r.torrent || (r.seeders ?? 0) >= view.seeders) && (!view.clean || !r.rejections.length));
    const order = SORTS[view.sort][1];
    if (order) fits.sort(order);
    rows.replaceChildren(...(fits.length ? fits.map(row) : [h('li.muted', {}, 'Nothing matches these filters.')]));
    const used = [view.text, view.indexer, view.quality, view.seeders, view.clean].filter(Boolean).length;
    const hidden = releases.some((r) => picked(r) && !fits.includes(r));
    total.textContent = `${used ? `${fits.length} of ${releases.length}` : releases.length} releases${hidden ? '. Your pick is hidden' : ''}`;
    toggle.textContent = used ? `Filters (${used})` : 'Filters';
    clear.hidden = !used;
  };
  const change = (next = {}) => {
    // The dialog keeps its size while the list gets shorter.
    scroller.style.height = `${scroller.offsetHeight}px`;
    Object.assign(view, next);
    fill();
    scroller.scrollTop = 0;
  };
  const select = (key, label, options) => {
    const element = h('select', { 'aria-label': label, onchange: () => change({ [key]: element.value }) }, options.map(([value, name]) => h('option', { value, selected: value === view[key] }, name)));
    return element;
  };
  const text = h('input', { type: 'text', placeholder: 'Filter by name', 'aria-label': 'Filter by name', value: view.text, oninput: () => change({ text: text.value }) });
  const sort = select('sort', 'Sort by', Object.entries(SORTS).map(([value, [name]]) => [value, name]));
  sort.addEventListener('change', () => {
    try {
      localStorage.setItem('pairr-sort', sort.value);
    } catch {
      // Then it only lasts until the dialog closes.
    }
  });
  const indexer = select('indexer', 'Indexer', [['', 'All indexers'], ...names('indexer').map((name) => [name, name])]);
  const quality = select('quality', 'Quality', [['', 'All qualities'], ...names('quality').map((name) => [name, name])]);
  const least = h('input', { type: 'number', min: 0, inputMode: 'numeric', placeholder: 'Any', value: view.seeders || '', oninput: () => change({ seeders: Math.max(0, Number(least.value) || 0) }) });
  const clean = h('input', { type: 'checkbox', checked: view.clean, onchange: () => change({ clean: clean.checked }) });
  fill();
  const search = h('button.btn.plain.small', { type: 'button', onclick: again }, 'Search again');
  if (releases.length < 2) return [h('div.tools', {}, h('div.line', {}, total, search)), rows];
  return [
    h('div.tools', {},
      h('div.line', {}, text, sort, toggle, search),
      h('div.line.filters', {}, indexer, quality,
        releases.some((r) => r.torrent) && h('label.least', {}, 'Seeders, at least', least),
        releases.some((r) => r.rejections.length) && h('label.check', {}, clean, `Hide what ${serviceOf(kind)} would skip`),
        total, clear)),
    rows,
  ];
}

/**
 * Lets an admin pick what to download for a request. A movie gets one release. A show gets one or more
 * for each season, as some seasons only come as single episodes.
 */
function approveDialog(request, reload) {
  const service = serviceOf(request.kind);
  const movie = request.kind === 'movie';
  const seasons = movie ? [0] : request.seasons;
  const nameOf = (season) => (season ? `season ${season}` : 'specials');
  /** For each season: what was found, and the ids of what is picked. */
  const state = new Map(seasons.map((season) => [season, { releases: null, error: '', picked: new Set() }]));
  const view = releaseView();
  const placed = {};
  const key = (r) => `${r.indexerId} ${r.guid}`;
  let season = seasons[0];

  openDialog(`Approve ${request.title}`, (close, dialog) => {
    const list = h('div.found');
    const tabs = h('div.choices', { role: 'group', 'aria-label': 'Season', hidden: seasons.length < 2 });
    const main = h('button.btn.primary', { type: 'button' });
    const auto = h('button.btn', { type: 'button' });
    const hint = h('p.muted.hint', { 'aria-live': 'polite' });
    const open = () => seasons.filter((s) => !state.get(s).picked.size);

    const send = (picks, done) => action(async () => {
      const { problems } = await api('POST', `/requests/${request.id}`, { approve: true, picks: picks(), ...placed });
      close();
      toast(problems.length ? `Approved, but: ${problems.join(' ')}` : done());
      refreshCounts();
      await reload();
    });
    const picks = () => seasons.flatMap((s) => (state.get(s).releases || [])
      .filter((r) => state.get(s).picked.has(key(r)))
      .map((r) => ({ guid: r.guid, indexerId: r.indexerId, season: s })));
    const approve = send(picks, () => (picks().length > 1 ? 'Approved, the downloads start' : 'Approved, the download starts'));
    const leave = send(() => (movie ? [] : picks()), () => `Approved, ${service} looks for ${!movie && open().length < seasons.length ? 'the rest' : 'a release'}`);

    const update = () => {
      const left = open();
      const here = state.get(season);
      const next = seasons.find((s) => s !== season && left.includes(s));
      const step = here.picked.size > 0 && next !== undefined;
      main.disabled = here.picked.size === 0;
      main.textContent = here.picked.size === 0 ? 'Pick a release' : step ? `Next: ${nameOf(next)}` : 'Approve and download';
      main.onclick = step ? () => show(next) : approve;
      auto.onclick = leave;
      auto.hidden = !movie && !left.length;
      const some = !movie && left.length < seasons.length;
      auto.textContent = `Let ${service} choose${some ? (left.length > 1 ? ` the other ${left.length}` : ` ${nameOf(left[0])}`) : ''}`;
      const chosen = (here.releases || []).filter((r) => here.picked.has(key(r)));
      const single = !movie && season > 0 && chosen.length > 0 && !chosen.some((r) => r.fullSeason);
      hint.textContent = single ? "That isn't a full season. Pick more if you like. Sonarr keeps an eye out for the rest." : '';
      hint.hidden = !single;
      tabs.replaceChildren(...seasons.map((s) => h('button', { type: 'button', 'aria-pressed': String(s === season), onclick: () => show(s) },
        s ? `Season ${s}` : 'Specials', state.get(s).picked.size > 0 && h('span.done', { 'aria-label': ', picked' }, '✓'))));
    };

    const row = (r) => {
      const here = state.get(season);
      const input = h('input', {
        type: movie ? 'radio' : 'checkbox', name: 'release', disabled: !r.allowed, checked: here.picked.has(key(r)),
        onchange: () => {
          if (movie) here.picked.clear();
          if (input.checked) here.picked.add(key(r));
          else here.picked.delete(key(r));
          update();
        },
      });
      return h(`li${r.rejections.length ? '.rejected' : ''}`, {}, h('label', {}, input, releaseInfo(r)));
    };

    const draw = () => {
      const here = state.get(season);
      if (here.error) {
        return [h('p.notice', {}, here.error), h('div', {}, h('button.btn', { type: 'button', onclick: () => search(season, true) }, 'Try again'))];
      }
      if (!here.releases) return [loading(`Asking your indexers for ${movie ? 'releases' : nameOf(season)}. This can take a minute.`)];
      if (!here.releases.length) {
        return [empty('No releases found', `None of your indexers has it right now. If you let ${service} choose, it keeps looking.`,
          h('div', {}, h('button.btn', { type: 'button', onclick: () => search(season, true) }, 'Search again')))];
      }
      return releaseBrowser(here.releases, { view, kind: request.kind, scroller: list, row, again: () => search(season, true), picked: (r) => here.picked.has(key(r)) });
    };
    const redraw = () => morph(dialog, () => {
      list.style.height = '';
      list.replaceChildren(h('div.fade', {}, draw()));
      list.scrollTop = 0;
      update();
    });

    const search = async (wanted, again = false) => {
      const here = state.get(wanted);
      Object.assign(here, { releases: null, error: '', searching: true });
      here.picked.clear();
      if (wanted === season) redraw();
      try {
        const found = await findReleases(`/requests/${request.id}/releases`, { season: wanted, again }, dialog);
        if (!found) return;
        here.releases = found;
      } catch (error) {
        here.error = error.message;
      } finally {
        here.searching = false;
      }
      if (wanted === season && dialog.open) redraw();
    };
    const show = (next) => {
      season = next;
      const here = state.get(season);
      if (here.releases || here.error || here.searching) redraw();
      else search(season);
    };

    list.append(h('div.fade', {}, draw()));
    update();
    setTimeout(() => search(season));
    return h('div.body', {},
      h('div.meta', {}, kindLabel(request.kind, request.year || '', seasonList(request.seasons)), h('span', {}, `Requested by ${request.user}`)),
      placeLine(request.kind, request.mediaId, dialog, placed),
      tabs, list,
      h('div.foot', {}, hint, h('div.actions', {}, cancelButton(close), auto, main)));
  }, `.wide.picker.${request.kind}`);
}

function releaseDialog(item, season, picked, reload) {
  const title = season === null ? item.title : `${item.title}, ${season ? `season ${season}` : 'specials'}`;
  const seasons = season === null ? [] : [season];
  const view = releaseView();
  openDialog(title, (close, dialog) => {
    const wait = () => loading('Asking your indexers. This can take a minute.');
    const list = h('div.found', {}, wait());
    const grab = (release) => action(async () => {
      await api('POST', '/releases/grab', { kind: item.kind, guid: release.guid, indexerId: release.indexerId });
      toast('Download started');
      close();
      await reload();
    });
    const row = (r) => h(`li.grab${r.rejections.length ? '.rejected' : ''}`, {},
      releaseInfo(r),
      h(`button.btn.small${r.rejections.length ? '' : '.primary'}`, { disabled: !r.allowed, onclick: grab(r) }, r.rejections.length ? 'Download anyway' : 'Download'));
    const fill = (...content) => morph(dialog, () => {
      list.style.height = '';
      list.replaceChildren(h('div.fade', {}, content));
      list.scrollTop = 0;
    });
    const search = async () => {
      try {
        const releases = await findReleases('/releases', { kind: item.kind, id: item.id, seasons, ...picked, again: true }, dialog);
        if (!releases) return;
        if (releases.length) fill(releaseBrowser(releases, { view, kind: item.kind, scroller: list, row, again }));
        else fill(empty('No releases found', 'None of your indexers has it right now.', h('div', {}, h('button.btn', { type: 'button', onclick: again }, 'Search again'))));
      } catch (error) {
        fill(h('p.notice', {}, error.message), h('div', {}, h('button.btn', { type: 'button', onclick: again }, 'Try again')));
      }
    };
    const again = () => {
      fill(wait());
      search();
    };
    // After the dialog has opened, as the search stops when it closes.
    setTimeout(search);
    return h('div.body', {},
      h('div.meta', {}, kindLabel(item.kind, item.year || ''), h('span', {}, 'Choose a release')),
      list,
      h('div.foot', {}, h('div.actions', {}, cancelButton(close, 'Close'))));
  }, `.wide.picker.${item.kind}`).addEventListener('close', () => reload().catch(() => {}));
}

// ---------------------------------------------------------------- downloads and requests

const STAGES = { downloading: '', queued: 'Queued', paused: 'Paused', delayed: 'Waiting for a better release', importing: 'Moving to the library', problem: 'Needs attention', done: 'Done' };

function downloadList(items, reload) {
  return h('ul.list', {}, items.map((item) => h('li', {},
    thumb(item, item.service),
    h('div', {},
      item.mediaId ? h('a.title', { href: `#/${item.service}/${item.mediaId}` }, item.title) : h('span.title', {}, item.title),
      h('div.meta', {}, kindLabel(item.service, item.detail)),
      bar(item.service, item.progress),
      h('div.meta', {},
        h('span.mono', {}, percent(item.progress)),
        STAGES[item.stage] && h(`span${item.stage === 'problem' ? '.problem' : ''}`, {}, STAGES[item.stage]),
        item.stage === 'downloading' && duration(item.secondsLeft) && h('span', {}, duration(item.secondsLeft)),
        size(item.size) && h('span', {}, size(item.size)),
        item.quality && h('span', {}, item.quality),
        item.client && h('span', {}, item.client)),
      item.problems.map((text) => h('div.problem', {}, text)),
      reload && h('div.release', { title: item.release }, item.release)),
    reload && me.admin && h('div.actions', {}, h('button.btn.small', { onclick: () => cancelDialog(item, reload) }, 'Cancel')))));
}

function cancelDialog(item, reload) {
  const name = item.detail ? `${item.title} (${item.detail})` : item.title;
  openDialog('Cancel this download?', (close) => {
    const run = (tryAnother, done) => action(async () => {
      await api('POST', '/queue/cancel', { service: item.service, ids: item.ids, tryAnother });
      close();
      toast(done);
      await reload();
    });
    return h('div.body', {},
      h('p', {}, `What was downloaded of ${name} so far is deleted.`),
      h('div.actions', {},
        cancelButton(close, 'Keep it'),
        h('button.btn', { onclick: run(true, 'Looking for another release') }, 'Try another release'),
        h('button.btn.primary', { onclick: run(false, 'Download cancelled') }, 'Cancel download')));
  });
}

async function downloadsPage(page) {
  const holder = h('div');
  const load = async () => {
    const { items, warnings } = await api('GET', '/queue');
    holder.replaceChildren(
      ...notices(warnings),
      items.length ? downloadList(items, load) : empty('Nothing is downloading', 'Downloads from Radarr and Sonarr show up here, whoever started them.'));
  };
  await load();
  page.every(4, () => {
    // Redrawing would take the focus away from whoever is using the keyboard here.
    if (!holder.contains(document.activeElement)) return load().catch(() => {});
  });
  return h('div', {}, h('div.head', {}, h('h1', {}, 'Downloads')), holder);
}

function seasonList(seasons) {
  if (!seasons.length) return '';
  const names = seasons.map((s) => (s ? String(s) : 'specials'));
  const run = seasons.length > 2 && seasons.every((s, i) => i === 0 || s === seasons[i - 1] + 1);
  if (seasons.length === 1) return seasons[0] ? `season ${seasons[0]}` : 'specials';
  return `seasons ${run ? `${names[0]} to ${names.at(-1)}` : names.join(', ')}`;
}

function denyDialog(request, reload) {
  openDialog(`Deny ${request.title}?`, (close) => {
    const reason = h('input', { type: 'text', maxLength: 300, placeholder: 'Optional' });
    const deny = async () => {
      await api('POST', `/requests/${request.id}`, { approve: false, reason: reason.value });
      close();
      toast('Denied');
      refreshCounts();
      await reload();
    };
    return h('form', { onsubmit: action(deny) },
      field('Reason, shown to whoever asked', reason),
      h('div.actions', {}, cancelButton(close), h('button.btn.primary', {}, 'Deny')));
  });
}

async function requestsPage(page, wanted) {
  const holder = h('div');
  const load = async () => {
    const { requests } = await api('GET', '/requests');
    holder.replaceChildren(requests.length
      ? h('ul.list', {}, requests.map((r) => {
          const open = r.decision === 'pending';
          const outcome = { pending: 'Waiting for approval', denied: `Denied by ${r.decidedBy}${r.reason ? `: ${r.reason}` : ''}` }[r.decision] || (r.status.state === 'downloading' ? `Downloading, ${percent(r.status.progress)}` : stateText(r.status)) || 'No longer in the library';
          const tone = { pending: 'pending', denied: 'none' }[r.decision] || r.status.state;
          return h('li', {},
            thumb(r, r.kind),
            h('div', {},
              h('a.title', { href: `#/${r.kind}/${r.mediaId}` }, r.title),
              h('div.meta', {}, kindLabel(r.kind, r.year || '', seasonList(r.seasons)), h('span', {}, `${r.user}, ${day(new Date(r.created * 1000).toISOString(), false)}`)),
              h(`div.is-${tone}`, {}, outcome)),
            h('div.actions', {},
              open && me.admin && [
                h('button.btn.small.primary', { onclick: () => approveDialog(r, load) }, 'Approve'),
                h('button.btn.small', { onclick: () => denyDialog(r, load) }, 'Deny'),
              ],
              (me.admin ? !open : open) && h('button.btn.small', { onclick: action(async () => { await api('DELETE', `/requests/${r.id}`); await load(); refreshCounts(); }) }, open ? 'Withdraw' : 'Remove from list')));
        }))
      : empty('No requests yet', me.canDownload ? 'What you and others download through Pairr is listed here.' : 'Search for a movie or show and request it. An admin then approves it.'));
    return requests;
  };
  const all = await load();
  if (wanted) {
    // Someone came from a notification. Reloading the page later shouldn't open the dialog again.
    page.hash = '#/requests';
    history.replaceState(null, '', page.hash);
    const request = all.find((r) => r.id === Number(wanted));
    if (!request) toast('That request is gone');
    else if (request.decision !== 'pending') toast(request.decidedBy ? `${request.decidedBy} already decided on that request` : 'That request is settled');
    else if (me.admin) approveDialog(request, load);
  }
  return h('div', {}, h('div.head', {}, h('h1', {}, 'Requests')), holder);
}

// ---------------------------------------------------------------- settings

async function settingsPage(page) {
  const holder = h('div.settings');
  const draw = async () => {
    const parts = [h('h1', {}, 'Settings')];
    if (me.admin) {
      const [settings, { users }, rules, updates, notifications] = await Promise.all([api('GET', '/settings'), api('GET', '/users'), api('GET', '/rules'), api('GET', '/updates'), api('GET', '/notifications')]);
      const about = updatesSection(updates, page);
      // A new version is worth seeing first. Otherwise this isn't what someone opens the settings for.
      if (updates.newer) parts.push(about);
      parts.push(serviceForm('movie', 'Radarr', 'http://192.168.1.10:7878', settings.movie, draw), serviceForm('show', 'Sonarr', 'http://192.168.1.10:8989', settings.show, draw), (me.radarr || me.sonarr) && rulesForm(rules, draw), notificationsSection(notifications), jellyfinForm(settings), tmdbForm(settings, draw), usersSection(users, draw));
      if (!updates.newer) parts.push(about);
    }
    parts.push(accountSection());
    holder.replaceChildren(...parts.filter(Boolean));
  };
  await draw();
  return holder;
}

const MODES = [['install', 'Install it'], ['notify', 'Only tell the admins'], ['off', "Don't look for it"]];
const BY_HAND = 'curl -fsSL https://github.com/eternal-desires/pairr/releases/latest/download/install.sh | sudo bash';

/** Release notes are plain text with "- " in front of each point. */
function releaseNotes(text) {
  const lines = text.replaceAll('**', '').replaceAll('`', '').split('\n').map((line) => line.trim()).filter(Boolean);
  const points = [];
  for (const line of lines) {
    if (/^[-*] /.test(line)) points.push(line.slice(2));
    // Long points go on in the next line.
    else if (points.length && !line.startsWith('#')) points[points.length - 1] += ` ${line}`;
  }
  return points.length > 0 && h('ul.notes', {}, points.map((point) => h('li', {}, point)));
}

function ago(seconds) {
  if (seconds < 90) return 'just now';
  const minutes = Math.round(seconds / 60);
  if (minutes < 90) return `${minutes} minutes ago`;
  const hours = Math.round(minutes / 60);
  return hours < 48 ? `${hours} hours ago` : `${Math.round(hours / 24)} days ago`;
}
const checkedText = (seconds) => (seconds === null ? 'Not checked yet' : `Checked ${ago(seconds)}`);

function updatesSection(updates, page) {
  const section = h('section');
  let watching = false;
  /** While the server installs it, until Pairr answers with another version or says what went wrong. */
  const watch = () => {
    if (watching) return;
    watching = true;
    page.every(3, async () => {
      if (!watching) return;
      const next = await api('GET', '/updates').catch(() => null);
      // It's restarting.
      if (!next) return;
      if (next.version !== updates.version) {
        watching = false;
        toast(`Pairr ${next.version} is installed`);
        await loadMe();
        if (updated()) return;
      }
      if (next.stage !== updates.stage || next.version !== updates.version) draw(next);
    });
  };
  const draw = (next) => {
    updates = next;
    const { latest, newer, stage, installer } = updates;
    const running = newer && stage === 'running';
    const problem = newer && {
      stuck: "The server didn't react. Look at the log there with journalctl -u pairr-update, or update by hand:",
      failed: 'The new version could not be downloaded, so nothing changed. The log is on the server: journalctl -u pairr-update',
      undone: `Version ${latest.version} didn't start, so the version before it is back. The next one gets installed as usual.`,
    }[stage];
    const mode = h('select', { onchange: action(async () => { draw(await api('PUT', '/updates', { mode: mode.value })); toast('Saved'); await loadMe(); }) },
      MODES.filter(([value]) => installer || value !== 'install').map(([value, name]) => h('option', { value, selected: value === updates.mode || (!installer && value === 'notify' && updates.mode === 'install') }, name)));
    section.replaceChildren(...[
      h('div', {}, h('h2', {}, 'Updates'),
        newer ? h('span.is-wanted', {}, running ? `Installing ${latest.version}` : `Version ${latest.version} is available`)
          : h('span', { className: updates.checked === null ? 'muted' : 'is-available' }, updates.checked === null ? `You have ${updates.version}` : `You have the newest version, ${updates.version}`)),
      problem && h('p.notice', {}, problem),
      newer && h('div.release', {}, h('h3', {}, latest.name), releaseNotes(latest.notes), h('a.link', { href: latest.url, target: '_blank', rel: 'noopener' }, 'Read more on GitHub')),
      running && h('p.muted', {}, 'This takes a minute or two. Pairr restarts by itself, and this page reloads when it is done. Downloads go on in the meantime.'),
      newer && (!installer || stage === 'stuck') && h('div', {}, !installer && h('p.muted', {}, 'To update, run this on the server:'), h('pre.command', {}, BY_HAND)),
      h('div.two', {}, field('When there is a new version', mode, installer && updates.mode === 'install' && 'Pairr waits until nobody has done anything for five minutes.')),
      h('div.actions', {},
        newer && installer && h('button.btn.primary', { disabled: running, onclick: action(async () => { draw(await api('POST', '/updates/install')); }) }, running ? 'Installing' : stage === 'idle' ? 'Update now' : 'Try again'),
        h('button.btn', { disabled: running, onclick: action(async () => {
          draw(await api('POST', '/updates/check'));
          toast(updates.newer ? `Version ${updates.latest.version} is available` : 'You have the newest version');
          await loadMe();
        }) }, 'Check for updates'),
        h('span.muted.small', {}, checkedText(updates.checked))),
    ].filter(Boolean));
    if (running) watch();
  };
  draw(updates);
  return section;
}

const LEVELS = [['first', 'Preferred'], ['normal', 'Normal'], ['last', 'Last resort'], ['never', 'Never automatically']];

/** The conditions for what Radarr and Sonarr download by themselves. */
function rulesForm(rules, draw) {
  const least = h('input', { type: 'number', min: 0, max: 100000, inputMode: 'numeric', value: rules.minSeeders ?? '', placeholder: rules.currentSeeders === null ? 'Differs by indexer' : `Not set, currently ${rules.currentSeeders}` });
  const changed = {};
  const save = (body, done) => action(async () => {
    const { problems } = await api('PUT', '/rules', body());
    toast(problems.length ? `Saved, but not everywhere yet: ${problems.join(' ')}` : done);
    await draw();
  });
  return h('section', {},
    h('div', {}, h('h2', {}, 'Automatic downloads'), h('p.muted', {}, 'Conditions for what Radarr and Sonarr download by themselves, now and later. Picking a release by hand always works.')),
    notices(rules.warnings),
    h('form', { onsubmit: save(() => ({ minSeeders: least.value === '' ? null : Number(least.value), indexers: changed }), 'Saved') },
      h('div.two', {}, field('Seeders, at least', least, 'Torrents with fewer are skipped.')),
      rules.indexers.length
        ? h('ul.list.indexers', {}, rules.indexers.map((indexer) => {
            const level = h('select', { 'aria-label': `How to use ${indexer.name}`, onchange: () => (changed[indexer.name] = level.value) }, LEVELS.map(([value, name]) => h('option', { value, selected: value === indexer.level }, name)));
            return h('li', {}, h('div', {}, h('span.title', {}, indexer.name), h('div.meta', {}, `${indexer.torrent ? 'Torrents' : 'Usenet'}, ${indexer.services.join(' and ')}`)), level);
          }))
        : h('p.muted', {}, 'Radarr and Sonarr have no indexers yet.'),
      h('p.muted.small', {}, 'Quality comes first. Between releases of the same quality and score, a preferred indexer wins, and after that the one with more seeders.',
        rules.prowlarr && ' Prowlarr puts its own values back when it syncs. Pairr then sets yours again within ten minutes, and before each search that it starts.'),
      h('div.actions', {},
        h('button.btn.primary', {}, 'Save'),
        rules.active && h('button.btn', { type: 'button', onclick: save(() => ({ reset: true }), 'Radarr and Sonarr keep the current values, and Pairr leaves them alone') }, 'Stop managing this'))));
}

/** Where the admins hear about new requests. The server describes the services, and what each one needs. */
function notificationsSection(data) {
  const section = h('section');
  /** The badge in the menu counts messages that didn't arrive. */
  const changed = async (next) => {
    draw(next);
    await loadMe();
  };
  const draw = (next) => {
    data = next;
    const address = h('input', { type: 'text', value: data.address, placeholder: here() });
    section.replaceChildren(...[
      h('div.head', {},
        h('div', {}, h('h2', {}, 'Notifications'), h('p.muted', {}, 'Tell the admins when someone requests something: on Discord, by email, on a phone and more.')),
        h('button.btn.small', { onclick: () => notificationDialog(data, null, changed) }, 'Add')),
      data.channels.length > 0 && h('ul.list.users', {}, data.channels.map((channel) => {
        const service = data.services.find((s) => s.via === channel.via);
        const { last } = channel;
        return h('li', {},
          h('div', {},
            h('span.title', {}, channel.name),
            h('div.meta', {}, channel.name !== service.name && h('span', {}, service.name), channel.target && h('span', {}, channel.target),
              h('span', {}, channel.on ? (channel.downloads ? 'Requests and downloads' : 'Requests') : 'Switched off')),
            channel.on && last && h(`div.${last.error ? 'is-wanted' : 'is-available'}`, {}, last.error ? `The last message didn't arrive. ${last.error}` : `The last message arrived ${ago(last.ago)}`)),
          h('div.actions', {},
            h('button.btn.small', { onclick: action(async () => {
              try {
                await api('POST', '/notifications/test', { id: channel.id });
                toast('Sent. Is it there?');
              } finally {
                await changed(await api('GET', '/notifications'));
              }
            }) }, 'Send a test'),
            h('button.btn.small', { onclick: () => notificationDialog(data, channel, changed) }, 'Edit')));
      })),
      data.channels.length > 0 && h('form', { onsubmit: action(async () => { draw(await api('PUT', '/notifications', { address: address.value })); toast('Saved'); }) },
        field("Pairr's address", address, 'Links in the messages go here, so it has to work wherever you read them.'),
        h('div.actions', {}, h('button.btn.primary', {}, 'Save'))),
    ].filter(Boolean));
  };
  draw(data);
  return section;
}

/** The address in the browser, without the page. */
const here = () => (location.origin + location.pathname).replace(/\/+$/, '');

function notificationDialog(data, channel, done) {
  openDialog(channel ? channel.name : 'Add a notification', (close, dialog) => {
    const body = h('div.body');
    const step = (title, show) => morph(dialog, () => {
      dialog.querySelector('h2').textContent = title;
      show();
    });
    const choose = () => {
      body.replaceChildren(
        h('ul.services', {}, data.services.map((service) => h('li', {},
          h('button', { type: 'button', onclick: () => step(service.name, () => fill(service)) }, h('strong', {}, service.name), h('span', {}, service.what))))),
        h('div.actions', {}, cancelButton(close)));
    };
    const fill = (service) => {
      const name = h('input', { type: 'text', maxLength: 60, value: channel?.name ?? '', placeholder: service.name });
      const downloads = h('input', { type: 'checkbox', checked: channel ? channel.downloads : true });
      const on = h('input', { type: 'checkbox', checked: channel ? channel.on : true });
      const result = h('p', { role: 'status', hidden: true });
      const rows = service.fields.map((f) => {
        const kept = channel?.saved.includes(f.key);
        const value = channel ? channel.values[f.key] ?? '' : f.initial;
        const input = f.options.length
          ? h('select', { onchange: () => morph(dialog, arrange) }, f.options.map(([option, label]) => h('option', { value: option, selected: option === value }, label)))
          : h('input', { type: f.secret ? 'password' : 'text', autocomplete: f.secret ? 'new-password' : 'off', value, placeholder: kept ? 'Saved. Fill in to replace it' : f.example });
        const row = field(f.optional ? `${f.label} (optional)` : f.label, input, f.hint);
        return { ...f, input, row, needed: !f.optional && !kept && !f.options.length };
      });
      /** Shows what matters for the current choices. */
      const arrange = () => {
        for (const { only, input, row, needed } of rows) {
          row.hidden = Boolean(only) && !only[1].includes(rows.find((r) => r.key === only[0]).input.value);
          input.required = needed && !row.hidden;
        }
      };
      arrange();
      const form = () => ({
        id: channel?.id ?? 0, via: service.via, name: name.value, on: on.checked, downloads: downloads.checked, address: here(),
        values: Object.fromEntries(rows.map(({ key, input }) => [key, input.value])),
      });
      const element = h('form', { onsubmit: action(async () => {
        const next = await api(channel ? 'PUT' : 'POST', channel ? `/notifications/${channel.id}` : '/notifications', form());
        close();
        toast('Saved');
        await done(next);
      }) },
        h('p.muted', {}, service.help),
        rows.map(({ row }) => row),
        field('Name (optional)', name, 'To tell several of them apart.'),
        h('div', {},
          h('label.check', {}, downloads, 'Also for downloads that need no approval'),
          channel && h('label.check', {}, on, 'Switched on')),
        result,
        h('div.actions', {},
          channel
            ? h('button.btn.first', { type: 'button', onclick: action(async () => { const next = await api('DELETE', `/notifications/${channel.id}`); close(); toast(`${channel.name} is removed`); await done(next); }) }, 'Remove')
            : h('button.btn.first', { type: 'button', onclick: () => step('Add a notification', choose) }, 'Back'),
          h('button.btn', { type: 'button', onclick: action(async () => {
            if (!element.reportValidity()) return;
            const error = await api('POST', '/notifications/test', form()).then(() => '', (e) => e.message);
            morph(dialog, () => {
              result.hidden = false;
              result.className = error ? 'is-wanted' : 'is-available';
              result.textContent = error || 'Sent. Is it there?';
            });
          }) }, 'Send a test'),
          h('button.btn.primary', {}, 'Save')));
      body.replaceChildren(element);
    };
    if (channel) fill(data.services.find((s) => s.via === channel.via));
    else choose();
    return body;
  });
}

function serviceForm(kind, name, example, service, draw) {
  const url = h('input', { type: 'url', value: service.url, placeholder: example, required: true });
  const key = h('input', { type: 'password', autocomplete: 'off', placeholder: service.url ? 'Saved. Fill in to replace it' : '', required: !service.url });
  const { options } = service;
  const profile = options && h('select', {}, options.profiles.map((p) => h('option', { value: p.id, selected: p.id === options.profileId }, p.name)));
  const folder = options && h('select', {}, options.folders.map((f) => h('option', { value: f.path, selected: f.path === options.rootFolder }, `${f.path} (${size(f.free)} free)`)));
  const anime = options && kind === 'show' && h('select', {}, h('option', { value: '' }, 'Same as other shows'), options.folders.map((f) => h('option', { value: f.path, selected: f.path === options.animeFolder }, `${f.path} (${size(f.free)} free)`)));
  const state = service.connected ? h('span.is-available', {}, `Connected, version ${service.version}`) : service.url ? h('span.problem', {}, service.error) : h('span.muted', {}, 'Not connected');
  // addresses without http:// are fine for the server, but not for a url field
  url.type = 'text';
  return h('section', {},
    h('div', {}, h('h2', {}, name), state),
    h('form', {
      onsubmit: action(async () => {
        await api('PUT', `/settings/${kind}`, { url: url.value, key: key.value, ...(options ? { profileId: Number(profile.value), rootFolder: folder.value, ...(anime ? { animeFolder: anime.value } : {}) } : {}) });
        toast(`${name} is connected`);
        await loadMe();
        await draw();
      }),
    },
      h('div.two', {}, field('Address', url), field('API key', key, `In ${name} under Settings > General`)),
      options && h('div.two', {}, field('Default quality', profile), field('Default folder', folder), anime && field('Folder for anime', anime)),
      h('div.actions', {},
        h('button.btn.primary', {}, service.url ? 'Save' : 'Connect'),
        service.url && h('button.btn', { type: 'button', onclick: action(async () => { await api('DELETE', `/settings/${kind}`); toast(`${name} is disconnected`); await loadMe(); await draw(); }) }, 'Disconnect'))));
}

function jellyfinForm(settings) {
  const url = h('input', { type: 'text', value: settings.jellyfinUrl, placeholder: 'http://192.168.1.10:8096' });
  const auto = h('input', { type: 'checkbox', checked: settings.jellyfinAutoApprove });
  return h('section', {},
    h('div', {}, h('h2', {}, 'Jellyfin'), h('p.muted', {}, 'Lets everyone sign in with their Jellyfin account. Leave the address empty to turn this off.')),
    h('form', { onsubmit: action(async () => { await api('PUT', '/settings', { jellyfinUrl: url.value, jellyfinAutoApprove: auto.checked }); toast('Saved'); }) },
      field('Address', url),
      h('label.check', {}, auto, 'New Jellyfin users can download without approval'),
      h('div.actions', {}, h('button.btn.primary', {}, 'Save'))));
}

function tmdbForm(settings, draw) {
  const key = h('input', { type: 'password', autocomplete: 'off', placeholder: settings.hasTmdbKey ? 'Saved. Fill in to replace it' : '', required: true });
  const save = (value) => action(async () => { await api('PUT', '/settings', { tmdbKey: value() }); toast('Saved'); await draw(); });
  return h('section', {},
    h('div', {}, h('h2', {}, 'Trending shows'), h('p.muted', {}, 'Optional. Radarr suggests movies by itself, but Sonarr has no suggestions. With a free TMDB key, the home page also lists trending shows.')),
    h('form', { onsubmit: save(() => key.value) },
      field('TMDB API key', key),
      h('div.actions', {}, h('button.btn.primary', {}, 'Save'), settings.hasTmdbKey && h('button.btn', { type: 'button', onclick: save(() => '') }, 'Remove'))));
}

function usersSection(users, draw) {
  const change = (user, body, message) => action(async (event) => {
    try {
      await api('PUT', `/users/${user.id}`, body(event));
      toast(message);
    } finally {
      await draw();
    }
  });
  return h('section', {},
    h('div.head', {}, h('h2', {}, 'Users'), h('button.btn.small', { onclick: () => userDialog(draw) }, 'Add a user')),
    h('ul.list.users', {}, users.map((user) => h('li', {},
      h('div', {}, h('span.title', {}, user.name), h('div.meta', {}, user.jellyfin ? 'Signs in with Jellyfin' : 'Signs in with a Pairr password')),
      h('div.actions', {},
        !user.admin && h('label.check', {}, h('input', { type: 'checkbox', checked: user.autoApprove, onchange: change(user, (e) => ({ autoApprove: e.target.checked }), 'Saved') }), 'No approval needed'),
        h('label.check', {}, h('input', { type: 'checkbox', checked: user.admin, disabled: user.me, onchange: change(user, (e) => ({ admin: e.target.checked }), 'Saved') }), 'Admin'),
        !user.jellyfin && !user.me && h('button.btn.small', { onclick: () => passwordDialog(user) }, 'Set password'),
        !user.me && h('button.btn.small', { onclick: () => deleteDialog(user, draw) }, 'Delete'))))));
}

function userDialog(draw) {
  openDialog('Add a user', (close) => {
    const name = h('input', { type: 'text', required: true, maxLength: 50, autocomplete: 'off' });
    const password = h('input', { type: 'password', required: true, minLength: 8, autocomplete: 'new-password' });
    const auto = h('input', { type: 'checkbox' });
    return h('form', { onsubmit: action(async () => { await api('POST', '/users', { name: name.value, password: password.value, autoApprove: auto.checked }); close(); toast(`${name.value} can sign in now`); await draw(); }) },
      field('Name', name), field('Password', password, 'At least 8 characters'),
      h('label.check', {}, auto, 'Can download without approval'),
      h('div.actions', {}, cancelButton(close), h('button.btn.primary', {}, 'Add')));
  });
}

function passwordDialog(user) {
  openDialog(`New password for ${user.name}`, (close) => {
    const password = h('input', { type: 'password', required: true, minLength: 8, autocomplete: 'new-password' });
    return h('form', { onsubmit: action(async () => { await api('PUT', `/users/${user.id}`, { password: password.value }); close(); toast('Password changed'); }) },
      field('Password', password, `At least 8 characters. ${user.name} is signed out everywhere.`),
      h('div.actions', {}, cancelButton(close), h('button.btn.primary', {}, 'Set password')));
  });
}

function deleteDialog(user, draw) {
  openDialog(`Delete ${user.name}?`, (close) => h('div.body', {},
    h('p', {}, user.jellyfin ? 'Open requests are removed. The Jellyfin account stays, so this person can sign in again as a new user.' : 'Open requests are removed. Downloads stay in the library.'),
    h('div.actions', {}, cancelButton(close), h('button.btn.primary', { onclick: action(async () => { await api('DELETE', `/users/${user.id}`); close(); toast(`${user.name} is deleted`); await draw(); }) }, 'Delete'))));
}

function accountSection() {
  const current = h('input', { type: 'password', required: true, autocomplete: 'current-password' });
  const next = h('input', { type: 'password', required: true, minLength: 8, autocomplete: 'new-password' });
  return h('section', {},
    h('div', {}, h('h2', {}, 'Account'), h('p.muted', {}, `Signed in as ${me.name}${me.hasPassword ? '' : ' with Jellyfin'}.`)),
    me.hasPassword && h('form', { onsubmit: action(async (_, form) => { await api('PUT', '/me/password', { current: current.value, new: next.value }); form.reset(); toast('Password changed'); }) },
      h('div.two', {}, field('Current password', current), field('New password', next, 'At least 8 characters')),
      h('div.actions', {}, h('button.btn', {}, 'Change password'))),
    h('div.actions', {}, h('button.btn', { onclick: action(async () => { await api('POST', '/logout'); me = null; showLogin(); }) }, 'Sign out')),
    h('p.muted.mono', {}, `Pairr ${me.version} “${me.codename}”`));
}

// ---------------------------------------------------------------- signing in

async function showLogin() {
  stopPage();
  document.title = 'Sign in to Pairr';
  const { jellyfin } = await api('GET', '/login').catch(() => ({ jellyfin: false }));
  let useJellyfin = jellyfin;
  const name = h('input', { type: 'text', required: true, autocomplete: 'username', autocapitalize: 'none', spellcheck: false });
  const password = h('input', { type: 'password', autocomplete: 'current-password' });
  const wrong = h('p.wrong', { role: 'alert', hidden: true });
  const button = h('button.btn.primary');
  const other = h('button.btn.plain', { type: 'button', onclick: () => { useJellyfin = !useJellyfin; label(); } });
  const label = () => {
    button.textContent = useJellyfin ? 'Sign in with Jellyfin' : 'Sign in';
    other.textContent = useJellyfin ? 'Use a Pairr password instead' : 'Use a Jellyfin account instead';
  };
  label();
  $('#app').replaceChildren(h('div.login', {}, h('form', {
    onsubmit: action(async () => {
      wrong.hidden = true;
      try {
        await api('POST', '/login', { name: name.value, password: password.value, jellyfin: useJellyfin });
      } catch (error) {
        wrong.textContent = error.message;
        wrong.hidden = false;
        password.select();
        return;
      }
      await start();
    }),
  }, h('div.brand.large', {}, 'pairr'), field('Name', name), field('Password', password), wrong, button, jellyfin && other)));
  name.focus();
}

// ---------------------------------------------------------------- frame and navigation

const PAGES = {
  '': ['Home', homePage],
  search: ['Search', searchPage],
  library: ['Library', libraryPage],
  downloads: ['Downloads', downloadsPage],
  requests: ['Requests', requestsPage],
  settings: ['Settings', settingsPage],
  movie: ['Movie', (page, id) => titlePage(page, 'movie', id)],
  show: ['Show', (page, id) => titlePage(page, 'show', id)],
};

let current = null;
let searchBox = null;
/** What was on screen before, so that going back is instant and lands on the same spot. */
const visited = [];

function stopPage() {
  if (!current) return;
  current.stopped = true;
  for (const timer of current.timers) clearInterval(timer);
}

/** The build of this file, from its own address. */
const BUILD = new URL(import.meta.url).searchParams.get('v');

/** Whoever had Pairr open during an update still has the old interface. The next page loads the new one. */
function updated() {
  if (!BUILD || !me.build || me.build === BUILD) return false;
  try {
    // Only once per build, in case something in between keeps handing out the old one.
    if (sessionStorage.getItem('pairr-build') === me.build) return false;
    sessionStorage.setItem('pairr-build', me.build);
  } catch {
    return false;
  }
  location.reload();
  return true;
}

async function route() {
  if (!me || updated()) return;
  const hash = location.hash || '#/';
  const [name, ...rest] = hash.slice(2).split('/');
  const argument = decodeURIComponent(rest.join('/'));
  const [title, view] = PAGES[name] || PAGES[''];
  const main = $('main');

  if (current) {
    stopPage();
    if (current.hash !== hash && current.done) visited.push({ hash: current.hash, nodes: [...main.childNodes], y: scrollY });
    if (visited.length > 12) visited.shift();
  }
  const page = {
    hash,
    title,
    timers: [],
    every(seconds, work) {
      if (!this.stopped) this.timers.push(setInterval(() => document.visibilityState === 'visible' && work(), seconds * 1000));
    },
  };
  const same = current?.hash === hash;
  current = page;

  for (const item of document.querySelectorAll('.nav a')) {
    if (item.getAttribute('href') === `#/${name}`) item.setAttribute('aria-current', 'page');
    else item.removeAttribute('aria-current');
  }
  if (document.activeElement !== searchBox) searchBox.value = name === 'search' ? argument : '';

  const before = visited.at(-2)?.hash === hash ? visited.splice(-2)[0] : null;
  if (before) {
    main.replaceChildren(...before.nodes);
    scrollTo(0, before.y);
  } else if (!same) {
    main.replaceChildren(loading(name === 'search' ? 'Searching Radarr and Sonarr' : 'Loading'));
    scrollTo(0, 0);
  }

  let content;
  try {
    content = await view(page, argument);
  } catch (error) {
    if (!(error instanceof Refused)) console.error(error);
    content = empty("That didn't work", error.message, h('div', {}, h('button.btn', { onclick: route }, 'Try again')));
  }
  if (current !== page || !me) {
    for (const timer of page.timers) clearInterval(timer);
    return;
  }
  document.title = `${page.title} - Pairr`;
  const y = scrollY;
  main.replaceChildren(content);
  if (before) scrollTo(0, y);
  page.done = true;
}

function drawFrame() {
  let timer;
  const go = (replace) => {
    clearTimeout(timer);
    const term = searchBox.value.trim();
    if (!term) return;
    const hash = `#/search/${encodeURIComponent(term)}`;
    if (hash === location.hash) return;
    // While typing, each search replaces the one before, so that "back" leaves the search.
    if (replace && location.hash.startsWith('#/search/')) {
      history.replaceState(null, '', hash);
      if (current) current.done = false;
      route();
    } else {
      location.hash = hash;
    }
  };
  searchBox = h('input', {
    type: 'search', placeholder: 'Search movies and shows', 'aria-label': 'Search movies and shows', autocomplete: 'off', enterkeyhint: 'search',
    oninput: () => {
      clearTimeout(timer);
      if (searchBox.value.trim().length > 2) timer = setTimeout(() => go(true), 600);
    },
  });
  const entry = (name, label, badge) => h('a', { href: `#/${name}` }, icon(name || 'home'), label, badge && h('span.count', { id: `count-${name}`, hidden: true }));
  $('#app').replaceChildren(
    h('header.top', {},
      h('a.brand', { href: '#/', 'aria-label': 'Pairr, home' }, 'pairr'),
      h('form', { role: 'search', onsubmit: (event) => { event.preventDefault(); go(false); searchBox.blur(); } }, searchBox),
      h('nav.nav', { 'aria-label': 'Main' }, entry('', 'Home'), entry('library', 'Library'), entry('downloads', 'Downloads', true), entry('requests', 'Requests', true), entry('settings', 'Settings', true))),
    h('main', { tabIndex: -1 }));
  document.onkeydown = (event) => {
    if (event.key === '/' && !event.ctrlKey && !event.metaKey && !/INPUT|SELECT|TEXTAREA/.test(document.activeElement.tagName) && !$('dialog')) {
      event.preventDefault();
      searchBox.focus();
    }
  };
}

async function loadMe() {
  me = await api('GET', '/me');
  setCount('requests', me.pending);
  setCount('settings', (me.update ? 1 : 0) + (me.failing ? 1 : 0));
}

function setCount(name, count) {
  const badge = $(`#count-${name}`);
  if (!badge) return;
  badge.hidden = !count;
  badge.textContent = count;
}

async function refreshCounts() {
  if (!me) return;
  try {
    await loadMe();
    const { items } = await api('GET', '/queue');
    setCount('downloads', items.length);
  } catch {
    // The next round tries again.
  }
}

async function start() {
  try {
    me = await api('GET', '/me');
  } catch (error) {
    if (error.status === 401) return showLogin();
    $('#app').replaceChildren(h('main', {}, empty("Pairr didn't answer", error.message, h('div', {}, h('button.btn', { onclick: start }, 'Try again')))));
    return;
  }
  visited.length = 0;
  current = null;
  drawFrame();
  refreshCounts();
  await route();
}

addEventListener('hashchange', route);
setInterval(() => document.visibilityState === 'visible' && refreshCounts(), 20000);
start();
