#!/usr/bin/env bash
# Build the docs of a release that predates the docs asset, with that tag's own
# `cargo xtask docs`, and pack them as the asset the release workflow attaches
# today. Only v0.5.0 needs it: older releases stay off the versioned site.
#
# Usage: backfill.sh <tag> <out.tar.gz>     (run from a full clone of the repository)
#
# The tag's xtask predates `--ref`, so the script patches its checkout first:
# repository links point at the tag instead of main, the site URL names the
# tag's directory, and the pages load this checkout's site.js (version picker,
# build line) with a version.js for the tag. Needs cargo, mdBook 0.5.4 and git.
# The release workflow uploads nothing here; upload the file with
# `gh release upload <tag> <out.tar.gz>`, or run the Docs workflow with the
# backfill input, which does both.
set -euo pipefail

tag=${1:?usage: backfill.sh <tag> <out.tar.gz>}
out=${2:?usage: backfill.sh <tag> <out.tar.gz>}
case "$tag" in v[0-9]*.[0-9]*.[0-9]*) ;; *) echo "not a release tag: $tag" >&2; exit 1 ;; esac
here=$(cd "$(dirname "$0")" && pwd)
case "$out" in /*) ;; *) out="$PWD/$out" ;; esac

work=$(mktemp -d)
trap 'git worktree remove --force "$work/src" 2>/dev/null || true; rm -rf "$work"' EXIT
git fetch --quiet --depth 1 origin "refs/tags/$tag:refs/tags/$tag" 2>/dev/null || true
git worktree add --quiet --detach "$work/src" "$tag"
cd "$work/src"
commit=$(git rev-parse --short=12 HEAD)

# The tag's link rewrite hard-codes main.
grep -q '{GITHUB}/{kind}/main/' xtask/src/docs.rs
sed -i.bak "s|{GITHUB}/{kind}/main/|{GITHUB}/{kind}/$tag/|" xtask/src/docs.rs
grep -qx 'site-url = "/buildkit-controller/"' docs/book/book.toml
sed -i.bak "s|^site-url = \"/buildkit-controller/\"|site-url = \"/buildkit-controller/$tag/\"|" docs/book/book.toml

# The tag's xtask stages only book.toml and the pages under target/book, so
# build once, then add the scripts to the staged book and run mdBook again.
cargo xtask docs
sed -i.bak "s|^site-url = \(.*\)$|site-url = \1\\
additional-css = [\"site.css\"]\\
additional-js = [\"version.js\", \"site.js\"]|" target/book/book.toml
version=${tag#v}
version=${version%%-*}
cp "$here/site.css" "$here/site.js" target/book/
cat >target/book/version.js <<JS
// Written by docs/book/backfill.sh.
window.BKC_DOCS = {
  "version": "$tag",
  "release": true,
  "commit": "$commit",
  "commitUrl": "https://github.com/smrt-devops/buildkit-controller/commit/$commit",
  "changelog": "CHANGELOG.html#${version//./}",
  "edit": {}
};
JS
mdbook build target/book
tar -czf "$out" -C target/book/html .
echo "wrote $out from $tag ($commit)"
