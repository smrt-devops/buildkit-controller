//! The content store: one object store, content addressed, with the index in
//! memory.
//!
//! Every object has a key of the [`layout`]. No key is written twice: each
//! write goes to a fresh id, and a key is deleted only after the index has
//! stopped naming it, so no write can race a delete of the same key. Store
//! I/O happens outside the index lock, a [`std::sync::Mutex`] that no await
//! may cross. Deletes run after the lock is released; one that fails goes on
//! the store's one retry list, which the next collection deletes first. A
//! commit reads the upload quota while it holds the index lock, so the quota
//! lock is never held while taking the index lock.
//!
//! A blob is visible in a repository only through a link, so one scope
//! cannot read another's cache by digest. Links live in memory: [`Store::open`]
//! rebuilds them from the manifest records, which carry each manifest's
//! references, so the open never reads a manifest body or a tag.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::io;
use std::str::FromStr;
use std::sync::{Arc, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use futures::stream::{self, BoxStream};
use futures::{Stream, StreamExt, TryStreamExt};
use object_store::path::Path;
use object_store::{GetOptions, MultipartUpload, ObjectStore, ObjectStoreExt, PutPayload};
use ring::digest::{Context, SHA256};
use tokio::sync::{OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;
use tracing::warn;

use super::gc::{self, Budgets, Reason};
use super::layout::{self, Id, Key};

/// A `sha256:` digest, the only algorithm served.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Digest(String);

impl Digest {
    /// The digest of `bytes`.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self(hex(ring::digest::digest(&SHA256, bytes).as_ref()))
    }

    fn finish(ctx: Context) -> Self {
        Self(hex(ctx.finish().as_ref()))
    }

    pub(super) fn from_hex(s: &str) -> Option<Self> {
        (s.len() == 64 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')))
            .then(|| Self(s.to_owned()))
    }

    /// The 64 hex characters.
    #[must_use]
    pub fn hex(&self) -> &str {
        &self.0
    }
}

impl FromStr for Digest {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, ()> {
        s.strip_prefix("sha256:").and_then(Self::from_hex).ok_or(())
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "sha256:{}", self.0)
    }
}

pub(super) fn hex(b: &[u8]) -> String {
    use std::fmt::Write as _;
    b.iter()
        .fold(String::with_capacity(b.len() * 2), |mut s, x| {
            let _ = write!(s, "{x:02x}");
            s
        })
}

/// A manifest reference: a tag or a digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reference {
    Tag(String),
    Digest(Digest),
}

impl FromStr for Reference {
    type Err = ();
    /// A digest, or a tag `[A-Za-z0-9_][A-Za-z0-9._-]{0,127}`.
    fn from_str(s: &str) -> Result<Self, ()> {
        if s.contains(':') {
            return s.parse().map(Self::Digest);
        }
        let ok = s.len() <= 128
            && s.bytes()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_')
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'));
        if ok {
            Ok(Self::Tag(s.to_owned()))
        } else {
            Err(())
        }
    }
}

/// Why a store operation failed.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("content does not match digest {0}")]
    DigestMismatch(Digest),
    #[error("blob larger than the {0} byte limit")]
    TooLarge(u64),
    #[error("invalid manifest: {0}")]
    ManifestInvalid(String),
    #[error("manifest references {0}, unknown in this repository")]
    ManifestBlobUnknown(Digest),
    #[error("open uploads hold all the upload space")]
    UploadSpace,
    #[error("the store is full until the next garbage collection")]
    Full,
    #[error("uploads hold every part buffer; try again")]
    PartsBusy,
    #[error("request body stalled")]
    Stalled,
    #[error("request body: {0}")]
    Body(String),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Store(#[from] object_store::Error),
}

/// One stored blob: its size and the id of its data object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Blob {
    pub size: u64,
    pub id: Id,
}

/// One manifest of a repository.
#[derive(Clone, Debug)]
pub(super) struct Manifest {
    pub media_type: String,
    /// Digests it references, sorted, without duplicates.
    pub refs: Vec<Digest>,
    /// Last pull or push, unix seconds.
    pub last_used: u64,
    /// `last_used` as its stored record holds it.
    pub persisted: u64,
    /// The id of its record's key.
    pub record: Id,
    /// Pushed to a branch scope, which reads through to a trusted scope. The
    /// volume budget evicts the manifests of such repositories first.
    pub branch: bool,
}

/// The record line that marks a manifest of a branch scope.
const BRANCH_LINE: &str = "branch";

impl Manifest {
    /// A manifest pushed at `now`, with a new record id.
    fn new(media_type: String, refs: Vec<Digest>, now: u64, branch: bool) -> io::Result<Self> {
        Ok(Self {
            media_type,
            refs,
            last_used: now,
            persisted: now,
            record: Id::random()?,
            branch,
        })
    }

    /// The record: media type, last-used time, [`BRANCH_LINE`] for a branch
    /// scope, then one line per reference.
    fn record_text(&self) -> String {
        use std::fmt::Write as _;
        let mut head = format!("{}\n{}\n", self.media_type, self.last_used);
        if self.branch {
            head.push_str(BRANCH_LINE);
            head.push('\n');
        }
        self.refs.iter().fold(head, |mut s, r| {
            let _ = writeln!(s, "{r}");
            s
        })
    }

    fn parse_record(text: &str, record: Id) -> Option<Self> {
        let mut lines = text.lines().peekable();
        let media_type = lines.next().filter(|m| !m.is_empty())?.to_owned();
        let last_used = lines.next()?.parse().ok()?;
        let branch = lines.next_if_eq(&BRANCH_LINE).is_some();
        let mut refs = lines
            .map(|l| l.parse().ok())
            .collect::<Option<Vec<Digest>>>()?;
        refs.sort();
        refs.dedup();
        Some(Self {
            media_type,
            refs,
            last_used,
            persisted: last_used,
            record,
            branch,
        })
    }
}

/// A tag: the manifest it names and the id of its marker.
#[derive(Clone, Debug)]
pub(super) struct Tag {
    pub digest: Digest,
    pub id: Id,
}

/// One repository.
#[derive(Debug, Default)]
pub(super) struct Repo {
    /// Linked blobs and when each link was last created or read (unix
    /// seconds; in memory only, set to the start time on open).
    pub links: HashMap<Digest, u64>,
    pub manifests: HashMap<Digest, Manifest>,
    pub tags: BTreeMap<String, Tag>,
}

/// The in-memory index.
#[derive(Debug, Default)]
pub(super) struct Index {
    pub blobs: HashMap<Digest, Blob>,
    pub repos: BTreeMap<String, Repo>,
    /// The bytes of all blobs.
    bytes: u64,
    /// Links, manifests, manifest references and tags: the entries that
    /// [`gc::ENTRY_COST`] is charged for.
    entries: u64,
}

impl Index {
    /// Blob bytes and entries, as garbage collection charges them.
    fn charged(&self) -> u64 {
        self.bytes
            .saturating_add(self.entries.saturating_mul(gc::ENTRY_COST))
    }

    /// Counts [`Self::bytes`] and [`Self::entries`] afresh.
    fn recount(&mut self) {
        self.bytes = self.blobs.values().map(|b| b.size).sum();
        self.entries = self
            .repos
            .values()
            .map(|r| {
                let manifests: usize = r.manifests.values().map(|m| 1 + m.refs.len()).sum();
                (r.links.len() + r.tags.len() + manifests) as u64
            })
            .sum();
    }

    /// What committing blob `d` of `size` bytes into `repo` adds.
    fn blob_charge(&self, repo: &str, d: &Digest, size: u64) -> u64 {
        let bytes = if self.blobs.contains_key(d) { 0 } else { size };
        let linked = self
            .repos
            .get(repo)
            .is_some_and(|r| r.links.contains_key(d));
        bytes + if linked { 0 } else { gc::ENTRY_COST }
    }

    /// What installing manifest `d` of `repo`, with its body of `size`
    /// bytes, its `refs` and `tag`, adds.
    fn manifest_charge(
        &self,
        repo: &str,
        d: &Digest,
        size: u64,
        refs: &[Digest],
        tag: Option<&str>,
    ) -> u64 {
        let bytes = if self.blobs.contains_key(d) { 0 } else { size };
        let r = self.repos.get(repo);
        let linked = |x: &Digest| r.is_some_and(|r| r.links.contains_key(x));
        let links = std::iter::once(d)
            .chain(refs)
            .filter(|x| !linked(x))
            .count();
        let manifest = if r.is_some_and(|r| r.manifests.contains_key(d)) {
            0
        } else {
            1 + refs.len()
        };
        let tag = tag.filter(|t| !r.is_some_and(|r| r.tags.contains_key(*t)));
        let entries = (links + manifest + usize::from(tag.is_some())) as u64;
        bytes.saturating_add(entries.saturating_mul(gc::ENTRY_COST))
    }
}

