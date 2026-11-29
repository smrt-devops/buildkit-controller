'use strict';
const fs = require('node:fs');
const { spawnSync } = require('node:child_process');
const gha = require('./gha');
const L = require('./lib');

/** The forwarder's error log, as a collapsed group, when it holds anything. */
function printForwarderLog(file) {
  if (!file) return;
  try {
    const text = fs.readFileSync(file, 'utf8');
    if (text.trim()) gha.group('buildkit tunnel forwarder errors', text.trimEnd());
    fs.rmSync(file, { force: true });
  } catch { /* no log, nothing to print */ }
}

async function run() {
  const ids = L.parseList(gha.getState('ids'));
  const dirs = L.parseList(gha.getState('dirs'));
  const builder = gha.getState('builder');
  const api = gha.getState('api');
  const caFile = gha.getState('ca-file');
  let failed = false;
  try {
    let ca;
    try { ca = L.readCaFile(caFile); } catch (e) { gha.warning(`CA file: ${e.message}`); }
    if (builder) spawnSync('docker', ['buildx', 'rm', '--force', builder], { encoding: 'utf8' });
    try { L.stopForwarder(gha.getState('forwarder'), gha.getState('forwarder-id')); } catch (e) { gha.warning(`tunnel forwarder: ${e.message}`); }
    printForwarderLog(gha.getState('forwarder-log'));
    if (ids.length) {
      const aud = gha.getState('audience');
      const getToken = L.cachedToken(() => L.fetchOidcToken(aud, gha.setSecret));
      // In parallel, each under its own short retry budget, so the step ends within a minute or two.
      await Promise.all(ids.map((id) => L.releaseAllocation({ api, ca, getToken, id, log: gha.info })
        .catch((e) => { failed = true; gha.warning(e.message); })));
    }
  } catch (e) {
    failed = true;
    gha.warning(e.message);
  } finally {
    for (const d of dirs) fs.rmSync(d, { recursive: true, force: true });
    if (caFile) fs.rmSync(caFile, { force: true });
  }
  if (failed) gha.warning('some allocations were not released; they drain at expiresAt');
}

run().catch((e) => gha.warning(e.message));
