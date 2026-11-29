# buildkit-controller

<!-- BRIEF
Reader: everyone landing on the site. Platform engineers, CI users, operators, evaluators.
Covers:
- What the controller is in two sentences, and the problem it solves (one worker pod per CI job, warm pools, built-in cache).
- One diagram of the mental model: CI job -> API -> claim -> worker pod, build traffic through the edge.
- Where each reader starts: evaluate on kind, install on a real cluster, wire CI, operate, reference.
- The version this site describes (the header shows it) and where other versions are.
Sources: README.md:1-16 (intro and Why, copied below; README.md stays the GitHub landing page and is trimmed later),
README.md:91-103 (the old documentation index, replace with the entry points above).
Docs audit rows: README.md:12 ("one first-in, first-out queue per pool", check against fair share),
README.md:12 ("No HTTP request stays open longer than 25 seconds"), README.md:95, README.md:99.
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from README.md:3-16. -->

GitHub ARC, but for remote BuildKit daemons. The controller keeps a pool of BuildKit workers on your Kubernetes cluster, hands one to each CI job, and deletes it when the job ends. Jobs reach their worker with buildx's remote driver. There is no client CLI.

[![License](https://img.shields.io/badge/license-Apache%202.0-blue.svg)](../LICENSE)

## Why

Long-lived BuildKit daemons share caches and CPU between unrelated jobs, and a compromised build can reach the next one. Per-job builders on a shared cluster fix that, but you then need warm capacity, queueing, expiry and certificates. buildkit-controller does that work.

- Each build gets its own worker pod. No other build runs on it, and the controller deletes the pod when the allocation ends.
- A pool keeps `scaling.min` warm pods (zero by default, or a time-of-day schedule) and grows to `scaling.max`. When the pool is full, requests wait in one first-in, first-out queue per pool, up to the pool's `queueTimeout`. The queue is a list of `BuildKitClaim` objects, so it survives restarts and `kubectl get bkc -A` shows it. No HTTP request stays open longer than 25 seconds: the client polls for its place.
- One install serves any number of pools in the namespaces you list in `watchNamespaces`, so amd64, arm64 and per-team pools live side by side. Outside them, its own namespace and `claims.namespaces` the controller can write nothing.
- The GitHub Action allocates builders for one or more pools and releases them when the job finishes, even after a failure.
- Builds get a cache with nothing to set up. The chart runs a small registry that only worker pods can reach, and the allocation response carries the `--cache-from` and `--cache-to` values for it. Each repository has its own cache. Pushes, schedules and manual runs on protected branches read and write it. Other builds, fork pull requests included, read it and cannot write it, so they start warm and cannot poison it. They write a cache of their own branch or pull request instead, which no trusted build reads ([details](install/build-cache.md#build-cache)).

