'use strict';
// Pure helpers and a tiny HTTP client. Node built-ins only.
const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const http = require('node:http');
const https = require('node:https');
const tls = require('node:tls');
const { spawn, spawnSync } = require('node:child_process');

/** Split a comma/newline list, trim, drop empties. */
function parseList(s) {
  return String(s || '').split(/[\n,]/).map((x) => x.trim()).filter(Boolean);
}

const DNS_LABEL = /^[a-z0-9]([-a-z0-9]*[a-z0-9])?$/;

/** "ns/pool" -> {namespace, pool}; throws on anything else. */
function parsePool(s) {
  const parts = s.split('/');
  if (parts.length !== 2 || !DNS_LABEL.test(parts[0]) || !DNS_LABEL.test(parts[1])) {
    throw new Error(`invalid pool "${s}": expected <namespace>/<pool>`);
  }
  return { namespace: parts[0], pool: parts[1] };
}

/** "3600", "90s", "5m", "1h" -> seconds; empty -> undefined. */
function parseDuration(s) {
  const v = String(s || '').trim();
  if (!v) return undefined;
  const m = /^(\d+)([smh]?)$/.exec(v);
  if (!m) throw new Error(`invalid duration "${v}": use seconds or a number with s, m or h`);
  return Number(m[1]) * { '': 1, s: 1, m: 60, h: 3600 }[m[2]];
}

/**
 * Socket timeout for each long poll. The server caps a poll's `wait` at 25 s; 40 s leaves room for the
 * network. A POST gets the whole remaining budget instead (see `postTimeoutMs`).
 */
const REQUEST_TIMEOUT_MS = 40000;
const POLL_WAIT = '25s';

/** Fresh ECDSA P-256 key as PEM strings (PKCS#8 private, SPKI public). */
function generateKey() {
  const { privateKey, publicKey } = crypto.generateKeyPairSync('ec', { namedCurve: 'prime256v1' });
  return {
    privateKey: privateKey.export({ type: 'pkcs8', format: 'pem' }),
    publicKey: publicKey.export({ type: 'spki', format: 'pem' }),
  };
}

/**
 * Request body for POST /v1/allocations. `cache` is the parseCacheInputs result, if any.
 * `auto` is the server default and is left out, so a request without cache inputs
 * stays valid for a controller that predates the cache fields.
 */
function allocationBody({ namespace, pool }, publicKey, ttl, queueTimeout, cache) {
  const b = { namespace, pool, publicKey };
  if (ttl !== undefined) b.ttlSeconds = ttl;
  if (queueTimeout !== undefined) b.queueTimeoutSeconds = queueTimeout;
  if (cache) {
    if (cache.cache !== 'auto') b.cache = cache.cache;
    if (cache.cacheKey) b.cacheKey = cache.cacheKey;
  }
  return b;
}

const CACHE_CHOICES = ['auto', 'none'];
// v0.1.0 upgrade shim: remove in the release after 0.2.0. Workflows pinned to @v0 that
// still pass a v0.1.0 cache layer get the built-in cache instead of a failed job.
const OLD_CACHE_CHOICES = ['registry', 'local'];
const CACHE_KEY = /^[A-Za-z0-9]([A-Za-z0-9._-]*[A-Za-z0-9])?$/;

/**
 * Cache inputs (cache.md §5) -> {cache, cacheKey, mode, from}. Empty inputs take
 * the defaults: `auto`, no key (the pool's defaultKey), the pool's mode, no extra refs.
 */
function parseCacheInputs({ cache, cacheKey, cacheMode, cacheFrom }, warn = () => {}) {
  let c = String(cache || '').trim() || 'auto';
  if (OLD_CACHE_CHOICES.includes(c)) {
    warn(`cache "${c}" is deprecated and now means auto; set cache: auto or none`);
    c = 'auto';
  }
  if (!CACHE_CHOICES.includes(c)) throw new Error(`invalid cache "${c}": use auto or none`);
  const k = String(cacheKey || '').trim();
  if (k && (k.length > 63 || !CACHE_KEY.test(k))) {
    throw new Error(`invalid cache-key "${k}": 1 to 63 of [A-Za-z0-9._-], starting and ending alphanumeric`);
  }
  const m = String(cacheMode || '').trim();
  if (m && m !== 'max' && m !== 'min') throw new Error(`invalid cache-mode "${m}": use max or min`);
  const from = String(cacheFrom || '').split('\n').map((x) => x.trim()).filter(Boolean);
  return { cache: c, cacheKey: k || undefined, mode: m || undefined, from };
}