/// An upload in progress. Its bytes go to `data/<id>`: on the volume as one
/// part per received chunk, on a bucket through a part buffer of
/// [`PART_SIZE`], or as one put if they never fill it.
pub struct Upload {
    repo: String,
    /// The worker that opened it: the DNS name of its certificate, nonce
    /// included, so a later pod of the same name starts with a clean quota.
    owner: String,
    id: Id,
    part: Option<Box<dyn MultipartUpload>>,
    /// Bytes not yet sent as a part. Holds its own copy, never a network
    /// buffer.
    buf: Vec<u8>,
    /// The part permit, held from the first byte to the end of the upload.
    permit: Option<OwnedSemaphorePermit>,
    hasher: Context,
    size: u64,
    /// When a request last wrote to it.
    touched: Instant,
}

impl Upload {
    /// Bytes received so far.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Whether it holds received bytes or a part permit, which other uploads
    /// may be waiting for.
    fn holds(&self) -> bool {
        self.size > 0 || self.permit.is_some()
    }

    /// Moves its last request back by `by`, as if it had been idle that long.
    #[cfg(test)]
    pub(super) fn idle_for(&mut self, by: Duration) {
        self.touched = self.touched.checked_sub(by).unwrap_or(self.touched);
    }
}

/// A blob found by [`Store::blob`]: its size, and what [`Store::read`] needs.
#[derive(Debug)]
pub struct Found {
    pub size: u64,
    id: Id,
}

/// A manifest found by [`Store::manifest`].
#[derive(Debug)]
pub struct FoundManifest {
    pub digest: Digest,
    pub media_type: String,
    pub blob: Found,
}

/// A body read from the store.
pub type Body = BoxStream<'static, Result<Bytes, object_store::Error>>;

/// Totals for the gauges.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub bytes: u64,
    pub blobs: u64,
    pub manifests: u64,
}

/// What one garbage collection removed.
#[derive(Debug, Default)]
pub struct GcReport {
    pub evicted_pool: u64,
    pub evicted_volume: u64,
    pub deleted_blobs: u64,
    pub freed_bytes: u64,
}

/// Uploads open at once; more are refused.
pub const MAX_UPLOADS: usize = 1024;
/// Uploads one worker may hold open at once.
pub const MAX_UPLOADS_PER_OWNER: usize = 64;
/// Uploads the workers of one pool may hold open at once: half, so one
/// pool's workers cannot take every slot.
pub const MAX_UPLOADS_PER_POOL: usize = MAX_UPLOADS / 2;
/// Record reads at open, and record writes in a collection, in flight at once.
const RECORD_IO: usize = 32;
/// Part buffers of uploads to a bucket, over all uploads.
pub const PART_PERMITS: usize = 48;
/// Part buffers one owner may hold: a quarter, as with upload bytes.
pub const PART_PERMITS_PER_OWNER: usize = PART_PERMITS / 4;
/// A part: the smallest S3 and the GCS XML API take, except the last.
pub const PART_SIZE: usize = 5 << 20;
/// An upload that holds received bytes or a part permit and has seen no
/// request for this long is aborted when upload space or a permit is wanted,
/// and at each collection. Twice the longest gap within a request body.
pub const PART_IDLE: Duration = Duration::from_mins(2);

/// How the store takes the parts of an upload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parts {
    /// Each chunk as it arrives: the volume, whose parts have no minimum.
    Direct,
    /// Through a part buffer of [`PART_SIZE`], one of [`PART_PERMITS`]: a
    /// bucket.
    Buffered,
}

/// Size bounds of the store.
#[derive(Clone, Copy, Debug)]
pub struct StoreLimits {
    /// Largest blob accepted.
    pub max_blob: u64,
    /// Bytes all open uploads may hold together. One worker may hold a
    /// quarter of it and one pool half, and never less than one largest blob.
    pub max_upload_bytes: u64,
    /// The budget of the whole store, as garbage collection charges it.
    /// Between collections the store may pass it by the upload space and no
    /// more: a commit that would take the store and the open uploads past
    /// `max_size + max_upload_bytes` is refused.
    pub max_size: u64,
}

/// What one owner's, or one pool's, open uploads hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Held {
    slots: usize,
    bytes: u64,
    permits: usize,
}

/// Slots, bytes and part permits held by open uploads, in total, per owner
/// and per pool (`<namespace>/<pool>` of the upload's repository; permits
/// are not counted per pool).
#[derive(Debug, Default)]
struct Quota {
    bytes: u64,
    owners: HashMap<String, Held>,
    pools: HashMap<String, Held>,
}

/// Takes back `slots`, `bytes` and `permits` from the share of `key` in
/// `shares`, and forgets a share that holds nothing.
fn give_back(
    shares: &mut HashMap<String, Held>,
    key: &str,
    slots: usize,
    bytes: u64,
    permits: usize,
) {
    if let Some(o) = shares.get_mut(key) {
        o.slots = o.slots.saturating_sub(slots);
        o.bytes = o.bytes.saturating_sub(bytes);
        o.permits = o.permits.saturating_sub(permits);
        if *o == Held::default() {
            shares.remove(key);
        }
    }
}

type Slot = Arc<tokio::sync::Mutex<Upload>>;

/// The store.
pub struct Store {
    os: Arc<dyn ObjectStore>,
    limits: StoreLimits,
    parts: Parts,
    /// [`PART_PERMITS`], taken only with [`Parts::Buffered`].
    permits: Arc<Semaphore>,
    index: std::sync::Mutex<Index>,
    uploads: std::sync::Mutex<HashMap<String, Slot>>,
    quota: std::sync::Mutex<Quota>,
    /// Keys the index no longer names whose delete failed.
    retry: std::sync::Mutex<Vec<Path>>,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn lock<T>(m: &std::sync::Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn is_not_found(e: &object_store::Error) -> bool {
    matches!(e, object_store::Error::NotFound { .. })
}

async fn abort_part(mut part: Box<dyn MultipartUpload>) {
    if let Err(e) = part.abort().await {
        warn!(error = %e, "aborting a cache upload");
    }
}

impl<'de> serde::Deserialize<'de> for Digest {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = <String as serde::Deserialize>::deserialize(d)?;
        s.parse()
            .map_err(|()| serde::de::Error::custom(format!("unsupported digest {s}")))
    }
}

/// The fields of a manifest body the store reads. The parser skips every
/// other field without keeping it, so a body of many annotations costs no
/// more memory than its references.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManifestBody {
    media_type: Option<String>,
    config: Option<Descriptor>,
    #[serde(default)]
    layers: Vec<Descriptor>,
    #[serde(default)]
    manifests: Vec<Descriptor>,
    #[serde(default)]
    blobs: Vec<Descriptor>,
}

#[derive(serde::Deserialize)]
struct Descriptor {
    digest: Digest,
}

/// The `mediaType` of a manifest and the digests it references: `config`,
/// and the `layers`, `manifests` and `blobs` entries.
pub(super) fn manifest_refs(body: &[u8]) -> Result<(Option<String>, Vec<Digest>), StoreError> {
    let m: ManifestBody =
        serde_json::from_slice(body).map_err(|e| StoreError::ManifestInvalid(e.to_string()))?;
    let mut refs: Vec<Digest> = m
        .config
        .into_iter()
        .chain(m.layers)
        .chain(m.manifests)
        .chain(m.blobs)
        .map(|d| d.digest)
        .collect();
    refs.sort();
    refs.dedup();
    refs.shrink_to_fit();
    Ok((m.media_type, refs))
}

/// Whether `m` is `type/subtype` in visible ASCII. Each pull sends it back
/// as a header value, and the record keeps it on one line.
fn valid_media_type(m: &str) -> bool {
    m.bytes().all(|b| b.is_ascii_graphic())
        && m.split_once('/')
            .is_some_and(|(t, s)| !t.is_empty() && !s.is_empty() && !s.contains('/'))
}

/// Checks that every ref is a stored blob linked in `repo` or in `fallback`,
/// and returns those linked only in `fallback`.
fn borrowed(
    idx: &Index,
    repo: &str,
    fallback: Option<&str>,
    refs: &[Digest],
) -> Result<Vec<Digest>, StoreError> {
    let linked = |name: Option<&str>, r: &Digest| {
        name.and_then(|n| idx.repos.get(n))
            .is_some_and(|x| x.links.contains_key(r))
    };
    let mut out = Vec::new();
    for r in refs {
        let here = linked(Some(repo), r);
        if !idx.blobs.contains_key(r) || !(here || linked(fallback, r)) {
            return Err(StoreError::ManifestBlobUnknown(r.clone()));
        }
        if !here {
            out.push(r.clone());
        }
    }
    Ok(out)
}

