#!/usr/bin/env bash
# Assemble the versioned documentation site for GitHub Pages.
#
# Usage: assemble-site.sh <main-html-dir> <site-dir>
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
# Releases without a docs asset are skipped. Releases from before the asset
# existed get one from backfill.sh.
set -euo pipefail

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
# Newest version first; drafts are not listed.
releases=$(gh release list --limit 1000 --exclude-drafts --json tagName,isPrerelease \
  --jq '.[] | "\(.tagName) \(.isPrerelease)"' | sort -k1,1 -V -r)
while read -r tag pre; do
  [ -n "$tag" ] || continue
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
done <<<"$releases"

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
