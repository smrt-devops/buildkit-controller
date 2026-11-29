# Releasing

<!-- BRIEF
Reader: maintainers cutting a release.
Covers: the release gate, the version bump, the tag, what release.yml builds and signs, the docs asset it attaches,
and the docs deploy that follows. Move the release section of .github/workflows/README.md here.
No text moved here yet. Sources: .github/workflows/README.md, .github/workflows/release.yml.
-->

## The docs of a release

The release workflow's `docs` job builds the tag's book with `cargo xtask docs --ref <tag>` and the `helm`
job attaches it to the GitHub release as `buildkit-controller-docs-<tag>.tar.gz`. When the Release run
finishes, the docs workflow deploys the site again, which adds `/<tag>/` and, for a release that is not a
pre-release, points `/latest/` at it. See [Documentation](docs.md#the-versioned-site).

Nothing else is needed per release. Check that `CHANGELOG.md` has a `## X.Y.Z` heading for the version:
the docs build fails without one, because every page links to it.
