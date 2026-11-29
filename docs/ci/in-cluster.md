# In-cluster claims

<!-- BRIEF
Reader: pipeline authors on Tekton, Argo or any pod in the cluster.
Covers: enabling claims.namespaces, the pool rule for claims, creating a BuildKitClaim, reading the Secret, running
buildctl or buildx with it, the claim phases and conditions (link to reference/buildkitclaim.md and
reference/conditions-and-labels.md), expiry and cleanup. Show examples/claim-pod.yaml inline with {{#include}}.
Sources moved below: docs/architecture.md:172-194 (BuildKitClaim), docs/operations.md:600-654 (In-cluster claims).
Docs audit rows: examples/claim-pod.yaml:21.
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from docs/architecture.md:172-194. -->

## BuildKitClaim

A claim is the record of one allocation. Two kinds exist.

- CI claims. The API creates them in the controller's namespace, named after the allocation id, with the caller's `publicKey` and `owner`. Callers use the HTTP API, never the claim.
- In-cluster claims. A pipeline such as Tekton or Argo creates one in its own namespace and reads the credentials from a Secret, with no HTTP API. This part is opt-in: list the namespace in `claims.namespaces` (see [operations.md](in-cluster.md#in-cluster-claims)).

```yaml
apiVersion: buildkit.smrt-devops.net/v1alpha1
kind: BuildKitClaim
metadata: {name: build-42, namespace: ci}
spec:
  poolRef: {namespace: buildkit, name: default}
  ttl: 30m             # optional, the pool's allocation.defaultTTL when unset
  queueTimeout: 5m     # optional, the pool's allocation.queueTimeout when unset
  cacheKey: app-main   # optional, same meaning as in the API
  cache: auto          # optional: auto or none
```

The spec is immutable, so a different builder is a different claim. The leader binds both kinds through the same queue. `kubectl get bkc -A` shows the pool, the phase, the Secret and the expiry; sorted by creation time it lists the queue in order. An in-cluster claim must be admitted by a pool access rule `claims: {namespaces: [...]}`. A claim's identity is its namespace, name and UID, which the API server sets, so a tenant cannot forge another namespace. A claim for a pool that is missing or does not admit its namespace fails with reason `PoolNotFound`. A claim under 30 seconds old stays Pending with that reason first, so a pool that is created together with the claim has time to appear.

When the worker is ready the controller creates a Secret `<claim>-buildkit` owned by the claim with `tls.crt`, `tls.key`, `ca.crt` (omitted when the edge uses public roots), `endpoint` and `server-name`, and sets `status.phase` to `Bound`. With `edge.endpoint` empty, the Secret's `endpoint` is `tcp://<edge.serviceName>.<controller namespace>.svc:<edge port>`, never the tunnel path. A claim ends as `Expired` at `status.expiresAt` or `Lost` if its worker pod disappears (the controller does not rebind it). A claim that cannot be served is `Failed`. All three are final: delete the claim and create a new one. Deleting a claim deletes its Secret, and the controller releases the worker within a few seconds.


<!-- Moved from docs/operations.md:600-654. -->

## In-cluster claims

Every allocation is a `BuildKitClaim` ([architecture.md](in-cluster.md#buildkitclaim)), so the claim CRD is always installed and the controller serves the claims the API creates in its own namespace. `claims.namespaces` is only for pipelines that create claims in their own namespaces. It is empty by default.

With `edge.endpoint` empty, the Secret of an in-cluster claim carries `tcp://<edge.serviceName>.<controller namespace>.svc:<edge port>`, never the tunnel path: in-cluster clients dial the edge port on the Service directly.

List those namespaces in `claims.namespaces` to start serving their claims and to grant the controller `buildkitclaims` read and status write across namespaces. Secret `get`, `create` and `delete` are granted by a
Role in each listed namespace only, and a claim from any other namespace fails
with `NamespaceNotServed`. With `watchNamespaces` set, the claim read and status rights are
Roles in each `claims.namespaces` namespace as well, and a claim in any other namespace is
ignored: it gets no status, not `NamespaceNotServed`.

A pool admits claims only through an access rule naming their namespaces:

```yaml
access:
  rules:
  - claims: {namespaces: [ci]}
```

Who in that namespace may create claims is ordinary RBAC on
`buildkitclaims`. Cap the number of claims with a ResourceQuota:

```yaml
apiVersion: v1
kind: ResourceQuota
metadata: {name: claims, namespace: ci}
spec:
  hard: {count/buildkitclaims.buildkit.smrt-devops.net: "10"}
```

The controller honours the `owner`, `cacheScope` and `cacheTier` fields of a claim only in its own namespace, so a tenant who can create claims cannot pass as a CI identity, borrow another scope's cache or write a cache the pool does not let it write. Without a `publicKey`, the controller generates the key and writes the Secret `<claim>-buildkit`.

`kubectl get bkc -A` shows each claim's phase. The `Bound` condition's reason
says why a claim waits or failed:

| Reason | Meaning | Action |
|---|---|---|
| `Queued` | No free worker; the claim waits in the pool queue | Raise `scaling.max` or wait |
| `QueueTimeout` | The claim was still pending at its `queueTimeout`. It is `Failed` | Raise `scaling.max` or the timeout, then recreate the claim |
| `PoolNotReady`, `CAUnavailable` | Transient; retried | Check the pool's conditions and controller logs |
| `PoolNotFound` | Pool missing or no `claims` rule names this namespace. A claim younger than 30 s stays Pending with this reason, so a pool created just after the claim is found | Fix `poolRef` or the pool's access rules, then recreate the claim |
| `InvalidRequest` | `ttl` above the pool's `maxTTL`, or a `queueTimeout`, key or cache choice the pool does not allow | Recreate with valid values |
| `NamespaceNotServed` | The claim's namespace is not in `claims.namespaces` | Add the namespace to `claims.namespaces` and upgrade, then recreate the claim |
| `SecretConflict` | A Secret `<claim>-buildkit` exists and the claim does not own it | Rename the claim or remove the Secret |
| `Expired` | The TTL ran out and the Secret was deleted | Delete the claim and create a new one |
| `WorkerLost` | The worker pod was deleted, evicted or failed before expiry; the Secret was deleted. The controller does not rebind, because the client holds a certificate for a pod that is gone | Delete the claim and create a new one |
| `SecretRejected` | The API server refused to create the claim Secret with a final error (a 4xx other than 401, 409 and 429), for example an admission policy. The controller retires the worker first | Fix the policy or the Secret settings, then recreate the claim |

Metrics: `buildkit_claims{phase}`, `buildkit_claim_reconciles_total{result}` and `buildkit_pool_waiting`.
Allocations for claims also count in `buildkit_allocations_total`.

A deleted claim's worker is released within a few seconds by the leader's tidy pass (every 2 seconds); if the controller is down at the time, the next leader releases it, and
the TTL bounds the leak in any case. The leader deletes finished CI claims 10 minutes after they end. In-cluster claims stay until their owner deletes them. Emptying `claims.namespaces` keeps every claim and claim Secret in tenant namespaces. Nothing reconciles them, and workers expire at their TTL. Delete
the claims to remove them.
