# Worker security

A build step is code that the caller chose, and it runs in a worker pod. This page describes what limits that code, and how to tighten the limits for builds you do not trust. The threat model as a whole is in the [Security model](../explanation/security-model.md).

## The worker sandbox

The controller starts rootless buildkitd as user 1000, with these settings, which rootless BuildKit needs:

- seccomp and AppArmor profiles set to `Unconfined`;
- `--oci-worker-no-process-sandbox`, so build steps share buildkitd's process namespace;
- the container drops `NET_RAW` and keeps the other default capabilities, which build steps need inside buildkitd's user namespace;
- no ServiceAccount token is mounted, and there are no host namespaces.

Workers have no persistent volume. The BuildKit state is an `emptyDir` that goes away with the pod, and the controller mounts the worker's certificates from a Secret. A pool template may add `configMap`, `secret`, `emptyDir` and `projected` volumes.

Each pool gets a NetworkPolicy, `<pool>-buildkit-worker`, that selects its workers and denies everything it does not list:

- Ingress: only the controller pods, on the BuildKit port 1234.
- Egress to DNS: UDP and TCP port 53 to the pods with `workerNetwork.dns.podLabels` in `workerNetwork.dns.namespace` (kube-dns in `kube-system` by default), and to `workerNetwork.dns.cidrs`.
- Egress to the cache registry, on its port, when the cache is on.
- Egress to the internet, when `spec.network.egress.internet` is `Allow` (the default): every address except `workerNetwork.deniedCIDRs`, `extraDeniedCIDRs` and `clusterCIDRs`. IPv6 opens only once `clusterCIDRs` holds an IPv6 range.
- Egress to the pool's `allowCIDRs` and `allowHosts`, described below.

