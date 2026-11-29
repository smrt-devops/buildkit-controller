'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const http = require('node:http');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const L = require('../dist/lib');

test('resolveCa: input, then NODE_EXTRA_CA_CERTS, then SSL_CERT_FILE, then none', (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'bk-ca-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const node = path.join(dir, 'node.pem');
  const ssl = path.join(dir, 'ssl.pem');
  fs.writeFileSync(node, 'NODE PEM');
  fs.writeFileSync(ssl, 'SSL PEM');
  assert.equal(L.resolveCa('INPUT PEM', { NODE_EXTRA_CA_CERTS: node, SSL_CERT_FILE: ssl }), 'INPUT PEM');
  assert.equal(L.resolveCa('', { NODE_EXTRA_CA_CERTS: node, SSL_CERT_FILE: ssl }), '# with built-in roots\nNODE PEM');
  assert.equal(L.resolveCa('', { SSL_CERT_FILE: ssl }), 'SSL PEM');
  assert.equal(L.resolveCa('', { NODE_EXTRA_CA_CERTS: '', SSL_CERT_FILE: ssl }), 'SSL PEM');
  assert.equal(L.resolveCa('', {}), undefined);
});

test('caOption: NODE_EXTRA_CA_CERTS text adds to the built-in roots, other text replaces them', () => {
  const tls = require('node:tls');
  assert.equal(L.caOption('INPUT PEM'), 'INPUT PEM');
  const withRoots = L.caOption(L.resolveCa('', { NODE_EXTRA_CA_CERTS: __filename }));
  assert.ok(Array.isArray(withRoots));
  assert.equal(withRoots.length, tls.rootCertificates.length + 1);
  assert.deepEqual(withRoots.slice(0, -1), tls.rootCertificates, 'public roots stay trusted, so a publicly trusted server still verifies');
});

test('resolveCa: a named file that is missing is an error naming the variable', () => {
  assert.throws(() => L.resolveCa('', { NODE_EXTRA_CA_CERTS: '/nonexistent/ca.pem' }), /NODE_EXTRA_CA_CERTS names \/nonexistent\/ca\.pem/);
  assert.throws(() => L.resolveCa('', { SSL_CERT_FILE: '/nonexistent/ca.pem' }), /SSL_CERT_FILE/);
  // The first variable that is set decides; a good second one does not paper over a bad first.
  assert.throws(() => L.resolveCa('', { NODE_EXTRA_CA_CERTS: '/nonexistent/ca.pem', SSL_CERT_FILE: __filename }), /NODE_EXTRA_CA_CERTS/);
});

test('writeCaFile writes the CA text to a new 0600 file; readCaFile reads it back', (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'bk-ca-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const big = `# with built-in roots\n${'x'.repeat(300 * 1024)}`;
  const a = L.writeCaFile(dir, big);
  const b = L.writeCaFile(dir, 'PEM');
  assert.notEqual(a, b, 'each call gets its own file');
  assert.equal(path.dirname(a), dir);
  assert.equal(fs.statSync(a).mode & 0o777, 0o600);
  assert.equal(L.readCaFile(a), big);
  assert.equal(L.readCaFile(b), 'PEM');
  assert.equal(L.writeCaFile(dir, undefined), undefined, 'no CA text, no file');
  assert.equal(L.readCaFile(''), undefined);
  assert.throws(() => L.readCaFile(path.join(dir, 'missing.pem')), /ENOENT/);
});

test('parseList splits commas and newlines', () => {
  assert.deepEqual(L.parseList('ci/a, ci/b\n\n ci/c\n'), ['ci/a', 'ci/b', 'ci/c']);
  assert.deepEqual(L.parseList(''), []);
});

test('parsePool', () => {
  assert.deepEqual(L.parsePool('ci/amd64'), { namespace: 'ci', pool: 'amd64' });
  for (const bad of ['amd64', 'a/b/c', 'Ci/x', '/x', 'x/']) assert.throws(() => L.parsePool(bad));
});

test('parseDuration', () => {
  assert.equal(L.parseDuration('3600'), 3600);
  assert.equal(L.parseDuration('90s'), 90);
  assert.equal(L.parseDuration('5m'), 300);
  assert.equal(L.parseDuration('1h'), 3600);
  assert.equal(L.parseDuration(''), undefined);
  assert.throws(() => L.parseDuration('1d'));
});

test('generateKey makes a P-256 pair', () => {
  const k = L.generateKey();
  assert.match(k.privateKey, /BEGIN PRIVATE KEY/);
  assert.match(k.publicKey, /BEGIN PUBLIC KEY/);
  const pub = crypto.createPublicKey(k.publicKey);
  assert.equal(pub.asymmetricKeyDetails.namedCurve, 'prime256v1');
});

