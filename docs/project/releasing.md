# Releasing

Maintainers cut a release by pushing a `vX.Y.Z` tag. The Release workflow (`.github/workflows/release.yml`) does the rest. This page lists what to do before and after the tag, and what the workflow checks and publishes. [The workflows overview](../../.github/workflows/README.md) gives the shorter overview of every workflow.

## Cut a release

1. **Bump the version in one commit.** Change `version` in `Cargo.toml` and the four path-dependency pins in `crates/api/Cargo.toml`, `crates/server/Cargo.toml` and `xtask/Cargo.toml`. Run `cargo update -w`. Change `version` and `appVersion` in `helm/buildkit-controller/Chart.yaml`, then run `cargo xtask helm-test --update`. `cargo test` fails while `Chart.yaml` and `Cargo.toml` disagree. Move the version in the examples that pin a release: `git grep -n '<old version>' README.md helm/buildkit-controller/README.md helm/buildkit-controller/values.yaml docs/ci docs/get-started docs/install/install.md docs/install/gitops-and-air-gapped.md`, leaving upgrade notes and other history as they are.
2. **Move the changelog.** Put the `CHANGELOG.md` entries under a `## X.Y.Z` heading, and leave an empty `## Unreleased` heading above it. The docs build fails without either: a release's pages link to its own heading, and the pages of main link to `Unreleased`.
3. **Wait for CI on main.** Push the commit and wait for green push runs of Rust, E2E and Action on it. A newer push cancels an older run, so a commit whose runs were cancelled must be rerun before you tag it.
4. **Run the full sweep.** On that commit, run `cargo xtask kind-all`, which includes `tunnel-verify` for the default tunnel setup. CI does not run it. For a release that touches the edge or the certificates, also run `cargo xtask kind-all --only soak,perf`. For one that touches shutdown or draining, run `cargo xtask drain-verify --long`. See [Development](development.md#the-kind-suites).
5. **Tag a release candidate.** Push `vX.Y.Z-rc1` on that commit. It makes a pre-release with a signed image and the chart. Pull requests build no release image, so this is the first run of the arm64 build and the `cargo auditable` build.
6. **Tag the release.** Push `vX.Y.Z` on the same commit.
7. **Move the Action's major tag.** When the Release run is green, and this is the highest stable `vN.*` release, move the `vN` tag that `@vN` users of the Action run:

   ```sh
   git tag -fa vN -m "Release vX.Y.Z" "vX.Y.Z^{}" && git push --force origin refs/tags/vN
   ```

   The tag ruleset lets only a repository admin move it.
8. **Check the site.** When the docs workflow finishes, `/vX.Y.Z/` exists and, for a release that is not a pre-release, `/latest/` points to it.

## What the Release workflow does

The workflow runs on tags that match `v[0-9]+.[0-9]+.[0-9]+*`. Its jobs, in order:

| Job | What it does |
|---|---|
| `gate` | Requires the tag commit to be reachable from `main`, and successful push runs of `rust.yml`, `e2e.yml` and `action.yml` on that commit. Requires `Cargo.toml` and `Chart.yaml` to name the tag's version: `v0.2.0-rc1` needs `0.2.0`. Reruns `cargo deny check advisories`, because the earlier runs may predate a new advisory. |
| `docs` | Builds the tag's book with `cargo xtask docs --ref <tag>` and packs it as `buildkit-controller-docs-<tag>.tar.gz`. It runs before the image builds, so a book that does not build stops the release before anything is pushed. |
| `build` | Compiles the controller with `cargo auditable` in the pinned rust image, and builds the image natively for `linux/amd64` and `linux/arm64`, on an amd64 and an arm64 runner. Each pushes its image by digest. |
| `index` | Creates the multi-arch index under a pending tag of the form `pending-<sha>-<run id>`, and reads the digest of the index and of each platform manifest. The pending tag stays after the release, because GHCR cannot untag it without deleting the version. |
| `scan` | For each platform, scans the unsigned digest with a checksum-pinned Trivy and fails on a fixable critical vulnerability. Then it generates an SPDX SBOM with a checksum-pinned Syft and checks that it lists Rust crates. The job has read-only package access and no OIDC token. |
| `sign` | Signs the index and the per-platform manifests with cosign (keyless), attests each platform's SBOM on that platform's digest, and attaches SLSA build provenance to the index. It runs only after both scans pass. |
| `tag` | Adds the `X.Y.Z` and `sha-<commit>` tags to the signed digest. The version tag is not pullable before this job. |
| `helm` | Packages the chart, attests its provenance, pushes it to `oci://ghcr.io/smrt-devops/charts`, signs the OCI chart, and attaches provenance to it. It writes the release notes and creates the GitHub release with the chart `.tgz` and the docs tarball attached. A tag with a `-` in it is a pre-release. |

No workflow needs a secret beyond the built-in `GITHUB_TOKEN`. Every third-party action is pinned to a full commit SHA with its version in a comment, and Renovate keeps the pins current, see [RENOVATE.md](../../.github/RENOVATE.md).

The release notes start with the image digest and the commands that verify the image and the chart, then link `CHANGELOG.md` at the tag, then list the merged pull requests that GitHub finds. Verify a release the way the notes say: `cosign verify` and `gh attestation verify` on the image and chart digests, and `gh attestation verify` on the chart file. To check an SBOM, run `cosign verify-attestation --type spdxjson` on the platform digest, not on the index digest.

## If a run fails

Rerun the failed Release run from the GitHub UI. The `docs`, `build`, `scan` and `sign` jobs finish before the `tag` job, so a failure in them publishes no version tag and leaves only the pending tag. If `helm` fails, the version tag is already pullable but the chart and the GitHub release are missing or unsigned. Rerun the failed run: it pushes and signs the chart again. Do not point users at the release until the run is green.

## The docs of a release

The `docs` job builds the tag's book, and the `helm` job attaches it to the GitHub release as `buildkit-controller-docs-<tag>.tar.gz`. When the Release run finishes, the Docs workflow deploys the site again. It builds main, downloads the docs asset of every release, and assembles `/main/`, `/<tag>/` for each release, `/latest/` and `/versions.json`. `/latest/` is a copy of the newest release that is not a pre-release. A release candidate gets its own `/<tag>/` and never `/latest/`. See [Documentation](docs.md#the-versioned-site).

Nothing else is needed per release. A release from before the docs asset existed (only `v0.5.0`) is backfilled once by hand, see the same section.
