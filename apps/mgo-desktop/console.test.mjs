// Run with node --test apps/mgo-desktop/console.test.mjs. No browser, network, adb or device.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';

const html = readFileSync(new URL('./index.html', import.meta.url), 'utf8');
const js = html.match(/<script>([\s\S]*?)<\/script>/)[1];
const SESSION = 1800000000000000000n;
const tick = () => new Promise(resolve => setImmediate(resolve));
const settle = async () => { for (let i = 0; i < 4; i++) await tick(); };

async function bench() {
  const elements = new Map([...html.matchAll(/\bid="([\w-]+)"/g)].map(([,id]) => [id, {
    value: '', dataset: {}, listeners: {}, textContent: '', hidden: false, disabled: false,
    width: 0, height: 0,
    getContext() { return {clearRect() {}, drawImage() {}}; },
    getBoundingClientRect() { return {left: 10, top: 20, width: 200, height: 400}; },
    replaceChildren(...children) { this.children = children; },
    addEventListener(event, fn) { this.listeners[event] = fn; },
    dispatchEvent(event) { return this.listeners[event.type]?.(event); }
  }]));
  const el = id => elements.get(id);
  const statuses = new Map(['A', 'B'].map((id,i) => [id, {
    owner: 'idle', paused: false, online: true, queued: 0, lease: null,
    session_id: JSON.rawJSON(String(SESSION + BigInt(i))), capabilities: ['touch', 'text_input'],
    backend: {name: 'android-mock-contract', transport: 'mock-contract', mock: true, online: true, real_device: false, action_calls: 10 + i}
  }]));
  const writes = [];
  let intercept, poll;
  const window = {addEventListener() {}, mgoConsole: null};
  const context = vm.createContext({
    document: {getElementById: el}, crypto, performance, AbortSignal,
    window,
    Option: class { constructor(text, value) { Object.assign(this, {text, value}); } },
    MouseEvent: class { constructor(type, init) { Object.assign(this, {type, ...init}); } },
    setInterval() {},

    setTimeout: fn => { poll = fn; },
    async fetch(url, opts) {
      assert.equal(url, '/api/rpc');
      const req = JSON.parse(opts.body);
      const status = statuses.get(req.device_id);
      let data;
      if (req.op === 'list_devices') data = {devices: [...statuses].map(([id,s]) => ({id, ...s}))};
      else if (req.op === 'get_status') data = status;
      else {
        writes.push({req, body: opts.body});
        if (req.op === 'acquire_lease') {
          status.owner = 'ai';
          status.lease = {actor_id: req.actor_id, session_id: status.session_id, id: 101, fence: 2, ttl_ms: 30000};
        }
        data = {};
      }
      const body = JSON.stringify({ok: true, data});
      if (intercept) await intercept(req);
      return {ok: true, text: async () => body};
    }
  });
  vm.runInContext(js, context);
  await tick();
  return {el, statuses, writes, window, poll: () => poll(), intercept: fn => { intercept = fn; },
    select: id => { el('target').value = id; return el('target').listeners.change(); },
    // Invoke the actual listener, even on disabled buttons, to test the dispatch guard too.
    click: id => el(id).listeners.click?.()};
}

test('explicit selection scopes the rendered metadata, takeover, human input and AI lease', async () => {
  const b = await bench();
  assert.equal(b.el('target').value, '');
  assert.equal(b.el('executedCalls').textContent, '—');
  await b.click('humanTap');
  assert.equal(b.writes.length, 0);
  await b.select('A');
  assert.equal(b.el('executedCalls').textContent, '10');
  // The old human routes have no listeners and must not write.
  await b.click('takeover');
  await b.click('humanTap');
  assert.equal(b.writes.length, 0);
  await b.select('B');
  assert.equal(b.el('executedCalls').textContent, '11');
  assert.equal(b.el('session').textContent, String(SESSION + 1n));
  await b.click('acquire'); await b.click('aiTap');
  assert.deepEqual(b.writes.map(({req}) => [req.op,req.device_id]), [
    ['acquire_lease','B'], ['execute','B']
  ]);
  assert.match(b.writes.at(-1).body, /"session_id":1800000000000000001[,}]/);
  b.statuses.get('B').lease.actor_id = 'another-client';
  await b.click('aiTap');
  assert.equal(b.writes.length, 2);
});

