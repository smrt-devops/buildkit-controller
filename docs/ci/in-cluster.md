# In-cluster claims

A pipeline that runs in the cluster, such as Tekton, Argo Workflows or a plain pod, can get a worker without the HTTP API. It creates a `BuildKitClaim` in its own namespace, and the controller answers with a Secret that holds the endpoint and the credentials. No token, no key generation and no polling are needed.

Every allocation is a claim. The API creates claims in the controller's namespace for CI callers, and those need no setup. This page is about claims that pipelines create in their own namespaces, which are off until you list those namespaces.

## 1. Serve the namespace

List each pipeline namespace in the chart value `claims.namespaces` and upgrade the release:

```yaml
claims:
  namespaces: [apps]
```

The chart then grants the controller what it needs, and nothing more:

- read and status write on `buildkitclaims` across namespaces. With `watchNamespaces` set, it gets these as a Role in each `claims.namespaces` namespace instead;
- Secret `create` and `delete`, and `patch` on `buildkitclaims`, through a Role in each listed namespace only. The controller cannot read Secrets there: it records on each claim the uid of the Secret it created, and deletes only that Secret.

A claim in a namespace that is not listed fails with reason `NamespaceNotServed`. With `watchNamespaces` set, a claim in an unlisted namespace is not seen at all and gets no status. The release namespace is refused: the API's own claims live there.

## 2. Admit the namespace in a pool

A pool admits claims only through an access rule that names their namespaces:

```yaml
spec:
  access:
    rules:
      - claims: {namespaces: [apps]}
```

Who in that namespace may create claims is ordinary RBAC. Give the pipeline's ServiceAccount a Role like this one:

```yaml
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata: {name: buildkit-claims, namespace: apps}
rules:
  - apiGroups: [buildkit.smrt-devops.net]
    resources: [buildkitclaims]
    verbs: [get, list, watch, create, delete]
  - apiGroups: [""]
    resources: [secrets]
    verbs: [get]
```

The `secrets` rule is only needed when the pipeline reads the Secret through the API. A pod that mounts it needs no rule for that.

Cap the number of claims in a namespace with a ResourceQuota:

```yaml
apiVersion: v1
kind: ResourceQuota
metadata: {name: claims, namespace: apps}
spec:
  hard: {count/buildkitclaims.buildkit.smrt-devops.net: "10"}
```

<a id="buildkitclaim"></a>

## 3. Create a claim and build

This example creates a claim for the pool `ci/minimal` from [`examples/pool-minimal.yaml`](../../examples/pool-minimal.yaml), with the rule above added, and a pod that builds through it with `buildctl`:

```yaml
{{#include ../../examples/claim-pod.yaml}}
```

The claim's spec is immutable, so a different builder is a different claim. Its fields:

| Field | Meaning |
|---|---|
| `poolRef` | The pool's namespace and name. Required. |
| `ttl` | Lifetime of the allocation, such as `30m`. At least 60 s, at most the pool's `allocation.maxTTL`. Defaults to the pool's `allocation.defaultTTL`. |
| `queueTimeout` | How long the claim may wait in the queue. At most the pool's `allocation.maxQueueTimeout`. Defaults to the pool's `allocation.queueTimeout`. |
| `cacheKey` | Cache tag, with the same rules as the API's `cacheKey`. Defaults to the pool name. |
| `cache` | `auto` (the default) or `none`. |

[BuildKitClaim](../reference/buildkitclaim.md) lists every field. The controller honours `owner`, `cacheScope` and `cacheTier` only for claims in its own namespace, so a tenant who can create claims cannot pass as a CI identity, borrow another scope's cache, or write a cache the pool does not let it write. A claim in a pipeline namespace is its own owner, `claim:<namespace>/<name>#<uid>`. The API server sets the namespace and the UID, so a tenant cannot forge another namespace.

### The Secret

When a worker is bound, the controller creates the Secret `<claim>-buildkit` in the claim's namespace, owned by the claim, and sets the claim's phase to `Bound`. The Secret holds:

| Key | Content |
|---|---|
| `endpoint` | The edge address, `tcp://...`. |
| `server-name` | The TLS server name of the edge. |
| `tls.crt`, `tls.key` | The allocation's client certificate and key. |
| `ca.crt` | The CA to trust for the edge. Absent when the edge serves a publicly trusted certificate. |