/** Set `mode=<mode>` in a --cache-to value, replacing any mode the server chose. */
function withMode(to, mode) {
  if (!mode) return to;
  const parts = to.split(',').filter((p) => !p.startsWith('mode='));
  parts.push(`mode=${mode}`);
  return parts.join(',');
}

/**
 * buildx cache flags from the allocation responses and the cache inputs.
 * Returns {to: [...], from: [...], args: [...]}: `to` and `from` hold values for
 * --cache-to and --cache-from without duplicates, `args` the flags themselves.
 */
function cacheFlags(allocs, { mode, from: extra = [] } = {}) {
  const uniq = (xs) => [...new Set(xs)];
  const reg = allocs.map((a) => a && a.cache && a.cache.registry).filter(Boolean);
  const to = uniq(reg.filter((r) => r.to).map((r) => withMode(r.to, mode)));
  const from = uniq([...reg.flatMap((r) => r.from || []), ...extra]);
  const args = [...from.map((f) => `--cache-from=${f}`), ...to.map((t) => `--cache-to=${t}`)];
  return { to, from, args };
}

/**
 * What one allocation may do with the cache, for the log line: 'writes' reads and
 * writes one cache, which is the shared cache for a trusted build and the branch's
 * own for any other (the response looks the same for both; the registry reads the
 * shared cache for a branch that lacks a step), 'read-only' only reads. `null`
 * without registry flags.
 */
function cacheAccess(alloc) {
  const reg = alloc && alloc.cache && alloc.cache.registry;
  if (!reg) return null;
  return reg.to ? 'writes' : 'read-only';
}

const CACHE_NOTES = {
  writes: "reads and writes the shared cache if the pool trusts this build, else this branch's own",
  'read-only': 'read only for this build',
};

/** The log line for `alloc`'s cache, or `null` without registry flags. */
function cacheNote(alloc) {
  const access = cacheAccess(alloc);
  return access && `${alloc.namespace}/${alloc.pool}: cache key ${alloc.cache.key}, ${CACHE_NOTES[access]}`;
}


/**
 * Check the GET /v1/pools answer against the wanted pools (api.md, Clients).
 * Returns the matching pool objects in request order; throws before any allocation.
 */
function validatePools(resp, wanted) {
  const listed = (resp && resp.pools) || [];
  const found = wanted.map((w) => {
    const p = listed.find((x) => x.namespace === w.namespace && x.name === w.pool);
    if (!p) throw new Error(`pool ${w.namespace}/${w.pool} not found or not accessible`);
    if (!p.ready) throw new Error(`pool ${w.namespace}/${w.pool} is not ready`);
    return p;
  });
  if (found.length > 1) {
    if (!resp.perAllocationEndpoints) {
      throw new Error('multiple pools need per-allocation endpoints: an empty edge.endpoint (tunnel) or edge.allocationDomain (perAllocationEndpoints is false)');
    }
    const seen = new Map();
    for (const p of found) {
      if (!p.platforms || p.platforms.length === 0) {
        throw new Error(`pool ${p.namespace}/${p.name} reports no platforms; required with multiple pools`);
      }
      for (const pl of p.platforms) {
        if (seen.has(pl)) {
          throw new Error(`platform ${pl} is reported by both ${seen.get(pl)} and ${p.namespace}/${p.name}`);
        }
        seen.set(pl, `${p.namespace}/${p.name}`);
      }
    }
  }
  return found;
}

/** Argument vectors for `docker buildx create` per node, plus `use`. */
function buildxCommands(builder, nodes) {
  const cmds = nodes.map((n, i) => {
    const args = ['buildx', 'create', '--name', builder];
    if (i > 0) args.push('--append');
    args.push('--node', `n${i}`, '--driver', 'remote');
    if (n.platforms && n.platforms.length) args.push('--platform', n.platforms.join(','));
    const opts = [`cert=${n.certPath}`, `key=${n.keyPath}`, `servername=${n.serverName}`];
    if (n.caPath) opts.unshift(`cacert=${n.caPath}`);
    args.push('--driver-opt', opts.join(','), n.endpoint);
    return args;
  });
  cmds.push(['buildx', 'use', builder]);
  return cmds;
}

