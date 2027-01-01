// TheaterTalk Server's window. Everything comes from the Rust side
// (src-tauri/src/main.rs) through invoke(); the list is refreshed a few
// times a second, so who is talking lights up as they talk.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
let st = null;
let shown = '';
let update = null;
/** A problem from this window (settings that didn't apply). */
let problem = '';

function esc(s) {
  return String(s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
}

/** Asks for a line of text (or a choice, with `choices`). Resolves to null on Cancel. */
function ask(title, { value = '', note = '', ok = 'OK', choices = null, danger = false, plain = false } = {}) {
  const d = $('ask');
  $('ask-title').textContent = title;
  $('ask-note').textContent = note;
  $('ask-ok').textContent = ok;
  $('ask-ok').classList.toggle('primary', !danger);
  const old = $('ask-input');
  let input;
  if (choices) {
    input = document.createElement('select');
    for (const [v, label] of choices) {
      const o = document.createElement('option');
      o.value = v;
      o.textContent = label;
      input.append(o);
    }
  } else {
    input = document.createElement('input');
  }
  input.id = 'ask-input';
  input.value = value;
  input.classList.toggle('hidden', plain);
  old.replaceWith(input);
  return new Promise((resolve) => {
    d.onclose = () => resolve(d.returnValue === 'ok' ? input.value : null);
    d.returnValue = '';
    d.showModal();
    if (!plain) {
      input.focus();
      if (input.select) input.select();
    }
  });
}

async function refresh() {
  try {
    st = await invoke('state');
  } catch (e) {
    return;
  }
  const text = JSON.stringify(st);
  if (text === shown) return;
  shown = text;
  render();
}

function render() {
  const on = st.running;
  $('dot').classList.toggle('on', on);
  $('title').textContent = on ? `Running · ${st.users.length} connected` : 'Stopped';
  $('subtitle').textContent = on
    ? `Visible on the local network as “${st.settings.name}”` +
      (st.addresses.length ? ` · connect to ${st.addresses.join(' or ')}, port ${st.port}` : ` · port ${st.port}`)
    : 'Devices can connect once the server is started.';
  $('toggle').textContent = on ? 'Stop' : 'Start';
  $('toggle').classList.toggle('primary', !on);
  $('restart').classList.toggle('hidden', !(on && st.needsRestart));
  $('message').disabled = !on || st.users.length === 0;
  $('version').textContent = `Version ${st.version}`;

  const banners = [];
  if (st.error) banners.push(`<div class="banner bad"><span>${esc(st.error)}</span></div>`);
  if (on && st.needsRestart) {
    banners.push('<div class="banner warn"><span>Restart to apply the new name, port, networks or user limit.</span></div>');
  }
  if (on && st.settings.interfaces.length) {
    banners.push(`<div class="banner info"><span>Only on ${esc(st.settings.interfaces.join(', '))}</span></div>`);
  }
  if (update) {
    banners.push(
      `<div class="banner info"><span>Version ${esc(update.version)} is available.</span>` +
        '<button class="small primary" data-act="install">Install and restart</button></div>',
    );
  }
  if (update?.error) {
    banners.push(`<div class="banner bad"><span>The update failed: ${esc(update.error)}</span></div>`);
  }
  if (problem) {
    banners.push(`<div class="banner bad"><span>${esc(problem)}</span></div>`,
    );
  }
  $('banners').innerHTML = banners.join('');

  const kids = (id) => st.channels.filter((c) => c.parent === id);
  const people = (id) => st.users.filter((u) => u.channel === id);
  const count = (id) => people(id).length + kids(id).reduce((n, c) => n + count(c.id), 0);
  const userRow = (u) => {
    const flags = [];
    if (u.serverMute) flags.push('muted by you');
    else if (u.selfMute) flags.push('muted');
    if (u.serverDeaf) flags.push('deafened by you');
    else if (u.selfDeaf) flags.push('deafened');
    const voice = u.udp ? '<span class="badge">UDP</span>' : `<span class="badge tcp" title="${u.heldOnTcp ? 'Kept on TCP: its UDP was losing packets' : 'Voice over TCP'}">TCP</span>`;
    return `<li class="user ${u.talking ? 'talking' : ''}">
      <span class="talkdot"></span>
      <div class="who"><div><span class="uname">${esc(u.name)}</span> ${voice} <span class="flag">${esc(flags.join(' · '))}</span></div>
      <div class="sub">${esc(u.client)} · ${esc(u.address)}</div></div>
      <span class="tools">
        <button class="small" data-act="move" data-s="${u.session}">Move…</button>
        <button class="small" data-act="mute" data-s="${u.session}" data-on="${!u.serverMute}">${u.serverMute ? 'Unmute' : 'Mute'}</button>
        <button class="small" data-act="deafen" data-s="${u.session}" data-on="${!u.serverDeaf}">${u.serverDeaf ? 'Undeafen' : 'Deafen'}</button>
        <button class="small" data-act="kick" data-s="${u.session}">Disconnect…</button>
      </span></li>`;
  };
  const chanRow = (c) => `<li>
      <div class="chan"><span class="name">${esc(c.name)}</span><span class="count">${count(c.id) || ''}</span>
        <span class="tools">
          <button class="small" data-act="add" data-c="${c.id}">New channel inside…</button>
          <button class="small" data-act="rename" data-c="${c.id}">Rename…</button>
          ${c.parent == null ? '' : `<button class="small" data-act="delete" data-c="${c.id}">Delete</button>`}
        </span></div>
      <ul>${people(c.id).map(userRow).join('')}${kids(c.id).map(chanRow).join('')}</ul></li>`;
  $('tree').innerHTML = kids(null).map(chanRow).join('');
}

const channelName = (id) => st.channels.find((c) => c.id === id)?.name ?? '';
const userName = (s) => st.users.find((u) => u.session === s)?.name ?? '';

document.addEventListener('click', async (e) => {
  const b = e.target.closest('[data-act]');
  if (!b) return;
  const c = Number(b.dataset.c);
  const s = Number(b.dataset.s);
  switch (b.dataset.act) {
    case 'add': {
      const name = await ask(`New channel inside “${channelName(c)}”`, { ok: 'Add' });
      if (name) await invoke('add_channel', { parent: c, name });
      break;
    }
    case 'rename': {
      const name = await ask(`Rename “${channelName(c)}”`, { value: channelName(c), ok: 'Rename' });
      if (name) await invoke('rename_channel', { id: c, name });
      break;
    }
    case 'delete':
      if (
        (await ask(`Delete “${channelName(c)}”?`, {
          note: 'The channels inside it go too. People in them move up.',
          ok: 'Delete',
          danger: true,
          plain: true,
        })) != null
      ) {
        await invoke('remove_channel', { id: c });
      }
      break;
    case 'move': {
      const to = await ask(`Move ${userName(s)} to`, { ok: 'Move', choices: st.channels.map((ch) => [ch.id, ch.name]) });
      if (to != null) await invoke('user', { session: s, what: 'move', channel: Number(to) });
      break;
    }
    case 'mute':
    case 'deafen':
      await invoke('user', { session: s, what: b.dataset.act, on: b.dataset.on === 'true' });
      break;
    case 'kick': {
      const reason = await ask(`Disconnect ${userName(s)}?`, { note: 'They can reconnect afterwards.', ok: 'Disconnect', danger: true });
      if (reason != null) await invoke('user', { session: s, what: 'kick', reason });
      break;
    }
    case 'install':
      b.disabled = true;
      b.textContent = 'Installing…';
      try {
        await invoke('install_update');
      } catch (err) {
        update = { ...update, error: String(err) };
        b.disabled = false;
        b.textContent = 'Install and restart';
      }
      break;
  }
  refresh();
});

$('toggle').onclick = async () => {
  try {
    await invoke(st.running ? 'stop' : 'start');
  } catch (e) {
    // Shown in the error banner.
  }
  refresh();
};
$('restart').onclick = async () => {
  await invoke('restart').catch(() => {});
  refresh();
};
$('add-root').onclick = async () => {
  const name = await ask('New channel', { ok: 'Add' });
  if (name) await invoke('add_channel', { parent: 0, name });
  refresh();
};
$('message').onclick = async () => {
  const text = await ask('Message everyone', { ok: 'Send', note: 'Everyone connected sees it.' });
  if (text) await invoke('message_everyone', { text });
};
$('credits').onclick = (e) => {
  e.preventDefault();
  $('credits-dialog').showModal();
  const pre = $('licences');
  if (pre.dataset.loaded) return;
  fetch('licenses.txt')
    .then((r) => r.text())
    .then((t) => { pre.textContent = t; pre.dataset.loaded = '1'; })
    .catch(() => { pre.textContent = 'The licence list is missing from this build.'; });
};
$('coffee').onclick = (e) => {
  e.preventDefault();
  invoke('buy_coffee');
};

// Settings: a copy of the saved settings, saved on Save.
$('settings').onclick = async () => {
  const f = $('settings-form');
  const s = st.settings;
  f.name.value = s.name;
  f.startAtLaunch.checked = s.startAtLaunch;
  f.port.value = s.port;
  f.maxUsers.value = s.maxUsers;
  f.password.value = s.password;
  f.welcomeText.value = s.welcomeText;
  $('with-windows').checked = await invoke('start_with_windows', {}).catch(() => false);
  const nets = await invoke('list_networks');
  for (const n of s.interfaces) if (!nets.some((x) => x.name === n)) nets.push({ name: n, ipv4: [] });
  $('network-list').innerHTML = nets
    .map(
      (n) => `<label class="check"><input type="checkbox" class="net" value="${esc(n.name)}" ${s.interfaces.includes(n.name) ? 'checked' : ''} />
        ${esc(n.name)} <span class="sub">${n.ipv4.length ? esc(n.ipv4.join(', ')) : 'not connected'}</span></label>`,
    )
    .join('');
  f.netmode.value = s.interfaces.length ? 'some' : 'all';
  const netsOn = () => document.querySelectorAll('.net').forEach((x) => (x.disabled = f.netmode.value === 'all'));
  f.querySelectorAll('[name=netmode]').forEach((r) => (r.onchange = netsOn));
  netsOn();
  $('cert-box').classList.toggle('hidden', !st.fingerprint);
  $('fingerprint').textContent = st.fingerprint;
  $('update-state').textContent = update ? `Version ${update.version} is available.` : `Version ${st.version}.`;
  $('settings-dialog').showModal();
};

$('settings-dialog').addEventListener('close', async () => {
  if ($('settings-dialog').returnValue !== 'save') return;
  const f = $('settings-form');
  const interfaces = f.netmode.value === 'some' ? [...document.querySelectorAll('.net:checked')].map((x) => x.value) : [];
  await invoke('save_settings', {
    settings: {
      ...st.settings,
      name: f.name.value.trim() || 'TheaterTalk',
      startAtLaunch: f.startAtLaunch.checked,
      port: Math.min(65535, Math.max(1, Number(f.port.value) || 64738)),
      maxUsers: Math.max(1, Number(f.maxUsers.value) || 50),
      password: f.password.value,
      welcomeText: f.welcomeText.value,
      interfaces,
    },
  });
  problem = '';
  await invoke('start_with_windows', { on: $('with-windows').checked }).catch((e) => (problem = `Couldn't change starting with Windows: ${e}`));
  shown = '';
  refresh();
});

$('check-update').onclick = async () => {
  $('update-state').textContent = 'Checking…';
  try {
    update = await invoke('check_for_update');
    $('update-state').textContent = update ? `Version ${update.version} is available: close Settings to install it.` : `Version ${st.version} is the latest.`;
  } catch (e) {
    $('update-state').textContent = `Couldn't check: ${e}`;
  }
  shown = '';
  refresh();
};

listen('update-available', (e) => {
  update = e.payload;
  shown = '';
  refresh();
});

refresh();
setInterval(refresh, 300);