/// What a manifest of a branch scope takes over from its trusted scope so
/// that the branch holds everything the manifest reaches, not only what the
/// trusted scope still keeps.
#[derive(Debug, Default)]
struct Adopted {
    /// Manifests of the trusted scope the new manifest reaches and the branch
    /// lacks: digest, media type and references.
    manifests: Vec<(Digest, String, Vec<Digest>)>,
    /// References of those manifests that the branch does not link and the
    /// new manifest does not name itself.
    links: BTreeSet<Digest>,
}

impl Adopted {
    /// The index entries it adds, as [`gc::ENTRY_COST`] charges them.
    fn charge(&self) -> u64 {
        let manifests: usize = self.manifests.iter().map(|(_, _, r)| 1 + r.len()).sum();
        ((manifests + self.links.len()) as u64).saturating_mul(gc::ENTRY_COST)
    }

    /// Matches what is to be adopted now against the `copies` of `repo`
    /// whose records were written ahead. Returns the copies to install, the
    /// links to add and the records of copies no longer needed. Fails when a
    /// manifest to adopt has no copy.
    #[allow(clippy::type_complexity)]
    fn take(
        self,
        repo: &str,
        copies: Vec<(Digest, Manifest)>,
    ) -> Result<(Vec<(Digest, Manifest)>, BTreeSet<Digest>, Vec<Path>), StoreError> {
        let needed = |c: &Digest| self.manifests.iter().any(|(n, ..)| n == c);
        let (keep, spare): (Vec<_>, Vec<_>) = copies.into_iter().partition(|(c, _)| needed(c));
        if let Some((n, ..)) = self
            .manifests
            .iter()
            .find(|(n, ..)| !keep.iter().any(|(c, _)| c == n))
        {
            return Err(StoreError::ManifestBlobUnknown(n.clone()));
        }
        let spare = spare.iter().map(|(c, m)| record_key(repo, c, m)).collect();
        Ok((keep, self.links, spare))
    }
}

/// The key of the record of manifest `m`, digest `d`, of `repo`.
fn record_key(repo: &str, d: &Digest, m: &Manifest) -> Path {
    Key::Record {
        repo: repo.to_owned(),
        digest: d.clone(),
        id: m.record.clone(),
    }
    .path()
}