/** Allocation ids become path segments and URL parts, so accept only what the server mints. */
function checkAllocationId(id) {
  if (typeof id !== "string" || !/^[a-z0-9]{1,63}$/.test(id)) throw new Error("controller returned an invalid allocation id");
  return id;
}

/**
 * Run the buildx commands. `onCreated` fires once the first `buildx create` succeeds, so the
 * post step never removes a builder this run did not create.
 */
function createBuilder(builder, nodes, run, onCreated) {
  buildxCommands(builder, nodes).forEach((args, i) => {
    run(args);
    if (i === 0) onCreated();
  });
}

/** Write ca/cert/key (0600) for one allocation; returns the paths. */
function writeMaterial(dir, alloc, privateKey) {
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  const w = (name, data) => {
    const p = path.join(dir, name);
    fs.writeFileSync(p, data, { mode: 0o600 });
    return p;
  };
  return {
    caPath: alloc.caCert ? w('ca.pem', alloc.caCert) : undefined,
    certPath: w('cert.pem', alloc.clientCert),
    keyPath: w('key.pem', privateKey),
  };
}

/** Minimal HTTP(S) client with an optional pinned CA. Resolves {status, headers, body}. */
function request(url, { method = 'GET', headers = {}, body, ca, timeoutMs = 900000 } = {}) {
  return new Promise((resolve, reject) => {
    const u = new URL(url);
    const lib = u.protocol === 'http:' ? http : https;
    const data = body === undefined ? undefined : Buffer.from(typeof body === 'string' ? body : JSON.stringify(body));
    const opts = { method, headers: { ...headers }, timeout: timeoutMs };
    if (ca) opts.ca = caOption(ca);
    if (data) opts.headers['Content-Length'] = data.length;
    const req = lib.request(u, opts, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks).toString('utf8') }));
    });
    req.on('timeout', () => req.destroy(new Error(`request to ${u.origin}${u.pathname} timed out`)));
    req.on('error', reject);
    if (data) req.write(data);
    req.end();
  });
}

/** Never put a response body with key material into an error: status and message only. */
function apiError(what, res) {
  let msg = '';
  try {
    const j = JSON.parse(res.body);
    const e = j && j.error;
    msg = e ? [e.code, e.message].filter(Boolean).join(': ') : '';
  } catch { /* not JSON */ }
  return new Error(`${what} failed: HTTP ${res.status}${msg ? ` ${String(msg).slice(0, 200)}` : ''}`);
}

/**
 * The queue timeout a request to `pool` (a GET /v1/pools entry) runs under: the caller's value if
 * set, else the pool default the server reports. Undefined when neither is known (a server that
 * predates `queueTimeoutSeconds` in the pool list).
 */
function effectiveQueueTimeout(queueTimeoutSeconds, pool) {
  if (queueTimeoutSeconds !== undefined) return queueTimeoutSeconds;
  const d = pool && pool.queueTimeoutSeconds;
  return Number.isInteger(d) && d >= 0 ? d : undefined;
}

/** True when the pool entry comes from the current server, which reports `queueTimeoutSeconds`. */
function isCurrentServer(pool) {
  return Number.isInteger(pool && pool.queueTimeoutSeconds);
}

/**
 * Socket timeout of a POST. The current server (`current`: its pool entry carries
 * `queueTimeoutSeconds`) answers within about 20 s, so a POST gets 40 s like a poll: a black-holed
 * response is retried with the same key long before the claim looks abandoned. A v0.1.0 controller
 * holds the POST open through the queue wait and the pod start, so it gets the whole budget left; a
 * short timeout would fail an allocation whose id the client never saw. v0.1.0 upgrade shim: drop the
 * long branch in the release after 0.2.0.
 */
function postTimeoutMs(remainingMs, current = false) {
  const t = Math.max(1000, remainingMs);
  return current ? Math.min(REQUEST_TIMEOUT_MS, t) : t;
}

/** Bound on the whole retry loop: the request's queue timeout (1 h, the largest allowed, if unknown) + 60 s. It covers the POST, every poll and any fresh POST after a queue timeout. */
function retryBudgetMs(queueTimeoutSeconds) {
  const q = queueTimeoutSeconds === undefined ? 3600 : queueTimeoutSeconds;
  return (q + 60) * 1000;
}