function frame(device, session, sequence, generation = 1, rotation = 'degrees_0', credit = 1, shape = {}) {
  const {deviceWidth = 100, deviceHeight = 200, viewportWidth = 120, viewportHeight = 240, offsetX = 10, offsetY = 20} = shape;
  return {
    key: {device_id: device, session_id: session, stream_id: 'stream-1', subscription_id: 'sub-1'},
    token: {sequence, credit_generation: credit},
    metadata: {display_transform: {
      generation, rotation, device_width: deviceWidth, device_height: deviceHeight,
      viewport_width: viewportWidth, viewport_height: viewportHeight, offset_x: offsetX, offset_y: offsetY
    }}
  };
}
const bitmap = {width: 120, height: 240};
// A 90°-rotated 100×200 surface is 200×100, so its viewport must be wider
// than it is tall. This fixture is the rotated viewport.
const rotatedBitmap = {width: 240, height: 140};
const rotatedShape = {deviceWidth: 100, deviceHeight: 200, viewportWidth: 240, viewportHeight: 140, offsetX: 20, offsetY: 20};

test('frame consumer replaces visible frames and rejects old stream/session generations', async () => {
  const b = await bench();
  await b.select('A');
  const accepted = [];
  b.window.mgoConsole.setInputSink(request => { accepted.push(request); });
  const session = String(SESSION);
  assert.equal(b.window.mgoConsole.offerFrame(frame('A', session, 1), bitmap).ok, true);
  assert.equal(b.el('frameCount').textContent, '1');
  assert.equal(b.window.mgoConsole.offerFrame(frame('A', session, 1), bitmap).ok, false);
  assert.equal(b.window.mgoConsole.offerFrame(frame('A', session, 0), bitmap).ok, false);
  assert.equal(b.window.mgoConsole.offerFrame(frame('A', session, 2, 0), bitmap).ok, false);
  assert.equal(b.window.mgoConsole.offerFrame(frame('B', session, 3), bitmap).ok, false);
  assert.equal(b.window.mgoConsole.offerFrame(frame('A', String(SESSION + 1n), 3), bitmap).ok, false);
  assert.equal(b.window.mgoConsole.offerFrame(frame('A', session, 2, 2), bitmap).ok, true);
  assert.equal(b.el('frameCount').textContent, '2');
  await b.select('B');
  assert.equal(b.el('frameCanvas').hidden, true);
  assert.equal(b.window.mgoConsole.offerFrame(frame('A', session, 4), bitmap).ok, false);
  assert.equal(accepted.length, 0);
});

test('frame input maps scale, black bars and rotation and stays frame-bound', async () => {
  const b = await bench();
  await b.select('A');
  const requests = [];
  b.window.mgoConsole.setInputSink(request => { requests.push(request); });
  const session = String(SESSION);
  // Canvas box is 200×400 and image is 120×240, so scale is 1.666… .
  // Viewport (120×240) has a device surface at offset (10,20), size 100×200.
  await b.poll();
  assert.equal(b.window.mgoConsole.offerFrame(frame('A', session, 9), bitmap).ok, true);
  await settle();
  await b.click('frameTap');
  await settle();
  assert.equal(requests.length, 1);
  assert.equal(requests[0].action.params.x, 50);
  assert.equal(requests[0].action.params.y, 100);
  assert.equal(requests[0].frame_sequence, 9);
  assert.equal(requests[0].transform_generation, 1);
  assert.equal(requests[0].device_id, 'A');
  assert.equal(requests[0].session_id, session);
  // A click in the browser letterbox is rejected before the sink.
  b.el('frameCanvas').dispatchEvent({type: 'click', clientX: 0, clientY: 0});
  await settle();
  assert.equal(requests.length, 1);
  // Rotation 90 maps the centre of the presented device to the centre again.
  assert.equal(b.window.mgoConsole.offerFrame(frame('A', session, 10, 2, 'degrees_90', 1, rotatedShape), rotatedBitmap).ok, true);
  const centre = b.el('frameCanvas').getBoundingClientRect();
  b.el('frameCanvas').dispatchEvent({type: 'click', clientX: centre.left + centre.width / 2, clientY: centre.top + centre.height / 2});
  await settle();
  assert.equal(requests.length, 2);
  assert.equal(requests[1].action.params.x, 50);
  assert.equal(requests[1].action.params.y, 100);
});