/// The [`Adopted`] of a manifest of `repo` with `refs`: the manifests of
/// `fallback` that `refs` reach, through manifests of `fallback`, and that
/// `repo` does not hold, with the references they add. Fails when such a
/// reference is not a stored blob linked in `repo` or `fallback`.
fn adopted(
    idx: &Index,
    repo: &str,
    fallback: Option<&str>,
    refs: &[Digest],
) -> Result<Adopted, StoreError> {
    let mut out = Adopted::default();
    let Some(trusted) = fallback.and_then(|f| idx.repos.get(f)) else {
        return Ok(out);
    };
    let own = idx.repos.get(repo);
    let mut seen = HashSet::new();
    let mut stack: Vec<&Digest> = refs.iter().collect();
    while let Some(d) = stack.pop() {
        if !seen.insert(d) || own.is_some_and(|r| r.manifests.contains_key(d)) {
            continue;
        }
        let Some(m) = trusted.manifests.get(d) else {
            continue;
        };
        out.manifests
            .push((d.clone(), m.media_type.clone(), m.refs.clone()));
        for r in &m.refs {
            let linked = own.is_some_and(|o| o.links.contains_key(r));
            if !linked && refs.binary_search(r).is_err() {
                if !idx.blobs.contains_key(r) || !trusted.links.contains_key(r) {
                    return Err(StoreError::ManifestBlobUnknown(r.clone()));
                }
                out.links.insert(r.clone());
            }
            stack.push(r);
        }
    }
    out.manifests.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn link(idx: &mut Index, repo: &str, d: &Digest) {
    let links = &mut idx.repos.entry(repo.to_owned()).or_default().links;
    if links.insert(d.clone(), now_secs()).is_none() {
        idx.entries += 1;
    }
}

/// Installs `blob` as `d` (or keeps the stored one, returning the keys of
/// `blob` to delete) and links it into `repo`.
fn commit(idx: &mut Index, repo: &str, d: &Digest, blob: Blob) -> Vec<Path> {
    let doomed = if idx.blobs.contains_key(d) {
        vec![
            Key::Marker(d.clone(), blob.id.clone()).path(),
            Key::Data(blob.id).path(),
        ]
    } else {
        idx.bytes += blob.size;
        idx.blobs.insert(d.clone(), blob);
        Vec::new()
    };
    link(idx, repo, d);
    doomed
}

/// Installs manifest `m` of `repo` with its body `blob`, links the refs it
/// `borrowed` and the `adopted` manifests with their refs, and points `tag`
/// at it. Returns the keys it replaced.
#[allow(clippy::too_many_arguments)]
fn install(
    idx: &mut Index,
    repo: &str,
    d: &Digest,
    blob: Blob,
    borrowed: &[Digest],
    m: Manifest,
    adopted: (Vec<(Digest, Manifest)>, BTreeSet<Digest>),
    tag: Option<(String, Id)>,
) -> Vec<Path> {
    let mut doomed = commit(idx, repo, d, blob);
    let (manifests, links) = adopted;
    for r in borrowed.iter().chain(&links) {
        link(idx, repo, r);
    }
    let r = idx.repos.entry(repo.to_owned()).or_default();
    for (d, m) in std::iter::once((d.clone(), m)).chain(manifests) {
        idx.entries += 1 + m.refs.len() as u64;
        if let Some(old) = r.manifests.insert(d.clone(), m) {
            idx.entries -= 1 + old.refs.len() as u64;
            let key = Key::Record {
                repo: repo.to_owned(),
                digest: d,
                id: old.record,
            };
            doomed.push(key.path());
        }
    }
    if let Some((t, id)) = tag {
        let new = Tag {
            digest: d.clone(),
            id,
        };
        match r.tags.insert(t.clone(), new) {
            Some(old) => {
                let key = Key::Tag {
                    repo: repo.to_owned(),
                    tag: t,
                    digest: old.digest,
                    id: old.id,
                };
                doomed.push(key.path());
            }
            None => idx.entries += 1,
        }
    }
    doomed
}

/// Keys found by the listings at open, sorted by what they hold.
#[derive(Default)]
struct Listed {
    data: HashMap<Id, u64>,
    markers: Vec<(Digest, Id, Path)>,
    records: Vec<(String, Digest, Manifest)>,
    tags: Vec<(String, String, Tag, (i64, u32))>,
    doomed: Vec<Path>,
}

impl Store {
    /// Opens the store on `os` and rebuilds the index from three listings
    /// and one read per manifest record. Keys that do not belong are queued
    /// for deletion, which the first collection performs, so they do not
    /// hold up serving.
    pub async fn open(
        os: Arc<dyn ObjectStore>,
        limits: StoreLimits,
        parts: Parts,
    ) -> Result<Self, StoreError> {
        let mut l = Self::list(&*os).await?;
        let now = now_secs();
        let mut idx = Index::default();

        // Markers with data are blobs; the first marker of a digest wins.
        let mut named = HashSet::new();
        for (d, id, path) in l.markers {
            match l.data.get(&id) {
                Some(&size) if !idx.blobs.contains_key(&d) && named.insert(id.clone()) => {
                    idx.blobs.insert(d, Blob { size, id });
                }
                _ => l.doomed.push(path),
            }
        }
        l.doomed.extend(
            l.data
                .into_keys()
                .filter(|id| !named.contains(id))
                .map(|id| Key::Data(id).path()),
        );

        // Records of stored manifests; of two for one manifest, the newer.
        for (repo, d, m) in l.records {
            let record = |id: &Id| {
                Key::Record {
                    repo: repo.clone(),
                    digest: d.clone(),
                    id: id.clone(),
                }
                .path()
            };
            if !idx.blobs.contains_key(&d) {
                l.doomed.push(record(&m.record));
                continue;
            }
            let r = idx.repos.entry(repo.clone()).or_default();
            match r.manifests.get(&d) {
                Some(old) if old.last_used >= m.last_used => l.doomed.push(record(&m.record)),
                _ => {
                    if let Some(old) = r.manifests.insert(d.clone(), m) {
                        l.doomed.push(record(&old.record));
                    }
                }
            }
        }
        // Links: every manifest and each of its refs that is stored.
        let Index { blobs, repos, .. } = &mut idx;
        for r in repos.values_mut() {
            let reached: Vec<Digest> = r
                .manifests
                .iter()
                .flat_map(|(d, m)| std::iter::once(d).chain(&m.refs))
                .filter(|d| blobs.contains_key(*d))
                .cloned()
                .collect();
            r.links.extend(reached.into_iter().map(|d| (d, now)));
        }

        // Tags whose manifest is in the repository; of several for one tag,
        // the newest marker, then the newer manifest, then the digest.
        l.tags.sort_by(|a, b| {
            let used = |x: &(String, String, Tag, (i64, u32))| {
                idx.repos
                    .get(&x.0)
                    .and_then(|r| r.manifests.get(&x.2.digest))
                    .map(|m| m.last_used)
            };
            (&a.0, &a.1, a.3, used(a), &a.2.digest).cmp(&(&b.0, &b.1, b.3, used(b), &b.2.digest))
        });
        for (repo, tag, t, _) in l.tags {
            let key = Key::Tag {
                repo: repo.clone(),
                tag: tag.clone(),
                digest: t.digest.clone(),
                id: t.id.clone(),
            };
            match idx.repos.get_mut(&repo) {
                Some(r) if r.manifests.contains_key(&t.digest) => {
                    // Sorted oldest first: each later marker replaces the one before.
                    if let Some(old) = r.tags.insert(tag.clone(), t) {
                        l.doomed.push(
                            Key::Tag {
                                repo,
                                tag,
                                digest: old.digest,
                                id: old.id,
                            }
                            .path(),
                        );
                    }
                }
                _ => l.doomed.push(key.path()),
            }
        }
        idx.recount();

        Ok(Self {
            os,
            limits,
            parts,
            permits: Arc::new(Semaphore::new(PART_PERMITS)),
            index: std::sync::Mutex::new(idx),
            uploads: std::sync::Mutex::default(),
            quota: std::sync::Mutex::default(),
            retry: std::sync::Mutex::new(l.doomed),
        })
    }

    /// Lists `data/`, `blobs/` and `repos/` at once, and reads each record
    /// as the `repos/` listing yields it.
    async fn list(os: &dyn ObjectStore) -> Result<Listed, StoreError> {
        let data = os
            .list(Some(&Path::from(layout::DATA)))
            .try_collect::<Vec<_>>();
        let blobs = os
            .list(Some(&Path::from(layout::BLOBS)))
            .try_collect::<Vec<_>>();
        let mut tags = Vec::new();
        let mut doomed = Vec::new();
        let records = os
            .list(Some(&Path::from(layout::REPOS)))
            .try_filter_map(|meta| {
                let out = match Key::parse(meta.location.as_ref()) {
                    Some(Key::Record { repo, digest, id }) => {
                        Some((repo, digest, id, meta.location))
                    }
                    Some(Key::Tag {
                        repo,
                        tag,
                        digest,
                        id,
                    }) => {
                        let t = meta.last_modified;
                        let at = (t.timestamp(), t.timestamp_subsec_nanos());
                        tags.push((repo, tag, Tag { digest, id }, at));
                        None
                    }
                    _ => {
                        doomed.push(meta.location);
                        None
                    }
                };
                futures::future::ready(Ok(out))
            })
            .map_ok(|(repo, digest, id, path)| async move {
                let text = match os.get(&path).await {
                    Ok(r) => r.bytes().await,
                    Err(e) => Err(e),
                };
                match text {
                    Ok(b) => Ok((repo, digest, id, path, Some(b))),
                    Err(e) if is_not_found(&e) => Ok((repo, digest, id, path, None)),
                    Err(e) => Err(e),
                }
            })
            .try_buffer_unordered(RECORD_IO)
            .try_collect::<Vec<_>>();
        let (data, blobs, records) = futures::try_join!(data, blobs, records)?;

        let mut l = Listed {
            tags,
            doomed,
            ..Listed::default()
        };
        for meta in data {
            match Key::parse(meta.location.as_ref()) {
                Some(Key::Data(id)) => {
                    l.data.insert(id, meta.size);
                }
                _ => l.doomed.push(meta.location),
            }
        }
        for meta in blobs {
            match Key::parse(meta.location.as_ref()) {
                Some(Key::Marker(d, id)) => l.markers.push((d, id, meta.location)),
                _ => l.doomed.push(meta.location),
            }
        }
        for (repo, d, id, path, body) in records {
            let m = body
                .as_deref()
                .and_then(|b| std::str::from_utf8(b).ok())
                .and_then(|t| Manifest::parse_record(t, id));
            match m {
                Some(m) => l.records.push((repo, d, m)),
                None => l.doomed.push(path),
            }
        }
        Ok(l)
    }

    /// The largest blob accepted.
    #[must_use]
    pub fn max_blob(&self) -> u64 {
        self.limits.max_blob
    }

    fn index(&self) -> MutexGuard<'_, Index> {
        lock(&self.index)
    }

    fn uploads(&self) -> MutexGuard<'_, HashMap<String, Slot>> {
        lock(&self.uploads)
    }

    fn quota(&self) -> MutexGuard<'_, Quota> {
        lock(&self.quota)
    }

    /// Deletes `keys`. When the store fails any of them, every key it did not
    /// confirm goes on the retry list; a key already gone counts as deleted.
    async fn delete(&self, keys: Vec<Path>) {
        if keys.is_empty() {
            return;
        }
        let sent = keys.clone();
        let mut done = HashSet::new();
        let mut failed = false;
        let mut results = self
            .os
            .delete_stream(stream::iter(keys.into_iter().map(Ok)).boxed());
        while let Some(r) = results.next().await {
            match r {
                Ok(p) => {
                    done.insert(p);
                }
                Err(e) if is_not_found(&e) => {}
                Err(e) => {
                    warn!(error = %e, "deleting a cache object");
                    failed = true;
                }
            }
        }
        if failed {
            lock(&self.retry).extend(sent.into_iter().filter(|p| !done.contains(p)));
        }
    }

    /// Deletes the keys on the retry list.
    async fn retry_deletes(&self) {
        let keys = std::mem::take(&mut *lock(&self.retry));
        self.delete(keys).await;
    }

    /// The blob `d` as seen from `repo`. Renews the link.
    pub fn blob(&self, repo: &str, d: &Digest) -> Option<Found> {
        let mut idx = self.index();
        let Index { blobs, repos, .. } = &mut *idx;
        let b = blobs.get(d)?;
        *repos.get_mut(repo)?.links.get_mut(d)? = now_secs();
        Some(Found {
            size: b.size,
            id: b.id.clone(),
        })
    }

    /// The bytes of `found`, or the inclusive `range` of them. `None` when
    /// garbage collection deleted the blob after it was found.
    pub async fn read(
        &self,
        found: &Found,
        range: Option<(u64, u64)>,
    ) -> Result<Option<Body>, StoreError> {
        let opts = GetOptions::default().with_range(range.map(|(s, e)| s..e + 1));
        match self
            .os
            .get_opts(&Key::Data(found.id.clone()).path(), opts)
            .await
        {
            Ok(r) => Ok(Some(r.into_stream())),
            Err(e) if is_not_found(&e) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Starts an upload into `repo` for `owner`. `None` when [`MAX_UPLOADS`]
    /// are open, [`MAX_UPLOADS_PER_OWNER`] of the owner's, or
    /// [`MAX_UPLOADS_PER_POOL`] of the repository's pool.
    pub fn start_upload(&self, repo: &str, owner: &str) -> io::Result<Option<String>> {
        let id = Id::random()?;
        let up = Upload {
            repo: repo.to_owned(),
            owner: owner.to_owned(),
            id: id.clone(),
            part: None,
            buf: Vec::new(),
            permit: None,
            hasher: Context::new(&SHA256),
            size: 0,
            touched: Instant::now(),
        };
        let pool = gc::pool_of(repo);
        let mut uploads = self.uploads();
        let mut q = self.quota();
        let slots = |m: &HashMap<String, Held>, k: &str| m.get(k).map_or(0, |h| h.slots);
        if uploads.len() >= MAX_UPLOADS
            || slots(&q.owners, owner) >= MAX_UPLOADS_PER_OWNER
            || slots(&q.pools, pool) >= MAX_UPLOADS_PER_POOL
        {
            return Ok(None);
        }
        q.owners.entry(owner.to_owned()).or_default().slots += 1;
        q.pools.entry(pool.to_owned()).or_default().slots += 1;
        let id = id.as_str().to_owned();
        uploads.insert(id.clone(), Arc::new(tokio::sync::Mutex::new(up)));
        Ok(Some(id))
    }

    /// Upload bytes one owner may hold: a quarter, or one largest blob.
    fn owner_bytes(&self) -> u64 {
        let l = self.limits;
        (l.max_upload_bytes / 4)
            .max(l.max_blob)
            .min(l.max_upload_bytes)
    }

    /// Upload bytes one pool may hold: half, and never less than one owner.
    fn pool_bytes(&self) -> u64 {
        (self.limits.max_upload_bytes / 2).max(self.owner_bytes())
    }

    /// Fails with [`StoreError::Full`] when adding `add` charged bytes to
    /// `idx` would take it and the open uploads past the total budget plus
    /// the upload space. The next collection brings the store back within
    /// budget, so the same push succeeds after it.
    fn room(&self, idx: &Index, add: u64) -> Result<(), StoreError> {
        let uploads = self.quota().bytes;
        let limit = self
            .limits
            .max_size
            .saturating_add(self.limits.max_upload_bytes);
        let charged = idx.charged();
        if charged.saturating_add(uploads).saturating_add(add) <= limit {
            return Ok(());
        }
        warn!(
            charged_bytes = charged,
            upload_bytes = uploads,
            limit_bytes = limit,
            "the cache store is full; refusing pushes until the next garbage collection"
        );
        Err(StoreError::Full)
    }

    /// Takes `n` more upload bytes for an upload of `owner` into `repo`, or
    /// fails when the total, the owner's share or the pool's share would
    /// pass its bound.
    fn reserve(&self, owner: &str, repo: &str, n: u64) -> Result<(), StoreError> {
        let (max_owner, max_pool) = (self.owner_bytes(), self.pool_bytes());
        let pool = gc::pool_of(repo);
        let mut q = self.quota();
        let bytes = |m: &HashMap<String, Held>, k: &str| m.get(k).map_or(0, |h| h.bytes);
        if q.bytes.saturating_add(n) > self.limits.max_upload_bytes
            || bytes(&q.owners, owner).saturating_add(n) > max_owner
            || bytes(&q.pools, pool).saturating_add(n) > max_pool
        {
            return Err(StoreError::UploadSpace);
        }
        q.bytes += n;
        q.owners.entry(owner.to_owned()).or_default().bytes += n;
        q.pools.entry(pool.to_owned()).or_default().bytes += n;
        Ok(())
    }

    /// Takes `n` upload bytes as [`Self::reserve`] does. When they
    /// do not fit, it first aborts the uploads that hold bytes or a part
    /// permit and have been idle for [`PART_IDLE`], then tries once more.
    async fn reserve_or_expire(&self, owner: &str, repo: &str, n: u64) -> Result<(), StoreError> {
        if self.reserve(owner, repo, n).is_ok() {
            return Ok(());
        }
        self.expire_where(|u| u.holds() && u.touched.elapsed() >= PART_IDLE)
            .await;
        self.reserve(owner, repo, n)
    }

    /// Gives back what `up` held: `slots` uploads, `bytes` and `permits`.
    fn release(&self, up: &Upload, slots: usize, bytes: u64, permits: usize) {
        let mut q = self.quota();
        q.bytes = q.bytes.saturating_sub(bytes);
        give_back(&mut q.owners, &up.owner, slots, bytes, permits);
        give_back(&mut q.pools, gc::pool_of(&up.repo), slots, bytes, 0);
    }

    /// Ends `up`: gives back its slot, bytes and permit, drops its buffer,
    /// and returns its multipart upload for the caller to abort or complete.
    fn end(&self, up: &mut Upload) -> Option<Box<dyn MultipartUpload>> {
        let permits = usize::from(up.permit.take().is_some());
        up.buf = Vec::new();
        self.release(up, 1, up.size, permits);
        up.part.take()
    }

    /// The upload `id` of `repo`, locked for this request. `Err(())` when
    /// another request holds it, `Ok(None)` when it does not exist.
    #[allow(clippy::result_unit_err)]
    pub fn upload(&self, repo: &str, id: &str) -> Result<Option<OwnedMutexGuard<Upload>>, ()> {
        let Some(slot) = self.uploads().get(id).cloned() else {
            return Ok(None);
        };
        self.lock_upload(repo, id, slot)
    }

    /// Locks `slot`, which the map held as the upload `id`. Expiry may have
    /// ended the upload since the lookup; once locked, it is checked to be in
    /// the map still, and nothing else can end it while the lock is held.
    fn lock_upload(
        &self,
        repo: &str,
        id: &str,
        slot: Slot,
    ) -> Result<Option<OwnedMutexGuard<Upload>>, ()> {
        let up = slot.try_lock_owned().map_err(|_| ())?;
        let open = self
            .uploads()
            .get(id)
            .is_some_and(|s| Arc::ptr_eq(s, OwnedMutexGuard::mutex(&up)));
        Ok((open && up.repo == repo).then_some(up))
    }

    /// Ends the upload `id` and deletes what it received.
    pub async fn abort(&self, id: &str, mut up: OwnedMutexGuard<Upload>) {
        self.uploads().remove(id);
        let part = self.end(&mut up);
        drop(up);
        if let Some(p) = part {
            abort_part(p).await;
        }
    }

    /// Gives `up` a part permit before a request writes to it, unless the
    /// store takes chunks directly, the request declares an empty body, or
    /// `up` holds one. With none free, it first aborts the uploads that hold
    /// one and have been idle for [`PART_IDLE`]. Fails with
    /// [`StoreError::PartsBusy`] when still none is free, or when the owner
    /// holds [`PART_PERMITS_PER_OWNER`]; the upload stays as it was.
    pub async fn take_permit(&self, up: &mut Upload, empty: bool) -> Result<(), StoreError> {
        if self.parts == Parts::Direct || empty || up.permit.is_some() {
            return Ok(());
        }
        if self.try_permit(up) {
            return Ok(());
        }
        self.expire_where(|u| u.permit.is_some() && u.touched.elapsed() >= PART_IDLE)
            .await;
        if self.try_permit(up) {
            Ok(())
        } else {
            Err(StoreError::PartsBusy)
        }
    }

    fn try_permit(&self, up: &mut Upload) -> bool {
        let mut q = self.quota();
        let held = q.owners.entry(up.owner.clone()).or_default();
        if held.permits >= PART_PERMITS_PER_OWNER {
            return false;
        }
        let Ok(p) = Arc::clone(&self.permits).try_acquire_owned() else {
            return false;
        };
        held.permits += 1;
        up.permit = Some(p);
        true
    }

    /// Appends `body` to the upload, hashing as it streams. A gap of `idle`
    /// between chunks fails with [`StoreError::Stalled`]. On error the caller
    /// aborts the upload.
    pub async fn append<S, E>(
        &self,
        up: &mut Upload,
        mut body: S,
        idle: Duration,
    ) -> Result<(), StoreError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
        E: fmt::Display,
    {
        up.touched = Instant::now();
        loop {
            let chunk = match tokio::time::timeout(idle, body.next()).await {
                Err(_) => return Err(StoreError::Stalled),
                Ok(None) => return Ok(()),
                Ok(Some(Err(e))) => return Err(StoreError::Body(e.to_string())),
                Ok(Some(Ok(c))) => c,
            };
            if chunk.is_empty() {
                continue;
            }
            let size = up.size.saturating_add(chunk.len() as u64);
            if size > self.limits.max_blob {
                return Err(StoreError::TooLarge(self.limits.max_blob));
            }
            let n = chunk.len() as u64;
            self.reserve_or_expire(&up.owner, &up.repo, n).await?;
            if let Err(e) = self.write(up, &chunk).await {
                self.release(up, 0, n, 0);
                return Err(e);
            }
            up.hasher.update(&chunk);
            up.size = size;
            up.touched = Instant::now();
        }
    }

    /// Writes `chunk`: on the volume as one part; on a bucket into the part
    /// buffer, sending each full part and waiting for it before more of the
    /// body is read, so an upload holds one buffer at most.
    async fn write(&self, up: &mut Upload, chunk: &Bytes) -> Result<(), StoreError> {
        if self.parts == Parts::Direct {
            return Ok(self.send_part(up, chunk.clone()).await?);
        }
        // A request that declared an empty body and sent bytes all the same.
        if up.permit.is_none() && !self.try_permit(up) {
            return Err(StoreError::PartsBusy);
        }
        let mut rest = &chunk[..];
        while !rest.is_empty() {
            if up.buf.capacity() == 0 {
                up.buf.reserve_exact(PART_SIZE);
            }
            let take = (PART_SIZE - up.buf.len()).min(rest.len());
            up.buf.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if up.buf.len() == PART_SIZE {
                let part = Bytes::from(std::mem::take(&mut up.buf));
                self.send_part(up, part).await?;
            }
        }
        Ok(())
    }

    async fn send_part(&self, up: &mut Upload, part: Bytes) -> Result<(), object_store::Error> {
        if up.part.is_none() {
            let key = Key::Data(up.id.clone()).path();
            up.part = Some(self.os.put_multipart(&key).await?);
        }
        match up.part.as_mut() {
            Some(p) => p.put_part(PutPayload::from(part)).await,
            None => Ok(()),
        }
    }

    /// Ends the upload `id` as blob `want`: verifies the digest, completes
    /// its data object, or puts it whole if it never filled a part, writes
    /// its marker and commits it into its repository. The upload is gone
    /// either way; it keeps its permit until its last bytes are sent.
    pub async fn finish(
        &self,
        id: &str,
        mut up: OwnedMutexGuard<Upload>,
        want: &Digest,
    ) -> Result<(), StoreError> {
        self.uploads().remove(id);
        let got = Digest::finish(up.hasher.clone());
        let (repo, size, data_id) = (up.repo.clone(), up.size, up.id.clone());
        let buf = Bytes::from(std::mem::take(&mut up.buf));
        let data = Key::Data(data_id.clone()).path();
        let marker = Key::Marker(want.clone(), data_id.clone()).path();
        let written = if &got == want {
            let part = up.part.take();
            async {
                match part {
                    Some(mut p) => {
                        let sent = async {
                            if !buf.is_empty() {
                                p.put_part(PutPayload::from(buf)).await?;
                            }
                            p.complete().await
                        }
                        .await;
                        if let Err(e) = sent {
                            abort_part(p).await;
                            return Err(e);
                        }
                    }
                    None => {
                        self.os.put(&data, PutPayload::from(buf)).await?;
                    }
                }
                self.os.put(&marker, PutPayload::default()).await
            }
            .await
            .map_err(StoreError::from)
        } else {
            Err(StoreError::DigestMismatch(want.clone()))
        };
        let part = self.end(&mut up);
        drop(up);
        if let Some(p) = part {
            abort_part(p).await;
        }
        if let Err(e) = written {
            if !matches!(e, StoreError::DigestMismatch(_)) {
                self.delete(vec![marker, data]).await;
            }
            return Err(e);
        }
        let committed = {
            let mut idx = self.index();
            self.room(&idx, idx.blob_charge(&repo, want, size))
                .map(|()| commit(&mut idx, &repo, want, Blob { size, id: data_id }))
        };
        match committed {
            Ok(doomed) => {
                self.delete(doomed).await;
                Ok(())
            }
            Err(e) => {
                self.delete(vec![marker, data]).await;
                Err(e)
            }
        }
    }

    /// Stores a manifest and, for a tag, points the tag at it. Every blob it
    /// references must already be linked in `repo`, or in `fallback`, the
    /// trusted repository that a branch repository reads through: such a blob
    /// is then linked into `repo` too, so the branch cache holds everything it
    /// references. A manifest of `fallback` that it reaches, such as a child
    /// of an image index, is copied into `repo` with a record of its own, and
    /// so on down, so the branch keeps the whole tree once the trusted scope
    /// evicts it. The check runs before anything is written and again under
    /// the lock that installs the manifest.
    pub async fn put_manifest(
        &self,
        repo: &str,
        fallback: Option<&str>,
        reference: &Reference,
        media_type: Option<&str>,
        body: Bytes,
    ) -> Result<Digest, StoreError> {
        let d = Digest::of(&body);
        if let Reference::Digest(want) = reference
            && *want != d
        {
            return Err(StoreError::DigestMismatch(want.clone()));
        }
        let (field, refs) = manifest_refs(&body)?;
        let media_type = media_type
            .map(str::to_owned)
            .or(field)
            .ok_or_else(|| StoreError::ManifestInvalid("no media type".to_owned()))?;
        if !valid_media_type(&media_type) {
            return Err(StoreError::ManifestInvalid("bad media type".to_owned()));
        }
        let tag_name = match reference {
            Reference::Tag(t) => Some(t.as_str()),
            Reference::Digest(_) => None,
        };
        let size = body.len() as u64;
        let check = |idx: &Index, refs: &[Digest]| {
            let borrowed = borrowed(idx, repo, fallback, refs)?;
            let adopted = adopted(idx, repo, fallback, refs)?;
            let charge = idx.manifest_charge(repo, &d, size, refs, tag_name);
            self.room(idx, charge.saturating_add(adopted.charge()))?;
            Ok::<_, StoreError>((borrowed, adopted))
        };
        let (_, first) = check(&self.index(), &refs)?;

        let (now, branch) = (now_secs(), fallback.is_some());
        let record = |media, refs| Manifest::new(media, refs, now, branch);
        let data_id = Id::random()?;
        let m = record(media_type, refs)?;
        let copies = first
            .manifests
            .into_iter()
            .map(|(c, media, refs)| Ok((c, record(media, refs)?)))
            .collect::<io::Result<Vec<_>>>()?;
        let tag = match reference {
            Reference::Tag(t) => Some((t.clone(), Id::random()?)),
            Reference::Digest(_) => None,
        };
        let data = Key::Data(data_id.clone()).path();
        let mut rest = vec![(Key::Marker(d.clone(), data_id.clone()).path(), Bytes::new())];
        rest.extend(
            std::iter::once((&d, &m))
                .chain(copies.iter().map(|(c, cm)| (c, cm)))
                .map(|(c, cm)| (record_key(repo, c, cm), Bytes::from(cm.record_text()))),
        );
        if let Some((t, id)) = &tag {
            let key = Key::Tag {
                repo: repo.to_owned(),
                tag: t.clone(),
                digest: d.clone(),
                id: id.clone(),
            };
            rest.push((key.path(), Bytes::new()));
        }
        let keys: Vec<Path> = std::iter::once(data.clone())
            .chain(rest.iter().map(|(k, _)| k.clone()))
            .collect();
        // The data first, so a marker never names a missing object. Then
        // the rest, [`RECORD_IO`] at a time: copied records can be many.
        let written = async {
            self.os.put(&data, PutPayload::from(body.clone())).await?;
            stream::iter(rest)
                .map(|(k, b)| async move { self.os.put(&k, PutPayload::from(b)).await })
                .buffer_unordered(RECORD_IO)
                .try_collect::<Vec<_>>()
                .await
        }
        .await;
        if let Err(e) = written {
            self.delete(keys).await;
            return Err(e.into());
        }

        let (outcome, doomed) = {
            let mut idx = self.index();
            let ready = check(&idx, &m.refs)
                .and_then(|(borrowed, fresh)| Ok((borrowed, fresh.take(repo, copies)?)));
            match ready {
                Err(e) => (Err(e), keys),
                Ok((borrowed, (keep, links, mut doomed))) => {
                    let blob = Blob { size, id: data_id };
                    doomed.extend(install(
                        &mut idx,
                        repo,
                        &d,
                        blob,
                        &borrowed,
                        m,
                        (keep, links),
                        tag,
                    ));
                    (Ok(()), doomed)
                }
            }
        };
        self.delete(doomed).await;
        outcome.map(|()| d)
    }

    /// The manifest `reference` of `repo`. Records the pull in memory; the
    /// next collection writes it to the record.
    pub fn manifest(&self, repo: &str, reference: &Reference) -> Option<FoundManifest> {
        let mut idx = self.index();
        let Index { blobs, repos, .. } = &mut *idx;
        let r = repos.get_mut(repo)?;
        let d = match reference {
            Reference::Tag(t) => r.tags.get(t)?.digest.clone(),
            Reference::Digest(d) => d.clone(),
        };
        let b = blobs.get(&d)?;
        let m = r.manifests.get_mut(&d)?;
        m.last_used = now_secs();
        Some(FoundManifest {
            media_type: m.media_type.clone(),
            blob: Found {
                size: b.size,
                id: b.id.clone(),
            },
            digest: d,
        })
    }

    /// Deletes uploads that no request holds and that have been idle for
    /// `max_age`, or for [`PART_IDLE`] while holding received bytes or a part
    /// permit. Returns how many.
    pub async fn expire_uploads(&self, max_age: Duration) -> usize {
        let part_idle = PART_IDLE.min(max_age);
        self.expire_where(|u| {
            let idle = u.touched.elapsed();
            idle >= max_age || (u.holds() && idle >= part_idle)
        })
        .await
    }

    /// Deletes the uploads that no request holds and that `doomed` picks.
    async fn expire_where(&self, doomed: impl Fn(&Upload) -> bool) -> usize {
        let mut parts = Vec::new();
        let mut n = 0;
        self.uploads().retain(|_, slot| match slot.try_lock() {
            Ok(mut up) if doomed(&up) => {
                parts.extend(self.end(&mut up));
                n += 1;
                false
            }
            _ => true,
        });
        for p in parts {
            abort_part(p).await;
        }
        n
    }

    /// Runs one garbage collection (see [`gc`]): deletes the retry list,
    /// applies the plan to the index under the lock, deletes what it removed
    /// after releasing it, then writes the records whose last-used time
    /// changed.
    pub async fn gc(&self, budgets: &dyn Budgets, grace: Duration) -> GcReport {
        self.retry_deletes().await;
        let (report, rounds) = self.apply(budgets, grace);
        for round in rounds {
            self.delete(round).await;
        }
        self.write_last_used().await;
        report
    }

    /// Applies one plan. Returns the keys to delete in three rounds: records
    /// and tag markers, then blob markers, then data objects, so a crash
    /// between rounds leaves only what the next open cleans.
    fn apply(&self, budgets: &dyn Budgets, grace: Duration) -> (GcReport, [Vec<Path>; 3]) {
        let mut idx = self.index();
        let plan = gc::plan(&idx, budgets, now_secs(), grace.as_secs(), gc::ENTRY_COST);
        let mut report = GcReport::default();
        let [mut repo_keys, mut markers, mut data] = [Vec::new(), Vec::new(), Vec::new()];
        for (name, d, reason) in &plan.evict {
            let Some(repo) = idx.repos.get_mut(name) else {
                continue;
            };
            let Some(m) = repo.manifests.remove(d) else {
                continue;
            };
            repo_keys.push(
                Key::Record {
                    repo: name.clone(),
                    digest: d.clone(),
                    id: m.record,
                }
                .path(),
            );
            let tags: Vec<String> = repo
                .tags
                .iter()
                .filter(|(_, t)| t.digest == *d)
                .map(|(k, _)| k.clone())
                .collect();
            for t in tags {
                if let Some(old) = repo.tags.remove(&t) {
                    repo_keys.push(
                        Key::Tag {
                            repo: name.clone(),
                            tag: t,
                            digest: old.digest,
                            id: old.id,
                        }
                        .path(),
                    );
                }
            }
            match reason {
                Reason::Pool => report.evicted_pool += 1,
                Reason::Volume => report.evicted_volume += 1,
            }
        }
        for (name, d) in &plan.unlink {
            if let Some(repo) = idx.repos.get_mut(name) {
                repo.links.remove(d);
            }
        }
        for d in &plan.delete {
            let Some(b) = idx.blobs.remove(d) else {
                continue;
            };
            report.deleted_blobs += 1;
            report.freed_bytes += b.size;
            markers.push(Key::Marker(d.clone(), b.id.clone()).path());
            data.push(Key::Data(b.id).path());
        }
        idx.repos
            .retain(|_, r| !(r.links.is_empty() && r.manifests.is_empty() && r.tags.is_empty()));
        idx.recount();
        (report, [repo_keys, markers, data])
    }

    /// Writes each manifest whose last-used time differs from its record to
    /// a fresh record key, and swaps the new key in where the index still
    /// names the old one. A failed write leaves the manifest changed for the
    /// next pass.
    async fn write_last_used(&self) {
        let changed: Vec<(String, Digest, Id, u64, String)> = {
            let idx = self.index();
            idx.repos
                .iter()
                .flat_map(|(name, r)| {
                    r.manifests
                        .iter()
                        .filter(|(_, m)| m.last_used != m.persisted)
                        .map(move |(d, m)| {
                            (
                                name.clone(),
                                d.clone(),
                                m.record.clone(),
                                m.last_used,
                                m.record_text(),
                            )
                        })
                })
                .collect()
        };
        if changed.is_empty() {
            return;
        }
        let written: Vec<_> = stream::iter(changed)
            .map(|(repo, d, old, used, text)| async move {
                let id = Id::random()?;
                let key = Key::Record {
                    repo: repo.clone(),
                    digest: d.clone(),
                    id: id.clone(),
                };
                self.os.put(&key.path(), PutPayload::from(text)).await?;
                Ok::<_, StoreError>((repo, d, old, used, id))
            })
            .buffer_unordered(RECORD_IO)
            .filter_map(|r| async move {
                r.inspect_err(|e| warn!(error = %e, "recording manifest pulls"))
                    .ok()
            })
            .collect()
            .await;
        let doomed: Vec<Path> = {
            let mut idx = self.index();
            written
                .into_iter()
                .map(|(repo, d, old, used, id)| {
                    let m = idx
                        .repos
                        .get_mut(&repo)
                        .and_then(|r| r.manifests.get_mut(&d))
                        .filter(|m| m.record == old);
                    // The new key replaces the old one, or loses to a push or
                    // an eviction that came in between.
                    let gone = match m {
                        Some(m) => {
                            m.record = id;
                            m.persisted = used;
                            old
                        }
                        None => id,
                    };
                    Key::Record {
                        repo,
                        digest: d,
                        id: gone,
                    }
                    .path()
                })
                .collect()
        };
        self.delete(doomed).await;
    }

    /// Totals for the gauges.
    pub fn stats(&self) -> Stats {
        let idx = self.index();
        Stats {
            bytes: idx.blobs.values().map(|b| b.size).sum(),
            blobs: idx.blobs.len() as u64,
            manifests: idx.repos.values().map(|r| r.manifests.len() as u64).sum(),
        }
    }

    /// Every key the index names. Also checks that the index's running
    /// counts match a fresh count.
    #[cfg(test)]
    pub(super) fn keys(&self) -> std::collections::BTreeSet<String> {
        let mut idx = self.index();
        let running = (idx.bytes, idx.entries);
        idx.recount();
        assert_eq!(running, (idx.bytes, idx.entries), "running counts drifted");
        let mut out = std::collections::BTreeSet::new();
        for (d, b) in &idx.blobs {
            out.insert(Key::Data(b.id.clone()).to_string());
            out.insert(Key::Marker(d.clone(), b.id.clone()).to_string());
        }
        for (name, r) in &idx.repos {
            for (d, m) in &r.manifests {
                let k = Key::Record {
                    repo: name.clone(),
                    digest: d.clone(),
                    id: m.record.clone(),
                };
                out.insert(k.to_string());
            }
            for (tag, t) in &r.tags {
                let k = Key::Tag {
                    repo: name.clone(),
                    tag: tag.clone(),
                    digest: t.digest.clone(),
                    id: t.id.clone(),
                };
                out.insert(k.to_string());
            }
        }
        out
    }

    /// Every key in the store.
    #[cfg(test)]
    pub(super) async fn listed(&self) -> std::collections::BTreeSet<String> {
        self.os
            .list(None)
            .map_ok(|m| m.location.to_string())
            .try_collect()
            .await
            .unwrap_or_default()
    }

    /// The last-used time of each manifest record in the store, read from
    /// the store.
    #[cfg(test)]
    pub(super) async fn recorded_times(&self) -> Vec<u64> {
        let mut out = Vec::new();
        for key in self.listed().await {
            if !key.contains("/_manifests/") {
                continue;
            }
            let Ok(r) = self.os.get(&Path::from(key)).await else {
                continue;
            };
            let text = r.bytes().await.unwrap_or_default();
            let text = String::from_utf8_lossy(&text);
            out.extend(text.lines().nth(1).and_then(|l| l.parse::<u64>().ok()));
        }
        out
    }

    /// The blobs linked in `repo`.
    #[cfg(test)]
    pub(super) fn links(&self, repo: &str) -> Vec<Digest> {
        self.index()
            .repos
            .get(repo)
            .map_or_default(|r| r.links.keys().cloned().collect())
    }

    /// Whether every manifest's record holds its last-used time.
    #[cfg(test)]
    pub(super) fn persisted(&self) -> bool {
        self.index()
            .repos
            .values()
            .flat_map(|r| r.manifests.values())
            .all(|m| m.last_used == m.persisted)
    }

    /// Sets every manifest's last-used time to `t`, as a pull at `t` would.
    #[cfg(test)]
    pub(super) fn set_last_used(&self, t: u64) {
        for r in self.index().repos.values_mut() {
            for m in r.manifests.values_mut() {
                m.last_used = t;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use object_store::memory::InMemory;

    use super::*;
    use crate::registry::testing::Probe;

    const LIMITS: StoreLimits = StoreLimits {
        max_blob: 1 << 20,
        max_upload_bytes: 4 << 20,
        max_size: u64::MAX,
    };

    /// Recording a pull is bookkeeping: when the store refuses the write, the
    /// manifest is still served, and the next pass tries again.
    #[tokio::test]
    async fn a_failed_pull_record_does_not_fail_the_read() {
        let probe = Arc::new(Probe::new(Arc::new(InMemory::new())));
        let store = Store::open(probe.clone(), LIMITS, Parts::Buffered)
            .await
            .unwrap();
        let body = br#"{"schemaVersion":2,"mediaType":"application/vnd.oci.image.index.v1+json","manifests":[]}"#;
        let tag = Reference::Tag("t".into());
        let d = store
            .put_manifest("ns/p/app", None, &tag, None, Bytes::from_static(body))
            .await
            .unwrap();
        store.set_last_used(1);
        probe.fail_puts(true);
        let big = gc::FixedBudgets {
            pool: u64::MAX,
            total: u64::MAX,
        };
        store.gc(&big, Duration::from_hours(1)).await;
        assert!(!store.persisted());
        let found = store.manifest("ns/p/app", &tag).unwrap();
        assert_eq!(found.digest, d);
        assert!(store.read(&found.blob, None).await.unwrap().is_some());
        // Once the store answers again, the pass writes the record.
        probe.fail_puts(false);
        store.gc(&big, Duration::from_hours(1)).await;
        assert!(store.persisted());
        assert_eq!(store.keys(), store.listed().await);
    }

    #[test]
    fn records_round_trip() {
        let m = Manifest {
            media_type: "application/vnd.oci.image.index.v1+json".into(),
            refs: {
                let mut r = vec![Digest::of(b"a"), Digest::of(b"b")];
                r.sort();
                r
            },
            last_used: 42,
            persisted: 42,
            record: Id::random().unwrap(),
            branch: false,
        };
        let back = Manifest::parse_record(&m.record_text(), m.record.clone()).unwrap();
        assert_eq!(
            (&back.media_type, &back.refs, back.last_used, back.branch),
            (&m.media_type, &m.refs, m.last_used, false)
        );
        // A branch scope's record says so; a record without the line is trusted.
        let branch = Manifest {
            branch: true,
            ..m.clone()
        };
        let text = branch.record_text();
        assert_eq!(text.lines().nth(2), Some(BRANCH_LINE));
        let back = Manifest::parse_record(&text, m.record.clone()).unwrap();
        assert_eq!((back.refs, back.branch), (m.refs.clone(), true));
        for bad in ["", "\n1\n", "x\nnot a time\n", "x\n1\nsha256:00\n"] {
            assert!(
                Manifest::parse_record(bad, m.record.clone()).is_none(),
                "{bad:?}"
            );
        }
    }

    /// Every manifest shape a cache push sends parses to its media type and
    /// references, whatever else it holds; a malformed one is refused.
    #[test]
    fn manifest_bodies_parse_to_their_references() {
        let (a, b, c) = (Digest::of(b"a"), Digest::of(b"b"), Digest::of(b"c"));
        let mut abc = vec![a.clone(), b.clone(), c.clone()];
        abc.sort();
        let image = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": {"mediaType": "application/vnd.buildkit.cacheconfig.v0", "digest": a.to_string(), "size": 1},
            "layers": [
                {"mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": b.to_string(), "size": 1,
                 "annotations": {"buildkit/createdat": "x", "containerd.io/uncompressed": c.to_string()}},
                {"mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": c.to_string(), "size": 1},
                {"mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": b.to_string(), "size": 1},
            ],
            "annotations": {"k": "v"},
            "subject": {"mediaType": "x/y", "digest": "sha512:00", "size": 1},
        });
        let index = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.index.v1+json",
            "manifests": [{"mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": a.to_string(), "size": 1,
                           "platform": {"architecture": "amd64", "os": "linux"}}],
        });
        let docker = serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.docker.distribution.manifest.v2+json",
            "config": {"digest": a.to_string()},
            "layers": [{"digest": b.to_string()}, {"digest": c.to_string()}],
        });
        let artifact = serde_json::json!({
            "mediaType": "application/vnd.oci.artifact.manifest.v1+json",
            "blobs": [{"digest": c.to_string()}],
        });
        let empty = serde_json::json!({"schemaVersion": 2, "manifests": []});
        let cases = [
            (
                image,
                Some("application/vnd.oci.image.manifest.v1+json"),
                abc.clone(),
            ),
            (
                index,
                Some("application/vnd.oci.image.index.v1+json"),
                vec![a.clone()],
            ),
            (
                docker,
                Some("application/vnd.docker.distribution.manifest.v2+json"),
                abc,
            ),
            (
                artifact,
                Some("application/vnd.oci.artifact.manifest.v1+json"),
                vec![c],
            ),
            (empty, None, vec![]),
        ];
        for (body, media, refs) in cases {
            let got = manifest_refs(&serde_json::to_vec(&body).unwrap()).unwrap();
            assert_eq!((got.0.as_deref(), got.1), (media, refs), "{body}");
        }
        let a = a.to_string();
        for bad in [
            "[]".to_owned(),
            "not json".to_owned(),
            r#"{"layers":[{"size":1}]}"#.to_owned(),
            r#"{"layers":{"digest":"x"}}"#.to_owned(),
            r#"{"config":{"digest":"sha512:00"}}"#.to_owned(),
            format!(r#"{{"manifests":[{{"digest":"{}"}}]}}"#, a.to_uppercase()),
            r#"{"mediaType":1}"#.to_owned(),
        ] {
            assert!(
                matches!(
                    manifest_refs(bad.as_bytes()),
                    Err(StoreError::ManifestInvalid(_))
                ),
                "{bad}"
            );
        }
    }

    /// Tags and tiny manifests cost almost no blob bytes, so a pool could
    /// hold any number of them. Each entry is charged [`gc::ENTRY_COST`],
    /// and a collection keeps only as many as the budget pays for.
    #[tokio::test]
    async fn tags_and_tiny_manifests_count_against_the_budget() {
        let store = Store::open(Arc::new(InMemory::new()), LIMITS, Parts::Buffered)
            .await
            .unwrap();
        let index = Bytes::from_static(
            br#"{"schemaVersion":2,"mediaType":"application/vnd.oci.image.index.v1+json","manifests":[]}"#,
        );
        for i in 0..100 {
            let tag = Reference::Tag(format!("t{i}"));
            store
                .put_manifest("ns/p/app", None, &tag, None, index.clone())
                .await
                .unwrap();
        }
        for i in 0..50 {
            let body = format!(r#"{{"mediaType":"x/y","n":{i}}}"#);
            let tag = Reference::Tag(format!("m{i}"));
            store
                .put_manifest("ns/p/app", None, &tag, None, Bytes::from(body))
                .await
                .unwrap();
        }
        let budget = 20 * gc::ENTRY_COST;
        let entries = |store: &Store| {
            let idx = store.index();
            idx.repos
                .values()
                .map(|r| {
                    let manifests: usize = r.manifests.values().map(|m| 1 + m.refs.len()).sum();
                    r.links.len() + r.tags.len() + manifests
                })
                .sum::<usize>() as u64
        };
        assert!(entries(&store) * gc::ENTRY_COST > budget);
        let b = gc::FixedBudgets {
            pool: budget,
            total: u64::MAX,
        };
        store.gc(&b, Duration::ZERO).await;
        let kept = entries(&store);
        assert!(
            kept > 0 && kept * gc::ENTRY_COST + store.stats().bytes <= budget,
            "{kept}"
        );
        assert_eq!(store.keys(), store.listed().await);
    }

    /// A branch index over many trusted manifests copies each one with a
    /// record of its own, but writes at most [`RECORD_IO`] records at once.
    #[tokio::test]
    async fn adopted_records_are_written_a_bounded_number_at_once() {
        let probe = Arc::new(Probe::new(Arc::new(InMemory::new())));
        let store = Store::open(probe.clone(), LIMITS, Parts::Buffered)
            .await
            .unwrap();
        let mut children = Vec::new();
        for i in 0..3 * RECORD_IO {
            let body = Bytes::from(format!(r#"{{"mediaType":"x/y","n":{i}}}"#));
            let d = Digest::of(&body);
            let at = Reference::Digest(d.clone());
            store
                .put_manifest("ns/p/app", None, &at, None, body)
                .await
                .unwrap();
            children
                .push(serde_json::json!({"mediaType": "x/y", "digest": d.to_string(), "size": 1}));
        }
        let index = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.index.v1+json",
            "manifests": children,
        }))
        .unwrap();
        store
            .put_manifest(
                "ns/p/br",
                Some("ns/p/app"),
                &Reference::Tag("main".into()),
                None,
                Bytes::from(index),
            )
            .await
            .unwrap();
        let copies = store.index().repos["ns/p/br"].manifests.len();
        assert_eq!(copies, 3 * RECORD_IO + 1);
        assert!(probe.peak_puts() <= RECORD_IO, "{}", probe.peak_puts());
        assert_eq!(store.keys(), store.listed().await);
    }

    /// Expiry can end an upload after a request has looked it up and before
    /// the request locks it. The request then finds no upload, so it cannot
    /// reserve bytes that no later end gives back.
    #[tokio::test]
    async fn an_upload_that_expires_before_its_lock_is_gone() {
        let store = Store::open(Arc::new(InMemory::new()), LIMITS, Parts::Direct)
            .await
            .unwrap();
        let id = store.start_upload("ns/p/app", "w").unwrap().unwrap();
        let slot = store.uploads().get(&id).cloned().unwrap();
        assert_eq!(store.expire_uploads(Duration::ZERO).await, 1);
        assert!(store.lock_upload("ns/p/app", &id, slot).unwrap().is_none());
        let q = store.quota();
        assert_eq!((q.bytes, q.owners.len()), (0, 0));
    }
}