> [!WARNING]
> The NetworkPolicy is the sandbox. On a CNI that does not enforce NetworkPolicy, such as kindnet or the default EKS VPC CNI, a build reaches every pod and the cloud metadata endpoint, and the pool still reports `Ready`. Check your CNI as the [requirements](requirements.md#a-cni-that-enforces-networkpolicy) show before you run untrusted builds.

The controller applies the NetworkPolicy and the worker ServiceAccount again before every pass that creates pods and every 5 minutes, and the CA bundle ConfigMap every 5 minutes. A new pod never starts under a policy that someone deleted or edited, and running pods get the policy back within 5 minutes.

## Worker egress

A pool's `spec.network.egress.allowCIDRs` opens ranges, such as a private registry or a proxy, to its workers. It applies under `internet: Allow` too, because the internet rule leaves out the denied ranges. The controller refuses an entry that:

- is `0.0.0.0/0`, `::/0` or `64:ff9b::/96` (the NAT64 well-known prefix, which reaches every IPv4 address);
- overlaps a protected range;
- overlaps a range in `workerNetwork.clusterCIDRs` or `workerNetwork.extraDeniedCIDRs`,

unless one range in `workerNetwork.permittedCIDRs` holds the whole entry. Overlap means either range holds the other. An entry inside `::ffff:0:0/96` (IPv4-mapped) or `64:ff9b::/96` counts as the IPv4 range it reaches.

The protected ranges are:

- link-local, 169.254.0.0/16 and fe80::/10, which holds the IPv4 metadata endpoint of AWS, GCE, Azure and Oracle;
- loopback, 127.0.0.0/8 and ::1;
- the Azure wire server, 168.63.129.16;
- metadata endpoints outside link-local: Alibaba 100.100.100.200, and the IPv6 endpoints of AWS (`fd00:ec2::254`), GCE (`fd20:ce::254`), Akamai (`fd00:a9fe:a9fe::1`), Oracle (`fd00:c1::a9fe:a9fe`) and Scaleway (`fd00:42::42`);
- 64:ff9b:1::/48, the local-use NAT64 prefix.

Every pool's internet rule leaves out the protected ranges other than loopback, plus 64:ff9b::/96, whatever `workerNetwork.deniedCIDRs` says. The list does not cover every provider's metadata endpoint. If your cloud serves metadata from another address, add it to `workerNetwork.extraDeniedCIDRs`. Add ranges there rather than replacing `deniedCIDRs`, because Helm replaces a list you set.

When `workerNetwork.clusterCIDRs` holds no range of an entry's family, the controller cannot tell cluster addresses from others. It then also refuses every IPv6 entry, and every IPv4 entry that overlaps `workerNetwork.deniedCIDRs` (the private ranges by default). List the cluster's ranges in `clusterCIDRs`, or permit the entry in `permittedCIDRs`.

List the pod, service and node ranges of the cluster in `workerNetwork.clusterCIDRs`, so no pool can open them. To let pools open one of them anyway, for example a NodeLocal DNSCache address or an in-cluster proxy's Service IP, list it in `workerNetwork.permittedCIDRs`. Permit the narrowest range that works. The controller refuses to start with `0.0.0.0/0` or `::/0` in `permittedCIDRs`.

### When an entry is refused

A refused entry makes the pool report `Ready=False/InvalidSpec`, naming the entry. The pool gets no new pods or allocations. The controller still applies the pool's NetworkPolicy, without the refused entries, so a policy that an older spec or config opened wider is narrowed. NetworkPolicy applies to running pods at once: warm pods and running builds lose the refused ranges, and the builds keep running.

The same happens when an operator adds a range to `clusterCIDRs` or `extraDeniedCIDRs`, or removes one from `permittedCIDRs`, once the controller restarts with the new config.

### Named hosts

A pool's `spec.network.egress.allowHosts` lists up to 16 hosts its workers may reach by name, each `<dns-name>` or `<dns-name>:<port>` (port 443 when left out). Use it for a private registry or proxy whose addresses you cannot pin, such as a VPC endpoint or a load balancer. Names are lowercase, with no wildcard and no IP address.

The controller looks each name up as an absolute name, so the controller pod's DNS search path never applies: `registry.corp` means that name, never `registry.corp.svc.cluster.local`. Write an in-cluster Service with its full name, such as `registry.corp.svc.cluster.local`.

The leader resolves every name of every pool with the controller pod's resolver every 30 seconds, and in each pass of the pool. Each name gets one egress rule: TCP on its port to at most 16 of its addresses, as `/32` and `/128` blocks. A change of address reaches the policy of every pool that lists the name within 30 seconds. A name behind a large or fast-changing set of addresses, such as a public object store, does not fit in 16 addresses. Its traffic leaves through the internet rule instead, or not at all under `internet: Deny`.

The controller checks each address as it checks an `allowCIDRs` entry, except that the operator permits a name, in `workerNetwork.permittedHosts`, not a range:

- A link-local, loopback, metadata, NAT64 local-use or unspecified address is never opened, whatever `permittedHosts` says.
- An address inside `workerNetwork.clusterCIDRs` or `workerNetwork.extraDeniedCIDRs` is opened only when `permittedHosts` lists the name exactly. Without that check a pool could name the API server's Service.
- While `clusterCIDRs` holds no range of an address's family, an IPv6 address, or an IPv4 address inside `deniedCIDRs`, also needs the name in `permittedHosts`.
- Other addresses need no permission.

An IPv4-mapped address counts as the IPv4 address. `permittedCIDRs` does not apply to `allowHosts`.

A name that fails to resolve keeps its last known addresses in the policy, and the pool reports `Degraded=True/UnresolvedHost`. A name whose known addresses are all refused gets no rule, and the pool reports `Degraded=True/HostNotPermitted`. In both cases the pool stays `Ready`.

Known addresses belong to one leadership term. Each term starts with none, after a restart or a failover and also when a replica leads again. A name that does not resolve at the start of a term has no rule until it does. A replica never applies addresses it learnt in an earlier term.

## Running untrusted builds

With unconfined seccomp, every `RUN` step reaches the node's kernel through an unfiltered system call interface. On a node that also runs other workloads, a kernel bug in that interface is a way out of the pod. The NetworkPolicy limits what a build can reach over the network. It does not limit the kernel. A pod also has no process limit of its own, so set the kubelet's `podPidsLimit` on the nodes that run workers to stop a fork bomb.

Pull requests from forks are the usual case of untrusted code. The build cache already keeps them from poisoning it: a build the pool does not trust reads its repository's shared cache and never writes it. It writes only a branch cache of its own, which no trusted build reads (see [Cache trust](build-cache.md#cache-trust)). That protects the cache, not the node. For the node, do one or both of the following:

- Run the workers on nodes that run nothing else. Taint a node group, then select and tolerate it in the pool template (`spec.template.spec.nodeSelector` and `tolerations`, as in [Designing pools](pools.md#the-pod-template)). Keep the pool for untrusted builds apart from the pool for trusted ones, and admit fork pull requests only to the former through its access rules.
- Set `spec.template.spec.runtimeClassName` to a sandboxed runtime class, such as gVisor or Kata. The controller copies the field onto the worker pods and changes nothing else for it. It does not check that the runtime supports rootless BuildKit with these settings, so run a representative build on the class before you rely on it.

Either way, give an untrusted pool no registry credentials, no write access to the shared cache (leave out `spec.workers.cache.writers` entries that match it), and no Secrets that a trusted build also uses. Keep it in a namespace of its own (see [Who may write a pool](authentication.md#who-may-write-a-pool)).