test('without a server-installed sink a frame tap writes nothing', async () => {
  const b = await bench();
  await b.select('A');
  const session = String(SESSION);
  assert.equal(b.window.mgoConsole.offerFrame(frame('A', session, 1), bitmap).ok, true);
  await settle();
  assert.equal(b.el('frameTap').disabled, true);
  b.el('frameCanvas').dispatchEvent({type: 'click', clientX: 110, clientY: 220});
  await settle();
  assert.deepEqual(b.writes, []);
  assert.equal(b.el('frameCanvas').hidden, false);
  // Losing the sink (a session change) disables the control and empties the surface.
  await b.select('B');
  assert.equal(b.el('frameCanvas').hidden, true);
  assert.equal(b.el('frameTap').disabled, true);
});

test('late status for A cannot overwrite B; a pending action cannot follow selection', async () => {
  const b = await bench();
  await b.select('A');
  let release;
  b.intercept(req => {
    if (req.op === 'get_status' && req.device_id === 'A') return new Promise(resolve => { release = resolve; });
  });
  const action = b.poll();
  await tick();
  await b.select('B');
  release(); await action;
  assert.equal(b.el('targetLabel').textContent, 'B');
  assert.equal(b.el('executedCalls').textContent, '11');
  assert.deepEqual(b.writes, []);
});

for (const reason of ['new session', 'removed', 'offline', 'status unavailable', 'backend replaced']) {
  test(`stop and require reselection: ${reason}`, async () => {
    const b = await bench();
    await b.select('A');
    b.el('humanText').value = 'synthetic';
    const s = b.statuses.get('A');
    if (reason === 'new session') s.session_id = JSON.rawJSON(String(SESSION + 1n)); // same rounded Number
    if (reason === 'removed') b.statuses.delete('A');
    if (reason === 'offline') s.online = false;
    if (reason === 'backend replaced') s.backend.mock = false;
    if (reason === 'status unavailable') b.intercept(req => { if (req.op === 'get_status') throw Error(); });
    await b.poll(); // the selected session is revalidated before any frame or input can be used
    await b.click('humanTextSend'); // legacy route is intentionally inert
    assert.equal(b.el('session').textContent, '—');
    assert.equal(b.el('executedCalls').textContent, '—');
    assert.equal(b.el('target').value, '');
    assert.equal(b.el('humanText').value, '');
    assert.equal(b.el('takeover').disabled, true);
    await b.poll(); await b.click('takeover');
    assert.deepEqual(b.writes, []);
  });
}

test('non-mock with advertised capture and input is read-only: no fallback, image, or mutation', async () => {
  const b = await bench();
  const s = b.statuses.get('B');
  Object.assign(s.backend, {mock: false, real_device: true, name: 'android-adb', transport: 'adb'});
  s.capabilities.push('screen_stream');
  await b.poll(); await b.select('B');
  assert.match(b.el('modeStamp').textContent, /Observation only/);
  assert.equal(b.el('targetLabel').textContent, 'B');
  assert.match(html, /No frame\./);
  assert.match(html, /<canvas id="frameCanvas"/i);
  assert.doesNotMatch(html, /<img\b|<video\b|<iframe\b/i);
  for (const [,id] of html.matchAll(/<button\b[^>]*\bid="(\w+)"/g)) {
    assert.equal(b.el(id).disabled, true);
    await b.click(id);
  }
  assert.deepEqual(b.writes, []);
});
