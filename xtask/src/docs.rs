//! `cargo xtask docs` builds the documentation site with mdBook.
//!
//! The book's pages live under `docs/`, listed in `docs/book/SUMMARY.md` by
//! their path below `docs/`. A few pages come from files at the repository root
//! (the changelog, the security policy, the code of conduct), listed in
//! [`PULLED`]. The task copies every page to its book path under
//! `target/book/src` and rewrites its links: a link to another page becomes a
//! relative link to that page, a link to any other repository file becomes a
//! link to that file on GitHub at the ref the site is built from, and a link to
//! a path that does not exist fails the build. `{{#include}}` paths are checked
//! and resolved the same way.
//!
//! After mdBook has run, every link and `#fragment` in the HTML, and every
//! redirect in `book.toml`, must resolve, and every page under `docs/` must be
//! in `SUMMARY.md`.
//!
//! `--ref` names what the site is built from: `main` (the default), or a
//! release tag such as `v0.5.0`. It sets the repository links, the site URL
//! (`/buildkit-controller/<ref>/`) and the version shown on every page.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};

use crate::root;

/// Base URL for links to repository files that are not book pages.
const GITHUB: &str = "https://github.com/smrt-devops/buildkit-controller";
/// The site's path on GitHub Pages; each version is a directory below it.
const SITE_PATH: &str = "/buildkit-controller/";
/// Repository directory that holds the book pages.
const DOCS: &str = "docs";
/// Directory of the book configuration, theme and scripts.
const CONF: &str = "docs/book";
/// The page mdBook renders for a missing path. It is not in `SUMMARY.md`.
const NOT_FOUND: &str = "404.md";
/// The mdbook-mermaid release the docs workflow installs.
const MERMAID_VERSION: &str = "0.17.1";
/// Book pages whose source is a file outside `docs/`: (book path, repository path).
pub(crate) const PULLED: &[(&str, &str)] = &[
    ("project/changelog.md", "CHANGELOG.md"),
    ("project/contributing.md", "CONTRIBUTING.md"),
    ("project/security.md", "SECURITY.md"),
    ("project/code-of-conduct.md", "CODE_OF_CONDUCT.md"),
];
/// Files copied from `docs/book` next to `book.toml`; `book.toml` names them.
const ASSETS: &[&str] = &["site.css", "site.js", "theme/favicon.svg"];

/// What the site is built from.
#[derive(Debug, PartialEq, Eq)]
struct Build {
    /// The git ref of repository links: `main` or the tag.
    git_ref: String,
    /// True for a release tag.
    release: bool,
    /// The commit, shortened.
    commit: String,
}

impl Build {
    /// `git_ref` must be `main` or a tag `v<version>[-<pre>]` whose version is
    /// the workspace's.
    fn new(git_ref: &str, workspace_version: &str, commit: String) -> Result<Self> {
        let release = git_ref != "main";
        if release {
            let Some(version) = git_ref.strip_prefix('v') else {
                bail!("--ref must be `main` or a release tag such as v{workspace_version}");
            };
            let base = version.split_once('-').map_or(version, |(b, _)| b);
            ensure!(
                base == workspace_version,
                "--ref {git_ref} names {base}, but the workspace is {workspace_version}"
            );
        }
        Ok(Self {
            git_ref: git_ref.to_owned(),
            release,
            commit,
        })
    }

    /// The heading id of this version's entry in the changelog page.
    fn changelog_id(&self) -> String {
        if self.release {
            let version = self.git_ref.trim_start_matches('v');
            heading_id(version.split_once('-').map_or(version, |(b, _)| b))
        } else {
            heading_id("Unreleased")
        }
    }

    /// `version.js`: what the theme script shows on every page.
    fn script(&self, edit: &BTreeMap<String, String>) -> Result<String> {
        let info = serde_json::json!({
            "version": self.git_ref,
            "release": self.release,
            "commit": self.commit,
            "commitUrl": format!("{GITHUB}/commit/{}", self.commit),
            "changelog": format!("project/changelog.html#{}", self.changelog_id()),
            "edit": edit,
        });
        Ok(format!(
            "// Written by `cargo xtask docs`.\nwindow.BKC_DOCS = {};\n",
            serde_json::to_string_pretty(&info)?
        ))
    }
}