/**
 * Queue timeout for an attempt that starts with `remainingMs` of the retry budget left: the requested
 * value, cut so that a full queue wait still ends inside the budget (budget minus 60 s of slack).
 * Undefined stays undefined: the pool default is unknown, so it is not overridden. Pass the
 * `effectiveQueueTimeout` result so that an unset input still gets a bound from the pool default.
 */
function queueTimeoutFor(queueTimeoutSeconds, remainingMs) {
  if (queueTimeoutSeconds === undefined) return undefined;
  return Math.max(0, Math.min(queueTimeoutSeconds, Math.floor((remainingMs - 60000) / 1000)));
}

/** Total retry budget of a release or a pool listing: neither queues, so neither follows the queue timeout. */
const SHORT_BUDGET_MS = 60000;

// Error codes that end a queued allocation's id for good: GET /v1/allocations/{id} will not change its answer.
const TERMINAL_POLL_CODES = new Set(['pool_exhausted', 'pod_lost', 'not_found', 'forbidden']);
// 503 codes that end the allocation a key names: a POST repeated with that key gets the same answer, so
// the next attempt needs a new key. pool_exhausted is the queue timeout running out, pod_lost a worker gone.
const ENDED_CODES = new Set(['pool_exhausted', 'pod_lost']);

// A 202 poll that came back faster than this was not held for `wait`; pause before asking again.
const FAST_POLL_MS = 1000;
const MIN_WAIT_MS = 1000;
const MAX_WAIT_MS = 30000;

/** Retry-After header (delta-seconds or HTTP date) -> ms clamped to [1 s, 30 s]; undefined if absent or unusable. */
function retryAfterMs(headers, now = Date.now()) {
  const v = headers && headers['retry-after'];
  if (typeof v !== 'string' || !v.trim()) return undefined;
  let ms;
  if (/^\d+$/.test(v.trim())) ms = Number(v.trim()) * 1000;
  else {
    const t = Date.parse(v);
    if (Number.isNaN(t)) return undefined;
    ms = t - now;
  }
  return Math.min(MAX_WAIT_MS, Math.max(MIN_WAIT_MS, ms));
}

/** Node TLS error codes that retrying cannot fix: the certificate or its name will not change between attempts. */
const CERT_ERROR_CODES = new Set([
  'UNABLE_TO_GET_ISSUER_CERT', 'UNABLE_TO_GET_ISSUER_CERT_LOCALLY', 'UNABLE_TO_VERIFY_LEAF_SIGNATURE',
  'SELF_SIGNED_CERT_IN_CHAIN', 'DEPTH_ZERO_SELF_SIGNED_CERT', 'CERT_HAS_EXPIRED', 'CERT_NOT_YET_VALID',
  'CERT_REVOKED', 'CERT_UNTRUSTED', 'CERT_REJECTED', 'CERT_CHAIN_TOO_LONG', 'CERT_SIGNATURE_FAILURE',
  'INVALID_CA', 'INVALID_PURPOSE', 'PATH_LENGTH_EXCEEDED', 'HOSTNAME_MISMATCH',
  'ERR_TLS_CERT_ALTNAME_INVALID',
]);

/** The error to throw for a permanent certificate verification failure `e`, or undefined for any other error. */
function certError(e) {
  if (!e || !CERT_ERROR_CODES.has(e.code)) return undefined;
  const err = new Error(`TLS certificate verification failed (${e.code}): ${e.message}. Set the \`ca-cert\` input to the CA that signed the API certificate, or point NODE_EXTRA_CA_CERTS at it.`);
  err.code = e.code;
  return err;
}

/**
 * `request` with retries. Every request the clients make is safe to repeat: GET and DELETE are
 * idempotent, and a POST /v1/allocations repeated with the same publicKey finds the allocation the
 * first one made instead of making another. So any transport failure (refused, reset, timeout) and any
 * 5xx is retried, after Retry-After when the answer has one, else after 1, 2, 4 ... 30 s. A 5xx for
 * which `final(res)` is true returns at once. `getToken` runs for every attempt (OIDC tokens are
 * short-lived). Stops retrying when the next wait would pass `budgetMs` from the first attempt,
 * returning the last 5xx or throwing the last error. `opts` may be a function of `{remainingMs}`
 * (budget left at the start of the attempt) so a retry can shrink its queue timeout and socket
 * timeout; a retry must not queue for a full timeout again. `what` labels the log line; `log`, `sleep`
 * and `now` are injectable for tests.
 */