test('allocationBody omits unset fields', () => {
  assert.deepEqual(L.allocationBody({ namespace: 'ci', pool: 'a' }, 'PK'), { namespace: 'ci', pool: 'a', publicKey: 'PK' });
  assert.deepEqual(L.allocationBody({ namespace: 'ci', pool: 'a' }, 'PK', 60, 0),
    { namespace: 'ci', pool: 'a', publicKey: 'PK', ttlSeconds: 60, queueTimeoutSeconds: 0 });
});

const pool = (name, platforms, ready = true) => ({ namespace: 'ci', name, ready, platforms });

test('validatePools: single pool needs no platforms', () => {
  const r = L.validatePools({ perAllocationEndpoints: false, pools: [pool('a', [])] }, [{ namespace: 'ci', pool: 'a' }]);
  assert.equal(r.length, 1);
});

test('validatePools rejects missing, unready, multi without per-allocation endpoints, empty or overlapping platforms', () => {
  const w = [{ namespace: 'ci', pool: 'a' }, { namespace: 'ci', pool: 'b' }];
  assert.throws(() => L.validatePools({ pools: [pool('a', ['linux/amd64'])] }, w), /not found/);
  assert.throws(() => L.validatePools({ pools: [pool('a', [], false)] }, [w[0]]), /not ready/);
  assert.throws(() => L.validatePools({ perAllocationEndpoints: false, pools: [pool('a', ['x']), pool('b', ['y'])] }, w), /allocationDomain/);
  assert.throws(() => L.validatePools({ perAllocationEndpoints: true, pools: [pool('a', ['x']), pool('b', [])] }, w), /no platforms/);
  assert.throws(() => L.validatePools({ perAllocationEndpoints: true, pools: [pool('a', ['x']), pool('b', ['x'])] }, w), /both/);
  assert.equal(L.validatePools({ perAllocationEndpoints: true, pools: [pool('a', ['x']), pool('b', ['y'])] }, w).length, 2);
});

test('buildxCommands: create, append per extra pool, use', () => {
  const n = (i, plat, ca) => ({ endpoint: `tcp://id${i}.alloc.bk:8444`, serverName: 'bk', certPath: `/d${i}/cert.pem`, keyPath: `/d${i}/key.pem`, caPath: ca, platforms: plat });
  const c = L.buildxCommands('bk-id0', [n(0, ['linux/amd64'], '/d0/ca.pem'), n(1, ['linux/arm64'])]);
  assert.deepEqual(c[0], ['buildx', 'create', '--name', 'bk-id0', '--node', 'n0', '--driver', 'remote', '--platform', 'linux/amd64',
    '--driver-opt', 'cacert=/d0/ca.pem,cert=/d0/cert.pem,key=/d0/key.pem,servername=bk', 'tcp://id0.alloc.bk:8444']);
  assert.deepEqual(c[1].slice(0, 6), ['buildx', 'create', '--name', 'bk-id0', '--append', '--node']);
  assert.ok(c[1].includes('n1') && c[1].includes('linux/arm64'));
  assert.ok(!c[1].join(' ').includes('cacert'));
  assert.deepEqual(c[2], ['buildx', 'use', 'bk-id0']);
  const single = L.buildxCommands('b', [n(0, [], undefined)]);
  assert.ok(!single[0].includes('--platform'));
});

test('writeMaterial writes 0600 files and omits ca when null', () => {
  const d = fs.mkdtempSync(path.join(os.tmpdir(), 'bk-test-'));
  try {
    const m = L.writeMaterial(path.join(d, 'x'), { caCert: null, clientCert: 'CERT' }, 'KEY');
    assert.equal(m.caPath, undefined);
    assert.equal(fs.readFileSync(m.certPath, 'utf8'), 'CERT');
    assert.equal(fs.statSync(m.keyPath).mode & 0o777, 0o600);
  } finally { fs.rmSync(d, { recursive: true, force: true }); }
});

test('apiError never echoes unknown bodies', () => {
  assert.equal(L.apiError('x', { status: 500, body: 'PRIVATE KEY' }).message, 'x failed: HTTP 500');
  assert.match(L.apiError('x', { status: 400, body: '{"error":{"code":"bad_request","message":"bad ttl"}}' }).message, /bad_request: bad ttl/);
});

