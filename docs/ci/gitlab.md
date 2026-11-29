# GitLab CI

<!-- BRIEF
Reader: CI users on GitLab.
Covers: an auth.oidc issuer for the GitLab instance, id_tokens with the controller audience, a pool rule on GitLab claims
(examples/pool-gitlab-oidc.yaml), a job that runs docs/ci/buildkit-allocate.sh, and that it needs a tcp:// controller
until the script has a tunnel client. Cache trust for merge requests and child pipelines.
No text moved here yet. Sources to draw from: examples/pool-gitlab-oidc.yaml, docs/ci/README.md:113-145 (now in
ci/other-ci.md), crates/server/src/alloc/cache.rs (READ_ONLY_PIPELINE_SOURCES).
Docs audit rows: SECURITY.md:17.
Old line numbers refer to commit 7d3a2a5.
-->
