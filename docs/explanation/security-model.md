# Security model

This page is for security reviewers. It lists who the controller trusts, the boundaries between them, what the controller enforces at each one, and what the operator must configure. To report a vulnerability, see the [Security policy](../project/security.md).

## Threat model

The controller runs code that its callers choose. Every build step is untrusted input that runs in a worker pod. The design assumes:

- A CI caller may be hostile. It may hold a valid token for a pool and try to reach another caller's worker, release another caller's allocation, read or poison another repository's cache, or exhaust the pool.
- A build may be hostile. It may try to reach the cluster network, the cloud metadata endpoint, other workers, the controller, or the node's kernel.
- A network attacker may sit between the client and the controller, or run a gateway that terminates TLS.
- Anyone on the internet can reach the API and, with a `tcp://` endpoint, the edge.

The controller does not defend against a cluster administrator, a node compromise, or anyone who can create pods or read Secrets in the controller's namespace.

## Trust boundaries

| Party | Trusted with | Not trusted with |
|---|---|---|
| CI caller | Its own allocations, for their TTL | Any other caller's allocation, worker or cache scope |
| Build step | Its own worker pod for one allocation | The cluster network, other pods, the shared cache unless the pool trusts the caller |
| Pool author | Everything a pod creator in that namespace can do | The controller's namespace and its CA Secret |
| Gateway | Routing and the outer TLS | The client certificate, the build bytes, the allocation's private key |
| Worker | Its own serving certificate and registry client certificate | Any other worker, the edge's identity, any buildkitd |
| Cache registry | Storing layers | Deciding who a worker is from anything but its certificate and live pod |
| Controller replica | Both CA keys | Nothing: a compromised replica is a compromise of both CAs |

## Callers and access

Callers authenticate with an OIDC token from an issuer in `auth.oidc`, or with a Kubernetes ServiceAccount token that the controller checks with a TokenReview. OIDC tokens are checked against the issuer's keys, the configured audiences and their expiry, and unsigned or HMAC tokens are refused. A ServiceAccount token must carry an audience in `auth.serviceAccount.audiences`. The controller refuses to start if that list holds the API server's own audience, so a pod's default token never authenticates.

A pool's `spec.access.rules` then decides who may use it. An empty list denies everyone. A caller that no rule admits gets `404 pool_not_found`, the same answer as for a pool that does not exist, so callers cannot probe for pools. A request for another caller's allocation, by id or by public key, gets `404 not_found`, and a lookup by id waits as long as one for an unknown id.