test('request round-trips JSON', async () => {
  const srv = http.createServer((req, res) => {
    const c = [];
    req.on('data', (d) => c.push(d));
    req.on('end', () => { res.writeHead(201); res.end(Buffer.concat(c)); });
  });
  await new Promise((r) => srv.listen(0, '127.0.0.1', r));
  try {
    const r = await L.request(`http://127.0.0.1:${srv.address().port}/v1/allocations`, { method: 'POST', body: { a: 1 } });
    assert.equal(r.status, 201);
    assert.equal(r.body, '{"a":1}');
  } finally { srv.close(); }
});

test('a poll times out at 40 s, a POST gets the whole remaining budget', () => {
  assert.equal(L.REQUEST_TIMEOUT_MS, 40000);
  assert.equal(L.postTimeoutMs(L.retryBudgetMs(300)), 360000);
  assert.equal(L.postTimeoutMs(0), 1000);
});

test('checkAllocationId rejects path traversal and odd shapes', () => {
  assert.equal(L.checkAllocationId('abc123'), 'abc123');
  for (const bad of ['x/../../..', '..', '', 'A1', 'a b', 'a'.repeat(64), undefined, 7, null]) {
    assert.throws(() => L.checkAllocationId(bad), /invalid allocation id/);
  }
});

test('createBuilder records the builder only after the first create succeeds', () => {
  const node = { certPath: 'c', keyPath: 'k', serverName: 's', endpoint: 'tcp://e:1' };
  const events = [];
  L.createBuilder('b', [node, node], (args) => events.push(args[1]), () => events.push('saved'));
  assert.deepEqual(events, ['create', 'saved', 'create', 'use']);

  const failed = [];
  assert.throws(() => L.createBuilder('b', [node], () => { throw new Error('exists'); }, () => failed.push('saved')));
  assert.deepEqual(failed, []);
});

test('parseCacheInputs: defaults, validation, one cache-from per line', () => {
  assert.deepEqual(L.parseCacheInputs({}), { cache: 'auto', cacheKey: undefined, mode: undefined, from: [] });
  assert.deepEqual(L.parseCacheInputs({ cache: 'none', cacheKey: 'app-main', cacheMode: 'min', cacheFrom: 'type=registry,ref=r/x:a\n\n type=gha \n' }),
    { cache: 'none', cacheKey: 'app-main', mode: 'min', from: ['type=registry,ref=r/x:a', 'type=gha'] });
  assert.throws(() => L.parseCacheInputs({ cache: 'all' }), /invalid cache/);
  for (const bad of ['-a', 'a/b', 'a-', 'x'.repeat(64)]) assert.throws(() => L.parseCacheInputs({ cacheKey: bad }), /invalid cache-key/);
  assert.equal(L.parseCacheInputs({ cacheKey: 'x'.repeat(63) }).cacheKey.length, 63);
  assert.throws(() => L.parseCacheInputs({ cacheMode: 'all' }), /invalid cache-mode/);
});

test('allocationBody sends cache and cacheKey, leaving out the auto default', () => {
  const p = { namespace: 'ci', pool: 'a' };
  assert.deepEqual(L.allocationBody(p, 'PK', undefined, undefined, L.parseCacheInputs({})), { namespace: 'ci', pool: 'a', publicKey: 'PK' });
  assert.deepEqual(L.allocationBody(p, 'PK', undefined, undefined, L.parseCacheInputs({ cache: 'none', cacheKey: 'k1' })),
    { namespace: 'ci', pool: 'a', publicKey: 'PK', cache: 'none', cacheKey: 'k1' });
  assert.deepEqual(L.allocationBody(p, 'PK', undefined, undefined, L.parseCacheInputs({ cacheKey: 'k1' })),
    { namespace: 'ci', pool: 'a', publicKey: 'PK', cacheKey: 'k1' });
});

