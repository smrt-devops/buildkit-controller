//! The leader's reconcile loop. One task per leadership term that runs pool
//! passes on Pool events, Pod events, CA Secret changes and requeue
//! deadlines, and on claim events (a pool is sized for its pending claims).
//! Nothing is polled. Every pass runs
//! inside the term's future, so dropping it (leadership lost) stops them all.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use buildkit_controller_api::claim::BuildKitClaim;
use buildkit_controller_api::v1alpha1::BuildKitPool;
use futures::stream::{FuturesUnordered, StreamExt};
use futures::{Stream, stream};
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::jiff::{SignedDuration, Timestamp};
use kube::runtime::reflector::{self, Store};
use kube::runtime::watcher;
use kube::{Client, ResourceExt};
use tokio::time::Instant;
use tracing::{Instrument, debug, info, info_span, warn};

use super::exec::CaGuard;
use super::hosts::{self, Hosts, RESOLVE_EVERY, Resolve, SystemResolver};
use super::metrics::{PodCounts, ReconcileMetrics, TermGauges};
use super::ops::{KubeClient, Timed};
use super::pass::{self, CaView, PoolMemory, Settings};
use super::plan::{PlanConfig, REAPPLY_AFTER};
use super::pods::{Alloc, WorkerPod};
use super::registry_tls;
use crate::alloc::claims;
use crate::config::{Config, ElectionTiming};
use crate::pki::LoadOutcome;
use crate::render::{ANN_CLAIM_UID, LABEL_POOL};
use crate::runtime::AppContext;
use crate::runtime::hooks::LeaderWork;
use crate::runtime::leader::BoxFut;
use crate::runtime::metrics::Metrics;
use crate::runtime::stores::{ClaimEvent, NamespaceReport, PodEvent, Unlisted, pool_watch};
use crate::telemetry::joined;

/// `(namespace, name)` of a pool.
pub type PoolKey = (String, String);

/// Why passes are due.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// One pool changed (its own event or one of its pods').
    Pool(PoolKey),
    /// Every pool (CA change, pod relist or lag).
    All,
}

/// Runs passes for due pools until `triggers` ends; never two passes of one
/// pool at once (a trigger during a pass reruns it afterwards). `run`
/// returns the pool's next requeue (`None`: wait for events).
pub async fn schedule<T, A, F, Fut>(triggers: T, all: A, mut run: F)
where
    T: Stream<Item = Trigger>,
    A: Fn() -> Vec<PoolKey>,
    F: FnMut(PoolKey) -> Fut,
    Fut: Future<Output = (PoolKey, Option<Duration>)>,
{
    let mut triggers = std::pin::pin!(triggers);
    let mut inflight = FuturesUnordered::new();
    let mut running: BTreeSet<PoolKey> = BTreeSet::new();
    let mut rerun: BTreeSet<PoolKey> = BTreeSet::new();
    let mut dirty: BTreeSet<PoolKey> = BTreeSet::new();
    let mut deadlines: HashMap<PoolKey, Instant> = HashMap::new();
    loop {
        for k in std::mem::take(&mut dirty) {
            if running.contains(&k) {
                rerun.insert(k);
            } else {
                deadlines.remove(&k);
                running.insert(k.clone());
                inflight.push(run(k));
            }
        }
        let next = deadlines.values().min().copied();
        tokio::select! {
            t = triggers.next() => match t {
                None => return,
                Some(Trigger::Pool(k)) => { dirty.insert(k); }
                Some(Trigger::All) => dirty.extend(all()),
            },
            Some((k, requeue)) = inflight.next(), if !inflight.is_empty() => {
                running.remove(&k);
                if let Some(d) = requeue {
                    deadlines.insert(k.clone(), Instant::now() + d);
                }
                if rerun.remove(&k) {
                    dirty.insert(k);
                }
            }
            () = sleep_until(next), if next.is_some() => {
                let now = Instant::now();
                let due: Vec<PoolKey> =
                    deadlines.iter().filter(|(_, t)| **t <= now).map(|(k, _)| k.clone()).collect();
                for k in due {
                    deadlines.remove(&k);
                    dirty.insert(k);
                }
            }
        }
    }
}

