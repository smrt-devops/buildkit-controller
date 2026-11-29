# Limits and quotas

<!-- BRIEF
Reader: CI users who hit a limit, and platform engineers setting them.
Covers, as one table with where each is set: allocation TTL (default and max), queue timeout (default and max), fair
share per caller (max/2, at least 1), the 25 s long poll, the idle timeout of a build connection, request and key size
limits, cache-key rules, cache sizes and upload limits. Link each to its reference row.
No text moved here yet. Sources to draw from: reference/buildkitpool.md, reference/configuration.md,
reference/http-api.md (all generated), docs/architecture.md:29-52 (claim queue, now in explanation/architecture.md).
Docs audit rows: docs/ci/README.md:53 (fair share), action/action.yml:33 (cache-key rule).
Old line numbers refer to commit 7d3a2a5.
-->
