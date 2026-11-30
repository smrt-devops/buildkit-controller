# Authentication and access rules

Every API request carries a bearer token. The controller accepts two kinds: OIDC ID tokens from issuers you configure in the chart, and Kubernetes ServiceAccount tokens. The token says who the caller is. The access rules of each pool then decide which callers may use it.

## OIDC issuers

The chart ships no issuer. Add one entry to `auth.oidc` per issuer:

```yaml
auth:
  oidc:
    - url: https://token.actions.githubusercontent.com   # GitHub Actions
      audiences: [buildkit-controller]
    - url: https://gitlab.example.com                     # a GitLab instance
      audiences: [buildkit-controller]
```

- `url` must equal the token's `iss` claim byte for byte. It must use `https://` and hold no `?` or `#`, because the controller appends the discovery path to it. A trailing slash counts.
- `audiences` lists the `aud` values the controller accepts. The CI job asks for a token with one of them. `buildkit-controller` is the value the Action and the examples use.
- `jwksUrl` is optional. Empty means OIDC discovery finds the key set. Set it, as an `https://` URL, for an issuer without a discovery document.
- For an issuer whose HTTPS certificate is signed by a private CA, give the CA in at most one of `caBundle` (inline PEM), `caBundleFile` (a path inside the controller pod), or `caBundleConfigMap: {name, key}`. The chart mounts the ConfigMap and sets `caBundleFile` for you. `key` defaults to `ca.crt`.

The [Helm values reference](../reference/helm-values.md) and the [configuration reference](../reference/configuration.md) list these keys with their checks.

## ServiceAccount tokens

`auth.serviceAccount.enabled` (on by default) accepts Kubernetes ServiceAccount tokens. The controller checks each one with a TokenReview against the cluster's API server. Use them for jobs that run in the cluster, such as a pod that calls the API.

The token's audience must be one of `auth.serviceAccount.audiences`, `[buildkit-controller]` by default. Never add the API server's own audience (`https://kubernetes.default.svc...`): every default pod token carries it, so any pod could then authenticate. The schema refuses it. A pod gets a token with the right audience from a projected volume, or with `kubectl create token <serviceaccount> --audience buildkit-controller`.

The controller bounds the TokenReviews that callers can make it send:

- at most `auth.serviceAccount.maxConcurrentReviews` (32) in flight per replica;
- at most `auth.serviceAccount.maxReviewsPerIp` (4) in flight per client address, and 5 a second per client address, a tenth of the 50 a second each replica sends. An IPv6 address counts as its /56. `maxReviewsPerIp: 0` turns off both per-address limits;
- an answer is reused for 10 seconds, keyed by a hash of the token. A token revoked by deleting its pod therefore works for up to 10 seconds more.

A caller over a limit gets `503 upstream_error` with `Retry-After`. Behind a Gateway without PROXY protocol, every caller shares the gateway's address and so the per-address limits. Raise `maxReviewsPerIp`, set it to 0, or turn on PROXY protocol (see [Exposure](exposure.md)).

## Access rules

<a id="choosing-access-rules"></a>

A pool's `spec.access.rules` lists who may allocate from it. A caller may use the pool when any one rule matches. Each rule sets exactly one of `oidc`, `serviceAccount` or `claims`. A pool with no rules denies everyone.

A caller that matches no rule gets `404 pool_not_found`, the same answer as for a pool that does not exist. A caller cannot tell the two apart, so it cannot probe for pools it may not use.

The field reference is [BuildKitPool](../reference/buildkitpool.md), under `spec.access`.

<a id="rule-changes-and-queued-claims"></a>

### Rule changes and queued requests

The rules are checked when a request arrives. An API request admitted then waits in the queue without a second check, so a rule removed later does not stop it: its pending claims can still bind and get a certificate until their queue timeout, at most the pool's `allocation.maxQueueTimeout`. In-cluster claims are checked again on every pass and stop at once.

To cut off a caller during an incident, remove its rule, then delete its pending claims in the release namespace:

```bash
kubectl -n <release-namespace> get buildkitclaims \
  -o custom-columns=NAME:.metadata.name,POOL:.spec.poolRef.name,OWNER:.spec.owner,PHASE:.status.phase
kubectl -n <release-namespace> delete buildkitclaim <name>
```

A lower `allocation.maxQueueTimeout` shortens the window for every request.

A pool that is deleted and created again under the same namespace and name is a new pool. Requests queued under the old one fail with `PoolNotFound` and are not served by the new one, whatever its rules.


### `oidc` rules

An `oidc` rule names an issuer and a map of claims. Every listed claim must match.