async function requestWithRetry(url, opts, { what, getToken, budgetMs, final = () => false, log = () => {}, sleep = (ms) => new Promise((r) => setTimeout(r, ms)), now = Date.now } = {}) {
  const start = now();
  let backoff = MIN_WAIT_MS;
  const next = () => {
    const w = backoff;
    backoff = Math.min(MAX_WAIT_MS, backoff * 2);
    return w;
  };
  for (let attempt = 1; ; attempt++) {
    let wait;
    let why;
    try {
      const headers = {};
      if (getToken) headers.Authorization = `Bearer ${await getToken()}`;
      const o = typeof opts === 'function' ? opts({ remainingMs: budgetMs - (now() - start) }) : opts;
      const res = await request(url, { ...o, headers: { ...(o.headers || {}), ...headers } });
      if (res.status < 500 || final(res)) return res;
      wait = retryAfterMs(res.headers, now()) ?? next();
      why = `HTTP ${res.status}`;
      if (now() - start + wait > budgetMs) return res;
    } catch (e) {
      const ce = certError(e);
      if (ce) throw ce;
      wait = next();
      why = e.code || e.message;
      if (now() - start + wait > budgetMs) throw e;
    }
    log(`${what || 'request'}: ${why}, retrying in ${Math.round(wait / 1000)}s (attempt ${attempt + 1})`);
    await sleep(wait);
  }
}

/** The `error.code` of a response body, or undefined. */
function errorCode(res) {
  try {
    const j = JSON.parse(res.body);
    return (j && j.error && j.error.code) || undefined;
  } catch { return undefined; }
}

/**
 * Long-poll GET /v1/allocations/{id} until the allocation is bound or fails for good. Resolves the
 * last response: 200 (bound) or a terminal answer (a 4xx, or a 503 pool_exhausted or pod_lost).
 * Everything else is transient and polls the same id again after Retry-After (else 2 s): 202, any
 * other 5xx, a 503 upstream_error, and transport failures. Throws once `budgetMs` (from the call)
 * is spent, so it never polls forever. `getToken` runs for every request.
 */
async function pollAllocation(api, id, { ca, getToken, budgetMs, log = () => {}, sleep = (ms) => new Promise((r) => setTimeout(r, ms)), now = Date.now } = {}) {
  const start = now();
  for (;;) {
    const left = budgetMs - (now() - start);
    if (left <= 0) throw new Error(`allocation ${id} was not bound within the queue budget`);
    let wait = 0;
    const polled = now();
    try {
      const headers = getToken ? { Authorization: `Bearer ${await getToken()}` } : {};
      const res = await request(`${api}/v1/allocations/${id}?wait=${POLL_WAIT}`,
        { ca, headers, timeoutMs: Math.min(REQUEST_TIMEOUT_MS, left + 5000) });
      if (res.status === 200) return res;
      if (res.status === 202) {
        if (now() - polled >= FAST_POLL_MS) continue;
        wait = FAST_POLL_MS + Math.floor(Math.random() * FAST_POLL_MS);
        await sleep(wait);
        continue;
      }
      if (res.status < 500 || (res.status === 503 && TERMINAL_POLL_CODES.has(errorCode(res)))) return res;
      wait = retryAfterMs(res.headers, now()) ?? 2000;
      log(`poll ${id}: HTTP ${res.status}, polling again in ${Math.round(wait / 1000)}s`);
    } catch (e) {
      const ce = certError(e);
      if (ce) throw ce;
      wait = 2000;
      log(`poll ${id}: ${e.message}, polling again in 2s`);
    }
    await sleep(wait);
  }
}