With an empty `edge.endpoint` (the tunnel default), `endpoint` is `tcp://<fullname>.<release namespace>.svc:8444`, the chart's Service and edge port, never the tunnel path. Pods in the cluster dial the edge Service directly.

A pod that reads the Secret before it exists waits: one that takes values with `secretKeyRef` stays in `CreateContainerConfigError`, and one that mounts it stays in `ContainerCreating`, until the controller creates it.

With buildx instead of `buildctl`, build the builder from the same files. Leave out `cacert=` when the Secret has no `ca.crt`:

```sh
docker buildx create --name claim --driver remote \
  --driver-opt cacert=/certs/ca.crt,cert=/certs/tls.crt,key=/certs/tls.key,servername="$BUILDKIT_SERVER_NAME" \
  "$BUILDKIT_HOST"
docker buildx build --builder claim .
```

### Tekton and Argo Workflows

Create the claim in a step before the build, wait for it to bind, then mount its Secret in the build step:

```sh
kubectl -n apps create -f claim.yaml
kubectl -n apps wait bkc/build-42 --for=jsonpath='{.status.phase}'=Bound --timeout=5m
```

In Argo Workflows a `resource` template can create the claim with `successCondition: status.phase == Bound`. Delete the claim in a final step that always runs, such as a Tekton `finally` task or an Argo exit handler, so the worker is released as soon as the build ends.

## Phases and conditions

`kubectl get bkc -n apps` shows each claim's pool, phase, Secret and expiry. A claim carries one condition, `Bound`, and its reason says why a claim waits or failed:

| Reason | Phase | Meaning | What to do |
|---|---|---|---|
| `Queued` | `Pending` | No free worker. The claim waits in the pool's queue. | Wait, or raise `scaling.max`. |
| `PoolNotReady`, `CAUnavailable` | `Pending` | A transient condition. The controller retries. | Check the pool's conditions and the controller logs. |
| `PoolNotFound` | `Pending`, then `Failed` | The pool is missing, or no `claims` rule names this namespace. A claim stays `Pending` with this reason for its first 30 s, so a pool created together with the claim is found. | Fix `poolRef` or the pool's rules, then create a new claim. |
| `QueueTimeout` | `Failed` | The claim was still pending at its queue timeout. | Raise `scaling.max` or the timeout, then create a new claim. |
| `InvalidRequest` | `Failed` | A `ttl` outside the pool's bounds, or a `queueTimeout`, key or cache choice the pool does not allow. | Create a new claim with valid values. |
| `NamespaceNotServed` | `Failed` | The namespace is not in `claims.namespaces`. | Add it and upgrade, then create a new claim. |
| `SecretConflict` | `Pending`, then `Failed` | A Secret `<claim>-buildkit` exists that the claim did not create. The controller never deletes it. The claim waits 30 s for it to go, which covers the Secret of an earlier claim of the same name that garbage collection removes, then fails. | Rename the claim or remove the Secret, then create a new claim. |
| `SecretRejected` | `Failed` | The API server refused the Secret with a final error, a 4xx other than 401, 409 and 429, for example from a quota or an admission policy. The controller retires the worker first. | Fix the policy, then create a new claim. |
| `Allocated` | `Bound` | A worker is bound and the Secret exists. | Build. |
| `Expired` | `Expired` | The TTL ran out. The Secret is deleted. | Create a new claim. |
| `WorkerLost` | `Lost` | The worker pod was deleted, evicted or failed before expiry. The Secret is deleted. The controller does not rebind, because the client holds a certificate for a pod that is gone. | Create a new claim. |

`Expired`, `Lost` and `Failed` are final. [Conditions, labels and timers](../reference/conditions-and-labels.md#claim-phases) lists every phase and reason.

## Expiry and cleanup

Deleting a claim deletes its Secret, and the leader releases the worker within a few seconds. If the controller is down at the time, the next leader releases it, and the TTL bounds the leak in any case. The controller never deletes a claim in a pipeline namespace: it stays, in its final phase, until its owner deletes it. The leader deletes only the finished CI claims in its own namespace, 10 minutes after they end.

Removing a namespace from `claims.namespaces` leaves its claims and Secrets in place. Nothing reconciles them any more, and their workers end at their TTL. Delete the claims to remove them.

Claims count in the metrics like any allocation: `buildkit_claims{phase}`, `buildkit_claim_reconciles_total{result}`, `buildkit_pool_waiting` and `buildkit_allocations_total`. See [Observability](../operate/observability.md).
