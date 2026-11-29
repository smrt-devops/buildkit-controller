# Designing pools

A `BuildKitPool` declares a set of BuildKit worker pods: where they run, how many stay warm, how long an allocation may last, what the workers may reach, and who may use them. One install serves any number of pools. Every field, with its default and its bounds, is in the generated [BuildKitPool reference](../reference/buildkitpool.md). `kubectl explain bkp.spec` prints the same descriptions.

The examples on this page use the namespace `ci`. Create and label it first, as [Install the chart](install.md#prepare-the-pool-namespaces) shows, and list it in `watchNamespaces`.

## One namespace per pool

Put each pool in a namespace of its own, with no other workloads, Secrets or NetworkPolicies. The worker sandbox is a NetworkPolicy, and NetworkPolicies add up, so another policy that selects the workers widens it. A pool author can also mount any Secret in the namespace into the workers (see [Who may write a pool](authentication.md#who-may-write-a-pool)).

The namespace must be in `watchNamespaces` when that is set, and must never be the release namespace. The controller ignores pools in both cases: they get no status and no pods.

## The smallest pool

```yaml
{{#include ../../examples/pool-minimal.yaml}}
```

This pool admits nobody until you add access rules. Rules are on the [Authentication and access rules](authentication.md) page.

## Platforms

`spec.platforms` lists the platforms a pool builds for, as `os/arch` or `os/arch/variant`, at most 8. Clients read them from the pool list to pick a pool per platform.

- With exactly one platform, the controller adds a `kubernetes.io/arch` node selector for it, so the workers land on nodes of that architecture. A template node selector that names another architecture is a `TemplateConflict`.
- With several platforms, the controller adds no node selector. A worker can build a platform other than its node's only if that node can run it, for example through QEMU emulation.
- With none, the pool reports the architecture of the template's `kubernetes.io/arch` node selector, if it has one.

For multi-platform images, prefer one single-platform pool per architecture, each on native nodes. The Action combines the pools you list into one buildx builder:

```yaml
{{#include ../../examples/pool-multiplatform-amd64.yaml}}
```

The arm64 pool, [pool-multiplatform-arm64.yaml](https://github.com/smrt-devops/buildkit-controller/blob/main/examples/pool-multiplatform-arm64.yaml), is the same with `arm64`. With the default tunnel this needs no other setting. With a `tcp://` endpoint, set `edge.allocationDomain` and point wildcard DNS for that domain at the edge (see [Exposure](exposure.md#multi-pool-builders-and-allocation-domain)).

## Scaling

- `scaling.min` (0 by default) is the number of warm pods the pool keeps. At 0 an idle pool costs nothing, and the first build waits for a pod to start.
- `scaling.max` (10 by default) caps the pods, warm and allocated together. Set it to the number of builds you want to run at once.
- `scaling.schedule` raises the floor in time windows, for example on working days. `scaling.timeZone` (an IANA name, UTC by default) sets the clock of the windows.
- `scaling.idleTimeout` (10 minutes by default) is how long a free pod above the floor lives before the controller removes it.

Each allocation gets a pod of its own. [Capacity and scaling](../operate/capacity.md) explains how the controller counts pods, queues and fair share between callers.

## The pod template

`spec.template` holds the part of the worker pod you control: labels and annotations, the node selector, tolerations, affinity, topology spread, `runtimeClassName`, `priorityClassName`, image pull secrets, `configMap`, `secret`, `emptyDir` and `projected` volumes, and the one container `buildkitd`, with its image, pull policy, resources, environment and mounts.

The controller sets the rest. It runs buildkitd rootless as user 1000 with unconfined seccomp and AppArmor, sets the command and the TLS setup, mounts a `certs` Secret volume and a `state` `emptyDir`, and adds its own labels. Workers have no persistent volume: the BuildKit state goes away with the pod. The CRD and the controller refuse a template that touches what the controller owns:

- the volume names `certs` and `state`, and mounts at or below `/certs`, `/etc/buildkit`, `/home/user/.local/share/buildkit` and `/run/user/1000`;
- environment variables that start with `BUILDKITD_` or `ROOTLESSKIT_`;
- the labels `app.kubernetes.io/managed-by` and `app.kubernetes.io/name`, and label or annotation keys under `buildkit.smrt-devops.net/`;
- annotations that change the pod's network or runtime (Multus, Calico, Cilium, OVN, Kata, CRI-O);
- a `priorityClassName` that starts with `system-`.

The template schema has no fields for the security context or the command, so there is nothing to set there.

The default container image is `moby/buildkit:v0.34.0-rootless`. It requests 500m CPU, 1Gi memory and 1Gi ephemeral storage, with limits of 4Gi memory and 20Gi ephemeral storage. A template that sets resources must give `limits.memory` and `limits.ephemeral-storage`. `spec.workers.stateSizeLimit` caps the state `emptyDir`; without it, the ephemeral-storage limit bounds it. `spec.workers.startTimeout` (2 minutes by default) is how long a pod may take to become Ready.

This pool runs on a dedicated node group, with larger workers and a warm floor on working days:

```yaml
{{#include ../../examples/pool-template.yaml}}
```

## Allocation lifetimes and the queue

- `allocation.defaultTTL` (1 hour) applies when a request names no TTL, and `allocation.maxTTL` (24 hours at most) caps what a request may ask for. An allocation ends at its TTL even if the build still runs, so set `maxTTL` above your longest build.
- When every pod is taken and the pool is at `max`, a request waits in the pool's queue for `allocation.queueTimeout` (2 minutes), or longer if it asks, up to `allocation.maxQueueTimeout` (10 minutes, at most 1 hour). `0s` fails at once. A request that waits its whole timeout gets `503 pool_exhausted`.

See [Limits and quotas](../ci/limits.md) for what a CI job sees.

## Egress

`spec.network.egress.internet` is `Allow` by default. The pool's NetworkPolicy then lets workers reach the internet, but not the private, link-local and metadata ranges in `workerNetwork.deniedCIDRs`. `Deny` closes the internet. `allowCIDRs` and `allowHosts` open specific ranges and names, such as a private registry:

```yaml
{{#include ../../examples/pool-private-registry.yaml}}
```

The rules and the operator's settings that bound them are on the [Worker security](worker-security.md) page.

## Build cache

Every pool uses the chart's cache registry unless `cache.enabled` is `false`. `spec.workers.cache` sets who writes the shared cache and how much space the pool's caches may use:

```yaml
{{#include ../../examples/pool-cache.yaml}}
```

See [Build cache](build-cache.md).

## buildkitd configuration

`spec.workers.buildkitdConfig` is TOML that the controller passes to buildkitd, at most 64 KiB, for settings such as registry mirrors. The controller writes its own entry for the cache registry host, and that entry replaces any entry the pool sets for the same host.

## More examples

The [examples directory](https://github.com/smrt-devops/buildkit-controller/tree/main/examples) also holds:

- [pool-github-oidc.yaml](https://github.com/smrt-devops/buildkit-controller/blob/main/examples/pool-github-oidc.yaml) and [pool-gitlab-oidc.yaml](https://github.com/smrt-devops/buildkit-controller/blob/main/examples/pool-gitlab-oidc.yaml), access rules for GitHub Actions and GitLab CI;
- [claim-pod.yaml](https://github.com/smrt-devops/buildkit-controller/blob/main/examples/claim-pod.yaml), a `BuildKitClaim` and a pod that builds through it (see [In-cluster claims](../ci/in-cluster.md));
- [helm-values.yaml](https://github.com/smrt-devops/buildkit-controller/blob/main/examples/helm-values.yaml), [helm-values-tcp.yaml](https://github.com/smrt-devops/buildkit-controller/blob/main/examples/helm-values-tcp.yaml) and [helm-values-store-s3.yaml](https://github.com/smrt-devops/buildkit-controller/blob/main/examples/helm-values-store-s3.yaml), chart values with a pool;
- [grafana/](https://github.com/smrt-devops/buildkit-controller/tree/main/examples/grafana), the dashboards described on the [Dashboards](../operate/dashboards.md) page.

Every example with an `oidc` rule names the GitHub or GitLab issuer, so it needs that issuer in `auth.oidc`. Without it the pool reports `Degraded=True/UnknownIssuer`. Check a pool against the CRD with `kubectl apply --dry-run=server -f <file>`.
