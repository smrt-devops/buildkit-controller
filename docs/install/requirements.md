# Requirements

<!-- BRIEF
Reader: platform engineers before an install. One checklist, each item with how to check it and what breaks without it.
Covers: Kubernetes 1.30 or later, a NetworkPolicy-enforcing CNI, the Pod Security Admission label per pool namespace,
one namespace per pool with no other NetworkPolicies, a default StorageClass (or cache.store.url), the Gateway API
version and a Gateway, the IPv6 and dual-stack clusterCIDRs, the Prometheus Operator CRD for the ServiceMonitor,
the client tools (kubectl, helm version).
Use an admonition for "a pool reports Ready while builds are not isolated".
Sources moved below: docs/quickstart.md:5-10, helm/buildkit-controller/README.md:207-227. README.md:17-25 holds a
third copy (leave it in README.md, which is trimmed later).
Docs audit rows: helm/buildkit-controller/templates/NOTES.txt:165, docs/quickstart.md:3, review-docs
"Duplication and structure" (Sandbox requirements in four places).
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from docs/quickstart.md:5-10. -->

## Requirements

- The cluster's CNI must enforce NetworkPolicy. The worker sandbox is a NetworkPolicy, and a CNI that ignores it, such as kindnet or the default EKS VPC CNI, lets a build reach every pod and the cloud metadata endpoint. The pool still reports Ready, so check your CNI before you run untrusted builds.
- Each pool namespace must admit privileged pods under Pod Security Admission, because rootless BuildKit needs unconfined seccomp and AppArmor. Step 1 sets the `pod-security.kubernetes.io/enforce=privileged` label. Without it the pool reports `Degraded` with reason `PodCreateFailed` and the PodSecurity error.
- Give each pool its own namespace, with no other workloads and no other NetworkPolicies. NetworkPolicies add up, so any other policy that selects the worker pods widens the sandbox.
- On an IPv6 or dual-stack cluster, list the IPv6 pod, service and node ranges in `workerNetwork.clusterCIDRs`, plus any IPv4 pod or node ranges outside RFC 1918 and 100.64.0.0/10. Until it holds an IPv6 range, workers get no IPv6 egress, and on an IPv6-only cluster every image pull fails while the pool reports Ready.

<!-- Moved from helm/buildkit-controller/README.md:207-227. -->

## Requirements

The build sandbox depends on these cluster settings. Without an enforcing CNI or the IPv6 cluster ranges, pools still report Ready while builds are not isolated or have no IPv6 egress. A Pod Security refusal shows as `Degraded` with reason `PodCreateFailed`.

- The cluster's CNI must enforce NetworkPolicy. The worker sandbox is a NetworkPolicy. kindnet
  and the default EKS VPC CNI ignore it, and on them a build reaches every pod and the cloud
  metadata endpoint.
- Each pool namespace must admit privileged pods under Pod Security Admission. Label it
  `pod-security.kubernetes.io/enforce=privileged`. Rootless BuildKit needs unconfined seccomp
  and AppArmor, which `baseline` and `restricted` refuse. Without the label the pool reports
  `Degraded` with reason `PodCreateFailed` and the PodSecurity error.
- Give each pool its own namespace, with no other workloads or NetworkPolicies, and never the
  release namespace, which holds the CA Secret. NetworkPolicies add up, so another policy that
  selects the worker pods widens the sandbox.
- List the cluster's IPv6 pod, service and node ranges in `workerNetwork.clusterCIDRs`, plus
  any IPv4 pod or node ranges outside RFC 1918 and 100.64.0.0/10. Until it holds an IPv6
  range, workers get no IPv6 egress, so on an IPv6-only cluster image pulls fail. Listing
  every pod, service and node range there also stops a pool's `allowCIDRs` from opening
  them; `workerNetwork.permittedCIDRs` lists the exceptions (see docs/operations.md, Worker
  egress). With the list empty, `helm install` prints a warning and the controller logs one at startup.

