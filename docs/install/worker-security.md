# Worker security

<!-- BRIEF
Reader: platform engineers and security reviewers.
Covers:
- The worker sandbox: rootless BuildKit, unconfined seccomp and AppArmor, the deny-by-default NetworkPolicy, what it
  allows (DNS, the cache registry), and that it needs an enforcing CNI (admonition).
- Egress: allowCIDRs and the protected ranges (full list including 64:ff9b::/96), allowHosts and permittedHosts.
- Untrusted builds: separate pools, tainted nodes, runtimeClassName, no shared cache writes.
Sources moved below: docs/operations.md:34-70 (Worker egress, Named hosts), :81-91 (Running untrusted builds).
Docs audit rows: docs/operations.md:36-44 (64:ff9b::/96 missing), helm/buildkit-controller/templates/NOTES.txt:165,
docs/architecture.md:55 ("Workers have no volumes" is wrong, also in README.md and SECURITY.md).
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from docs/operations.md:34-70. -->

## Worker egress

A pool's `spec.network.egress.allowCIDRs` opens ranges such as a private registry or proxy to its workers. The controller refuses an entry that overlaps a protected range, any range in `workerNetwork.clusterCIDRs` or `workerNetwork.extraDeniedCIDRs`, or is 0.0.0.0/0 or ::/0. The protected ranges are:

- link-local, 169.254.0.0/16 and fe80::/10, which holds the IPv4 metadata endpoint of AWS, GCE, Azure and Oracle;
- loopback, 127.0.0.0/8 and ::1;
- the Azure wire server, 168.63.129.16;
- metadata endpoints outside link-local: Alibaba 100.100.100.200 and the IPv6 endpoints of AWS (`fd00:ec2::254`), GCE (`fd20:ce::254`), Akamai (`fd00:a9fe:a9fe::1`), Oracle (`fd00:c1::a9fe:a9fe`) and Scaleway (`fd00:42::42`);
- 64:ff9b:1::/48, the local-use NAT64 prefix.

Every pool's NetworkPolicy denies the protected ranges other than loopback, whatever `workerNetwork.deniedCIDRs` says. The list does not cover every provider's metadata endpoint. If your cloud serves metadata from another address, add it to `workerNetwork.extraDeniedCIDRs`. To deny more, add to `extraDeniedCIDRs` rather than replacing `deniedCIDRs`, because Helm replaces a list you set.

Overlap means either range holds the other. An IPv4-mapped IPv6 entry (`::ffff:a.b.c.d`) and an entry in the NAT64 well-known prefix 64:ff9b::/96 count as the IPv4 range they reach.

When `workerNetwork.clusterCIDRs` holds no range of an entry's family, the controller cannot tell cluster addresses from others. It then also refuses an IPv6 entry, and an IPv4 entry that overlaps `workerNetwork.deniedCIDRs` (the private ranges by default). List the cluster's ranges in `clusterCIDRs`, or permit the entry in `permittedCIDRs`.

A refused entry makes the pool report `Ready=False/InvalidSpec` naming the entry. The pool gets no new pods or allocations. The controller still applies its NetworkPolicy, without the refused entries, so a policy that an older spec or config opened wider is narrowed. NetworkPolicy applies to running pods at once: warm pods and running builds lose the refused ranges, and the builds keep running. The same happens when an operator adds a range to `clusterCIDRs` or `extraDeniedCIDRs`, or removes one from `permittedCIDRs`, once the controller restarts with the new config. The controller applies its NetworkPolicy again before every pass that creates pods and every 5 minutes, so a new pod never starts under a policy that someone deleted or edited, and running pods get it back within 5 minutes. The worker ServiceAccount comes back the same way, and the CA bundle ConfigMap every 5 minutes.

List the pod, service and node ranges of the cluster in `workerNetwork.clusterCIDRs` so no pool can open them. To let pools open one of these ranges anyway, for example a NodeLocal DNSCache address or an in-cluster proxy's service IP, list it in `workerNetwork.permittedCIDRs`. An entry passes only when one permitted range holds all of it, so permit the narrowest range that works. `permittedCIDRs` never permits 0.0.0.0/0 or ::/0, and the controller refuses to start with either in the list.

### Named hosts