/// The pages of the book: each book path with the repository file it is built from.
struct Book {
    pages: BTreeMap<PathBuf, PathBuf>,
    by_source: BTreeMap<PathBuf, PathBuf>,
}

impl Book {
    fn new(summary: &str) -> Self {
        let pulled: BTreeMap<&str, &str> = PULLED.iter().copied().collect();
        let mut pages: BTreeMap<PathBuf, PathBuf> = summary
            .lines()
            .flat_map(link_targets)
            .map(|(_, t)| {
                let source = pulled
                    .get(t)
                    .map_or_else(|| Path::new(DOCS).join(t), PathBuf::from);
                (PathBuf::from(t), source)
            })
            .collect();
        pages.insert(NOT_FOUND.into(), Path::new(DOCS).join(NOT_FOUND));
        let by_source = pages.iter().map(|(p, s)| (s.clone(), p.clone())).collect();
        Self { pages, by_source }
    }

    /// The book page a repository path stands for: a page's source file, or
    /// `docs/<page>` for a pulled page, so pages can link to either.
    fn page_for(&self, repo_path: &Path) -> Option<&PathBuf> {
        self.by_source.get(repo_path).or_else(|| {
            let p = repo_path.strip_prefix(DOCS).ok()?;
            self.pages.get_key_value(p).map(|(k, _)| k)
        })
    }

    /// Markdown files under `docs/` (given repository-relative) that are not pages.
    fn orphans(&self, files: &[PathBuf]) -> Vec<PathBuf> {
        files
            .iter()
            .filter(|f| !f.starts_with(CONF) && !self.by_source.contains_key(*f))
            .cloned()
            .collect()
    }

    /// Where the book's edit link of each page opens, for pages that are not
    /// their own source: pulled pages and generated ones.
    fn edit_targets(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for (page, source) in &self.pages {
            if !source.starts_with(DOCS) {
                out.insert(
                    page.display().to_string(),
                    format!("{GITHUB}/edit/main/{}", source.display()),
                );
            }
        }
        for generated in crate::refdoc::PAGES {
            if let Some(page) = generated.path.strip_prefix("docs/") {
                let is_dir = Path::new(generated.source).extension().is_none();
                let kind = if is_dir { "tree" } else { "edit" };
                out.insert(
                    page.to_owned(),
                    format!("{GITHUB}/{kind}/main/{}", generated.source),
                );
            }
        }
        out
    }
}

