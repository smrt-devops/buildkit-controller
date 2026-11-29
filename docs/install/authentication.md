# Authentication and access rules

<!-- BRIEF
Reader: platform engineers deciding who may use which pool.
Covers:
- OIDC issuers (auth.oidc: url, audiences, jwksUrl, caBundleFile) and ServiceAccount tokens (TokenReview audiences).
- Writing spec.access.rules: GitHub claims (ids over names, pull_request_target), GitLab claims, ServiceAccounts,
  the "*" presence match, a pool with no rules denies everyone, 404 pool_not_found for no match.
- Who may create or edit a BuildKitPool, and why a pool author is as trusted as a pod author in that namespace.
Sources moved below: docs/quickstart.md:169-176 (Choosing access rules), docs/operations.md:71-80 (Who may write a pool),
helm/buildkit-controller/README.md:262-265 (Access rules).
Docs audit rows: review-docs Appendix B (auth.oidc[].jwksUrl and caBundleFile only in the schema),
examples/README.md:23 (which examples need an issuer).
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from docs/quickstart.md:169-176. -->

### Choosing access rules

The GitHub OIDC rule in `examples/pool-github-oidc.yaml` decides which workflows can use the pool. Match on ids, not names:

- Prefer `repository_id` and `repository_owner_id` over `repository` and `repository_owner`. A name can be re-registered after a rename or deletion by someone else, but an id cannot.
- A `ref` rule also matches `pull_request_target` runs. For that event GitHub sets `ref` to the base branch, for example `refs/heads/main`, even though the workflow can check out and run code from the pull request. Add `event_name` (for example `push`) to the same rule to exclude it. `job_workflow_ref` excludes the event only when the named workflow has no `pull_request_target` trigger, because a run of that workflow on the base branch carries the same value for every event.

An `oidc` rule may require that a claim is present without naming its value: a value made only of `*` matches a non-empty string claim, a boolean or number claim, or an array claim holding one, and never a missing or empty claim. Patterns compare a boolean claim as `true` or `false` and a number in its JSON form, so `exclude: {repository_private: ["true"]}` works whether the issuer sends `true` or `"true"`. Such a rule needs another claim with a real value, such as `repository_owner_id`, so it is always pinned. `exclude` maps a claim name to patterns, and a token that matches any of them does not match that rule, so `claims: {repository_owner_id: "146818127", repo_property_domain: "*"}` with `exclude: {repo_property_domain: [pci]}` admits every domain of one organisation except `pci`, provided no other rule in the list admits it (add the same `exclude` to those rules). `exclude` never admits a caller on its own, and a value made only of `*` is refused in it. Both work in `spec.workers.cache.writers` too. See `examples/pool-github-oidc.yaml`.

<!-- Moved from docs/operations.md:71-80. -->

### Who may write a pool

A pool author is as trusted as anyone who can create pods in the pool's namespace. The pod template reaches past the controller in three ways:

- Template labels are copied onto the worker pods, and NetworkPolicies add up. A label that matches another policy in the namespace grants that policy's egress to the workers, whatever `allowCIDRs` says.
- A `secret` volume or `secretKeyRef` in the template can name any Secret in the namespace. BuildKit runs without a process sandbox (`--oci-worker-no-process-sandbox`), so a build step can read buildkitd's environment and files, including that Secret, through `/proc`.
- Template annotations are copied onto the worker pods. The controller refuses the keys that Multus, Calico, Cilium, OVN, Kata and CRI-O read to change a pod's network or runtime (`TemplateConflict`), but an admission webhook or another component may act on other annotations.

Give each pool its own namespace, with no other workloads, Secrets or NetworkPolicies in it, and grant create and update on `buildkitpools` only to people you would trust with pods there.


<!-- Moved from helm/buildkit-controller/README.md:262-265. -->

## Access rules

An `oidc` rule may require that a claim is present without naming its value: a value made only of `*` matches a non-empty string claim, or an array claim holding one, and never a missing or empty claim. Such a rule needs another claim with a real value, such as `repository_owner_id`, so it is always pinned. `exclude` maps a claim name to patterns, and a token that matches any of them does not match that rule, so `claims: {repository_owner_id: "146818127", repo_property_domain: "*"}` with `exclude: {repo_property_domain: [pci]}` admits every domain of one organisation except `pci`, provided no other rule in the list admits it (add the same `exclude` to those rules). `exclude` never admits a caller on its own, and a value made only of `*` is refused in it. Both work in `spec.workers.cache.writers` too. See `examples/pool-github-oidc.yaml`.