A pool's `spec.network.egress.allowHosts` lists hosts its workers may reach by name, each `<dns-name>` or `<dns-name>:<port>` (port 443 when left out), at most 16. Use it for a private registry or proxy whose addresses you cannot pin, such as a VPC endpoint or a load balancer. Names are lowercase, with no wildcard and no IP address. The controller looks each name up as an absolute name, so the controller pod's DNS search path never applies: `registry.corp` means that name, never `registry.corp.svc.cluster.local`. Write an in-cluster Service with its full name, such as `registry.corp.svc.cluster.local`.

The leader resolves every name of every pool with the controller pod's resolver every 30 seconds and in each pass of the pool. Each name gets one egress rule: TCP on its port to at most 16 of its addresses, as `/32` and `/128` blocks, sorted. A change of address reaches the policy of every pool that lists the name within 30 seconds, whichever pool's pass noticed it first, and NetworkPolicy applies to running pods at once. A name behind a large or fast-rotating set of addresses, such as a public object store, does not fit. Its traffic leaves through the internet rule instead.

The controller checks each address the way it checks an `allowCIDRs` entry, with one difference: the operator's consent is per name, in `workerNetwork.permittedHosts`, not per range.

- A link-local, loopback, metadata, NAT64 local-use or unspecified address is never opened, whatever `permittedHosts` says.
- An address inside `workerNetwork.clusterCIDRs` or `workerNetwork.extraDeniedCIDRs` is opened only when `permittedHosts` lists the name exactly. Without that check a pool could name the API server's Service.
- While `clusterCIDRs` holds no range of an address's family, an IPv6 address, or an IPv4 address inside `deniedCIDRs`, also needs the name in `permittedHosts`.
- Other addresses need no permission.

An IPv4-mapped address counts as the IPv4 address. `permittedCIDRs` does not apply to `allowHosts`.

A name that fails to resolve keeps its last known addresses in the policy, and the pool reports `Degraded=True/UnresolvedHost`. A name whose known addresses are all refused gets no rule, and the pool reports `Degraded=True/HostNotPermitted`. In both cases the pool stays Ready. Known addresses belong to one leadership term. Each term starts with none, after a restart or failover and also when a replica leads again, so a name that does not resolve at the start of a term has no rule until it does. A replica never applies addresses it learnt in an earlier term.


<!-- Moved from docs/operations.md:81-91. -->

## Running untrusted builds

A build step is code that the caller chose, and it runs in the worker pod. The controller starts rootless buildkitd as user 1000, but with the seccomp and AppArmor profiles set to `Unconfined` and with `--oci-worker-no-process-sandbox`, which rootless BuildKit needs here. So every `RUN` step reaches the node's kernel through an unfiltered system call interface, and build steps share buildkitd's process namespace. On a node that also runs other workloads, a kernel bug in that interface is a way out of the pod. The NetworkPolicy limits what a build can reach over the network. It does not limit the kernel. The worker container drops `NET_RAW` and keeps the other default capabilities, which build steps need inside buildkitd's user namespace. A pod has no process limit of its own, so set the kubelet's `podPidsLimit` on the nodes that run workers to stop a fork bomb.

Pull requests from forks are the usual case of untrusted code. The build cache already keeps them from poisoning it: a build the pool does not trust (a `pull_request` event by default, see [Cache trust](build-cache.md#cache-trust)) reads its repository's shared cache and never writes it. It writes only a branch cache of its own, which no trusted build reads. That protects the cache, not the node. For the node, do one or both of the following:

- Run the workers on nodes that run nothing else. Taint a node group, then select and tolerate it in the pool template (`spec.template.spec.nodeSelector` and `tolerations`, as in [pool-template.yaml](../../examples/pool-template.yaml)). Keep the pool for untrusted builds separate from the pool for trusted ones, and admit fork pull requests only to the former through its access rules.
- Set `spec.template.spec.runtimeClassName` in the pool to a sandboxed runtime class, such as gVisor or Kata. The controller copies the field onto the worker pods and changes nothing else for it. It does not check that the runtime supports rootless BuildKit with these settings, so run a representative build on the class before you rely on it.

Either way, give an untrusted pool no registry credentials, no write access to the shared cache (leave out `spec.workers.cache.writers` entries that match it) and no secrets that a trusted build also uses, and keep it in a namespace of its own (see [Who may write a pool](authentication.md#who-may-write-a-pool)).

