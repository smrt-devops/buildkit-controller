# Documentation

The site is an [mdBook](https://rust-lang.github.io/mdBook/) book built by `cargo xtask docs`. Its pages
are the Markdown files under `docs/`, so they also read well on GitHub.

## Build and preview

You need mdBook 0.5.4 and mdbook-mermaid 0.17.1 on `PATH`, the versions CI installs (their checksums are
in `.github/actions/mdbook/action.yml`). `cargo xtask docs` says what to install when one is missing.

```sh
cargo xtask docs                  # builds target/book/html from the checkout, as main
cargo xtask docs --ref v0.5.0     # as the v0.5.0 release: links to the tag, version v0.5.0
mdbook serve target/book --open   # preview on http://localhost:3000
```

`mdbook serve` rebuilds from the staged copy in `target/book/src`, so after editing a page under `docs/`, run
`cargo xtask docs` again. A local build has no `versions.json`, so the version menu shows only that build.

`--ref` takes `main` (the default) or a release tag. A tag must name the workspace version (`v0.5.0` or
`v0.5.0-rc1` for 0.5.0). The ref sets three things: the GitHub links to repository files, the site URL
(`/buildkit-controller/<ref>/`), and the version and commit shown at the bottom of every page, which
link to that version's changelog entry.

> [!NOTE]
> The build fails on a link to a missing file, a missing `#fragment` in the built HTML, a redirect whose target
> does not exist, an `{{#include}}` of a missing file, and a page under `docs/` that `SUMMARY.md` does not list.

## Layout

- `docs/book/SUMMARY.md` is the table of contents, with paths below `docs/`. Part titles (`# Install and
  configure`) group the sidebar.
- `docs/book/book.toml` is the mdBook configuration, including the redirects from the old page paths.
- `docs/book/site.js`, `site.css` and `theme/favicon.svg` are the version menu, the unreleased banner, the
  build line, wide-table scrolling and the icon.
- `docs/404.md` is the page for a missing path. It is not in `SUMMARY.md`.
- The changelog, the contributing guide, the security policy and the code of conduct are the files at the
  repository root, pulled into `project/` (the `PULLED` table in `xtask/src/docs.rs`). Edit the root file.
  A pulled page has no file under `docs/`.

## Page tree

`SUMMARY.md` sets the order. The sections:

| Section | Where | Holds |
|---|---|---|
| Introduction, Concepts | `docs/index.md`, `docs/concepts.md` | What the controller is and the words the docs use. |
| Get started | `docs/get-started/` | Try it on kind, then a first build on a real cluster. |
| Install and configure | `docs/install/` | Requirements, the chart, exposure, TLS, authentication, pools, the build cache, GitOps, upgrade and uninstall. |
| Use from CI | `docs/ci/` | The GitHub Action, GitLab CI, other CI systems, in-cluster claims and limits. `buildkit-allocate.sh` is the recipe the pages describe. |
| Operate | `docs/operate/` | Observability and dashboards, capacity, lifecycle and troubleshooting. |
| Reference | `docs/reference/` | Fields, values, the API, the Action, metrics, configuration and conditions. Mostly generated. |
| Explanation | `docs/explanation/` | Architecture, the security model and performance. |
| Project | `docs/project/` | Contributing, development, documentation and releasing, with the pulled root files. |

## Links and includes

Link to another page by its relative path, with `.md`: `[Upgrade](../install/upgrade.md#rollback)`. Link to
any other repository file by its relative path too; the build turns it into a GitHub link at the ref the
site is built from, so a release's pages link to that release's files.

To show a file from the repository, include it instead of copying it:

````md
```yaml
\{{#include ../../examples/pool-minimal.yaml}}
```
````

When you move or rename a page, add a redirect from its old path in `book.toml`, so old links keep working.

## Generated pages

`cargo xtask crdgen` writes these from the code and files they describe (`xtask/src/refdoc/`):

| Page | Generated from |
|---|---|
| `reference/buildkitpool.md`, `reference/buildkitclaim.md` | The doc comments of the CRD types in `crates/api` |
| `reference/helm-values.md` | `values.yaml` and `values.schema.json` |
| `reference/http-api.md` | The types in `crates/api/src/dto.rs` (the marked tables) |
| `reference/action.md` | `action/action.yml` |
| `reference/metrics.md` | The metric tables in `crates/server` |
| `reference/configuration.md` | `crates/server/src/config/mod.rs` |
| `reference/conditions-and-labels.md` | `crates/server/src/reconcile/plan.rs` |
| `operate/dashboards.md` | `examples/grafana` (the marked tables) |

CI runs `cargo xtask crdgen --check` and fails when one is stale. Each generated page says at the top what
it is generated from. Edit that source, not the page. `reference/http-api.md` and `operate/dashboards.md`
mix hand-written text with generated blocks between `start` and `end` markers. Only the text outside the
markers is yours.

## Style

- Write plain, specific English. Say what the reader does and what happens. Use short sentences and the
  active voice.
- Name the thing. Write `scaling.idleTimeout` and `503 pool_exhausted`, not "the timeout" or "an error".
  Give the default, the unit and the limit of a value.
- No em dashes, no filler such as "note that" or "it is important to", and no marketing words. If a
  sentence could sit unchanged in another project's docs, cut it.
- Write headings in sentence case. Start a how-to heading with a verb.
- Put every command, flag, path, field and value in code. mdBook's smart punctuation turns `--` and `---`
  in prose into dashes, so a flag outside code breaks.
- Use an admonition (`> [!WARNING]`, `> [!NOTE]`) only for what can lose data, break a build, or open the
  sandbox. GitHub and mdBook render them the same way. Do not use one for a tip or a summary.
- Use a table for facts a reader looks up, and prose for a reason or a sequence.
- Mermaid diagrams go in a `mermaid` code block.
- Check every statement against the code. A command in a page must work on the version the page documents.
- Do not copy a value the code owns. Link to the generated reference, so the page cannot drift.

## The versioned site

The site has one directory per version:

| Path | Built from |
|---|---|
| `/main/` | main, with a banner that the docs describe unreleased code |
| `/vX.Y.Z/` | each release tag, from the docs asset attached to the release |
| `/latest/` | a copy of the newest release that is not a pre-release |
| `/` | a redirect to `/latest/` |

The release workflow builds the tag's book (`cargo xtask docs --ref <tag>`) and attaches it to the GitHub
release as `buildkit-controller-docs-<tag>.tar.gz`. The docs workflow runs on every push to main and after
every release: it builds main, downloads the docs asset of every release, and runs
`docs/book/assemble-site.sh`, which lays out the directories, writes `/versions.json` for the version menu,
and adds redirects from the pages of the site before it had versions. Releases without a docs asset are
left out.

v0.5.0 predates the asset. `docs/book/backfill.sh v0.5.0 <file>` builds it with the tag's own xtask; run the
Docs workflow by hand with the backfill input `v0.5.0` to build it and attach it to the release.
