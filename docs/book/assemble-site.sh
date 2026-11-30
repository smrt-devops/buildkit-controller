#!/usr/bin/env bash
# Assemble the versioned documentation site for GitHub Pages.
#
# Usage: assemble-site.sh <main-html-dir> <site-dir>
#        assemble-site.sh --self-test
#
# <main-html-dir> is `cargo xtask docs` output built from main. The script
# downloads the docs asset (buildkit-controller-docs-<tag>.tar.gz) of every
# published release with gh, which needs GH_TOKEN and GH_REPO (owner/name), and
# writes <site-dir>:
#
#   main/          the main build, with its "unreleased" banner
#   <tag>/         one directory per release that has a docs asset
#   latest/        a copy of the newest release that is not a pre-release
#   versions.json  {"latest": "<tag>", "versions": ["main", "<tag>", ...]}, read by site.js
#   index.html     a redirect to latest/ (main/ before the first release with docs)
#   404.html       the 404 page of latest/ (or main/)
#   the URLs of the site before it had versions, redirecting into latest/
#
# The picker lists main, then releases newest first by semver. A release
# candidate is left out once its final release exists.
#
# Releases without a docs asset are skipped. Releases from before the asset
# existed get one from backfill.sh.
set -euo pipefail

# version_order: tags on stdin (one per line), the tags to list on stdout, newest
# first by semver. A final release sorts above its own release candidates, and a
# candidate whose final release is in the input is dropped. Tags that are not
# vMAJOR.MINOR.PATCH[-pre] are dropped.
version_order() {
  local tags tag core pre a b c final
  tags=$(cat)
  while read -r tag; do
    [[ $tag =~ ^v([0-9]+)\.([0-9]+)\.([0-9]+)(-[0-9A-Za-z.-]+)?$ ]] || continue
    a=${BASH_REMATCH[1]} b=${BASH_REMATCH[2]} c=${BASH_REMATCH[3]} pre=${BASH_REMATCH[4]#-}
    if [ -n "$pre" ] && grep -qxF "v$a.$b.$c" <<<"$tags"; then continue; fi
    final=0
    [ -z "$pre" ] && final=1
    printf '%09d.%09d.%09d %d %s %s\n' "$((10#$a))" "$((10#$b))" "$((10#$c))" "$final" "${pre:-~}" "$tag"
  done <<<"$tags" | sort -k1,1r -k2,2r -k3,3Vr | awk '{print $4}'
}

# self_test: run with --self-test.
self_test() {
  local got want
  check() {
    got=$(printf '%s\n' "${@:2}" | version_order | paste -sd' ' -)
    want=$1
    if [ "$got" = "$want" ]; then echo "ok: ${*:2} -> $got"; else echo "FAIL: got '$got', want '$want'" >&2; exit 1; fi
  }
  check "v0.6.0 v0.5.0" v0.6.0-rc1 v0.6.0 v0.5.0
  check "v0.7.0-rc2 v0.7.0-rc1 v0.6.0 v0.5.0" v0.5.0 v0.7.0-rc1 v0.6.0 v0.7.0-rc2 v0.6.0-rc1
  check "v0.10.0 v0.9.0" v0.9.0 v0.10.0
  check "v1.0.0 v0.9.0" v0.9.0 junk v1.0.0
}
if [ "${1:-}" = --self-test ]; then
  self_test
  exit 0
fi

main=${1:?usage: assemble-site.sh <main-html-dir> <site-dir>}
site=${2:?usage: assemble-site.sh <main-html-dir> <site-dir>}
[ -f "$main/index.html" ] || { echo "$main/index.html is missing" >&2; exit 1; }

rm -rf "$site"
mkdir -p "$site"
cp -R "$main" "$site/main"
dl=$(mktemp -d)
trap 'rm -rf "$dl"' EXIT

latest=""
versions=(main)
# Drafts are not listed. version_order sorts and drops candidates that have a final release.
releases=$(gh release list --limit 1000 --exclude-drafts --json tagName,isPrerelease \
  --jq '.[] | "\(.tagName) \(.isPrerelease)"')
while read -r tag; do
  [ -n "$tag" ] || continue
  pre=false
  grep -qxF "$tag true" <<<"$releases" && pre=true
  asset="buildkit-controller-docs-$tag.tar.gz"
  if ! gh release view "$tag" --json assets --jq '.assets[].name' | grep -qxF "$asset"; then
    echo "skip $tag: no $asset"
    continue
  fi
  gh release download "$tag" --pattern "$asset" --dir "$dl"
  mkdir -p "$site/$tag"
  tar -xzf "$dl/$asset" -C "$site/$tag" --no-same-owner
  [ -f "$site/$tag/index.html" ] || { echo "$asset has no index.html" >&2; exit 1; }
  versions+=("$tag")
  if [ -z "$latest" ] && [ "$pre" = false ]; then
    latest=$tag
  fi
  echo "added $tag"
done < <(version_order <<<"$(awk '{print $1}' <<<"$releases")")

# The root and the old URLs lead to latest/, or to main/ before the first release with docs.
home=main
if [ -n "$latest" ]; then
  cp -R "$site/$latest" "$site/latest"
  home=latest
fi
jq -n --arg latest "$latest" '{latest: (if $latest == "" then null else $latest end), versions: $ARGS.positional}' \
  --args "${versions[@]}" >"$site/versions.json"
cp "$site/$home/404.html" "$site/404.html"
touch "$site/.nojekyll"

# redirect <file> <target>: a page at <file> that sends the browser to <target>,
# keeping the #fragment (the old pages have their own fragment redirects).
redirect() {
  mkdir -p "$(dirname "$1")"
  cat >"$1" <<HTML
<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Redirecting</title>
<meta http-equiv="refresh" content="0; URL=$2">
<link rel="canonical" href="$2">
<script>window.location.replace("$2" + window.location.hash);</script>
</head>
<body><p>This page moved to <a href="$2">$2</a>.</p></body>
</html>
HTML
}

redirect "$site/index.html" "$home/"
# Every page of the site before it had version directories.
for old in README.html CHANGELOG.html CONTRIBUTING.html SECURITY.html \
  docs/quickstart.html docs/operations.html docs/architecture.html docs/metrics.html \
  docs/dashboards.html docs/performance.html docs/ci/README.html \
  helm/buildkit-controller/README.html examples/README.html; do
  up=""
  rest=$old
  while [ "${rest#*/}" != "$rest" ]; do
    up="../$up"
    rest=${rest#*/}
  done
  redirect "$site/$old" "${up}$home/$old"
done
echo "site: ${versions[*]}; latest ${latest:-none}"