/// Build the site into `target/book/html` from `git_ref`.
pub(crate) fn docs(git_ref: &str) -> Result<()> {
    let root = root();
    let build = Build::new(git_ref, env!("CARGO_PKG_VERSION"), commit(&root))?;
    let conf = root.join(CONF);
    let out = root.join("target/book");
    let src = out.join("src");
    if out.exists() {
        std::fs::remove_dir_all(&out).with_context(|| format!("removing {}", out.display()))?;
    }
    std::fs::create_dir_all(&src)?;
    let summary = std::fs::read_to_string(conf.join("SUMMARY.md")).context("reading SUMMARY.md")?;
    std::fs::write(src.join("SUMMARY.md"), &summary)?;
    let toml = std::fs::read_to_string(conf.join("book.toml")).context("reading book.toml")?;
    std::fs::write(out.join("book.toml"), site_url(&toml, &build.git_ref)?)?;
    for asset in ASSETS {
        let dest = out.join(asset);
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::copy(conf.join(asset), &dest).with_context(|| format!("copying {asset}"))?;
    }

    let book = Book::new(&summary);
    std::fs::write(out.join("version.js"), build.script(&book.edit_targets())?)?;
    let mut problems = Vec::new();
    let docs_files: Vec<PathBuf> = markdown_files(&root.join(DOCS))?
        .into_iter()
        .filter_map(|f| f.strip_prefix(&root).ok().map(Path::to_path_buf))
        .collect();
    for orphan in book.orphans(&docs_files) {
        problems.push(format!("{}: not in docs/book/SUMMARY.md", orphan.display()));
    }
    let exists = |p: &Path| {
        let full = root.join(p);
        full.exists().then(|| full.is_dir())
    };
    for (page, source) in &book.pages {
        let text = std::fs::read_to_string(root.join(source))
            .with_context(|| format!("reading {}", source.display()))?;
        match rewrite(&text, page, &book, &build.git_ref, &root, exists) {
            Ok(text) => {
                let dest = src.join(page);
                if let Some(dir) = dest.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::write(&dest, text)?;
            }
            Err(mut e) => problems.append(&mut e),
        }
    }
    ensure!(
        problems.is_empty(),
        "broken links and pages missing from SUMMARY.md:\n{}",
        problems.join("\n")
    );

    run_tool(
        Command::new("mdbook-mermaid")
            .arg("install")
            .arg(&out)
            .env("RUST_LOG", "warn"),
        &format!(
            "mdbook-mermaid {MERMAID_VERSION}: download it from \
             https://github.com/badboy/mdbook-mermaid/releases/tag/v{MERMAID_VERSION} \
             or run `cargo install mdbook-mermaid --version {MERMAID_VERSION} --locked`"
        ),
    )?;
    run_tool(
        Command::new("mdbook").arg("build").arg(&out),
        "mdBook 0.5.4 (the docs workflow's pin): download it from \
         https://github.com/rust-lang/mdBook/releases/tag/v0.5.4 \
         or run `cargo install mdbook --version 0.5.4 --locked`",
    )?;

    let html = out.join("html");
    let site = read_site(&html)?;
    let mut problems = check_links(&site);
    problems.extend(check_redirects(&toml, &site));
    let changelog = format!("project/changelog.html#{}", build.changelog_id());
    if !resolves(&site, Path::new("index.html"), &changelog) {
        problems.push(format!(
            "CHANGELOG.md has no heading for {} (the version link points at {changelog})",
            build.git_ref
        ));
    }
    ensure!(
        problems.is_empty(),
        "the built site has broken links:\n{}",
        problems.join("\n")
    );
    println!("built {} from {}", html.display(), build.git_ref);
    Ok(())
}

/// Run a build tool, and say how to install it when it is not on `PATH`.
fn run_tool(cmd: &mut Command, install: &str) -> Result<()> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    let status = match cmd.status() {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!("`{name}` is not on PATH. Install {install}.")
        }
        Err(e) => return Err(e).with_context(|| format!("running {name}")),
    };
    ensure!(status.success(), "{name} failed with {status}");
    Ok(())
}

/// The short commit of the checkout, or `unknown` outside a git checkout.
fn commit(root: &Path) -> String {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map_or_else(
            || "unknown".to_owned(),
            |o| String::from_utf8_lossy(&o.stdout).trim().to_owned(),
        )
}

/// `book.toml` with its `site-url` set to the directory of `git_ref`.
fn site_url(toml: &str, git_ref: &str) -> Result<String> {
    let line = format!("site-url = \"{SITE_PATH}\"");
    ensure!(
        toml.lines().any(|l| l == line),
        "book.toml must have the line `{line}`"
    );
    Ok(toml.replace(&line, &format!("site-url = \"{SITE_PATH}{git_ref}/\"")))
}

/// Every `.md` file below `dir`, sorted.
fn markdown_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        if path.is_dir() {
            out.extend(markdown_files(&path)?);
        } else if path.extension().is_some_and(|e| e == "md") {
            out.push(path);
        }
    }
    out.sort();
    Ok(out)
}

/// The mdBook id of a heading: lowercase, spaces to `-`, other punctuation dropped.
fn heading_id(text: &str) -> String {
    text.chars()
        .filter_map(|c| {
            if c.is_whitespace() {
                Some('-')
            } else if c.is_alphanumeric() || c == '-' || c == '_' {
                Some(c.to_ascii_lowercase())
            } else {
                None
            }
        })
        .collect()
}