- `issuer` must equal one of the `auth.oidc[].url` values byte for byte. A rule with an unknown issuer makes the pool report `Degraded=True/UnknownIssuer`, and the rule matches nobody.
- Each claim value is a pattern of 1 to 256 characters, in which `*` matches any run of characters. An array claim matches when one of its elements matches.
- A boolean claim compares as `true` or `false`, and a number in its JSON form. `ref_protected: "true"` matches whether the issuer sends `true` or `"true"`.
- A value made only of `*` means "the claim is present": a non-empty string, a boolean, a number, or an array holding one. It never matches a missing or empty claim. A rule needs at least one other claim with a real value, so it stays pinned to something.
- `exclude` maps a claim name to a list of patterns. A token that matches any of them does not match this rule. `exclude` never admits a caller on its own, and a pattern made only of `*` is refused in it.

`exclude` stops only its own rule. Another rule in the list can still admit the same caller, so add the same `exclude` to every rule that could match. For example, this rule admits every repository of one organisation except those whose `domain` custom property is `pci`:

```yaml
- oidc:
    issuer: https://token.actions.githubusercontent.com
    claims:
      repository_owner_id: "12345678"
      repo_property_domain: "*"
    exclude:
      repo_property_domain: [pci]
```

The same `oidc` rule format, with `exclude`, works in `spec.workers.cache.writers`, which decides who writes the shared build cache (see [Build cache](build-cache.md)).

### Rules for GitHub Actions

- Match on ids, not names. Prefer `repository_id` and `repository_owner_id` over `repository` and `repository_owner`. Someone else can register a name after a rename or a deletion, but an id never comes back. Look them up with `gh api repos/<owner>/<repo> --jq .id` and `gh api orgs/<org> --jq .id`.
- A `ref` rule also matches `pull_request_target` runs. For that event GitHub sets `ref` to the base branch, for example `refs/heads/main`, although the workflow can check out and run code from the pull request. Add `event_name` (for example `push`) to the same rule to keep it out.
- `job_workflow_ref` keeps `pull_request_target` out only when the named workflow has no `pull_request_target` trigger. A run of that workflow on the base branch carries the same value for every event.

[examples/pool-github-oidc.yaml](https://github.com/smrt-devops/buildkit-controller/blob/main/examples/pool-github-oidc.yaml) shows these rules together. Wiring the workflow is on the [GitHub Actions](../ci/github-actions.md) page.

### Rules for GitLab CI

GitLab ID tokens carry `namespace_id` (the group), `project_id`, `ref`, `ref_protected` and `pipeline_source`, among others. Match on the numeric ids, not on `namespace_path` or `project_path`, which can be renamed and taken by someone else. Avoid `*` in GitLab claims, since it can match more groups or projects than you mean.

```yaml
- oidc:
    issuer: https://gitlab.example.com
    claims:
      namespace_id: "1234"
      ref_protected: "true"
```

A GitLab token has no `event_name`, so the default cache trust lets no GitLab job write the shared cache. Add a `spec.workers.cache.writers` rule for the jobs that should, as [examples/pool-gitlab-oidc.yaml](https://github.com/smrt-devops/buildkit-controller/blob/main/examples/pool-gitlab-oidc.yaml) does. GitLab CI needs a `tcp://` edge endpoint; see [GitLab CI](../ci/gitlab.md).

### `serviceAccount` rules

A `serviceAccount` rule matches a ServiceAccount token. `namespace` defaults to the pool's namespace, and leaving out `name` matches every ServiceAccount in that namespace.

```yaml
- serviceAccount:
    namespace: ci
    name: builder
```

### `claims` rules

A `claims` rule admits the `BuildKitClaim` objects of up to 32 namespaces, with no wildcards. The controller serves claims only from namespaces in the chart's `claims.namespaces`. See [In-cluster claims](../ci/in-cluster.md).

```yaml
- claims:
    namespaces: [apps]
```

## Who may write a pool

Treat the right to create or edit a `BuildKitPool` like the right to create pods in its namespace. The pod template reaches past the controller in three ways:

- Template labels are copied onto the worker pods, and NetworkPolicies add up. A label that matches another policy in the namespace gives the workers that policy's egress, whatever `allowCIDRs` says.
- A `secret` volume or `secretKeyRef` in the template can name any Secret in the namespace. BuildKit runs without a process sandbox (`--oci-worker-no-process-sandbox`), so a build step can read buildkitd's environment and files, that Secret included, through `/proc`.
- Template annotations are copied onto the worker pods. The controller refuses the keys that Multus, Calico, Cilium, OVN, Kata and CRI-O read to change a pod's network or runtime (the pool reports `TemplateConflict`), but an admission webhook or another component may act on other annotations.

Give each pool its own namespace, with no other workloads, Secrets or NetworkPolicies. Grant `create`, `update` and `patch` on `buildkitpools` only to people you would trust with pods there. The access rules are part of the pool, so whoever can edit a pool also decides who may build on it.