/**
 * Allocate one worker. The publicKey names the allocation, so a POST that fails in transit or with a
 * 5xx is repeated with the same key and finds the allocation the first one made. POST answers 201
 * (bound) or 202 (queued, with an id); a 202 is polled until bound. The queue timeout can run out, on
 * a poll or on the POST itself (503 pool_exhausted): that ends the key's allocation, so a fresh POST
 * with a new key from `newKey()` follows while the overall budget (`budgetMs`, from the call) allows.
 * `attemptOpts({remainingMs, publicKey})` builds each POST's request options. `onId(id)` fires as
 * soon as an id is known and `onGone(id)` when that id ended for good, so the caller can release
 * exactly the ids that may still hold a worker. A fresh POST is not sent when its queue timeout would
 * be 0 (`queueSeconds`, the effective queue timeout, is above 0 but no time is left): the last
 * answer fails the call. Resolves the AllocationResponse.
 */
async function allocate(api, { what, ca, getToken, attemptOpts, budgetMs, queueSeconds, newKey = generateKey, onId = () => {}, onGone = () => {}, log = () => {}, sleep = (ms) => new Promise((r) => setTimeout(r, ms)), now = Date.now }) {
  const start = now();
  for (;;) {
    const { publicKey } = newKey();
    const opts = typeof attemptOpts === 'function' ? ({ remainingMs }) => attemptOpts({ remainingMs, publicKey }) : attemptOpts;
    let res = await requestWithRetry(`${api}/v1/allocations`, opts,
      { what, getToken, budgetMs: budgetMs - (now() - start), final: (r) => ENDED_CODES.has(errorCode(r)), log, sleep, now });
    if (res.status === 201) return JSON.parse(res.body);
    let id;
    if (res.status === 202) {
      try { id = checkAllocationId(JSON.parse(res.body).id); } catch { throw new Error(`${what} failed: controller returned an invalid allocation id`); }
      onId(id);
      log(`${what}: queued as ${id}`);
      res = await pollAllocation(api, id, { ca, getToken, budgetMs: budgetMs - (now() - start), log, sleep, now });
      if (res.status === 200) return JSON.parse(res.body);
      // A 401 may be the token, not the allocation, so the id stays for the release.
      if (res.status !== 401) onGone(id);
    }
    const wait = retryAfterMs(res.headers, now()) ?? 5000;
    if (errorCode(res) !== 'pool_exhausted' || now() - start + wait > budgetMs) throw apiError(what, res);
    if (queueSeconds > 0 && queueTimeoutFor(queueSeconds, budgetMs - (now() - start) - wait) === 0) throw apiError(what, res);
    log(`${what}: queue timeout ran out${id ? ` for ${id}` : ''}, allocating again with a new key in ${Math.round(wait / 1000)}s`);
    await sleep(wait);
  }
}

/** Marks a CA text that adds to Node's built-in roots instead of replacing them. */
const WITH_ROOTS = '# with built-in roots\n';

/** The `ca` option for https: a marked text is Node's built-in roots plus the text; any other text replaces the roots. */
function caOption(ca) {
  return ca.startsWith(WITH_ROOTS) ? [...tls.rootCertificates, ca] : ca;
}

/**
 * The CA text to trust for the API and the forwarder: the ca-cert input, else the file named by
 * NODE_EXTRA_CA_CERTS, else the one named by SSL_CERT_FILE, else undefined (system roots). The input
 * and SSL_CERT_FILE replace the roots; NODE_EXTRA_CA_CERTS adds to them, as it does for Node itself
 * (the text is marked, see `caOption`). A named file that cannot be read is an error naming its variable.
 */
function resolveCa(input, env = process.env) {
  if (input) return input;
  for (const name of ['NODE_EXTRA_CA_CERTS', 'SSL_CERT_FILE']) {
    const file = env[name];
    if (!file) continue;
    try {
      const pem = fs.readFileSync(file, 'utf8');
      return name === 'NODE_EXTRA_CA_CERTS' ? WITH_ROOTS + pem : pem;
    } catch (e) { throw new Error(`${name} names ${file}, which cannot be read (${e.code || e.message}); set ca-cert or fix ${name}`); }
  }
  return undefined;
}

/**
 * Write the CA text from `resolveCa` to a new file in `dir` (mode 0600) and return its path, or
 * undefined when there is no CA text. The post step and the forwarder get the path, not the text:
 * Linux refuses to start a process with an environment variable over 128 KiB, and a full CA
 * bundle is larger.
 */
function writeCaFile(dir, ca) {
  if (!ca) return undefined;
  const file = path.join(dir, `buildkit-ca-${crypto.randomBytes(8).toString('hex')}.pem`);
  fs.writeFileSync(file, ca, { mode: 0o600, flag: 'wx' });
  return file;
}