/// Byte ranges and text of the inline link targets on one line.
/// Text inside inline code spans is not a link.
fn link_targets(line: &str) -> Vec<(std::ops::Range<usize>, &str)> {
    let spans = crate::markdown::code_spans(line);
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = line[from..].find("](") {
        let start = from + i + 2;
        let len = line[start..].find([')', ' ']).unwrap_or(line.len() - start);
        if !spans.iter().any(|s| s.contains(&(from + i))) {
            out.push((start..start + len, &line[start..start + len]));
        }
        from = start + len;
    }
    out
}

/// Byte ranges and paths of the `{{#include path}}` directives on one line,
/// without any `:anchor` or line range after the path. A directive escaped as
/// `\{{#include ...}}` is text, as mdBook treats it.
fn include_paths(line: &str) -> Vec<std::ops::Range<usize>> {
    const OPEN: &str = "{{#include ";
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = line[from..].find(OPEN) {
        let start = from + i + OPEN.len();
        let rest = &line[start..];
        let len = rest.find([':', '}', ' ']).unwrap_or(rest.len());
        if !line[..from + i].ends_with('\\') {
            out.push(start..start + len);
        }
        from = start + len;
    }
    out
}

/// Rewrite the links of the book page `page` for the book. `exists` reports
/// whether a repository path is a directory, or `None` when it does not exist.
/// Include paths become absolute paths under `root`. Returns every broken link
/// on failure.
fn rewrite(
    text: &str,
    page: &Path,
    book: &Book,
    git_ref: &str,
    root: &Path,
    exists: impl Fn(&Path) -> Option<bool>,
) -> Result<String, Vec<String>> {
    let source = &book.pages[page];
    let dir = source.parent().unwrap_or(Path::new(""));
    let page_dir = page.parent().unwrap_or(Path::new(""));
    let mut broken = Vec::new();
    let mut fenced = false;
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fenced = !fenced;
        }
        let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
        for range in include_paths(line) {
            let target = &line[range.clone()];
            match normalize(&dir.join(target)) {
                Some(p) if exists(&p) == Some(false) => {
                    edits.push((range, root.join(p).display().to_string()));
                }
                _ => broken.push(format!("{}: include {target}", source.display())),
            }
        }
        if !fenced {
            for (range, target) in link_targets(line) {
                if target.contains("://")
                    || target.starts_with('#')
                    || target.starts_with("mailto:")
                {
                    continue;
                }
                let (path, anchor) = target.split_once('#').map_or((target, ""), |(p, a)| (p, a));
                let hash = if anchor.is_empty() { "" } else { "#" };
                let Some(resolved) = normalize(&dir.join(path)) else {
                    broken.push(format!(
                        "{}: {target} leaves the repository",
                        source.display()
                    ));
                    continue;
                };
                let replacement = if let Some(to) = book.page_for(&resolved) {
                    let rel = relative(page_dir, to);
                    if rel == Path::new(path) {
                        continue;
                    }
                    format!("{}{hash}{anchor}", rel.display())
                } else if let Some(is_dir) = exists(&resolved) {
                    let kind = if is_dir { "tree" } else { "blob" };
                    format!(
                        "{GITHUB}/{kind}/{git_ref}/{}{hash}{anchor}",
                        resolved.display()
                    )
                } else {
                    broken.push(format!("{}: {target}", source.display()));
                    continue;
                };
                edits.push((range, replacement));
            }
        }
        edits.sort_by_key(|(r, _)| r.start);
        let mut last = 0;
        for (range, replacement) in edits {
            out.push_str(&line[last..range.start]);
            out.push_str(&replacement);
            last = range.end;
        }
        out.push_str(&line[last..]);
    }
    if broken.is_empty() {
        Ok(out)
    } else {
        Err(broken)
    }
}

/// The path of `to` relative to the directory `from`, both below the same root.
fn relative(from: &Path, to: &Path) -> PathBuf {
    let from: Vec<_> = from.components().collect();
    let to: Vec<_> = to.components().collect();
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..from.len() {
        out.push("..");
    }
    for c in &to[common..] {
        out.push(c);
    }
    out
}

/// Resolve `.` and `..` without touching the filesystem. `None` when the path
/// climbs above the repository root.
fn normalize(p: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(n) => out.push(n),
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(out)
}

