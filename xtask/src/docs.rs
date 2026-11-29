//! `cargo xtask docs` builds the documentation site with mdBook.
//!
//! The book's pages live under `docs/`, listed in `docs/book/SUMMARY.md` by
//! their path below `docs/`. A few pages come from files at the repository root
//! (the changelog, the security policy, the code of conduct), listed in
//! [`PULLED`]. The task copies every page to its book path under
//! `target/book/src` and rewrites its links: a link to another page becomes a
//! relative link to that page, a link to any other repository file becomes a
//! link to that file on GitHub, and a link to a path that does not exist fails
//! the build.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};

use crate::root;

/// Base URL for links to repository files that are not book pages.
const GITHUB: &str = "https://github.com/smrt-devops/buildkit-controller";
/// Repository directory that holds the book pages.
const DOCS: &str = "docs";
/// Book pages whose source is a file outside `docs/`: (book path, repository path).
pub(crate) const PULLED: &[(&str, &str)] = &[
    ("project/changelog.md", "CHANGELOG.md"),
    ("project/security.md", "SECURITY.md"),
    ("project/code-of-conduct.md", "CODE_OF_CONDUCT.md"),
];

/// The pages of the book: each book path with the repository file it is built from.
struct Book {
    pages: BTreeMap<PathBuf, PathBuf>,
    by_source: BTreeMap<PathBuf, PathBuf>,
}

impl Book {
    fn new(summary: &str) -> Self {
        let pulled: BTreeMap<&str, &str> = PULLED.iter().copied().collect();
        let pages: BTreeMap<PathBuf, PathBuf> = summary
            .lines()
            .flat_map(link_targets)
            .map(|(_, t)| {
                let source = pulled
                    .get(t)
                    .map_or_else(|| Path::new(DOCS).join(t), PathBuf::from);
                (PathBuf::from(t), source)
            })
            .collect();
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
}

/// Build the site into `target/book/html`.
pub(crate) fn docs() -> Result<()> {
    let root = root();
    let conf = root.join("docs/book");
    let out = root.join("target/book");
    let src = out.join("src");
    if out.exists() {
        std::fs::remove_dir_all(&out).with_context(|| format!("removing {}", out.display()))?;
    }
    std::fs::create_dir_all(&src)?;
    let summary = std::fs::read_to_string(conf.join("SUMMARY.md")).context("reading SUMMARY.md")?;
    std::fs::write(src.join("SUMMARY.md"), &summary)?;
    std::fs::copy(conf.join("book.toml"), out.join("book.toml")).context("copying book.toml")?;

    let book = Book::new(&summary);
    let exists = |p: &Path| {
        let full = root.join(p);
        full.exists().then(|| full.is_dir())
    };
    let mut broken = Vec::new();
    for (page, source) in &book.pages {
        let text = std::fs::read_to_string(root.join(source))
            .with_context(|| format!("reading {}", source.display()))?;
        match rewrite(&text, page, &book, exists) {
            Ok(text) => {
                let dest = src.join(page);
                if let Some(dir) = dest.parent() {
                    std::fs::create_dir_all(dir)?;
                }
                std::fs::write(&dest, text)?;
            }
            Err(mut e) => broken.append(&mut e),
        }
    }
    ensure!(broken.is_empty(), "broken links:\n{}", broken.join("\n"));

    let status = Command::new("mdbook")
        .arg("build")
        .arg(&out)
        .status()
        .context("running mdbook (install it with `cargo install mdbook --locked`)")?;
    ensure!(status.success(), "mdbook build failed with {status}");
    println!("built {}", out.join("html").display());
    Ok(())
}

/// Byte ranges and text of the inline link targets on one line. Text inside
/// inline code spans is not a link.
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

/// Rewrite the links of the book page `page` for the book. `exists` reports
/// whether a repository path is a directory, or `None` when it does not exist.
/// Returns every broken link on failure.
fn rewrite(
    text: &str,
    page: &Path,
    book: &Book,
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
        if fenced {
            out.push_str(line);
            continue;
        }
        let mut last = 0;
        for (range, target) in link_targets(line) {
            if target.contains("://") || target.starts_with('#') || target.starts_with("mailto:") {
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
                format!("{GITHUB}/{kind}/main/{}{hash}{anchor}", resolved.display())
            } else {
                broken.push(format!("{}: {target}", source.display()));
                continue;
            };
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
            "helm/buildkit-controller/values.yaml" | "LICENSE" => Some(false),
            "examples" => Some(true),
            _ => None,
        }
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
        let got = rewrite(text, Path::new("operate/lifecycle.md"), &book(), exists).unwrap();
        assert_eq!(
            got,
            "See [helm](../install/install.md#values), [ops](#sizing), \
             [values](https://github.com/smrt-devops/buildkit-controller/blob/main/helm/buildkit-controller/values.yaml \"t\") \
             and [x](https://a.b/c).\n"
        );
    }

    #[test]
    fn pulled_pages_link_to_book_paths() {
        let text = "[ops](docs/operate/lifecycle.md#ca-rotation) [l](LICENSE)\n";
        let got = rewrite(text, Path::new("project/changelog.md"), &book(), exists).unwrap();
        assert_eq!(
            got,
            "[ops](../operate/lifecycle.md#ca-rotation) \
             [l](https://github.com/smrt-devops/buildkit-controller/blob/main/LICENSE)\n"
        );
        let got = rewrite(
            "[c](../project/changelog.md)\n",
            Path::new("install/install.md"),
            &book(),
            exists,
        );
        assert_eq!(got.unwrap(), "[c](../project/changelog.md)\n");
    }

    #[test]
    fn directories_use_tree_urls() {
        let got = rewrite(
            "[ex](../examples)\n",
            Path::new("index.md"),
            &book(),
            exists,
        )
        .unwrap();
        assert_eq!(
            got,
            "[ex](https://github.com/smrt-devops/buildkit-controller/tree/main/examples)\n"
        );
    }

    #[test]
    fn broken_and_escaping_links_are_all_reported() {
        let text = "[a](missing.md) [b](../../../up.md)\n";
        let err = rewrite(text, Path::new("operate/lifecycle.md"), &book(), exists).unwrap_err();
        assert_eq!(err.len(), 2, "{err:?}");
    }

    #[test]
    fn fenced_code_is_left_alone() {
        let text = "```md\n[a](missing.md)\n```\n[l](../../LICENSE)\n";
        let got = rewrite(text, Path::new("operate/lifecycle.md"), &book(), exists).unwrap();
        assert!(got.starts_with("```md\n[a](missing.md)\n```\n"));
        assert!(got.ends_with("blob/main/LICENSE)\n"));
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
}
