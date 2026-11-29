# Concepts

<!-- BRIEF
Reader: everyone, before the install and CI pages. Short definitions, no procedures.
Covers, one short section each, then a glossary table:
- Pool (BuildKitPool), allocation, claim (BuildKitClaim), worker pod and its states (use one vocabulary:
  warm, starting, allocated, draining, as the metrics do), the edge, the tunnel against a tcp:// endpoint,
  the leader, the cache registry and its trust tiers (shared, branch, read only).
- Link each term to the page that configures it and to its reference page.
Sources moved below: docs/architecture.md:22-28 (Two CRDs), docs/architecture.md:53-58 (Pods are the workers).
Docs audit rows: docs/architecture.md:55 (pod states free/allocated/draining against the metrics' names;
"Workers have no volumes" is wrong; "The API server rejects a template that sets those" is imprecise),
review-docs "Duplication and structure" last bullet (vocabulary differs between pages).
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from docs/architecture.md:22-28. -->

## Two CRDs

- `BuildKitPool` (`buildkit.smrt-devops.net/v1alpha1`, namespaced, short name `bkp`) declares platforms, a pod template, scaling bounds and schedule, allocation TTLs and queue limits, egress rules, cache settings and access rules. One install serves any number of pools, like ARC runner scale sets. The field reference is the generated CRD, [buildkitpools.yaml](../helm/buildkit-controller/crds/buildkitpools.yaml), and `kubectl explain bkp.spec` prints the same descriptions.
- `BuildKitClaim` (short name `bkc`) is one request for one worker. Every allocation is a claim, whether it comes from CI over HTTP or from a pipeline in the cluster. See [BuildKitClaim](ci/in-cluster.md#buildkitclaim).

There is no worker CRD and no cache CRD.


<!-- Moved from docs/architecture.md:53-58. -->

## Pods are the workers

The reconciler creates plain pods named `<pool>-<slot>` and owns them by label. A pod is `free`, `allocated` or `draining`. Retiring a pod is a patch, followed by deletion. The reconciler force-deletes any owned pod that is still terminating 2 minutes after its grace period ended. The pod template is yours, but the controller owns the security context, TLS mounts, command and labels. The API server rejects a template that sets those. Workers have no volumes: the buildkitd state directory is an `emptyDir` that goes away with the pod.

A new pod is created before its worker Secret, and the Secret is created with the pod as its owner, so the garbage collector deletes it with the pod and no other object ever owns a worker's private key. A pod whose Secret was never created cannot mount it, never becomes ready, and is retired at `startTimeout`. When the answer to a pod create is lost, the controller reads the pod back and creates the Secret only if the pod exists.

