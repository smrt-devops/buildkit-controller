# Documentation

<!-- BRIEF
Reader: contributors editing the docs.
Covers: how the book is built (cargo xtask docs), previewing locally, the page tree, generated pages, style rules,
the versioned site. The build and deploy sections below are complete; the style section is a start for the
prose writers to extend.
-->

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
- The changelog, the security policy and the code of conduct are the files at the repository root, pulled into
  `project/` (the `PULLED` table in `xtask/src/docs.rs`).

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

`cargo xtask crdgen` writes the pages under `docs/reference/` and the panel tables in
`operate/dashboards.md` from the code and files they describe (`xtask/src/refdoc/`). CI runs
`cargo xtask crdgen --check` and fails when one is stale. Each generated page says at the top what it is
generated from; edit that source, not the page. `reference/http-api.md` and `operate/dashboards.md` mix
hand-written text with generated blocks between `start` and `end` markers; only the text outside the
markers is yours.

## Style

- Plain, specific English. Say what the reader does and what happens.
- No em dashes. mdBook's smart punctuation turns `--` and `---` in prose into dashes, so put flags and
  commands in code.
- Use GitHub-style admonitions (`> [!WARNING]`) for what can break a build or the sandbox. GitHub and mdBook
  render them the same way.
- Mermaid diagrams go in a `mermaid` code block.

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
