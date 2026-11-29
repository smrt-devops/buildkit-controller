# GitOps and air-gapped installs

<!-- BRIEF
Reader: platform engineers installing with Argo CD, Flux or helm template, or without internet access.
Covers:
- helm template and GitOps tools: --api-versions for the Gateway API kinds, the lookup guards that are skipped,
  applying crds/ yourself, the CRD guard.
- Air-gapped: mirroring the controller and BuildKit images (and their digests), image overrides in the chart and in
  the pool template, the chart from a mirrored OCI registry, the Action from a mirror.
No text moved here yet. Sources to draw from: helm/buildkit-controller/README.md:52-53 and :184-188 (now in
install/exposure.md), helm/buildkit-controller/templates/_helpers.tpl (crdGuard, lookups), values.yaml image keys.
Docs audit rows: helm/buildkit-controller/README.md:52-53, 184-188.
Old line numbers refer to commit 7d3a2a5.
-->