test('cacheFlags: registry flags from responses, mode override, extra refs, dedup', () => {
  const to = 'type=registry,ref=r/c:app,mode=max,image-manifest=true,oci-mediatypes=true';
  const a = { cache: { key: 'app', registry: { to, from: ['type=registry,ref=r/c:app', 'type=registry,ref=r/c:trunk'] }} };
  const f = L.cacheFlags([a, a], { from: ['type=registry,ref=r/c:extra', 'type=registry,ref=r/c:app'] });
  assert.deepEqual(f.to, [to]);
  assert.deepEqual(f.from, ['type=registry,ref=r/c:app', 'type=registry,ref=r/c:trunk', 'type=registry,ref=r/c:extra']);
  assert.deepEqual(f.args, ['--cache-from=type=registry,ref=r/c:app', '--cache-from=type=registry,ref=r/c:trunk',
    '--cache-from=type=registry,ref=r/c:extra', `--cache-to=${to}`]);
  assert.deepEqual(L.cacheFlags([a], { mode: 'min' }).to, ['type=registry,ref=r/c:app,image-manifest=true,oci-mediatypes=true,mode=min']);
  // A read-only allocation gets --cache-from only; no cache object, no flags, but extra refs still apply.
  const ro = { cache: { key: 'app', registry: { from: ['type=registry,ref=r/c:app'] } } };
  assert.deepEqual(L.cacheFlags([ro], {}), { to: [], from: ['type=registry,ref=r/c:app'], args: ['--cache-from=type=registry,ref=r/c:app'] });
  assert.deepEqual(L.cacheFlags([{}], {}), { to: [], from: [], args: [] });
  assert.deepEqual(L.cacheFlags([{}], { from: ['type=gha'] }).args, ['--cache-from=type=gha']);
});

test('cacheFlags: to and every from entry pass through in order', () => {
  const br = 'type=registry,ref=h/ns/p/bbbb:app';
  const sh = 'type=registry,ref=h/ns/p/ssss:app';
  const to = 'type=registry,ref=h/ns/p/bbbb:app,mode=max,ignore-error=true,oci-mediatypes=true';
  const a = { cache: { key: 'app', registry: { to, from: [br, sh] } } };
  assert.deepEqual(L.cacheFlags([a], {}), { to: [to], from: [br, sh], args: [`--cache-from=${br}`, `--cache-from=${sh}`, `--cache-to=${to}`] });
});

test('cacheNote: a build that writes and a read-only build each say what they may do', () => {
  const sh = 'type=registry,ref=h/ns/p/ssss:app';
  const br = 'type=registry,ref=h/ns/p/bbbb:app';
  const alloc = (registry) => ({ namespace: 'ns', pool: 'p', cache: { key: 'app', registry } });
  const trusted = alloc({ to: `${sh},mode=max,ignore-error=true,oci-mediatypes=true`, from: [sh] });
  const branch = alloc({ to: `${br},mode=max,ignore-error=true,oci-mediatypes=true`, from: [br] });
  const ro = alloc({ from: [sh] });
  for (const a of [trusted, branch]) {
    assert.equal(L.cacheAccess(a), 'writes');
    assert.equal(L.cacheNote(a), "ns/p: cache key app, reads and writes the shared cache if the pool trusts this build, else this branch's own");
  }
  assert.equal(L.cacheAccess(ro), 'read-only');
  assert.equal(L.cacheAccess({}), null);
  assert.equal(L.cacheNote(ro), 'ns/p: cache key app, read only for this build');
  assert.equal(L.cacheNote({ namespace: 'ns', pool: 'p' }), null);
});

test('the current server gets a 40 s POST timeout, v0.1.0 keeps the whole budget', () => {
  const budget = L.retryBudgetMs(300);
  assert.equal(L.isCurrentServer({ queueTimeoutSeconds: 300 }), true);
  assert.equal(L.isCurrentServer({ queueTimeoutSeconds: 0 }), true);
  assert.equal(L.isCurrentServer({}), false);
  assert.equal(L.postTimeoutMs(budget, true), 40000);
  assert.equal(L.postTimeoutMs(5000, true), 5000);
  assert.equal(L.postTimeoutMs(budget, false), 360000);
});

const jwt = (exp) => `h.${Buffer.from(JSON.stringify({ exp })).toString('base64url')}.s`;

test('cachedToken reuses a token until 60 s before its exp', async () => {
  let t = 1000000;
  let n = 0;
  const get = L.cachedToken(async () => { n += 1; return jwt(Math.floor(t / 1000) + 300); }, { now: () => t });
  await get();
  t += 239000;
  await get();
  assert.equal(n, 1, 'reused');
  t += 2000;
  await get();
  assert.equal(n, 2, 'refetched inside the last 60 s');
});

test('cachedToken fetches every time when exp cannot be read', async () => {
  let n = 0;
  const get = L.cachedToken(async () => { n += 1; return 'opaque'; });
  await get();
  await get();
  assert.equal(n, 2);
});

test('parseCacheInputs: the v0.1.0 layers registry and local mean auto, with a warning', () => {
  for (const old of ['registry', 'local']) {
    const warned = [];
    assert.equal(L.parseCacheInputs({ cache: old }, (m) => warned.push(m)).cache, 'auto');
    assert.equal(warned.length, 1);
    assert.match(warned[0], new RegExp(`cache "${old}" is deprecated`));
  }
});