async fn sleep_until(t: Option<Instant>) {
    match t {
        Some(t) => tokio::time::sleep_until(t).await,
        None => std::future::pending().await,
    }
}

/// The [`LeaderWork`] the runtime starts per leadership term.
pub struct Reconciler {
    ctx: AppContext,
    metrics: ReconcileMetrics,
    /// The v0.1.0 cache volumes are gone ([`super::sweep`]). v0.1.0 upgrade
    /// shim: remove in the release after 0.2.0.
    swept: Arc<AtomicBool>,
    /// Resolves `allowHosts` names. Each term builds its own [`Hosts`] from it.
    resolver: Arc<dyn Resolve>,
}

impl Reconciler {
    /// Registers the metrics; build once.
    #[must_use]
    pub fn new(ctx: &AppContext) -> Self {
        Self {
            metrics: ReconcileMetrics::register(ctx.metrics()),
            ctx: ctx.clone(),
            swept: Arc::default(),
            resolver: Arc::new(SystemResolver),
        }
    }
}

impl LeaderWork for Reconciler {
    fn run(&self, term: u64) -> BoxFut {
        let (ctx, metrics) = (self.ctx.clone(), self.metrics.clone());
        let side = side_work(ctx.clone(), Arc::clone(&self.swept));
        Box::pin(
            run_term(ctx, metrics, term_hosts(&self.resolver), side)
                .instrument(info_span!("reconcile", term)),
        )
    }
}

/// The `allowHosts` cache of a new leadership term: no addresses, so a replica
/// that leads again never applies addresses from an earlier term.
pub(super) fn term_hosts(resolver: &Arc<dyn Resolve>) -> Arc<Hosts> {
    Arc::new(Hosts::new(Arc::clone(resolver)))
}

/// The planner's settings from the config. `status.endpoint` is the endpoint
/// the API returns, so it is the tunnel path when `edge.endpoint` is empty.
fn plan_config(c: &Config) -> PlanConfig {
    let mut plan = PlanConfig {
        endpoint: c.edge.client_endpoint().to_owned(),
        server_name: c.edge.server_name.clone(),
        ..PlanConfig::default()
    };
    if let Some((_, min_left)) = c.test_worker_thresholds() {
        plan.worker_cert_min_left = SignedDuration::from_secs(min_left.whole_seconds());
    }
    plan
}

fn settings(ctx: &AppContext) -> Settings {
    let c = ctx.config();
    Settings {
        plan: plan_config(c),
        worker_cert_validity: c.leaf_validity().worker_serving,
        render: c.render_config(ctx.namespace()),
        ca_secret_name: c.pki.ca_secret_name.clone(),
        replica: ctx.replica().to_owned(),
        issuers: c.auth.oidc.iter().map(|o| o.url.clone()).collect(),
    }
}

