# Workflows

CI stays small so it fits on free GitHub runners. The full kind sweep, the soak and the perf rig run locally when a release is cut.

- `rust.yml` (Rust): on every pull request and push to main. Jobs `fmt`, `clippy`, `test`, `deny` (`cargo deny check`) and `chart` (`cargo xtask crdgen --check` and `cargo xtask helm-test` with a checksum-pinned helm).
- `e2e.yml` (E2E): on every pull request and push to main. Job `e2e` runs `cargo xtask kind-all --only e2e`: one kind cluster and one end-to-end build through the chart on the `tcp://` path (TLS passthrough), with the suite log kept as an artifact. CI does not run `cargo xtask tunnel-verify`, which covers the default tunnel setup. It is part of the full sweep that a maintainer runs before a release. Job `examples` dry-runs `examples/` against the CRDs on a kind cluster.
- `action.yml` (Action): on pushes to main and on pull requests that touch `action/`, `docs/ci/` or the workflow. Tests the JavaScript GitHub Action, checks `action/action.yml` as YAML, and runs shellcheck on `docs/ci/*.sh`.
- `docs.yml` (Docs): builds the documentation site (`cargo xtask docs`) on every pull request, which fails on a broken link, anchor, include or redirect. On pushes to main and after each Release run, it builds main, downloads the docs asset of every release and deploys the versioned site to GitHub Pages (`/main/`, `/vX.Y.Z/`, `/latest/`). Deploys queue and are never cancelled midway. Run it by hand with the `backfill` input to build an old release's docs with its own xtask and attach them (only v0.5.0 needs it). See [Documentation](../../docs/project/docs.md#the-versioned-site).
- `release.yml` (Release): on `vX.Y.Z` tags. It gates on the tag commit, builds the book, the images and the chart, scans, signs and attests the images, and publishes the GitHub release with the chart and the docs tarball attached. The jobs and the steps a maintainer takes are in [Releasing](../../docs/project/releasing.md).

Rust, E2E and Action cancel their older in-progress run when a newer push or pull request update lands on the same ref. The release gate counts only successful runs on the tag commit, so a commit whose runs were cancelled must be rerun before it is tagged.

No workflow needs a repository secret beyond the built-in `GITHUB_TOKEN`. Every third-party action is pinned to a full commit SHA with its version in a comment, and Renovate keeps the pins current (see [RENOVATE.md](../RENOVATE.md)).

The release gate runs inside `release.yml`, the workflow it protects. A `v*` tag on a branch commit whose `release.yml` has no gate would get the same signing identity. The control that prevents this is the repository's tag ruleset, which restricts creating `v*` tags to administrators. Verifiers also check the signature against a tag push and check that the source commit is on `main`; see [Security](../../SECURITY.md#what-protects-releases).