Unauthenticated load is bounded. The API caps connections per replica and per client address, closes a connection that sends no TLS ClientHello within 2 seconds, and evicts idle connections first when full. TokenReview calls are capped per replica and per client address, so forged ServiceAccount tokens from one address cannot use up the whole budget. One owner may hold at most 256 open claims in one pool. The limits are in the [Helm values](../reference/helm-values.md#api).

## Allocation owner

Every allocation records its caller as the owner, and only the same owner can read or release it. The owner strings are:

- A ServiceAccount: `sa:<namespace>/<name>`, plus `#pod=<uid>` when the token is bound to a pod, so pods that share a ServiceAccount are different owners.
- An in-cluster claim: `claim:<namespace>/<name>#<uid>`.
- An OIDC caller: `oidc:<iss>#<sub>`, then each of the run claims `run_id`, `run_attempt`, `job_workflow_ref` and `pipeline_id` that the token carries, as `#run_id=<value>` and so on. `%` and `#` in the issuer, the `sub` and each value are percent-encoded, so no `sub` can imitate another caller's owner. An owner longer than 1024 bytes is folded to `oidc:<iss>#%sha256=<hex>`, which is the same for every token of the run.

GitHub Actions tokens carry the first three run claims and GitLab tokens carry `pipeline_id`. Without them, every run of one repository and ref, and every `pull_request` run, would share one `sub` and so one owner.

The owner is per run attempt, not per job. All jobs of one GitHub attempt, such as the legs of a matrix, share an owner, and any of them can release another's allocation if it learns the id. The controller treats the jobs of one run as one trust domain. A re-run attempt is a different owner and cannot release the earlier attempt's worker. That worker ends at its TTL or the pool's idle timeout.

The API writes a claim's owner in the controller's own namespace, and the leader honours a written owner only there. Tenants have no write access to that namespace, so a tenant cannot create a claim that poses as a CI identity. Elsewhere a claim's owner is always the claim itself.

## Two CAs

The CA Secret `<fullname>-ca` (`buildkit-controller-ca` by default), in the controller's namespace, holds two CAs, each valid for 7305 days.

- The client CA signs the allocation certificates, the controller's self-issued API and edge serving certificate, and each worker's registry client certificate.
- The internal CA signs the worker serving certificates, the cache registry's serving certificate and the client certificate the edge presents to workers.

buildkitd trusts only the internal CA, so an allocation certificate cannot open a connection to a worker. The edge requires a client CA certificate with the clientAuth usage and exactly one URI SAN that names an allocation, so a worker's registry certificate (a DNS SAN) and a serving certificate are refused. The registry accepts only a worker's registry certificate.

An allocation certificate ends exactly at the allocation's expiry, at most `maxTTL` (24 hours by default). The client generates the key pair and sends only the public key, so the private key never leaves the CI job. A claim created without a public key is the exception: the leader generates its key and writes it to the Secret `<claim>-buildkit` in the claim's namespace.

The leader creates the CAs and repairs them. If the CA Secret goes missing or cannot be parsed, it saves a copy as `<fullname>-ca-replaced-<timestamp>`, and creates new CAs. New allocations then go only to workers issued under the new internal CA, and the pool reports `Degraded=True/CAReplaced` while older workers remain. [Certificate lifetimes and timers](../reference/conditions-and-labels.md#certificate-lifetimes-and-timers) lists every lifetime.

## Worker identity

Each worker pod has its own serving certificate from the internal CA, valid for 30 days. Its only name is `<nonce>.<pod>.<pool>.<namespace>.worker.buildkit.internal`, where `<pod>` is the slot name `<pool>-<slot>` and `<nonce>` is 16 random hex characters chosen before the pod is created and stored on it. Slot names are reused, so the nonce tells two pods of one slot apart.

The edge dials the worker by the name of the pod it found for the allocation. Any other pod, including an earlier pod of the same slot or a pod that took over a deleted pod's IP, holds a certificate for another name, so the handshake fails. A connection cannot be steered to the wrong worker.

A worker certificate is never renewed. The leader binds an allocation only to a pod whose certificate outlasts the allocation by at least 5 minutes, and retires a free pod with less than 25 hours left.

The pod is created before its Secret, and the Secret names the pod as its owner, so the garbage collector deletes the worker's private key with the pod and no other object owns it.

## Workers

Each worker serves one allocation and is then deleted. Nothing a build leaves in the pod reaches another build. The buildkitd state directory is an `emptyDir` that goes with the pod. A pool template may add `configMap`, `secret`, `emptyDir` and `projected` volumes, but no persistent volume.

The controller owns the security-relevant parts of the pod. The template schema has no fields for the security context or the command, and the API server rejects template labels and annotations under the controller's keys, volumes named `certs` or `state`, and mounts under the controller's paths. The pod runs rootless buildkitd as user 1000, `privileged: false`, with `NET_RAW` dropped, its own ServiceAccount, and no ServiceAccount token mounted.

Rootless BuildKit needs seccomp and AppArmor set to `Unconfined` and no process sandbox, so every `RUN` step reaches the node's kernel through an unfiltered system call interface. The pool namespace must therefore admit privileged pods under Pod Security Admission.

Each pool gets a NetworkPolicy. Ingress is allowed only from controller pods in the controller's namespace, on the buildkitd port. Egress is allowed to cluster DNS, the cache registry, the hosts and ranges the pool opens, and, unless `spec.network.egress.internet` is `Deny`, the internet minus `workerNetwork.deniedCIDRs`. Link-local, cloud metadata and NAT64 local-use ranges are always denied. The leader applies the policy again every 5 minutes and before it creates pods, so a deleted or edited policy comes back. [Worker security](../install/worker-security.md) covers egress in detail.

## Edge and tunnel

All traffic to a worker goes through the edge. The edge accepts TLS 1.3 only, with no session resumption, so every connection goes through full certificate verification. It then checks that the certificate's pod still exists, belongs to the named pool, holds this allocation, is unexpired and running. It closes open connections when the allocation is released or expires, or when the pod goes away.

Behind a gateway that terminates TLS, the client runs the edge handshake inside a WebSocket on the API route. The gateway sees only the inner TLS, never the client certificate or the build bytes. The GitHub Action's forwarder listens on `127.0.0.1` and holds neither the token nor the private key.

## Cache registry

Only worker pods reach the cache registry, and mTLS is the boundary. A NetworkPolicy adds a second layer, but its label selector can be matched by any pod in a pool namespace, so it is not relied on. The registry checks the worker's registry certificate, finds the calling pod and its live allocation, and from that pod's annotations allows:

- a pull from the allocation's own cache scope, and from its branch scope if it has one;
- a push to the shared scope only for a trusted allocation, or to its own branch scope for an untrusted one.

A build cannot read or write another scope's cache, whatever `--cache-to` it passes. Builds from events that can run fork code never write the shared cache, whatever the pool's `writers` say, and a branch cache is never read by a trusted build, so an untrusted build cannot poison the cache a protected branch reads. [Concepts](../concepts.md#build-cache) defines the tiers, and [Cache trust lists](../reference/conditions-and-labels.md#cache-trust-lists) lists the events.

The registry bounds stored bytes, uploads and index entries, and answers `429` when a push would pass its budget, so one writer cannot fill the volume.

## The controller itself

The controller and the registry run as non-root (UID 65532) with a read-only root filesystem, all capabilities dropped and the RuntimeDefault seccomp profile. With `watchNamespaces` set, the controller can write only in those namespaces, its own namespace and `claims.namespaces`. It ignores a pool in its own namespace, so no pool can mount the CA Secret. Tokens, private keys, certificates and Secret data are never logged.

## What the operator is responsible for

The controller cannot enforce these. Each one is a setting or a policy outside it.

> [!WARNING]
> Worker isolation depends on a CNI that enforces NetworkPolicy, such as Calico, Cilium, or the AWS VPC CNI with network policy on. On a CNI that ignores NetworkPolicy, such as kindnet or the default EKS VPC CNI, a build can reach every pod in the cluster and the cloud metadata endpoint, and pools still report Ready.

- List `watchNamespaces`. Left empty, the controller gets a ClusterRole that can create, patch and delete pods, create Secrets, and create and patch ServiceAccounts and NetworkPolicies in every namespace, `kube-system` included. The controller faces the internet, so a compromise of it would then reach the whole cluster.
- Restrict access to the CA Secret `<fullname>-ca` in the controller's namespace. It holds both CA keys. Grant `get` on Secrets there to nobody else, and let no one create pods or claims there. Treat a compromise of any controller replica as a compromise of both CAs and rotate them ([Lifecycle and maintenance](../operate/lifecycle.md)). Rotate the CAs before they expire.
- Decide who may write pools. A pool author can do anything a pod creator in that namespace can, and the access rules they write decide who may build. Limit `create` and `update` on `BuildKitPool` with RBAC ([Authentication and access rules](../install/authentication.md)).
- Write narrow access rules. A claim pattern such as `repository_owner: "*"` admits every GitHub organization. Match the organization or repository by its numeric id (`repository_owner_id`, `repository_id`), because names can be registered again.
- Decide who may write the cache. By default, pushes, schedules and manual runs on a protected ref, ServiceAccounts and claims write the shared cache, and everything else only reads it. `spec.workers.cache.writers` and `spec.workers.cache.scope: pool` widen that. Widen them only for callers you trust equally, because a trusted build can plant what other builds of the same cache then read. Anyone who can patch pods in a pool namespace can change a worker's cache annotations, and so can write any cache of that pool.
- Keep untrusted builds, such as fork pull requests, in their own pool on dedicated tainted nodes, or give that pool a sandboxed `runtimeClassName` such as gVisor or Kata. Set the kubelet's `podPidsLimit` on worker nodes ([Worker security](../install/worker-security.md)).
- Label each pool namespace `pod-security.kubernetes.io/enforce=privileged`, give each pool its own namespace, and run nothing else there.
- Open only the egress builds need. `spec.network.egress.allowCIDRs` and `allowHosts` re-open ranges and names. List the cluster's pod, service and node ranges in `workerNetwork.clusterCIDRs` so no pool can open them, and add any other metadata address your cloud uses to `workerNetwork.extraDeniedCIDRs`.
- Keep the ops port (8080, `metrics.port`) off the internet. It serves `/metrics`, `/healthz` and `/readyz` with no authentication. Restrict it with a NetworkPolicy and never route it through a gateway.
- Keep `claims.namespaces` short. Each listed namespace gives the controller `create` and `delete` on every Secret in it. It cannot read them, and it deletes only the Secrets it created for claims, by uid.
- Apply the chart's CRDs before every upgrade. From this release on, `helm upgrade` refuses a CRD older than 0.4.0 (the 0.5.0 chart only refuses one older than 0.2.0), but the API server silently drops fields an older CRD lacks, and a dropped `exclude` would widen an access rule ([Upgrade](../install/upgrade.md)).
- Trust the API certificate correctly in clients. Pass a CA only when the API certificate is not publicly trusted, and never turn verification off.