/// Everything a term's passes share.
struct Term {
    ctx: AppContext,
    ops: Timed<KubeClient>,
    guard: CaGuard,
    settings: Settings,
    pools: Store<BuildKitPool>,
    /// Namespaces the Pool watch gave up on.
    pools_unlisted: Unlisted,
    ca: Mutex<CaView>,
    memory: Mutex<HashMap<PoolKey, PoolMemory>>,
    metrics: ReconcileMetrics,
    /// Namespaces whose claims are served.
    served: HashSet<String>,
    /// `allowHosts` addresses.
    hosts: Arc<Hosts>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn run_term(
    ctx: AppContext,
    metrics: ReconcileMetrics,
    hosts: Arc<Hosts>,
    side: impl Future<Output = ()>,
) {
    info!("reconciler started");
    let _gauges = TermGauges(metrics.clone());
    let client: Client = ctx.client();
    let report = NamespaceReport::log("controller");
    let pools_unlisted = report.unlisted_namespaces();
    let (pools, pool_triggers) = leader_pools(
        &client,
        ctx.config().watched_namespaces(),
        ctx.namespace(),
        report,
        Arc::clone(ctx.metrics()),
    );
    let pod_triggers = stream::unfold(ctx.pod_events(), |mut sub| async move {
        let ev = sub.recv().await?;
        let t = match &ev {
            PodEvent::Apply(p) | PodEvent::Delete(p) => p
                .labels()
                .get(LABEL_POOL)
                .map(|pool| Trigger::Pool((p.namespace().unwrap_or_default(), pool.clone()))),
            PodEvent::Resync => Some(Trigger::All),
        };
        Some((t, sub))
    })
    .filter_map(std::future::ready);
    // A claim that waits, binds or goes changes its pool's demand.
    let claim_triggers = stream::unfold(ctx.claim_events(), |mut sub| async move {
        let ev = sub.recv().await?;
        let t = match &ev {
            ClaimEvent::Apply(c) | ClaimEvent::Delete(c) => Trigger::Pool(claims::pool_key(c)),
            ClaimEvent::Resync => Trigger::All,
        };
        Some((t, sub))
    });

    // One receiver. The view starts at the version it marks seen, so no CA
    // change between the two can be missed.
    let mut ca_rx = ctx.ca_secret();
    let term = Arc::new(Term {
        ops: Timed::new(
            KubeClient(client),
            call_timeout(&ctx.config().election_timing()),
        ),
        guard: CaGuard::default(),
        settings: settings(&ctx),
        pools: pools.clone(),
        pools_unlisted,
        ca: Mutex::new(CaView {
            epoch: 0,
            secret: ca_rx.borrow_and_update().secret.clone(),
        }),
        memory: Mutex::new(HashMap::new()),
        metrics,
        served: ctx.config().served_claim_namespaces(ctx.namespace()),
        hosts,
        ctx: ctx.clone(),
    });
    let ca_triggers = stream::unfold((ca_rx, Arc::clone(&term)), |(mut rx, term)| async move {
        rx.changed().await.ok()?;
        let secret = rx.borrow_and_update().secret.clone();
        {
            let mut ca = lock(&term.ca);
            ca.epoch += 1;
            ca.secret = secret;
        }
        Some((Trigger::All, (rx, term)))
    });

    let host_triggers = host_triggers(Arc::clone(&term));
    // The CA pass runs once at leadership start, then with every `All`.
    let triggers = stream::once(std::future::ready(Trigger::Pool(ca_key()))).chain(stream::select(
        stream::select(pool_triggers, pod_triggers),
        stream::select(ca_triggers, stream::select(claim_triggers, host_triggers)),
    ));
    let all = {
        let term = Arc::clone(&term);
        move || all_keys(&term.pools.state(), lock(&term.memory).keys())
    };
    let passes = schedule(triggers, all, |key| {
        let term = Arc::clone(&term);
        async move {
            let requeue = pass_once(&term, &key).await;
            (key, requeue)
        }
    });
    // The side work never ends on its own; the passes end with the watches.
    tokio::select! {
        () = passes => {}
        () = side => {}
    }
    info!("reconciler stopped: watches ended");
}

/// The leader's own Pool watch of `namespaces`, the store a pass reads the
/// pool from, and its pass triggers. Like the shared Pool store, it leaves out
/// the controller's namespace `own` ([`pool_watch`]). A namespace that cannot
/// be listed is given up after a while rather than holding every pool. Its
/// pools stay in the store as last listed, and `report` records it, so that
/// passes leave them alone ([`pool_of`]).
fn leader_pools(
    client: &Client,
    namespaces: &[String],
    own: &str,
    report: NamespaceReport,
    metrics: Arc<Metrics>,
) -> (
    Store<BuildKitPool>,
    impl Stream<Item = Trigger> + Send + 'static,
) {
    let (pools, writer) = reflector::store();
    let events = pool_watch(client, namespaces, Some(own), pools.clone(), report);
    let triggers = reflector::reflector(writer, events).filter_map(move |ev| {
        let t = match ev {
            Ok(ev) => pool_trigger(&ev),
            Err(e) => {
                warn!(error = %e, "pool watch error");
                metrics.watch_error("controller");
                None
            }
        };
        std::future::ready(t)
    });
    (pools, triggers)
}

/// Every [`RESOLVE_EVERY`], resolves the `allowHosts` names of every pool in
/// the store and passes each pool whose view differs from the one its latest
/// pass used ([`Hosts::due`]), so a change another pool's pass noticed first
/// still reaches every pool that lists the name. The lookups run inside the
/// stream, so passes go on while they wait.
fn host_triggers(term: Arc<Term>) -> impl Stream<Item = Trigger> {
    let mut tick = tokio::time::interval(RESOLVE_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    stream::unfold((tick, term), |(mut tick, term)| async move {
        tick.tick().await;
        let pools = term.pools.state();
        let per_pool: Vec<(PoolKey, BTreeSet<String>)> = pools
            .iter()
            .map(|p| {
                (
                    (p.namespace().unwrap_or_default(), p.name_any()),
                    hosts::names(p),
                )
            })
            .filter(|(_, n)| !n.is_empty())
            .collect();
        let all: BTreeSet<String> = per_pool
            .iter()
            .flat_map(|(_, n)| n.iter().cloned())
            .collect();
        term.hosts.refresh(&all).await;
        let due: Vec<Trigger> = term
            .hosts
            .due(&per_pool)
            .into_iter()
            .map(Trigger::Pool)
            .collect();
        Some((stream::iter(due), (tick, term)))
    })
    .flatten()
}

/// Leader work beside the passes: the sweep of v0.1.0 cache volumes, once per
/// process (v0.1.0 upgrade shim: remove in the release after 0.2.0), then the
/// cache registry certificate. Never returns.
async fn side_work(ctx: AppContext, swept: Arc<AtomicBool>) {
    let client = ctx.client();
    if !swept.load(Ordering::Relaxed)
        && super::sweep::old_cache_volumes(&client, ctx.config().watched_namespaces()).await
    {
        swept.store(true, Ordering::Relaxed);
    }
    let c = &ctx.config().registry;
    if c.host.is_empty() {
        return std::future::pending().await;
    }
    let target = registry_tls::Target {
        namespace: ctx.namespace().to_owned(),
        secret_name: c.tls_secret_name.clone(),
        server_name: c.server_name().to_owned(),
        validity: ctx.config().leaf_validity().edge_serving,
    };
    let ca = ctx.ca_secret();
    registry_tls::keep(client, target, move || {
        let view = CaView {
            epoch: 0,
            secret: ca.borrow().secret.clone(),
        };
        match pass::load_ca(&view, Timestamp::now()) {
            LoadOutcome::Valid(b) => Some(*b),
            _ => None,
        }
    })
    .await;
}

async fn pass_once(term: &Term, key: &PoolKey) -> Option<Duration> {
    if *key == ca_key() {
        return ca_pass_once(term).await;
    }
    let Some(pool) = pool_of(term.pools.state(), key, &term.pools_unlisted) else {
        lock(&term.memory).remove(key);
        term.metrics.forget(&key.0, &key.1);
        debug!(namespace = %key.0, pool = %key.1, "pool gone or its namespace unlisted");
        return None;
    };
    let span = info_span!("reconcile", namespace = %key.0, pool = %key.1);
    async {
        let started = std::time::Instant::now();
        let names = hosts::names(&pool);
        term.hosts.refresh(&names).await;
        let view = term.hosts.view(&names);
        term.hosts.passed(key, view.clone());
        let mut mem = lock(&term.memory).remove(key).unwrap_or_default();
        let ca = lock(&term.ca).clone();
        let pods = term.ctx.pods().state();
        let claims = term.ctx.claims_unlisted().listed(term.ctx.claims().state());
        let waiting = waiting(
            &claims,
            &pods,
            &term.served,
            key,
            &pool.uid().unwrap_or_default(),
        );
        // Boxed: the pass future (pod spawns and Secret writes) is too large for the stack.
        let out = Box::pin(pass::run(
            &term.ops,
            &term.guard,
            &term.settings,
            &pool,
            &pods,
            &ca,
            &mut mem,
            waiting,
            &view,
            Timestamp::now(),
        ))
        .await;
        lock(&term.memory).insert(key.clone(), mem);
        let workers: Vec<WorkerPod> = pods
            .iter()
            .filter_map(|p| WorkerPod::from_pod(p, &key.0, &key.1, &pool.uid().unwrap_or_default()))
            .collect();
        let counts = PodCounts::of(&workers);
        term.metrics.set_max(&key.0, &key.1, pool.spec.scaling.max);
        let elapsed = started.elapsed();
        term.metrics.pass(
            &key.0,
            &key.1,
            out.report.status_sent.as_ref().or(pool.status.as_ref()),
            counts,
            &out.report,
            elapsed.as_secs_f64(),
        );
        let duration_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        log_pass(duration_ms, &out);
        out.requeue
    }
    .instrument(span)
    .await
}

/// The pool a pass of `key` acts on. A pool of a namespace the Pool watch gave
/// up on is as last listed and may be gone, so the pass leaves it alone, as it
/// does a pool gone from the store.
fn pool_of(
    pools: Vec<Arc<BuildKitPool>>,
    key: &PoolKey,
    unlisted: &Unlisted,
) -> Option<Arc<BuildKitPool>> {
    unlisted
        .listed(pools)
        .into_iter()
        .find(|p| p.namespace().as_deref() == Some(key.0.as_str()) && p.name_any() == key.1)
}

/// How many `claims` of served namespaces wait for pool `key` (uid
/// `pool_uid`) without a worker. A bind patches the pod before it writes the
/// claim's status, so a claim that a live allocated pod of the pool already
/// names has its worker and is not demand.
fn waiting(
    claims: &[Arc<BuildKitClaim>],
    pods: &[Arc<Pod>],
    served: &HashSet<String>,
    key: &PoolKey,
    pool_uid: &str,
) -> i32 {
    let bound: HashSet<&str> = pods
        .iter()
        .filter(|p| {
            WorkerPod::from_pod(p, &key.0, &key.1, pool_uid)
                .is_some_and(|w| !w.terminating() && matches!(w.alloc, Alloc::Allocated(_)))
        })
        .filter_map(|p| p.annotations().get(ANN_CLAIM_UID).map(String::as_str))
        .collect();
    let n = claims::queues(claims, served).get(key).map_or(0, |q| {
        q.iter()
            .filter(|c| !c.metadata.uid.as_deref().is_some_and(|u| bound.contains(u)))
            .count()
    });
    i32::try_from(n).unwrap_or(i32::MAX)
}

/// The scheduler key of the pool-independent CA pass; no pool has an empty
/// namespace.
pub(super) fn ca_key() -> PoolKey {
    (String::new(), String::new())
}

/// [`pass::ca_pass`]; retried every 10 s while its writes fail, and run again
/// every [`REAPPLY_AFTER`] so a deleted or edited CA bundle `ConfigMap` is
/// restored without a pool or a CA change.
async fn ca_pass_once(term: &Term) -> Option<Duration> {
    let ca = lock(&term.ca).clone();
    let report = pass::ca_pass(
        &term.ops,
        &term.guard,
        &term.settings,
        &ca,
        Timestamp::now(),
    )
    .instrument(info_span!("reconcile_ca"))
    .await;
    term.metrics.record_ca(&report);
    if report.errors.is_empty() {
        if !report.trace.is_empty() {
            info!(actions = %joined(&report.trace), "CA pass");
        }
        REAPPLY_AFTER.try_into().ok()
    } else {
        warn!(errors = %joined(&report.errors), actions = %joined(&report.trace), "CA pass failed");
        Some(Duration::from_secs(10))
    }
}

/// The trigger for one Pool watch event. The reflector buffers `InitApply`
/// objects and publishes them to the store only at `InitDone`, so a pass
/// triggered by `InitApply` finds no pool and is dropped; `InitDone` (start
/// and every relist) therefore requeues every pool instead.
pub(super) fn pool_trigger(ev: &watcher::Event<BuildKitPool>) -> Option<Trigger> {
    match ev {
        watcher::Event::Apply(p) | watcher::Event::Delete(p) => Some(Trigger::Pool((
            p.namespace().unwrap_or_default(),
            p.name_any(),
        ))),
        watcher::Event::InitDone => Some(Trigger::All),
        watcher::Event::Init | watcher::Event::InitApply(_) => None,
    }
}

/// Bound of every reconciler API call: `kube.requestTimeout`, never more than
/// the fence margin, so a write sent before the self-fence is abandoned before
/// another replica can take the Lease.
pub(super) fn call_timeout(t: &ElectionTiming) -> Duration {
    t.request_timeout.min(t.fence_margin)
}

/// Every key an `All` trigger runs: the pools in the leader's store, the CA
/// pass, and every pool the term still remembers. A pool deleted while the
/// watch was relisting produces no `Delete` event, so only its remembered key
/// brings it to the pass that forgets its memory and gauges.
pub(super) fn all_keys<'a>(
    pools: &[Arc<BuildKitPool>],
    remembered: impl Iterator<Item = &'a PoolKey>,
) -> Vec<PoolKey> {
    let mut keys: BTreeSet<PoolKey> = pools
        .iter()
        .map(|p| (p.namespace().unwrap_or_default(), p.name_any()))
        .collect();
    keys.extend(remembered.cloned());
    keys.insert(ca_key());
    keys.into_iter().collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::sync::Mutex;

    use bytes::Bytes;
    use hyper::{Request, Response};
    use kube::client::Body;
    use serde_json::json;

    use super::*;
    use crate::render::fixtures;

    /// A pool of a namespace the leader's Pool watch gave up on stays in its
    /// store as last listed, maybe deleted since. A pass leaves it alone, as
    /// it does a pool gone from the store, so it gets no pods.
    #[test]
    fn a_pass_leaves_out_pools_of_an_unlisted_namespace() {
        let pool = |ns: &str| {
            let mut p = fixtures::pool("p", json!({})).unwrap();
            p.metadata.namespace = Some(ns.into());
            Arc::new(p)
        };
        let pools = vec![pool("a"), pool("b")];
        let key = |ns: &str| (ns.to_owned(), "p".to_owned());
        let b: Unlisted = ["b"].into_iter().collect();
        assert!(pool_of(pools.clone(), &key("a"), &b).is_some());
        assert!(pool_of(pools.clone(), &key("b"), &b).is_none());
        assert!(pool_of(pools, &key("b"), &Unlisted::default()).is_some());
    }

    /// The claims of an unlisted claim namespace keep no workers warm.
    #[test]
    fn claims_of_an_unlisted_namespace_are_not_waiting() {
        let claim = |ns: &str, name: &str| {
            let spec =
                serde_json::from_value(json!({"poolRef": {"namespace": "pools", "name": "p"}}))
                    .unwrap();
            let mut c = BuildKitClaim::new(name, spec);
            c.metadata.namespace = Some(ns.into());
            c.metadata.uid = Some(format!("uid-{ns}-{name}"));
            // Admitted: the leader marked it waiting.
            c.status = Some(serde_json::from_value(json!({"phase": "Pending"})).unwrap());
            Arc::new(c)
        };
        let claims = vec![claim("a", "x"), claim("b", "y"), claim("b", "z")];
        let served: HashSet<String> = ["a", "b"].into_iter().map(str::to_owned).collect();
        let key = ("pools".to_owned(), "p".to_owned());
        assert_eq!(waiting(&claims, &[], &served, &key, "pool-uid"), 3);
        let b: Unlisted = ["b"].into_iter().collect();
        assert_eq!(
            waiting(&b.listed(claims), &[], &served, &key, "pool-uid"),
            1
        );
    }

    /// A bind patches the pod before it writes the claim's status, so a pass
    /// in between sees the pod allocated to a claim still pending. That claim
    /// has its worker: counting it as demand started a second worker on a
    /// cold start of a `min: 0` pool. A claim whose pod is gone, retired or of
    /// another pool still waits.
    #[test]
    fn a_claim_whose_pod_is_already_bound_is_not_waiting() {
        let claim = |name: &str| {
            let spec =
                serde_json::from_value(json!({"poolRef": {"namespace": "pools", "name": "p"}}))
                    .unwrap();
            let mut c = BuildKitClaim::new(name, spec);
            c.metadata.namespace = Some("a".into());
            c.metadata.uid = Some(format!("uid-{name}"));
            c.status = Some(serde_json::from_value(json!({"phase": "Pending"})).unwrap());
            Arc::new(c)
        };
        let pod = |name: &str, owner: &str, alloc: &str, claim_uid: &str| {
            let p: Pod = serde_json::from_value(json!({"metadata": {
                "name": name, "namespace": "pools", "uid": format!("pod-{name}"),
                "ownerReferences": [{"apiVersion": "buildkit.smrt-devops.net/v1alpha1",
                    "kind": "BuildKitPool", "name": "p", "uid": owner, "controller": true}],
                "annotations": {
                    (crate::render::ANN_ALLOC): alloc,
                    (ANN_CLAIM_UID): claim_uid,
                },
            }}))
            .unwrap();
            p
        };
        let id = "a".repeat(26);
        let claims = vec![claim("x"), claim("y")];
        let served: HashSet<String> = ["a"].into_iter().map(str::to_owned).collect();
        let key = ("pools".to_owned(), "p".to_owned());
        let n = |pods: Vec<Pod>| {
            let pods: Vec<Arc<Pod>> = pods.into_iter().map(Arc::new).collect();
            waiting(&claims, &pods, &served, &key, "pool-uid")
        };
        assert_eq!(n(vec![]), 2);
        assert_eq!(n(vec![pod("p-0", "pool-uid", &id, "uid-x")]), 1);
        assert_eq!(
            n(vec![
                pod("p-0", "pool-uid", &id, "uid-x"),
                pod("p-1", "pool-uid", &id, "uid-y")
            ]),
            0
        );
        // Retired, of another pool, or terminating: the claim needs a worker.
        assert_eq!(n(vec![pod("p-0", "pool-uid", "draining", "uid-x")]), 2);
        assert_eq!(n(vec![pod("p-0", "other-uid", &id, "uid-x")]), 2);
        let mut gone = pod("p-0", "pool-uid", &id, "uid-x");
        gone.metadata.deletion_timestamp = Some(
            k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(Timestamp::now()),
        );
        assert_eq!(n(vec![gone]), 2);
    }

    /// A pool in the controller's namespace never reaches the leader's store,
    /// so no pass acts on it and it gets no pods. The fake API server applies
    /// a `metadata.namespace!=` field selector the way a real one does.
    #[tokio::test]
    async fn the_leader_leaves_out_pools_in_the_controller_namespace() {
        let pool = |ns: &str| {
            let mut p = fixtures::pool("p", json!({})).unwrap();
            p.metadata.namespace = Some(ns.into());
            serde_json::to_value(p).unwrap()
        };
        let queries = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = Arc::clone(&queries);
        let svc = tower::service_fn(move |req: Request<Body>| {
            let q = req
                .uri()
                .query()
                .unwrap_or_default()
                .replace("%21", "!")
                .replace("%3D", "=");
            seen.lock().unwrap().push(q.clone());
            let body = if q.contains("watch=true") {
                String::new()
            } else {
                let items: Vec<_> = ["ctl", "team"]
                    .into_iter()
                    .filter(|ns| !q.contains(&format!("fieldSelector=metadata.namespace!={ns}")))
                    .map(pool)
                    .collect();
                json!({"apiVersion": "buildkit.smrt-devops.net/v1alpha1", "kind": "BuildKitPoolList",
                    "metadata": {"resourceVersion": "1"}, "items": items})
                .to_string()
            };
            std::future::ready(Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .header("content-type", "application/json")
                    .body(Body::from(Bytes::from(body)))
                    .unwrap(),
            ))
        });
        let client = Client::new(svc, "default");
        let (pools, triggers) = leader_pools(
            &client,
            &[],
            "ctl",
            NamespaceReport::log("controller"),
            Arc::new(Metrics::new()),
        );
        let mut triggers = std::pin::pin!(triggers);
        let first = tokio::time::timeout(Duration::from_secs(10), triggers.next())
            .await
            .expect("the first list completes");
        assert_eq!(first, Some(Trigger::All));
        let keys = all_keys(&pools.state(), std::iter::empty());
        assert_eq!(keys, [ca_key(), ("team".into(), "p".into())]);
        assert!(
            queries.lock().unwrap()[0].contains("fieldSelector=metadata.namespace!=ctl"),
            "{queries:?}"
        );
    }

