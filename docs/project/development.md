# Development

<!-- BRIEF
Reader: contributors changing the code.
Covers: the xtask tasks (generate the table from the clap doc comments, cargo xtask --help), the kind suites and when
to run them, the generated files and how to regenerate them, how-tos for common changes (a CRD field, a metric,
a chart value).
Sources moved below: helm/buildkit-controller/README.md:318-324 (Tests). CONTRIBUTING.md holds the current xtask table.
Docs audit rows: CONTRIBUTING.md:38, CONTRIBUTING.md:41.
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from helm/buildkit-controller/README.md:318-324. -->

## Tests

`cargo xtask helm-test` lints and compares `helm template` output with the
goldens in `xtask/fixtures/helm-test` (`--update` rewrites them) and checks that
invalid values are rejected. `cargo xtask helm-verify` installs the chart on a
throwaway kind cluster in LoadBalancer mode and applies a pool after the
controller is Ready. `cargo xtask e2e` runs the Gateway exposure on Envoy Gateway.
