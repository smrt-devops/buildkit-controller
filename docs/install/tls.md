# TLS and certificates

<!-- BRIEF
Reader: platform engineers and security reviewers.
Covers:
- The API and edge serving certificates: self-issued by default, or edge.tls.secretName (cert-manager example),
  the SANs they need (edge.serverName, edge.extraNames, the allocation domain).
- The two CAs (client CA, internal CA), what each signs, the CA bundle ConfigMap and how clients get it (BK_CA, API_CA).
- What certificate a client sees in each exposure mode (Gateway terminate, passthrough, LoadBalancer).
- Certificate lifetimes from reference/conditions-and-labels.md (generated), and a link to operate/lifecycle.md for rotation.
No text moved here yet. Sources to draw from: docs/architecture.md:90-93 (Two CAs, now in explanation/security-model.md),
docs/quickstart.md:158-167 (now in get-started/first-build.md), docs/ci/README.md:22-29 (now in ci/github-actions.md),
docs/operations.md:207-228 (CA rotation, now in operate/lifecycle.md), helm/buildkit-controller/values.yaml edge.tls.
Docs audit rows: docs/architecture.md:96 (worker certificate lifetime), docs/operations.md:208, :213, :216 (Secret name
depends on fullname), SECURITY.md:24.
Old line numbers refer to commit 7d3a2a5.
-->