    #[test]
    fn status_endpoint_is_the_client_endpoint() {
        let tunnel = Config::from_yaml("edge:\n  serverName: bk.example.com\n").unwrap();
        assert_eq!(plan_config(&tunnel).endpoint, "/v1/tunnel");
        let tcp = Config::from_yaml(
            "edge:\n  endpoint: tcp://bk.example.com:8444\n  serverName: bk.example.com\n",
        )
        .unwrap();
        assert_eq!(plan_config(&tcp).endpoint, "tcp://bk.example.com:8444");
    }
}

/// A requeue past this is a far-future deadline (the CA expiry warning is years
/// away), not a timer anyone waits on, so the pass line leaves it out.
const REQUEUE_LOG_MAX: Duration = Duration::from_hours(720);

/// One line per pass: quiet when nothing happened, `info` when it acted, `warn` on errors.
/// Every field is a plain string or number.
fn log_pass(duration_ms: u64, out: &pass::Outcome) {
    let requeue_ms = out
        .requeue
        .filter(|d| *d <= REQUEUE_LOG_MAX)
        .and_then(|d| u64::try_from(d.as_millis()).ok());
    let actions = joined(&out.report.trace);
    if out.report.errors.is_empty() && out.report.trace.is_empty() {
        debug!(duration_ms, requeue_ms, "pass");
    } else if out.report.errors.is_empty() {
        info!(duration_ms, %actions, requeue_ms, "pass");
    } else {
        let errors = joined(&out.report.errors);
        warn!(duration_ms, %errors, %actions, "pass failed");
    }
}