/// The built site: every file's path below the output directory, with the
/// text of each HTML file (empty for other files).
type Site = BTreeMap<PathBuf, String>;

fn read_site(dir: &Path) -> Result<Site> {
    fn walk(base: &Path, dir: &Path, out: &mut Site) -> Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                walk(base, &path, out)?;
                continue;
            }
            let rel = path.strip_prefix(base)?.to_path_buf();
            let text = if path.extension().is_some_and(|e| e == "html") {
                std::fs::read_to_string(&path)?
            } else {
                String::new()
            };
            out.insert(rel, text);
        }
        Ok(())
    }
    let mut site = Site::new();
    walk(dir, dir, &mut site).with_context(|| format!("reading {}", dir.display()))?;
    Ok(site)
}

/// The values of every `attr="..."` in `html`, with `&amp;` decoded.
fn attr_values(html: &str, attr: &str) -> Vec<String> {
    let open = format!(" {attr}=\"");
    html.match_indices(&open)
        .filter_map(|(i, _)| {
            let start = i + open.len();
            html[start..].find('"').map(|len| &html[start..start + len])
        })
        .map(|v| v.replace("&amp;", "&"))
        .collect()
}

/// Whether `href`, from the page `from`, names a file of the site and, when it
/// has a fragment, an id in that file.
fn resolves(site: &Site, from: &Path, href: &str) -> bool {
    let (path, fragment) = href.split_once('#').map_or((href, ""), |(p, f)| (p, f));
    let path = path.split_once('?').map_or(path, |(p, _)| p);
    let target = if path.is_empty() {
        from.to_path_buf()
    } else {
        let dir = from.parent().unwrap_or(Path::new(""));
        let Some(mut target) = normalize(&dir.join(path)) else {
            return false;
        };
        if path.ends_with('/') {
            target.push("index.html");
        }
        target
    };
    let Some(text) = site.get(&target) else {
        return false;
    };
    fragment.is_empty() || attr_values(text, "id").iter().any(|id| id == fragment)
}

/// Every relative `href` of every HTML file that does not resolve. The 404
/// page can be served at any path, so mdBook gives it a `<base>` of the site
/// URL and its links are relative to the book's root.
fn check_links(site: &Site) -> Vec<String> {
    let mut broken = BTreeSet::new();
    for (file, text) in site {
        if file.extension().is_none_or(|e| e != "html") {
            continue;
        }
        let not_found = file == Path::new("404.html");
        let from = if not_found {
            Path::new("index.html")
        } else {
            file.as_path()
        };
        for href in attr_values(text, "href") {
            // The 404 page's own heading links would point into the root page.
            let own_heading = not_found && href.starts_with('#');
            let absolute = own_heading
                || href.starts_with('/')
                || href.contains("://")
                || href.starts_with("mailto:")
                || href.starts_with("javascript:");
            if !absolute && !resolves(site, from, &href) {
                broken.insert(format!("{}: {href}", file.display()));
            }
        }
    }
    broken.into_iter().collect()
}

/// The `[output.html.redirect]` entries of `book.toml`: (old path, target).
fn redirects(toml: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in toml.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == "[output.html.redirect]";
            continue;
        }
        if !inside {
            continue;
        }
        let Some((key, value)) = line.split_once(" = ") else {
            continue;
        };
        let unquote = |s: &str| s.trim().trim_matches('"').to_owned();
        out.push((unquote(key), unquote(value)));
    }
    out
}