/** The CA text in `file`, or undefined when no file is named. */
function readCaFile(file) {
  return file ? fs.readFileSync(file, 'utf8') : undefined;
}

/** Release allocation `id`. 404 counts as released. Own short retry budget: a down API must not hold the job. */
async function releaseAllocation({ api, ca, getToken, id, log, ...inject }) {
  const res = await requestWithRetry(`${api}/v1/allocations/${id}`, { method: 'DELETE', ca, timeoutMs: 30000 },
    { what: `release ${id}`, getToken, budgetMs: SHORT_BUDGET_MS, log, ...inject });
  if (res.status !== 204 && res.status !== 404) throw apiError(`release ${id}`, res);
}

/** An allocation `endpoint` that starts with "/" is a path on the API base URL: the tunnel. */
function isTunnelEndpoint(endpoint) {
  return typeof endpoint === 'string' && endpoint.startsWith('/');
}

/** The tunnel URL for a tunnel `endpoint`: a path on the API base URL (no trailing slash), so never another host. */
function tunnelUrl(api, endpoint) {
  return new URL(api + endpoint).href;
}

/**
 * Start dist/tunnel.js detached (it outlives this step) with one listener per URL. The child gets
 * no token or key, only the paths of the CA bundle for the WebSocket and of its error log. Resolves {pid, id, ports} once it has printed
 * its ports; on any failure the child is killed. `id` is a random token on the child's command
 * line, which `stopForwarder` checks before it signals the pid.
 */
function startForwarder({ urls, caFile, logFile, timeoutMs = 10000, script = path.join(__dirname, 'tunnel.js') }) {
  return new Promise((resolve, reject) => {
    const id = crypto.randomBytes(16).toString('hex');
    const args = [script, '--id', id, ...urls.flatMap((u) => ['--url', u])];
    // The tracking id is not a secret; a self-hosted runner's orphan cleanup finds the process by it.
    const env = {};
    if (caFile) env.BUILDKIT_TUNNEL_CA_FILE = caFile;
    if (logFile) env.BUILDKIT_TUNNEL_LOG = logFile;
    if (process.env.RUNNER_TRACKING_ID) env.RUNNER_TRACKING_ID = process.env.RUNNER_TRACKING_ID;
    const child = spawn(process.execPath, args, { detached: true, stdio: ['ignore', 'pipe', 'pipe'], env });
    let out = '';
    let err = '';
    let settled = false;
    const settle = (fn, v) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      child.stdout.destroy();
      child.stderr.destroy();
      if (fn === reject) child.kill('SIGKILL'); else child.unref();
      fn(v);
    };
    const timer = setTimeout(() => settle(reject, new Error('tunnel forwarder did not start in time')), timeoutMs);
    child.on('error', (e) => settle(reject, new Error(`tunnel forwarder failed to start: ${e.message}`)));
    child.on('exit', (code) => settle(reject, new Error(`tunnel forwarder exited with ${code}: ${err.trim().slice(0, 300)}`)));
    child.stderr.on('data', (c) => { err += c; });
    child.stdout.on('data', (c) => {
      out += c;
      const nl = out.indexOf('\n');
      if (nl < 0) return;
      try {
        const { ports } = JSON.parse(out.slice(0, nl));
        if (!Array.isArray(ports) || ports.length !== urls.length || !ports.every((p) => Number.isInteger(p) && p > 0 && p < 65536)) throw new Error('bad ports');
        settle(resolve, { pid: child.pid, id, ports });
      } catch { settle(reject, new Error('tunnel forwarder printed an unreadable port line')); }
    });
  });
}

/**
 * The argv of process `pid`, from /proc on Linux, else from ps; [] when neither can read it
 * (the process is gone, or neither is available).
 */
function commandLine(pid) {
  try { return fs.readFileSync(`/proc/${pid}/cmdline`, 'utf8').split('\0'); } catch { /* not Linux, or gone */ }
  const r = spawnSync('ps', ['-ww', '-o', 'args=', '-p', String(pid)], { encoding: 'utf8' });
  return r.status === 0 ? r.stdout.trim().split(/\s+/) : [];
}