#[cfg(test)]
mod log_tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::reconcile::exec::Report;
    use crate::telemetry::logs::JsonWithReplica;

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Buf {
        type Writer = Self;
        fn make_writer(&'a self) -> Self {
            self.clone()
        }
    }

    fn line(out: &pass::Outcome) -> serde_json::Value {
        let buf = Buf::default();
        let sub = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .fmt_fields(tracing_subscriber::fmt::format::JsonFields::new())
            .event_format(JsonWithReplica::new("r0"))
            .with_writer(buf.clone())
            .finish();
        tracing::subscriber::with_default(sub, || log_pass(12, out));
        let text = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        serde_json::from_str(text.trim()).unwrap()
    }

    fn outcome(requeue: Option<Duration>, errors: &[&str]) -> pass::Outcome {
        pass::Outcome {
            report: Report {
                trace: ["apply_sa", "create:default-0"].map(String::from).to_vec(),
                errors: errors.iter().map(|e| (*e).to_owned()).collect(),
                ..Report::default()
            },
            requeue,
        }
    }

    #[test]
    fn the_pass_line_carries_plain_values() {
        let v = line(&outcome(Some(Duration::from_millis(1500)), &[]));
        assert_eq!(v["actions"], "apply_sa, create:default-0");
        assert_eq!(v["requeue_ms"], 1500);
        assert_eq!(v["duration_ms"], 12);
    }

    #[test]
    fn a_far_future_requeue_is_not_logged() {
        let v = line(&outcome(Some(Duration::from_secs(599_615_999)), &[]));
        assert!(v.get("requeue_ms").is_none(), "{v}");
    }

    #[test]
    fn a_failed_pass_joins_its_errors() {
        let v = line(&outcome(None, &["a", "b"]));
        assert_eq!(v["errors"], "a, b");
        assert_eq!(v["actions"], "apply_sa, create:default-0");
    }
}