/// Every redirect whose target is not in the site.
fn check_redirects(toml: &str, site: &Site) -> Vec<String> {
    redirects(toml)
        .into_iter()
        .filter(|(from, to)| {
            let page = from.split_once('#').map_or(from.as_str(), |(p, _)| p);
            !resolves(site, Path::new(page.trim_start_matches('/')), to)
        })
        .map(|(from, to)| format!("redirect {from} -> {to}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book() -> Book {
        Book::new(
            "[Intro](index.md)\n- [Ops](operate/lifecycle.md)\n- [Helm](install/install.md)\n\
             - [Changes](project/changelog.md)\n",
        )
    }

    fn exists(p: &Path) -> Option<bool> {
        match p.to_str()? {
            "helm/buildkit-controller/values.yaml" | "LICENSE" | "examples/pool.yaml" => {
                Some(false)
            }
            "examples" => Some(true),
            _ => None,
        }
    }

    fn rw(text: &str, page: &str) -> Result<String, Vec<String>> {
        rewrite(
            text,
            Path::new(page),
            &book(),
            "main",
            Path::new("/r"),
            exists,
        )
    }

    #[test]
    fn summary_maps_book_paths_to_sources() {
        let b = book();
        let got: Vec<(&str, &str)> = b
            .pages
            .iter()
            .map(|(p, s)| (p.to_str().unwrap(), s.to_str().unwrap()))
            .collect();
        assert_eq!(
            got,
            [
                ("404.md", "docs/404.md"),
                ("index.md", "docs/index.md"),
                ("install/install.md", "docs/install/install.md"),
                ("operate/lifecycle.md", "docs/operate/lifecycle.md"),
                ("project/changelog.md", "CHANGELOG.md"),
            ]
        );
    }

    #[test]
    fn page_links_stay_and_file_links_go_to_github() {
        let text = "See [helm](../install/install.md#values), [ops](#sizing), \
                    [values](../../helm/buildkit-controller/values.yaml \"t\") and [x](https://a.b/c).\n";
        let got = rw(text, "operate/lifecycle.md").unwrap();
        assert_eq!(
            got,
            "See [helm](../install/install.md#values), [ops](#sizing), \
             [values](https://github.com/smrt-devops/buildkit-controller/blob/main/helm/buildkit-controller/values.yaml \"t\") \
             and [x](https://a.b/c).\n"
        );
    }

    #[test]
    fn repository_links_use_the_build_ref() {
        let got = rewrite(
            "[l](../LICENSE)\n",
            Path::new("index.md"),
            &book(),
            "v0.5.0",
            Path::new("/r"),
            exists,
        );
        assert_eq!(
            got.unwrap(),
            "[l](https://github.com/smrt-devops/buildkit-controller/blob/v0.5.0/LICENSE)\n"
        );
    }

    #[test]
    fn pulled_pages_link_to_book_paths() {
        let text = "[ops](docs/operate/lifecycle.md#ca-rotation) [l](LICENSE)\n";
        assert_eq!(
            rw(text, "project/changelog.md").unwrap(),
            "[ops](../operate/lifecycle.md#ca-rotation) \
             [l](https://github.com/smrt-devops/buildkit-controller/blob/main/LICENSE)\n"
        );
        let got = rw("[c](../project/changelog.md)\n", "install/install.md");
        assert_eq!(got.unwrap(), "[c](../project/changelog.md)\n");
    }

    #[test]
    fn directories_use_tree_urls() {
        assert_eq!(
            rw("[ex](../examples)\n", "index.md").unwrap(),
            "[ex](https://github.com/smrt-devops/buildkit-controller/tree/main/examples)\n"
        );
    }

    #[test]
    fn broken_and_escaping_links_are_all_reported() {
        let err = rw(
            "[a](missing.md) [b](../../../up.md)\n",
            "operate/lifecycle.md",
        )
        .unwrap_err();
        assert_eq!(err.len(), 2, "{err:?}");
    }

    #[test]
    fn fenced_code_keeps_links_but_resolves_includes() {
        let text = "```yaml\n[a](missing.md)\n{{#include ../../examples/pool.yaml:5:9}}\n```\n\
                    [l](../../LICENSE)\n";
        let got = rw(text, "operate/lifecycle.md").unwrap();
        assert_eq!(
            got,
            "```yaml\n[a](missing.md)\n{{#include /r/examples/pool.yaml:5:9}}\n```\n\
             [l](https://github.com/smrt-devops/buildkit-controller/blob/main/LICENSE)\n"
        );
        let err = rw("{{#include ../missing.yaml}}\n", "index.md").unwrap_err();
        assert_eq!(err, ["docs/index.md: include ../missing.yaml"]);
        let escaped = "\\{{#include ../missing.yaml}}\n";
        assert_eq!(rw(escaped, "index.md").unwrap(), escaped);
    }

    #[test]
    fn inline_code_is_not_a_link() {
        let line = "`^[a-z]([-a-z0-9]*[a-z0-9])?$` and ``a`](b)`` then [x](y.md)";
        let got: Vec<&str> = link_targets(line).into_iter().map(|(_, t)| t).collect();
        assert_eq!(got, ["y.md"]);
    }

    #[test]
    fn relative_paths_climb_to_the_common_directory() {
        let rel = |a: &str, b: &str| relative(Path::new(a), Path::new(b));
        assert_eq!(
            rel("project", "operate/lifecycle.md"),
            Path::new("../operate/lifecycle.md")
        );
        assert_eq!(rel("", "index.md"), Path::new("index.md"));
        assert_eq!(rel("install", "install/tls.md"), Path::new("tls.md"));
    }

    #[test]
    fn orphans_are_docs_pages_missing_from_the_summary() {
        let files: Vec<PathBuf> = [
            "docs/index.md",
            "docs/404.md",
            "docs/book/SUMMARY.md",
            "docs/old.md",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(book().orphans(&files), [PathBuf::from("docs/old.md")]);
    }

    #[test]
    fn refs_are_main_or_the_workspace_release() {
        let b = |r: &str| Build::new(r, "0.5.0", "abc".into());
        assert!(!b("main").unwrap().release);
        assert_eq!(b("v0.5.0").unwrap().changelog_id(), "050");
        assert_eq!(b("v0.5.0-rc1").unwrap().changelog_id(), "050");
        assert_eq!(b("main").unwrap().changelog_id(), "unreleased");
        assert!(b("v0.4.0").is_err());
        assert!(b("feature").is_err());
    }

    #[test]
    fn heading_ids_match_mdbook() {
        assert_eq!(heading_id("From 0.1.0 to 0.2.0"), "from-010-to-020");
        assert_eq!(heading_id("Gateway API (default)"), "gateway-api-default");
    }

    #[test]
    fn site_url_names_the_version_directory() {
        let toml = "[output.html]\nsite-url = \"/buildkit-controller/\"\n";
        assert_eq!(
            site_url(toml, "v0.5.0").unwrap(),
            "[output.html]\nsite-url = \"/buildkit-controller/v0.5.0/\"\n"
        );
        assert!(site_url("[output.html]\n", "main").is_err());
    }

    fn site() -> Site {
        [
            ("index.html", r#"<h1 id="intro"></h1><a href="a/b.html#x">"#),
            (
                "a/b.html",
                r##"<h2 id="x"></h2><a href="../index.html#nope"> <a href="#x">"##,
            ),
            (
                "a/c.html",
                r#"<a href="https://e.com/#y"> <a href="../missing.html">"#,
            ),
            (
                "404.html",
                r#"<a href="/x/main/x.html"> <a href="a/b.html#x"> <a href="nope.html">"#,
            ),
            ("css/x.css", ""),
        ]
        .into_iter()
        .map(|(p, t)| (PathBuf::from(p), t.to_owned()))
        .collect()
    }

    #[test]
    fn link_check_finds_missing_files_and_fragments() {
        assert_eq!(
            check_links(&site()),
            [
                "404.html: nope.html",
                "a/b.html: ../index.html#nope",
                "a/c.html: ../missing.html"
            ]
        );
    }

    #[test]
    fn redirect_targets_are_checked_from_the_old_directory() {
        let toml = "[output.html]\nx = 1\n[output.html.redirect]\n\
                    \"/docs/old.html\" = \"../a/b.html\"\n\
                    \"/docs/old.html#y\" = \"../a/b.html#y\"\n\
                    \"/top.html\" = \"index.html#intro\"\n[other]\n\"k\" = \"v\"\n";
        assert_eq!(redirects(toml).len(), 3);
        assert_eq!(
            check_redirects(toml, &site()),
            ["redirect /docs/old.html#y -> ../a/b.html#y"]
        );
    }
}