/**
 * SIGTERM the forwarder with this pid and id. Only a process whose command line carries `--id <id>`
 * is signalled: after a forwarder dies its pid can pass to another process, which is left alone.
 * A missing process is not an error; returns whether one was signalled.
 */
function stopForwarder(pid, id) {
  const n = Number(pid);
  if (!Number.isInteger(n) || n <= 1 || !id) return false;
  const args = commandLine(n);
  const at = args.indexOf('--id');
  if (at < 0 || args[at + 1] !== id) return false;
  try {
    process.kill(n, 'SIGTERM');
    return true;
  } catch (e) {
    if (e.code === 'ESRCH') return false;
    throw e;
  }
}

/**
 * Give every node whose endpoint is a tunnel path a local `tcp://127.0.0.1:<port>` endpoint from one
 * forwarder process, one listener per node. Nodes with a tcp:// endpoint are returned as they are
 * and no process starts when there is no tunnel node. `onStarted(pid, id)` fires as soon as the
 * forwarder is up, so the caller can record both for the post step.
 */
async function useTunnels(nodes, { api, caFile, logFile, start = startForwarder, onStarted = () => {} }) {
  const idx = nodes.flatMap((n, i) => (isTunnelEndpoint(n.endpoint) ? [i] : []));
  if (idx.length === 0) return nodes;
  const urls = idx.map((i) => tunnelUrl(api, nodes[i].endpoint));
  const { pid, id, ports } = await start({ urls, caFile, logFile });
  onStarted(pid, id);
  const out = nodes.slice();
  idx.forEach((i, k) => { out[i] = { ...nodes[i], endpoint: `tcp://127.0.0.1:${ports[k]}` }; });
  return out;
}

/** Payload `exp` of a JWT in ms since the epoch, or undefined when the token cannot be decoded. */
function jwtExpiryMs(token) {
  try {
    const exp = JSON.parse(Buffer.from(String(token).split('.')[1], 'base64url').toString('utf8')).exp;
    return Number.isFinite(exp) ? exp * 1000 : undefined;
  } catch { return undefined; }
}

/**
 * Wrap `fetchToken` so that a token is reused until `marginMs` before its `exp`. A token without a
 * readable `exp` is never reused: every call fetches.
 */
function cachedToken(fetchToken, { now = Date.now, marginMs = 60000 } = {}) {
  let cached;
  return async () => {
    if (cached && now() < cached.until) return cached.token;
    const token = await fetchToken();
    const exp = jwtExpiryMs(token);
    cached = exp === undefined ? undefined : { token, until: exp - marginMs };
    return token;
  };
}

/** GitHub OIDC token for `audience`. Masks the bearer and the token via `setSecret`. */
async function fetchOidcToken(audience, setSecret) {
  const base = process.env.ACTIONS_ID_TOKEN_REQUEST_URL;
  const bearer = process.env.ACTIONS_ID_TOKEN_REQUEST_TOKEN;
  if (!base || !bearer) throw new Error('OIDC unavailable: add `permissions: id-token: write` to the job');
  setSecret(bearer);
  const url = `${base}${base.includes('?') ? '&' : '?'}audience=${encodeURIComponent(audience)}`;
  const res = await request(url, { headers: { Authorization: `Bearer ${bearer}` }, timeoutMs: 30000 });
  if (res.status !== 200) throw apiError('OIDC token request', res);
  const token = JSON.parse(res.body).value;
  if (!token) throw new Error('OIDC token response had no value');
  setSecret(token);
  return token;
}

module.exports = {
  parseList, parsePool, REQUEST_TIMEOUT_MS, postTimeoutMs, isCurrentServer, cachedToken, jwtExpiryMs, FAST_POLL_MS, pollAllocation, allocate, errorCode, parseDuration, generateKey, allocationBody,
  validatePools, buildxCommands, parseCacheInputs, cacheFlags, cacheAccess, cacheNote, checkAllocationId, createBuilder, writeMaterial, request, apiError,
  resolveCa, caOption, writeCaFile, readCaFile, isTunnelEndpoint, tunnelUrl, startForwarder, stopForwarder, useTunnels,
  effectiveQueueTimeout, retryBudgetMs, SHORT_BUDGET_MS, releaseAllocation, queueTimeoutFor, retryAfterMs, requestWithRetry, certError, fetchOidcToken,
};
