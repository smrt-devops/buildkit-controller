'use strict';
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const gha = require('./gha');
const L = require('./lib');

function docker(args) {
  const r = spawnSync('docker', args, { encoding: 'utf8' });
  if (r.status !== 0) throw new Error(`docker ${args.slice(0, 2).join(' ')} failed: ${(r.stderr || r.error || '').toString().trim()}`);
}

async function run() {
  const api = gha.getInput('url').replace(/\/+$/, '');
  const pools = L.parseList(gha.getInput('pools')).map(L.parsePool);
  if (!/^https:\/\//.test(api)) throw new Error('url must be https:// (the OIDC token is sent to it)');
  if (!api || pools.length === 0) throw new Error('url and pools are required');
  const ttl = L.parseDuration(gha.getInput('ttl'));
  const qt = L.parseDuration(gha.getInput('queue-timeout'));
  const ca = L.resolveCa(gha.getInput('ca-cert'));
  const cache = L.parseCacheInputs({
    cache: gha.getInput('cache'), cacheKey: gha.getInput('cache-key'),
    cacheMode: gha.getInput('cache-mode'), cacheFrom: gha.getInput('cache-from'),
  }, gha.warning);
  const aud = gha.getInput('audience') || 'buildkit-controller';
  const getToken = L.cachedToken(() => L.fetchOidcToken(aud, gha.setSecret));

  const lr = await L.requestWithRetry(`${api}/v1/pools`, { ca, timeoutMs: 30000 },
    { what: 'list pools', getToken, budgetMs: L.SHORT_BUDGET_MS, log: gha.info });
  if (lr.status !== 200) throw L.apiError('list pools', lr);
  const found = L.validatePools(JSON.parse(lr.body), pools);

  // The key of each pool's current allocation; a new allocation after a queue timeout gets a new one.
  const keys = [];
  // Persist state before any POST so a cancel mid-way still releases what succeeded.
  gha.saveState('api', api);
  gha.saveState('audience', aud);
  const root = process.env.RUNNER_TEMP || require('node:os').tmpdir();
  // The post step and the forwarder read the CA from this file; post deletes it.
  const caFile = L.writeCaFile(root, ca);
  gha.saveState('ca-file', caFile || '');
  // Every id that may still hold a worker, bound or queued. State is rewritten on each change, so a
  // cancel while an allocation is still queued releases it in the post step.
  const live = new Set();
  const saveIds = () => {
    const ids = [...live];
    gha.saveState('ids', ids.join(','));
    gha.saveState('dirs', ids.map((id) => path.join(root, `buildkit-${id}`)).join(','));
  };
  const results = await Promise.allSettled(pools.map(async (p, i) => {
    // The key names the allocation, so a POST that fails in transit or with a 5xx is repeated with the
    // same key and finds the allocation the first one made. A 202 hands out the id, which is polled
    // until bound; a queue timeout that runs out starts a fresh POST with a new key. A retry queues
    // only for what is left of the budget, so the total stays near the queue timeout + 60 s. Without
    // queue-timeout, the pool default from GET /v1/pools sets the budget.
    const pqt = L.effectiveQueueTimeout(qt, found[i]);
    const newKey = () => {
      keys[i] = L.generateKey();
      gha.setSecret(keys[i].privateKey);
      return keys[i];
    };
    const attemptOpts = ({ remainingMs, publicKey }) => {
      const q = L.queueTimeoutFor(pqt, remainingMs);
      return {
        method: 'POST', ca, timeoutMs: L.postTimeoutMs(remainingMs, L.isCurrentServer(found[i])), headers: { 'Content-Type': 'application/json' },
        body: L.allocationBody(p, publicKey, ttl, q, cache),
      };
    };
    const a = await L.allocate(api, {
      what: `allocate ${p.namespace}/${p.pool}`, ca, getToken, attemptOpts, newKey, budgetMs: L.retryBudgetMs(pqt), queueSeconds: pqt, log: gha.info,
      onId: (id) => { live.add(id); saveIds(); },
      onGone: (id) => { live.delete(id); saveIds(); },
    });
    L.checkAllocationId(a.id);
    live.add(a.id);
    saveIds();
    return a;
  }));
  const allocs = results.map((r) => (r.status === 'fulfilled' ? r.value : undefined));
  const failed = results.find((r) => r.status === 'rejected');
  if (failed) {
    await Promise.all([...live].map((id) => L.releaseAllocation({ api, ca, getToken, id, log: gha.info })
      .catch((e) => gha.warning(e.message))));
    throw failed.reason;
  }

  const ids = allocs.map((a) => a.id);
  const dirs = ids.map((id) => path.join(root, `buildkit-${id}`));
  const builder = gha.getInput('builder-name') || `bk-${ids[0]}`;

  const direct = allocs.map((a, i) => {
    const m = L.writeMaterial(dirs[i], a, keys[i].privateKey);
    return { ...m, endpoint: a.endpoint, serverName: a.serverName, platforms: found[i].platforms || [] };
  });
  // A path endpoint is the tunnel: one detached forwarder, one local port per allocation.
  const logFile = path.join(root, `buildkit-tunnel-${ids[0]}.log`);
  const nodes = await L.useTunnels(direct, {
    api, caFile, logFile,
    onStarted: (pid, id) => {
      gha.saveState('forwarder', String(pid));
      gha.saveState('forwarder-id', id);
      gha.saveState('forwarder-log', logFile);
    },
  });
  L.createBuilder(builder, nodes, docker, () => gha.saveState('builder', builder));

  gha.setOutput('builder', builder);
  gha.setOutput('allocation-ids', ids.join(','));
  const flags = L.cacheFlags(allocs, cache);
  gha.setOutput('cache-to', flags.to.join('\n'));
  gha.setOutput('cache-from', flags.from.join('\n'));
  gha.setOutput('cache-args', flags.args.join(' '));
  for (const a of allocs) { const note = L.cacheNote(a); if (note) gha.info(note); }
  gha.setOutput('platforms', [...new Set(nodes.flatMap((n) => n.platforms))].join(','));
  gha.info(`builder ${builder} ready with ${ids.length} node(s)`);
}

run().catch((e) => {
  gha.error(e.message);
  process.exitCode = 1;
});
