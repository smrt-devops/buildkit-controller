# Contributing

Read [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md) first. Contributions are licensed under Apache 2.0.

## Reporting bugs and requesting features

Search the [existing issues](https://github.com/smrt-devops/buildkit-controller/issues) first, then use the [bug report](.github/ISSUE_TEMPLATE/bug_report.md) or [feature request](.github/ISSUE_TEMPLATE/feature_request.md) template. A bug report needs the controller and Kubernetes versions, the steps to reproduce, the expected and actual behavior, and relevant logs. Report security problems as described in [SECURITY.md](SECURITY.md), not in public issues.

## Development setup

You need the Rust toolchain pinned in `rust-toolchain.toml` (rustup installs it on first use). Docker, `kubectl`, `kind` and `helm` are only for the cluster checks.

```sh
git clone https://github.com/smrt-devops/buildkit-controller.git
cd buildkit-controller
cargo build --workspace --locked
```

The workspace has `crates/api` (CRD and API types, and the HTTP client), `crates/server` (the `buildkit-controller` binary) and `xtask` (the task runner). The GitHub Action in `action/` is dependency-free JavaScript, and `action/dist` is its source with no build step. [Development](docs/project/development.md) has the code map, every `cargo xtask` task, the kind suites, the generated files and how to make the common changes.

## Checks

Run these before you open a pull request:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo deny check
```

Clippy denies `unwrap`, `expect` and `unsafe` outside tests. Use `thiserror` for errors in library crates, `anyhow` in binaries, and `tracing` with structured fields for logs.

CI runs the same four checks on every pull request. It also runs:

- `cargo xtask crdgen --check` and `cargo xtask helm-test`, which fail when a generated file is stale or the chart renders differently from its golden files.
- One end-to-end build on kind (`cargo xtask kind-all --only e2e`) and a dry run of the files in `examples/`.
- The documentation build, which fails on a broken link, anchor or include.
- The Action's tests (`node --test action/test/*.test.js`), a YAML check of `action/action.yml`, and shellcheck of `docs/ci/*.sh`, on a change that touches `action/` or `docs/ci/`.

The full kind sweep is not part of CI. Run the suite that covers your change, as [Development](docs/project/development.md#the-kind-suites) describes. Maintainers run the whole sweep before a release.

## Pull requests

1. Branch from `main`.
2. Add a test that fails without your change.
3. Update the docs and `examples/` when behavior changes. The doc comments in `crates/api` are the field reference, so run `cargo xtask crdgen` when you change them and commit the result. Never edit a generated file by hand. [Documentation](docs/project/docs.md) lists them and gives the style rules.
4. Use [Conventional Commits](https://www.conventionalcommits.org/) for messages, for example `fix(server/edge): close connections when a pod disappears`.
5. Open the pull request, fill in the template and link the issue.

A pull request needs one maintainer approval and passing CI.

## Releases

Maintainers cut releases. The procedure is in [Releasing](docs/project/releasing.md).
