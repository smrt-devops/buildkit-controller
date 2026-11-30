#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use buildkit_controller_api::claim::{BuildKitClaim, BuildKitClaimStatus, ClaimPhase};
use buildkit_controller_api::dto::CreateAllocationRequest;
use buildkit_controller_api::v1alpha1::BuildKitPool;
use futures::future::BoxFuture;
use k8s_openapi::api::core::v1::{Pod, Secret};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use kube::runtime::reflector::store::Writer;
use kube::runtime::watcher;
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::sync::{broadcast, watch};

use super::backend::{Backend, PatchOutcome, Write};
use super::certs::MaterialSource;
use super::claims::{self, reason};
use super::front::MISS_WAIT;
use super::metrics::AllocMetrics;
use super::pods::*;
use super::{AllocError, BindConfig, Binder, Front, Outcome};
use crate::auth::Identity;
use crate::certs::{CaCertRule, CertMaterial};
use crate::pki::CaBundle;
use crate::render::{
    ANN_ALLOC, ANN_ALLOCATED_AT, ANN_CLAIM, ANN_CREATED_AT, ANN_OWNER, PodInputs, fixtures,
    worker_pod,
};
use crate::runtime::stores::{ClaimEvent, ClaimSubscription};

const POOL_NS: &str = fixtures::POOL_NAMESPACE;
const POOL: &str = "p";
/// The controller's namespace.
const OWN: &str = "bk-system";
/// `cache.host` of the harness.
const CACHE_HOST: &str = "bk-registry.bk.svc:5000";
/// A tenant namespace the pool admits claims from.
const CI: &str = "ci";
/// A client public key, PEM.
static KEY: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| rcgen::KeyPair::generate().unwrap().public_key_pem());

/// An in-memory API server for pods, claims and Secrets.
#[derive(Default)]
struct World {
    pods: BTreeMap<String, Pod>,
    claims: BTreeMap<(String, String), BuildKitClaim>,
    secrets: BTreeMap<(String, String), Secret>,
    calls: Vec<String>,
    /// Answers the next pod patches with these, unapplied.
    patch_out: VecDeque<PatchOutcome>,
    /// Answers the next claim status writes with these, unapplied.
    status_out: VecDeque<Write>,
    /// Answers the next claim creates with these, unapplied.
    create_out: VecDeque<Write>,
    /// Answers the next claim annotation writes with these, unapplied.
    annotate_out: VecDeque<Write>,
    /// Answers the next claim deletes with these, unapplied.
    delete_out: VecDeque<Write>,
    rv: u64,
    uid: u64,
}

struct Fake {
    w: Mutex<World>,
    pods: Mutex<Writer<Pod>>,
    claims: Mutex<Writer<BuildKitClaim>>,
    tx: broadcast::Sender<ClaimEvent>,
}

impl Fake {
    fn new() -> Self {
        let (tx, _) = broadcast::channel(1024);
        Self {
            w: Mutex::default(),
            pods: Mutex::default(),
            claims: Mutex::default(),
            tx,
        }
    }

    fn put_pod(&self, pod: Pod) {
        self.pods
            .lock()
            .unwrap()
            .apply_watcher_event(&watcher::Event::Apply(pod.clone()));
        let name = pod.metadata.name.clone().unwrap();
        self.w.lock().unwrap().pods.insert(name, pod);
    }

    fn pod(&self, name: &str) -> Pod {
        self.w.lock().unwrap().pods[name].clone()
    }

    fn put_claim(&self, mut c: BuildKitClaim) -> BuildKitClaim {
        {
            let mut w = self.w.lock().unwrap();
            w.rv += 1;
            c.metadata.resource_version = Some(w.rv.to_string());
            let key = (
                c.metadata.namespace.clone().unwrap(),
                c.metadata.name.clone().unwrap(),
            );
            w.claims.insert(key, c.clone());
        }
        self.claims
            .lock()
            .unwrap()
            .apply_watcher_event(&watcher::Event::Apply(c.clone()));
        let _ = self.tx.send(ClaimEvent::Apply(Arc::new(c.clone())));
        c
    }

    fn claim(&self, ns: &str, name: &str) -> Option<BuildKitClaim> {
        self.w
            .lock()
            .unwrap()
            .claims
            .get(&(ns.to_owned(), name.to_owned()))
            .cloned()
    }

    fn status(&self, ns: &str, name: &str) -> BuildKitClaimStatus {
        self.claim(ns, name).unwrap().status.unwrap_or_default()
    }

    fn calls(&self) -> Vec<String> {
        self.w.lock().unwrap().calls.clone()
    }

    fn call(&self, s: String) {
        self.w.lock().unwrap().calls.push(s);
    }
}

fn ready<T: Send + 'static>(v: T) -> BoxFuture<'static, T> {
    Box::pin(async move { v })
}

impl Backend for Fake {
    fn patch_pod(&self, _: &str, name: &str, patch: Value) -> BoxFuture<'static, PatchOutcome> {
        let alloc = patch
            .as_array()
            .and_then(|a| a.iter().find(|o| o["op"] == "replace"))
            .and_then(|o| o["value"].as_str())
            .unwrap_or_default()
            .to_owned();
        self.call(format!("patch {name} {alloc}"));
        if let Some(out) = self.w.lock().unwrap().patch_out.pop_front() {
            return ready(out);
        }
        let Some(pod) = self.w.lock().unwrap().pods.get(name).cloned() else {
            return ready(PatchOutcome::Lost);
        };
        let ops: json_patch::Patch = serde_json::from_value(patch).unwrap();
        let mut doc = serde_json::to_value(&pod).unwrap();
        if json_patch::patch(&mut doc, &ops.0).is_err() {
            return ready(PatchOutcome::Lost);
        }
        let p: Pod = serde_json::from_value(doc).unwrap();
        self.put_pod(p.clone());
        ready(PatchOutcome::Applied(Box::new(p)))
    }

    fn delete_pod(
        &self,
        _: &str,
        name: &str,
        _: &str,
        _: Option<u32>,
    ) -> BoxFuture<'static, Result<(), String>> {
        self.call(format!("delete_pod {name}"));
        if let Some(p) = self.w.lock().unwrap().pods.remove(name) {
            self.pods
                .lock()
                .unwrap()
                .apply_watcher_event(&watcher::Event::Delete(p));
        }
        ready(Ok(()))
    }

    fn create_claim(&self, mut c: BuildKitClaim) -> BoxFuture<'static, Write> {
        let name = c.metadata.name.clone().unwrap();
        self.call(format!("create_claim {name}"));
        if let Some(out) = self.w.lock().unwrap().create_out.pop_front() {
            return ready(out);
        }
        if self
            .claim(c.metadata.namespace.as_deref().unwrap(), &name)
            .is_some()
        {
            return ready(Write::Exists);
        }
        let uid = {
            let mut w = self.w.lock().unwrap();
            w.uid += 1;
            w.uid
        };
        c.metadata.uid = Some(format!("00000000-0000-4000-8000-{uid:012}"));
        c.metadata.creation_timestamp = Some(Time(k8s_openapi::jiff::Timestamp::now()));
        self.put_claim(c);
        ready(Write::Done)
    }

    fn get_claim(
        &self,
        ns: &str,
        name: &str,
    ) -> BoxFuture<'static, Result<Option<BuildKitClaim>, Write>> {
        self.call(format!("get_claim {name}"));
        ready(Ok(self.claim(ns, name)))
    }

    fn delete_claim(&self, ns: &str, name: &str, uid: &str) -> BoxFuture<'static, Write> {
        self.call(format!("delete_claim {name}"));
        if let Some(out) = self.w.lock().unwrap().delete_out.pop_front() {
            return ready(out);
        }
        let key = (ns.to_owned(), name.to_owned());
        let gone = {
            let mut w = self.w.lock().unwrap();
            match w.claims.get(&key) {
                Some(c) if c.metadata.uid.as_deref() == Some(uid) => w.claims.remove(&key),
                _ => None,
            }
        };
        let Some(c) = gone else {
            return ready(Write::Gone);
        };
        self.claims
            .lock()
            .unwrap()
            .apply_watcher_event(&watcher::Event::Delete(c.clone()));
        let _ = self.tx.send(ClaimEvent::Delete(Arc::new(c)));
        ready(Write::Done)
    }

    fn delete_claim_at(
        &self,
        ns: &str,
        name: &str,
        uid: &str,
        resource_version: &str,
    ) -> BoxFuture<'static, Write> {
        let current = self.claim(ns, name);
        if current
            .as_ref()
            .is_some_and(|c| c.metadata.resource_version.as_deref() != Some(resource_version))
        {
            self.call(format!("delete_claim {name} refused"));
            return ready(Write::Gone);
        }
        self.delete_claim(ns, name, uid)
    }

    fn annotate_claim(
        &self,
        ns: &str,
        name: &str,
        uid: &str,
        annotations: BTreeMap<String, String>,
    ) -> BoxFuture<'static, Write> {
        self.call(format!("annotate_claim {name}"));
        if let Some(out) = self.w.lock().unwrap().annotate_out.pop_front() {
            return ready(out);
        }
        match self.claim(ns, name) {
            Some(mut c) if c.metadata.uid.as_deref() == Some(uid) => {
                c.metadata
                    .annotations
                    .get_or_insert_default()
                    .extend(annotations);
                self.put_claim(c);
                ready(Write::Done)
            }
            _ => ready(Write::Gone),
        }
    }

    fn patch_claim_status(
        &self,
        ns: &str,
        name: &str,
        rv: &str,
        status: &BuildKitClaimStatus,
    ) -> BoxFuture<'static, Write> {
        let phase = status.phase.map_or("", ClaimPhase::as_str);
        self.call(format!("status {name} {phase}"));
        if let Some(out) = self.w.lock().unwrap().status_out.pop_front() {
            return ready(out);
        }
        let Some(mut c) = self.claim(ns, name) else {
            return ready(Write::Gone);
        };
        if c.metadata.resource_version.as_deref() != Some(rv) {
            return ready(Write::Stale);
        }
        c.status = Some(status.clone());
        self.put_claim(c);
        ready(Write::Done)
    }

    fn create_secret(&self, mut s: Secret) -> BoxFuture<'static, Result<String, Write>> {
        let key = (
            s.metadata.namespace.clone().unwrap(),
            s.metadata.name.clone().unwrap(),
        );
        self.call(format!("create_secret {}", key.1));
        let mut w = self.w.lock().unwrap();
        if w.secrets.contains_key(&key) {
            return ready(Err(Write::Exists));
        }
        w.uid += 1;
        let uid = format!("secret-{}", w.uid);
        s.metadata.uid = Some(uid.clone());
        w.secrets.insert(key, s);
        ready(Ok(uid))
    }

    /// A uid that is not the Secret's is a 409, which is [`Write::Gone`].
    fn delete_secret(&self, ns: &str, name: &str, uid: &str) -> BoxFuture<'static, Write> {
        self.call(format!("delete_secret {name} {uid}"));
        let mut w = self.w.lock().unwrap();
        let key = (ns.to_owned(), name.to_owned());
        if w.secrets.get(&key).and_then(|s| s.metadata.uid.as_deref()) != Some(uid) {
            return ready(Write::Gone);
        }
        w.secrets.remove(&key);
        ready(Write::Done)
    }
}

fn pod_ready() -> k8s_openapi::api::core::v1::PodStatus {
    serde_json::from_value(json!({
        "phase": "Running", "podIP": "10.0.0.9",
        "conditions": [{"type": "Ready", "status": "True"}]
    }))
    .unwrap()
}

fn pool() -> BuildKitPool {
    let spec = json!({
        "template": {"spec": {"containers": [{"name": "buildkitd", "image": "moby/buildkit:v0.26.3",
            "resources": {"limits": {"memory": "1Gi", "ephemeral-storage": "1Gi"}}}]}},
        "scaling": {"min": 0, "max": 4},
        "access": {"rules": [{"serviceAccount": {}}, {"claims": {"namespaces": [CI]}}]},
        "allocation": {"defaultTTL": "1h", "maxTTL": "2h", "queueTimeout": "2m", "maxQueueTimeout": "10m"},
    });
    let mut p = fixtures::pool(POOL, spec).unwrap();
    let status = json!({"conditions": [{"type": "Ready", "status": "True", "reason": "Ready",
        "message": "", "lastTransitionTime": "2026-01-01T00:00:00Z"}]});
    p.status = Some(serde_json::from_value(status).unwrap());
    p
}

struct Env {
    fake: Arc<Fake>,
    binder: Binder,
    front: Front,
    pool: BuildKitPool,
    ca: Arc<CaBundle>,
    metrics: AllocMetrics,
    pools: Writer<BuildKitPool>,
    _ca_tx: watch::Sender<CertMaterial>,
}

fn env() -> Env {
    env_with("tcp://bk.example.com:8444", Some("alloc.bk.example.com"))
}

/// [`env`] with another `edge.endpoint` and `edge.allocationDomain`.
fn env_with(endpoint: &str, allocation_domain: Option<&str>) -> Env {
    let ca = Arc::new(CaBundle::generate(OffsetDateTime::now_utc()).unwrap());
    let pool = pool();
    let mut pools = Writer::<BuildKitPool>::default();
    pools.apply_watcher_event(&watcher::Event::Apply(pool.clone()));
    let fake = Arc::new(Fake::new());
    let (pods, claims) = (
        fake.pods.lock().unwrap().as_reader(),
        fake.claims.lock().unwrap().as_reader(),
    );
    let (ca_tx, ca_rx) = watch::channel(CertMaterial::from_bundle(
        Arc::clone(&ca),
        CaCertRule::ClientCa,
    ));
    let certs = Arc::new(MaterialSource::new(ca_rx));
    let metrics = AllocMetrics::default();
    let served: HashSet<String> = [OWN, CI].into_iter().map(str::to_owned).collect();
    let binder = Binder::new(
        Arc::clone(&fake) as Arc<dyn Backend>,
        (pools.as_reader(), pods.clone(), claims.clone()),
        Arc::clone(&certs) as Arc<dyn super::CertSource>,
        BindConfig {
            endpoint: endpoint.into(),
            service_endpoint: "tcp://bkc.ops.svc:8444".into(),
            server_name: "bk.example.com".into(),
            allocation_domain: allocation_domain.map(str::to_owned),
            namespace: OWN.into(),
            served: served.clone(),
            registry_host: Some(CACHE_HOST.into()),
        },
        metrics.clone(),
    );
    let tx = fake.tx.clone();
    let front = Front::new(
        Arc::clone(&fake) as Arc<dyn Backend>,
        pools.as_reader(),
        claims,
        Box::new(move || ClaimSubscription::new(tx.subscribe())),
        certs,
        OWN.into(),
        served,
        metrics.clone(),
    )
    .with_pods(pods);
    Env {
        fake,
        binder,
        front,
        pool,
        ca,
        metrics,
        pools,
        _ca_tx: ca_tx,
    }
}

fn key() -> (String, String) {
    (POOL_NS.to_owned(), POOL.to_owned())
}

fn sa(name: &str) -> Identity {
    Identity::ServiceAccount {
        namespace: POOL_NS.into(),
        name: name.into(),
        uid: "u".into(),
        pod_uid: None,
    }
}

impl Env {
    /// A free Ready pod in `slot`.
    fn warm(&self, slot: u32) -> String {
        let mut pod = worker_pod(
            &self.pool,
            &PodInputs {
                slot,
                internal_ca_fingerprint: self.ca.internal_ca().fingerprint_hex(),
                worker_cert_not_after: "2099-01-01T00:00:00Z".into(),
                nonce: "00000000000000aa".into(),
            },
        )
        .unwrap();
        pod.metadata.uid = Some(format!("11111111-0000-4000-8000-{slot:012}"));
        pod.status = Some(pod_ready());
        let name = pod.metadata.name.clone().unwrap();
        self.fake.put_pod(pod);
        name
    }

    /// A claim created `ago` seconds ago; `spec` is merged over a spec naming the pool.
    fn claim(&self, ns: &str, name: &str, ago: i64, spec: Value) -> BuildKitClaim {
        let mut base = json!({"poolRef": {"namespace": POOL_NS, "name": POOL}});
        if let (Value::Object(b), Value::Object(s)) = (&mut base, spec) {
            b.extend(s);
        }
        let mut c = BuildKitClaim::new(name, serde_json::from_value(base).unwrap());
        c.metadata.namespace = Some(ns.into());
        let n = {
            let mut w = self.fake.w.lock().unwrap();
            w.uid += 1;
            w.uid
        };
        c.metadata.uid = Some(format!("22222222-0000-4000-8000-{n:012}"));
        let at =
            k8s_openapi::jiff::Timestamp::now() - k8s_openapi::jiff::SignedDuration::from_secs(ago);
        c.metadata.creation_timestamp = Some(Time(at));
        self.fake.put_claim(c)
    }

    /// A CI claim as the API writes it, named after a fresh allocation id.
    fn ci_claim(&self, ago: i64, owner: &str) -> String {
        let id = new_alloc_id().unwrap().to_string();
        self.claim(OWN, &id, ago, json!({"owner": owner, "publicKey": *KEY}));
        id
    }
}

fn phase(s: &BuildKitClaimStatus) -> ClaimPhase {
    s.phase.unwrap_or_default()
}

fn why(s: &BuildKitClaimStatus) -> String {
    s.conditions.first().map_or_default(|c| c.reason.clone())
}

/// Pending claims bind oldest first. The claim left over waits `Queued` and
/// binds once a pod frees.
#[tokio::test]
async fn claims_bind_oldest_first() {
    let e = env();
    e.warm(0);
    e.warm(1);
    let newest = e.ci_claim(10, "sa:x/newest");
    e.claim(
        OWN,
        "b2222222222222222222222222",
        60,
        json!({"owner": "sa:x/b", "publicKey": *KEY}),
    );
    e.claim(
        OWN,
        "a2222222222222222222222222",
        60,
        json!({"owner": "sa:x/a", "publicKey": *KEY}),
    );
    e.binder.pass(&key()).await;
    let a = e.fake.status(OWN, "a2222222222222222222222222");
    let b = e.fake.status(OWN, "b2222222222222222222222222");
    let n = e.fake.status(OWN, &newest);
    assert_eq!(
        (phase(&a), phase(&b), phase(&n)),
        (ClaimPhase::Bound, ClaimPhase::Bound, ClaimPhase::Pending)
    );
    assert_eq!(why(&n).as_str(), reason::QUEUED);
    // The first in line got the first pod tried; both pods carry their claims.
    for (s, owner) in [(&a, "sa:x/a"), (&b, "sa:x/b")] {
        let pod = e.fake.pod(s.pod.as_deref().unwrap());
        assert_eq!(ann(&pod, ANN_OWNER), Some(owner));
        assert_eq!(ann(&pod, ANN_ALLOC), s.allocation_id.as_deref());
        assert!(
            s.certificate
                .as_deref()
                .unwrap()
                .contains("BEGIN CERTIFICATE")
        );
        assert!(s.secret_name.is_none(), "publicKey claims get no Secret");
        assert!(s.endpoint.as_deref().unwrap().starts_with("tcp://"));
    }
    assert_eq!(
        e.fake
            .pod(a.pod.as_deref().unwrap())
            .metadata
            .annotations
            .unwrap()[ANN_CLAIM],
        format!("{OWN}/a2222222222222222222222222")
    );
    // A pod frees: the waiter binds on the next pass.
    e.warm(2);
    e.binder.pass(&key()).await;
    assert_eq!(phase(&e.fake.status(OWN, &newest)), ClaimPhase::Bound);
}

/// A claim still pending at its queue timeout fails `QueueTimeout`; with a
/// timeout of `0s` a warm pod still binds.
#[tokio::test]
async fn queue_timeout_fails_a_waiting_claim() {
    let e = env();
    e.claim(
        OWN,
        "a2222222222222222222222222",
        5,
        json!({"owner": "sa:x/a", "publicKey": *KEY, "queueTimeout": "2s"}),
    );
    let wait = e.binder.pass(&key()).await;
    let s = e.fake.status(OWN, "a2222222222222222222222222");
    assert_eq!(
        (phase(&s), why(&s).as_str()),
        (ClaimPhase::Failed, reason::QUEUE_TIMEOUT)
    );
    assert_eq!(wait, None);
    // A young claim waits, and the pass asks to run again at its deadline.
    e.claim(
        OWN,
        "b2222222222222222222222222",
        0,
        json!({"owner": "sa:x/b", "publicKey": *KEY, "queueTimeout": "30s"}),
    );
    let wait = e.binder.pass(&key()).await.unwrap();
    assert!(
        wait <= Duration::from_secs(31) && wait >= Duration::from_secs(29),
        "{wait:?}"
    );
    // The pool caps the timeout (maxQueueTimeout 10m).
    e.claim(
        OWN,
        "c2222222222222222222222222",
        700,
        json!({"owner": "sa:x/c", "publicKey": *KEY, "queueTimeout": "1h"}),
    );
    e.binder.pass(&key()).await;
    assert_eq!(
        phase(&e.fake.status(OWN, "c2222222222222222222222222")),
        ClaimPhase::Failed
    );
    // `0s` with a warm pod binds (the claim waiting ahead takes the other one).
    e.warm(0);
    e.warm(1);
    e.claim(
        OWN,
        "d2222222222222222222222222",
        0,
        json!({"owner": "sa:x/d", "publicKey": *KEY, "queueTimeout": "0s"}),
    );
    e.binder.pass(&key()).await;
    assert_eq!(
        phase(&e.fake.status(OWN, "d2222222222222222222222222")),
        ClaimPhase::Bound
    );
}

/// A pod another writer took (a deposed leader, the reconciler) loses the
/// patch's `test`; the claim is not bound to it, and the pass comes back soon.
#[tokio::test]
async fn a_lost_patch_never_double_books() {
    let e = env();
    let name = e.warm(0);
    // Taken behind the store's back: the store still shows it free.
    let mut taken = e.fake.pod(&name);
    taken
        .metadata
        .annotations
        .as_mut()
        .unwrap()
        .insert(ANN_ALLOC.into(), "otheralloc22222222222222222".into());
    e.fake.w.lock().unwrap().pods.insert(name.clone(), taken);
    let id = e.ci_claim(0, "sa:x/a");
    let wait = e.binder.pass(&key()).await;
    assert_eq!(
        wait,
        Some(Duration::from_secs(1)),
        "store lag: look again soon"
    );
    let s = e.fake.status(OWN, &id);
    assert_eq!(phase(&s), ClaimPhase::Pending);
    assert_eq!(
        ann(&e.fake.pod(&name), ANN_ALLOC),
        Some("otheralloc22222222222222222")
    );
    // An unknown outcome also stays pending.
    e.warm(1);
    e.fake
        .w
        .lock()
        .unwrap()
        .patch_out
        .push_back(PatchOutcome::Unknown);
    e.binder.pass(&key()).await;
    assert_eq!(phase(&e.fake.status(OWN, &id)), ClaimPhase::Pending);
}

/// A pod patch with an unknown outcome that did not land leaves the pod free:
/// the next pass offers it again instead of hiding it for [`super::bind`]'s
/// memory window.
#[tokio::test]
async fn a_pod_patch_that_did_not_land_is_offered_again() {
    let e = env();
    let name = e.warm(0);
    let id = e.ci_claim(0, "sa:x/a");
    e.fake
        .w
        .lock()
        .unwrap()
        .patch_out
        .push_back(PatchOutcome::Unknown);
    assert_eq!(e.binder.pass(&key()).await, Some(Duration::from_secs(1)));
    assert_eq!(phase(&e.fake.status(OWN, &id)), ClaimPhase::Pending);
    e.binder.pass(&key()).await;
    let s = e.fake.status(OWN, &id);
    assert_eq!(phase(&s), ClaimPhase::Bound);
    assert_eq!(s.pod.as_deref(), Some(name.as_str()));
}

/// A bind whose status write failed, while the pod store still shows the pod
/// free: no pod event will follow (an allocated pod is not offered), so the
/// pass keeps looking until the store catches up and the bind is adopted.
#[tokio::test]
async fn a_bind_behind_a_lagging_pod_store_is_retried() {
    let e = env();
    let name = e.warm(0);
    let free = e.fake.pod(&name);
    let id = e.ci_claim(0, "sa:x/a");
    e.fake
        .w
        .lock()
        .unwrap()
        .status_out
        .push_back(Write::Unknown);
    assert_eq!(e.binder.pass(&key()).await, Some(Duration::from_secs(1)));
    // The store has not seen the bind yet.
    let bound = e.fake.pod(&name);
    e.fake
        .pods
        .lock()
        .unwrap()
        .apply_watcher_event(&watcher::Event::Apply(free));
    assert_eq!(
        e.binder.pass(&key()).await,
        Some(Duration::from_secs(1)),
        "no event will come: look again soon"
    );
    assert_eq!(phase(&e.fake.status(OWN, &id)), ClaimPhase::Pending);
    e.fake.put_pod(bound);
    e.binder.pass(&key()).await;
    let s = e.fake.status(OWN, &id);
    assert_eq!(phase(&s), ClaimPhase::Bound);
    assert_eq!(s.pod.as_deref(), Some(name.as_str()));
}

/// A bind that landed on the pod while its status write did not is finished
/// by the next pass, with no second pod patch.
#[tokio::test]
async fn a_bind_without_its_status_is_adopted() {
    let e = env();
    let name = e.warm(0);
    e.warm(1);
    let id = e.ci_claim(0, "sa:x/a");
    e.fake
        .w
        .lock()
        .unwrap()
        .status_out
        .push_back(Write::Unknown);
    let wait = e.binder.pass(&key()).await;
    assert_eq!(wait, Some(Duration::from_secs(1)));
    assert_eq!(phase(&e.fake.status(OWN, &id)), ClaimPhase::Pending);
    let bound: Vec<String> = e
        .fake
        .calls()
        .into_iter()
        .filter(|c| c.starts_with("patch "))
        .collect();
    assert_eq!(bound.len(), 1);
    e.binder.pass(&key()).await;
    let s = e.fake.status(OWN, &id);
    assert_eq!(phase(&s), ClaimPhase::Bound);
    let patches = e
        .fake
        .calls()
        .into_iter()
        .filter(|c| c.starts_with("patch "))
        .count();
    assert_eq!(patches, 1, "adopted, not bound again");
    let pod = e.fake.pod(s.pod.as_deref().unwrap());
    assert_eq!(
        s.expires_at.as_deref(),
        ann(&pod, crate::render::ANN_EXPIRES_AT)
    );
    assert!(s.pod.as_deref() == Some(name.as_str()) || s.pod.as_deref() == Some("p-1"));
}

/// The owner a claim writes counts only in the controller's namespace. A
/// tenant claim is owned by itself and needs a `claims` access rule.
#[tokio::test]
async fn a_written_owner_counts_only_in_the_controllers_namespace() {
    let e = env();
    e.warm(0);
    e.warm(1);
    let ci = e.claim(CI, "build", 0, json!({"owner": "sa:render-verify/admin"}));
    e.binder.pass(&key()).await;
    let s = e.fake.status(CI, "build");
    assert_eq!(phase(&s), ClaimPhase::Bound);
    let pod = e.fake.pod(s.pod.as_deref().unwrap());
    let want = format!("claim:{CI}/build#{}", ci.metadata.uid.unwrap());
    assert_eq!(ann(&pod, ANN_OWNER), Some(want.as_str()));
    // Its allocation id comes from its uid, so it is the same on every pass.
    assert_eq!(
        s.allocation_id,
        claims::alloc_id(&e.fake.claim(CI, "build").unwrap(), OWN).map(|a| a.to_string())
    );
    // Without a publicKey it got a Secret with the key, controlled by the claim.
    assert_eq!(s.secret_name.as_deref(), Some("build-buildkit"));
    let secret =
        e.fake.w.lock().unwrap().secrets[&(CI.to_owned(), "build-buildkit".to_owned())].clone();
    let data = secret.data.unwrap();
    assert!(
        String::from_utf8(data["tls.key"].0.clone())
            .unwrap()
            .contains("PRIVATE KEY")
    );
    assert_eq!(
        String::from_utf8(data["tls.crt"].0.clone()).unwrap(),
        s.certificate.unwrap()
    );
    assert!(data.contains_key("ca.crt"));
    // A namespace no claims rule admits: `PoolNotFound`, after the grace.
    e.claim("other", "build", 0, json!({}));
    e.binder.pass(&key()).await;
    assert!(
        e.fake.claim("other", "build").unwrap().status.is_none(),
        "not served: the tidy pass refuses it"
    );
}

/// With no `edge.endpoint`, the API's allocations tunnel, and an in-cluster
/// claim gets the edge Service in its status and Secret, never the tunnel.
#[tokio::test]
async fn without_an_edge_endpoint_only_the_api_tunnels() {
    let e = Arc::new(env_with("", None));
    e.warm(0);
    e.warm(1);
    e.claim(CI, "build", 0, json!({}));
    e.binder.pass(&key()).await;
    let s = e.fake.status(CI, "build");
    assert_eq!(phase(&s), ClaimPhase::Bound);
    assert_eq!(s.endpoint.as_deref(), Some("tcp://bkc.ops.svc:8444"));
    let data = e.fake.w.lock().unwrap().secrets[&(CI.to_owned(), "build-buildkit".to_owned())]
        .clone()
        .data
        .unwrap();
    let text = |k: &str| String::from_utf8(data[k].0.clone()).unwrap();
    assert_eq!(text("endpoint"), "tcp://bkc.ops.svc:8444");
    assert_eq!(text("server-name"), "bk.example.com");

    let req: CreateAllocationRequest = serde_json::from_value(json!({
        "namespace": POOL_NS, "pool": POOL, "ttlSeconds": 600, "queueTimeoutSeconds": 30, "publicKey": *KEY
    }))
    .unwrap();
    let leader = {
        let e = Arc::clone(&e);
        let mut sub = ClaimSubscription::new(e.fake.tx.subscribe());
        tokio::spawn(async move {
            while sub.recv().await.is_some() {
                e.binder.pass(&key()).await;
            }
        })
    };
    let out = e.front.allocate(&sa("alice"), &req).await.unwrap();
    leader.abort();
    let Outcome::Bound(r) = out else {
        panic!("{out:?}")
    };
    assert_eq!(r.endpoint, "/v1/tunnel");
    assert_eq!(r.server_name, "bk.example.com");
}

/// Claims the pool cannot serve fail at once: no `publicKey` in the
/// controller's namespace, a TTL above `maxTTL`, a bad key, a pool
/// gone past the grace.
#[tokio::test]
async fn unservable_claims_fail() {
    let e = env();
    e.warm(0);
    e.claim(
        OWN,
        "a2222222222222222222222222",
        0,
        json!({"owner": "sa:x/a"}),
    );
    e.claim(
        OWN,
        "b2222222222222222222222222",
        0,
        json!({"owner": "sa:x/b", "publicKey": *KEY, "ttl": "3h"}),
    );
    e.claim(
        OWN,
        "c2222222222222222222222222",
        0,
        json!({"owner": "sa:x/c", "publicKey": "not a key"}),
    );
    e.binder.pass(&key()).await;
    for n in [
        "a2222222222222222222222222",
        "b2222222222222222222222222",
        "c2222222222222222222222222",
    ] {
        let s = e.fake.status(OWN, n);
        assert_eq!(
            (phase(&s), why(&s).as_str()),
            (ClaimPhase::Failed, reason::INVALID_REQUEST),
            "{n}"
        );
    }
    // Another pool: missing. Young claims wait, old ones fail.
    let other = |n: &str, ago| {
        let c = e.claim(OWN, n, ago, json!({"owner": "sa:x/o", "publicKey": *KEY}));
        let mut c = c;
        c.spec.pool_ref.name = "gone".into();
        e.fake.put_claim(c);
    };
    other("d2222222222222222222222222", 0);
    other("e2222222222222222222222222", 40);
    let gone = (POOL_NS.to_owned(), "gone".to_owned());
    e.binder.pass(&gone).await;
    assert!(
        e.fake
            .claim(OWN, "d2222222222222222222222222")
            .unwrap()
            .status
            .is_none()
    );
    let s = e.fake.status(OWN, "e2222222222222222222222222");
    assert_eq!(
        (phase(&s), why(&s).as_str()),
        (ClaimPhase::Failed, reason::POOL_NOT_FOUND)
    );
}

/// The front door checks the request, then creates the caller's claim in the
/// controller's namespace, named after the allocation id, and answers 201
/// once the leader binds it.
#[tokio::test]
async fn allocate_creates_the_claim_and_answers_once_bound() {
    let e = Arc::new(env());
    e.warm(0);
    let req: CreateAllocationRequest = serde_json::from_value(json!({
        "namespace": POOL_NS, "pool": POOL, "ttlSeconds": 600, "queueTimeoutSeconds": 30, "publicKey": *KEY
    }))
    .unwrap();
    // The leader, on its own: one pass per claim event.
    let leader = {
        let e = Arc::clone(&e);
        let mut sub = ClaimSubscription::new(e.fake.tx.subscribe());
        tokio::spawn(async move {
            while sub.recv().await.is_some() {
                e.binder.pass(&key()).await;
            }
        })
    };
    let out = e.front.allocate(&sa("alice"), &req).await.unwrap();
    leader.abort();
    let Outcome::Bound(r) = out else {
        panic!("{out:?}")
    };
    let c = e.fake.claim(OWN, &r.id).unwrap();
    assert_eq!(c.spec.owner.as_deref(), Some("sa:render-verify/alice"));
    assert_eq!(c.spec.public_key.as_deref(), Some(KEY.as_str()));
    assert_eq!(
        c.spec.ttl.as_ref().map(|d| d.as_str().to_owned()),
        Some("600s".into())
    );
    assert_eq!(
        c.spec.queue_timeout.as_ref().map(|d| d.as_str().to_owned()),
        Some("30s".into())
    );
    assert_eq!(r.owner, "sa:render-verify/alice");
    assert_eq!(
        r.endpoint,
        format!("tcp://{}.alloc.bk.example.com:8444", r.id)
    );
    assert!(r.ca_cert.as_deref().unwrap().contains("BEGIN CERTIFICATE"));
    assert_eq!(r.client_key, None);
    assert_eq!(
        Some(r.client_cert.as_str()),
        c.status.unwrap().certificate.as_deref()
    );
    // The caller's input is checked before any claim exists.
    for (body, code) in [
        (
            json!({"namespace": POOL_NS, "pool": "nope", "publicKey": *KEY}),
            "pool_not_found",
        ),
        (
            json!({"namespace": POOL_NS, "pool": POOL, "ttlSeconds": 10, "publicKey": *KEY}),
            "invalid_request",
        ),
        (
            json!({"namespace": POOL_NS, "pool": POOL, "queueTimeoutSeconds": 3600, "publicKey": *KEY}),
            "invalid_request",
        ),
        (
            json!({"namespace": POOL_NS, "pool": POOL, "publicKey": "x"}),
            "invalid_request",
        ),
    ] {
        let req: CreateAllocationRequest = serde_json::from_value(body).unwrap();
        let err = e.front.allocate(&sa("alice"), &req).await.unwrap_err();
        assert_eq!(err.code().as_str(), code);
    }
    let creates = e
        .fake
        .calls()
        .iter()
        .filter(|c| c.starts_with("create_claim"))
        .count();
    assert_eq!(creates, 1);
}

/// With no worker within the create wait the answer is pending, with the
/// claim's place; a poll then follows the claim to bound or failed. Only its
/// owner reads or releases it.
#[tokio::test(start_paused = true)]
async fn pending_allocation_is_polled_and_released_by_its_owner() {
    let e = env();
    let req: CreateAllocationRequest = serde_json::from_value(json!({
        "namespace": POOL_NS, "pool": POOL, "publicKey": *KEY
    }))
    .unwrap();
    e.ci_claim(30, "sa:x/ahead");
    let Outcome::Pending(p) = e.front.allocate(&sa("alice"), &req).await.unwrap() else {
        panic!("bound without a pod")
    };
    assert_eq!(p.position, Some(2));
    assert_eq!(
        e.front
            .get(&sa("mallory"), &p.id, Duration::ZERO)
            .await
            .unwrap_err(),
        AllocError::NotFound,
        "another caller learns nothing about a live id"
    );
    assert_eq!(
        e.front
            .get(&sa("alice"), "aaaaaaaaaaaaaaaaaaaaaaaaaa", Duration::ZERO)
            .await
            .unwrap_err(),
        AllocError::NotFound
    );
    let polled = e
        .front
        .get(&sa("alice"), &p.id, Duration::from_secs(25))
        .await
        .unwrap();
    assert!(matches!(polled, Outcome::Pending(_)), "{polled:?}");
    // The leader fails it: the poll answers with the error.
    let c = e.fake.claim(OWN, &p.id).unwrap();
    let mut failed = c.clone();
    failed.status = Some(claims::unbound_status(
        &c,
        ClaimPhase::Failed,
        reason::QUEUE_TIMEOUT,
        "no worker became free",
    ));
    e.fake.put_claim(failed);
    let err = e
        .front
        .get(&sa("alice"), &p.id, Duration::from_secs(25))
        .await
        .unwrap_err();
    assert_eq!(
        err,
        AllocError::PoolExhausted("no worker became free".into())
    );
    // Release: owner only; transient failures are 503 upstream_error.
    assert_eq!(
        e.front.release(&sa("mallory"), &p.id).await.unwrap_err(),
        AllocError::NotFound
    );
    e.fake
        .w
        .lock()
        .unwrap()
        .delete_out
        .push_back(Write::Unknown);
    assert_eq!(
        e.front.release(&sa("alice"), &p.id).await.unwrap_err(),
        AllocError::UpstreamError
    );
    e.front.release(&sa("alice"), &p.id).await.unwrap();
    assert!(e.fake.claim(OWN, &p.id).is_none());
    assert_eq!(
        e.front.release(&sa("alice"), &p.id).await.unwrap_err(),
        AllocError::NotFound
    );
}

fn post_req(key: &str) -> CreateAllocationRequest {
    serde_json::from_value(json!({"namespace": POOL_NS, "pool": POOL, "publicKey": key})).unwrap()
}

fn claim_names(e: &Env) -> Vec<String> {
    e.fake
        .w
        .lock()
        .unwrap()
        .claims
        .keys()
        .map(|(_, n)| n.clone())
        .collect()
}

/// The claim is named after the public key. A repeated POST from the same
/// caller answers for the claim the first one made: pending with its place,
/// then bound. It never creates a second claim.
#[tokio::test(start_paused = true)]
async fn a_repeated_post_follows_the_same_claim() {
    let e = env();
    let req = post_req(&KEY);
    let Outcome::Pending(first) = e.front.allocate(&sa("alice"), &req).await.unwrap() else {
        panic!("bound without a pod")
    };
    assert_eq!(first.position, Some(1));
    e.ci_claim(-5, "sa:x/behind");
    let again = e.front.allocate(&sa("alice"), &req).await.unwrap();
    assert_eq!(again, Outcome::Pending(first.clone()));
    e.warm(0);
    e.binder.pass(&key()).await;
    let Outcome::Bound(r) = e.front.allocate(&sa("alice"), &req).await.unwrap() else {
        panic!("not bound")
    };
    assert_eq!(r.id, first.id);
    let creates = e
        .fake
        .calls()
        .iter()
        .filter(|c| c.starts_with("create_claim"))
        .count();
    assert_eq!(
        (creates, claim_names(&e).len()),
        (3, 2),
        "one claim per key"
    );
}

/// Another caller presenting the same key gets the 404 of an unknown
/// allocation, after the same wait, and learns nothing about the claim,
/// pending or bound; the claim is left as it was. A key that names a claim of
/// another pool is a 400.
#[tokio::test(start_paused = true)]
async fn a_key_in_use_by_another_caller_is_not_found() {
    let e = env();
    let req = post_req(&KEY);
    let Outcome::Pending(p) = e.front.allocate(&sa("alice"), &req).await.unwrap() else {
        panic!("bound without a pod")
    };
    let rv = |e: &Env| e.fake.claim(OWN, &p.id).unwrap().metadata.resource_version;
    let before = rv(&e);
    let t = tokio::time::Instant::now();
    assert_eq!(
        e.front.allocate(&sa("mallory"), &req).await,
        Err(AllocError::NotFound)
    );
    assert_eq!(t.elapsed(), MISS_WAIT);
    assert_eq!(rv(&e), before, "untouched");
    e.warm(0);
    e.binder.pass(&key()).await;
    assert_eq!(
        e.front.allocate(&sa("mallory"), &req).await,
        Err(AllocError::NotFound)
    );
    assert_eq!(claim_names(&e), vec![p.id.clone()]);
    let other = rcgen::KeyPair::generate().unwrap().public_key_pem();
    let id = key_alloc_id(&crate::pki::ClientPublicKey::from_pem(&other).unwrap()).unwrap();
    e.claim(
        OWN,
        id.as_str(),
        0,
        json!({"poolRef": {"namespace": POOL_NS, "name": "elsewhere"},
            "owner": "sa:render-verify/alice", "publicKey": other}),
    );
    assert!(matches!(
        e.front.allocate(&sa("alice"), &post_req(&other)).await,
        Err(AllocError::InvalidRequest(_))
    ));
}

/// A POST dropped while it waits (the client's connection went) leaves its
/// claim where it was. The client's retry with the same key finds it, still
/// ahead of a claim made in between, and it binds first.
#[tokio::test(start_paused = true)]
async fn a_dropped_post_keeps_its_claim_for_the_retry() {
    let e = Arc::new(env());
    let req = post_req(&KEY);
    let task = {
        let (e, req) = (Arc::clone(&e), req.clone());
        tokio::spawn(async move { e.front.allocate(&sa("alice"), &req).await })
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    let [id] = &claim_names(&e)[..] else {
        panic!("one claim")
    };
    let id = id.clone();
    task.abort();
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(e.fake.claim(OWN, &id).is_some(), "{:?}", e.fake.calls());
    let later = e.ci_claim(-5, "sa:x/later");
    let Outcome::Pending(p) = e.front.allocate(&sa("alice"), &req).await.unwrap() else {
        panic!("bound without a pod")
    };
    assert_eq!((p.id.as_str(), p.position), (id.as_str(), Some(1)));
    e.warm(0);
    e.binder.pass(&key()).await;
    assert_eq!(phase(&e.fake.status(OWN, &id)), ClaimPhase::Bound);
    assert_eq!(phase(&e.fake.status(OWN, &later)), ClaimPhase::Pending);
}

/// A key reused after a release makes a new claim of the same name. The
/// released pod, not yet retired, carries the old claim's uid: the new claim
/// never adopts it, and tidy retires it.
#[tokio::test(start_paused = true)]
async fn a_claim_recreated_under_the_same_name_never_gets_the_released_pod() {
    let e = env();
    let req = post_req(&KEY);
    let old = e.warm(0);
    let Outcome::Pending(p) = e.front.allocate(&sa("alice"), &req).await.unwrap() else {
        panic!("bound before the leader ran")
    };
    e.binder.pass(&key()).await;
    assert_eq!(e.fake.status(OWN, &p.id).pod.as_deref(), Some(old.as_str()));
    e.front.release(&sa("alice"), &p.id).await.unwrap();
    let Outcome::Pending(again) = e.front.allocate(&sa("alice"), &req).await.unwrap() else {
        panic!("bound to the released pod")
    };
    assert_eq!(again.id, p.id, "same key, same name");
    let fresh = e.warm(1);
    e.binder.pass(&key()).await;
    assert_eq!(
        e.fake.status(OWN, &p.id).pod.as_deref(),
        Some(fresh.as_str()),
        "the new claim takes a fresh pod"
    );
    let claims = e.fake.claims.lock().unwrap().as_reader().state();
    let pods = e.fake.pods.lock().unwrap().as_reader().state();
    super::leader::tidy_with(&e.binder, &claims, &pods, OffsetDateTime::now_utc()).await;
    let calls = e.fake.calls();
    assert!(
        calls.contains(&format!("patch {old} draining")),
        "{calls:?}"
    );
    assert!(
        !calls.contains(&format!("patch {fresh} draining")),
        "{calls:?}"
    );
}

/// Backdate `seen-at` of claim `id` by `secs`, as if its caller last asked then.
fn seen_ago(e: &Env, id: &str, secs: i64) {
    let mut c = e.fake.claim(OWN, id).unwrap();
    c.metadata.annotations.get_or_insert_default().insert(
        claims::ANN_SEEN_AT.into(),
        fmt_ts(OffsetDateTime::now_utc() - time::Duration::seconds(secs)),
    );
    e.fake.put_claim(c);
}

async fn tidy_at(e: &Env, now: OffsetDateTime) {
    let claims = e.fake.claims.lock().unwrap().as_reader().state();
    let pods = e.fake.pods.lock().unwrap().as_reader().state();
    super::leader::tidy_with(&e.binder, &claims, &pods, now).await;
}

/// A client that gave up while its claim waited never asks for it again: a
/// [`claims::ABANDON_AFTER`] after it was last seen, the leader deletes the
/// pending claim.
#[tokio::test(start_paused = true)]
async fn an_abandoned_pending_claim_is_deleted_after_three_minutes() {
    let e = env();
    let Outcome::Pending(p) = e
        .front
        .allocate(&sa("alice"), &post_req(&KEY))
        .await
        .unwrap()
    else {
        panic!("bound without a pod")
    };
    let now = OffsetDateTime::now_utc();
    tidy_at(&e, now + time::Duration::seconds(170)).await;
    assert!(e.fake.claim(OWN, &p.id).is_some(), "seen 170 s ago: kept");
    tidy_at(&e, now + time::Duration::seconds(181)).await;
    assert!(e.fake.claim(OWN, &p.id).is_none(), "{:?}", e.fake.calls());
}

/// A claim that bound after its client went, with the answer never
/// delivered, is deleted the same way and its worker retired. A delivered
/// claim is left to its TTL.
#[tokio::test(start_paused = true)]
async fn an_abandoned_bound_claim_frees_its_worker_and_a_delivered_one_stays() {
    let e = env();
    let Outcome::Pending(gone) = e
        .front
        .allocate(&sa("alice"), &post_req(&KEY))
        .await
        .unwrap()
    else {
        panic!("bound without a pod")
    };
    let other = rcgen::KeyPair::generate().unwrap().public_key_pem();
    let Outcome::Pending(kept) = e
        .front
        .allocate(&sa("bob"), &post_req(&other))
        .await
        .unwrap()
    else {
        panic!("bound without a pod")
    };
    let (a, b) = (e.warm(0), e.warm(1));
    e.binder.pass(&key()).await;
    let pod_of = |id: &str| e.fake.status(OWN, id).pod.unwrap();
    let gone_pod = pod_of(&gone.id);
    assert!([&a, &b].contains(&&gone_pod));
    // Bob polls and gets his allocation: delivered.
    let got = e
        .front
        .get(&sa("bob"), &kept.id, Duration::ZERO)
        .await
        .unwrap();
    assert!(matches!(got, Outcome::Bound(_)), "{got:?}");
    assert!(claims::delivered(&e.fake.claim(OWN, &kept.id).unwrap()));
    let later = OffsetDateTime::now_utc() + time::Duration::seconds(181);
    tidy_at(&e, later).await;
    assert!(
        e.fake.claim(OWN, &gone.id).is_none(),
        "undelivered: deleted"
    );
    assert!(e.fake.claim(OWN, &kept.id).is_some(), "delivered: kept");
    tidy_at(&e, later).await;
    let calls = e.fake.calls();
    assert!(
        calls.contains(&format!("patch {gone_pod} draining")),
        "{calls:?}"
    );
    let kept_pod = pod_of(&kept.id);
    assert!(
        !calls.contains(&format!("patch {kept_pod} draining")),
        "{calls:?}"
    );
}

/// A client that comes back within three minutes, by POST with the same key or
/// by GET, is seen again: its claim is not deleted and keeps its place.
#[tokio::test(start_paused = true)]
async fn a_claim_whose_client_comes_back_keeps_its_place() {
    let e = env();
    let req = post_req(&KEY);
    let Outcome::Pending(p) = e.front.allocate(&sa("alice"), &req).await.unwrap() else {
        panic!("bound without a pod")
    };
    let later = e.ci_claim(-5, "sa:x/later");
    seen_ago(&e, &p.id, 150);
    let Outcome::Pending(again) = e.front.allocate(&sa("alice"), &req).await.unwrap() else {
        panic!("bound without a pod")
    };
    assert_eq!(
        (again.id.as_str(), again.position),
        (p.id.as_str(), Some(1))
    );
    tidy_at(&e, OffsetDateTime::now_utc() + time::Duration::seconds(100)).await;
    assert!(e.fake.claim(OWN, &p.id).is_some(), "the retry was seen");
    seen_ago(&e, &p.id, 150);
    e.front
        .get(&sa("alice"), &p.id, Duration::ZERO)
        .await
        .unwrap();
    tidy_at(&e, OffsetDateTime::now_utc() + time::Duration::seconds(100)).await;
    assert!(e.fake.claim(OWN, &p.id).is_some(), "the poll was seen");
    e.warm(0);
    e.binder.pass(&key()).await;
    assert_eq!(phase(&e.fake.status(OWN, &p.id)), ClaimPhase::Bound);
    assert_eq!(phase(&e.fake.status(OWN, &later)), ClaimPhase::Pending);
}

/// A claim last seen 60 to 170 s ago is a client between requests (a poll
/// lost on the way, a `Retry-After`, clock skew): kept. Past
/// [`claims::ABANDON_AFTER`] it goes.
#[tokio::test(start_paused = true)]
async fn a_claim_seen_within_three_minutes_is_kept() {
    let e = env();
    let Outcome::Pending(p) = e
        .front
        .allocate(&sa("alice"), &post_req(&KEY))
        .await
        .unwrap()
    else {
        panic!("bound without a pod")
    };
    for ago in [60, 120, 170] {
        seen_ago(&e, &p.id, ago);
        tidy_at(&e, OffsetDateTime::now_utc()).await;
        assert!(e.fake.claim(OWN, &p.id).is_some(), "seen {ago} s ago: kept");
    }
    seen_ago(&e, &p.id, 181);
    tidy_at(&e, OffsetDateTime::now_utc()).await;
    assert!(
        e.fake.claim(OWN, &p.id).is_none(),
        "seen 181 s ago: deleted"
    );
}

/// The leader decides from its store, which may predate the client coming
/// back. The delete names the resourceVersion it decided on, so the client's
/// new `seen-at` makes the API server refuse it, and the claim stays.
#[tokio::test(start_paused = true)]
async fn an_abandon_decided_on_a_stale_store_is_refused() {
    let e = env();
    let Outcome::Pending(p) = e
        .front
        .allocate(&sa("alice"), &post_req(&KEY))
        .await
        .unwrap()
    else {
        panic!("bound without a pod")
    };
    seen_ago(&e, &p.id, 200);
    let stale = e.fake.claims.lock().unwrap().as_reader().state();
    e.front
        .get(&sa("alice"), &p.id, Duration::ZERO)
        .await
        .unwrap();
    let pods = e.fake.pods.lock().unwrap().as_reader().state();
    super::leader::tidy_with(&e.binder, &stale, &pods, OffsetDateTime::now_utc()).await;
    assert!(e.fake.claim(OWN, &p.id).is_some(), "{:?}", e.fake.calls());
    assert!(
        e.fake
            .calls()
            .contains(&format!("delete_claim {} refused", p.id))
    );
}
/// The tidy pass: refuses unserved namespaces, ends expired and lost claims,
/// deletes finished CI claims after ten minutes, and retires pods whose claim
/// is gone.
#[tokio::test]
async fn tidy_ends_claims_and_retires_strays() {
    let e = env();
    e.warm(0);
    e.warm(1);
    let gone = e.ci_claim(0, "sa:x/gone");
    let kept = e.ci_claim(0, "sa:x/kept");
    e.binder.pass(&key()).await;
    let pod_gone = e.fake.status(OWN, &gone).pod.unwrap();
    // The client released it: the claim is deleted, its pod retired.
    let c = e.fake.claim(OWN, &gone).unwrap();
    assert_eq!(
        e.fake
            .delete_claim(OWN, &gone, c.metadata.uid.as_deref().unwrap())
            .await,
        Write::Done
    );
    // An expired one, and a finished one 11 minutes old.
    let mut expired = e.fake.claim(OWN, &kept).unwrap();
    expired.status.as_mut().unwrap().expires_at = Some("2020-01-01T00:00:00Z".into());
    e.fake.put_claim(expired);
    let old = e.ci_claim(0, "sa:x/old");
    let mut done = e.fake.claim(OWN, &old).unwrap();
    let mut st = claims::unbound_status(&done, ClaimPhase::Failed, reason::QUEUE_TIMEOUT, "");
    st.conditions[0].last_transition_time = Time(
        k8s_openapi::jiff::Timestamp::now() - k8s_openapi::jiff::SignedDuration::from_mins(11),
    );
    done.status = Some(st);
    e.fake.put_claim(done);
    e.claim("other", "x", 0, json!({}));
    let claims = e.fake.claims.lock().unwrap().as_reader().state();
    let pods = e.fake.pods.lock().unwrap().as_reader().state();
    super::leader::tidy_with(&e.binder, &claims, &pods, OffsetDateTime::now_utc()).await;
    let calls = e.fake.calls();
    assert!(
        calls.contains(&format!("patch {pod_gone} draining")),
        "{calls:?}"
    );
    assert!(calls.contains(&format!("delete_pod {pod_gone}")));
    assert_eq!(phase(&e.fake.status(OWN, &kept)), ClaimPhase::Expired);
    assert!(e.fake.claim(OWN, &old).is_none(), "collected");
    let refused = e.fake.status("other", "x");
    assert_eq!(
        (phase(&refused), why(&refused).as_str()),
        (ClaimPhase::Failed, reason::NAMESPACE_NOT_SERVED)
    );
    // The metric counts the release.
    e.metrics.register(&crate::runtime::metrics::Metrics::new());
}

/// An allocation made before every allocation was a claim has no claim: its
/// owner's DELETE retires its pod; anyone else, like an unknown id, gets 404.
#[tokio::test(start_paused = true)]
async fn release_retires_a_pod_allocated_before_claims() {
    let e = env();
    let name = e.warm(0);
    let id = new_alloc_id().unwrap().to_string();
    let mut pod = e.fake.pod(&name);
    let a = pod.metadata.annotations.as_mut().unwrap();
    a.insert(ANN_ALLOC.into(), id.clone());
    a.insert(ANN_OWNER.into(), "sa:render-verify/alice".into());
    e.fake.put_pod(pod);
    assert_eq!(
        e.front.release(&sa("mallory"), &id).await,
        Err(AllocError::NotFound)
    );
    assert_eq!(
        e.fake.pod(&name).metadata.annotations.unwrap()[ANN_ALLOC],
        id
    );
    e.front.release(&sa("alice"), &id).await.unwrap();
    let calls = e.fake.calls();
    assert!(
        calls.contains(&format!("patch {name} draining")),
        "{calls:?}"
    );
    assert!(calls.contains(&format!("delete_pod {name}")), "{calls:?}");
    assert_eq!(
        e.front.release(&sa("alice"), &id).await,
        Err(AllocError::NotFound)
    );
    // A pod bound for a claim is never released this way.
    let name = e.warm(1);
    let other = new_alloc_id().unwrap().to_string();
    let mut pod = e.fake.pod(&name);
    let a = pod.metadata.annotations.as_mut().unwrap();
    a.insert(ANN_ALLOC.into(), other.clone());
    a.insert(ANN_OWNER.into(), "sa:render-verify/alice".into());
    a.insert(ANN_CLAIM.into(), format!("{OWN}/{other}"));
    e.fake.put_pod(pod);
    assert_eq!(
        e.front.release(&sa("alice"), &other).await,
        Err(AllocError::NotFound)
    );
}

/// A CA source whose bundle is gone after the first call: the replica checked
/// the CA before the create, then lost it.
struct CaOnce(Arc<CaBundle>, std::sync::atomic::AtomicBool);

impl super::CertSource for CaOnce {
    fn bundle(&self) -> Option<Arc<CaBundle>> {
        (!self.1.swap(true, std::sync::atomic::Ordering::SeqCst)).then(|| Arc::clone(&self.0))
    }
    fn ca_cert_pem(&self, _: &CaBundle) -> Option<String> {
        None
    }
}

/// A bound claim whose response this replica cannot finish (no CA right now)
/// answers pending with the id, so the client polls instead of losing it.
#[tokio::test]
#[allow(
    clippy::used_underscore_binding,
    reason = "the pool store kept alive by Env"
)]
async fn a_bound_claim_without_a_ca_answers_pending() {
    let e = Arc::new(env());
    e.warm(0);
    let tx = e.fake.tx.clone();
    let front = Front::new(
        Arc::clone(&e.fake) as Arc<dyn Backend>,
        e.pools.as_reader(),
        e.fake.claims.lock().unwrap().as_reader(),
        Box::new(move || ClaimSubscription::new(tx.subscribe())),
        Arc::new(CaOnce(
            Arc::clone(&e.ca),
            std::sync::atomic::AtomicBool::new(false),
        )),
        OWN.into(),
        HashSet::from([OWN.to_owned()]),
        AllocMetrics::default(),
    );
    let leader = {
        let e = Arc::clone(&e);
        let mut sub = ClaimSubscription::new(e.fake.tx.subscribe());
        tokio::spawn(async move {
            while sub.recv().await.is_some() {
                e.binder.pass(&key()).await;
            }
        })
    };
    let req: CreateAllocationRequest = serde_json::from_value(json!({
        "namespace": POOL_NS, "pool": POOL, "publicKey": *KEY
    }))
    .unwrap();
    let out = front.allocate(&sa("alice"), &req).await.unwrap();
    leader.abort();
    let Outcome::Pending(p) = out else {
        panic!("{out:?}")
    };
    let c = e
        .fake
        .claim(OWN, &p.id)
        .expect("the claim is kept for the client to poll");
    assert_eq!(c.status.and_then(|s| s.phase), Some(ClaimPhase::Bound));
}

#[path = "tests_cache.rs"]
mod cache_tests;

#[path = "tests_idle.rs"]
mod idle_tests;

fn fresh_key() -> String {
    rcgen::KeyPair::generate().unwrap().public_key_pem()
}

/// Any caller can name random ids. A lookup reads the store only, never the
/// API server, and waits briefly for a claim another replica just created.
#[tokio::test(start_paused = true)]
async fn a_lookup_by_id_never_reads_the_api_server() {
    let e = env();
    let random = new_alloc_id().unwrap().to_string();
    assert_eq!(
        e.front.get(&sa("alice"), &random, Duration::ZERO).await,
        Err(AllocError::NotFound)
    );
    assert_eq!(
        e.front.release(&sa("alice"), &random).await,
        Err(AllocError::NotFound)
    );
    assert!(
        !e.fake.calls().iter().any(|c| c.starts_with("get_claim")),
        "{:?}",
        e.fake.calls()
    );
    // A claim that reaches the store during the wait is found.
    let id = new_alloc_id().unwrap().to_string();
    let fake = Arc::clone(&e.fake);
    let late = id.clone();
    let mut c = BuildKitClaim::new(
        &late,
        serde_json::from_value(json!({"poolRef": {"namespace": POOL_NS, "name": POOL},
            "owner": sa("alice").owner(), "publicKey": *KEY}))
        .unwrap(),
    );
    c.metadata.namespace = Some(OWN.into());
    c.metadata.uid = Some("33333333-0000-4000-8000-000000000001".into());
    c.metadata.creation_timestamp = Some(Time(k8s_openapi::jiff::Timestamp::now()));
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        fake.put_claim(c);
    });
    assert!(matches!(
        e.front.get(&sa("alice"), &id, Duration::ZERO).await,
        Ok(Outcome::Pending(_))
    ));
}

/// Another caller's live id and an unknown id answer the same 404 after the
/// same wait, so the response time does not tell them apart either.
#[tokio::test(start_paused = true)]
async fn another_callers_id_takes_as_long_as_an_unknown_one() {
    let e = env();
    let Outcome::Pending(p) = e
        .front
        .allocate(&sa("alice"), &post_req(&KEY))
        .await
        .unwrap()
    else {
        panic!("bound without a pod")
    };
    let unknown = new_alloc_id().unwrap().to_string();
    for id in [&p.id, &unknown] {
        let t = tokio::time::Instant::now();
        let r = e.front.get(&sa("mallory"), id, Duration::ZERO).await;
        assert_eq!((r, t.elapsed()), (Err(AllocError::NotFound), MISS_WAIT));
        let t = tokio::time::Instant::now();
        let r = e.front.release(&sa("mallory"), id).await;
        assert_eq!((r, t.elapsed()), (Err(AllocError::NotFound), MISS_WAIT));
    }
    // The owner is answered at once.
    let t = tokio::time::Instant::now();
    e.front
        .get(&sa("alice"), &p.id, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(t.elapsed(), Duration::ZERO);
}

/// A poll waits on its own claim only: deleting a tenant claim of the same
/// name in another namespace does not end the wait, and the poll still sees
/// its claim bind.
#[tokio::test(start_paused = true)]
async fn a_same_named_claim_elsewhere_does_not_end_a_wait() {
    let e = Arc::new(env());
    let Outcome::Pending(p) = e
        .front
        .allocate(&sa("alice"), &post_req(&KEY))
        .await
        .unwrap()
    else {
        panic!("bound without a pod")
    };
    let poll = {
        let (e, id) = (Arc::clone(&e), p.id.clone());
        tokio::spawn(async move {
            e.front
                .get(&sa("alice"), &id, Duration::from_secs(20))
                .await
        })
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    let mut twin = e.fake.claim(OWN, &p.id).unwrap();
    twin.metadata.namespace = Some(POOL_NS.into());
    let _ = e.fake.tx.send(ClaimEvent::Delete(Arc::new(twin)));
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        !poll.is_finished(),
        "the wait ended on another claim's delete"
    );
    e.warm(0);
    e.binder.pass(&key()).await;
    let r = poll.await.unwrap().unwrap();
    assert!(matches!(r, Outcome::Bound(_)), "{r:?}");
}

/// Below [`claims::MAX_OPEN_PER_OWNER`] the front refuses no claim for its
/// owner's count: a CI matrix wider than the pool (4 here) queues instead of
/// failing.
#[tokio::test(start_paused = true)]
async fn one_owner_may_queue_more_claims_than_the_pool_holds() {
    let e = env();
    for _ in 0..6 {
        let req = post_req(&fresh_key());
        let r = e.front.allocate(&sa("alice"), &req).await;
        assert!(matches!(r, Ok(Outcome::Pending(_))), "{r:?}");
    }
    assert_eq!(claim_names(&e).len(), 6);
}

/// One owner's open claims of a pool stop at [`claims::MAX_OPEN_PER_OWNER`]:
/// the next POST is the retryable `pool_exhausted`. A retry of a claim it
/// already has, another owner, and a claim that has ended do not count.
#[tokio::test(start_paused = true)]
async fn one_owner_stops_at_the_open_claim_cap() {
    let e = env();
    let alice = sa("alice");
    let owner = alice.owner();
    let mut seeded: Vec<String> = (0..claims::MAX_OPEN_PER_OWNER - 1)
        .map(|_| e.ci_claim(0, &owner))
        .collect();
    let last = fresh_key();
    let r = e.front.allocate(&alice, &post_req(&last)).await;
    assert!(matches!(r, Ok(Outcome::Pending(_))), "{r:?}");
    let r = e.front.allocate(&alice, &post_req(&fresh_key())).await;
    assert!(matches!(r, Err(AllocError::PoolExhausted(_))), "{r:?}");
    let r = e.front.allocate(&alice, &post_req(&last)).await;
    assert!(matches!(r, Ok(Outcome::Pending(_))), "retry: {r:?}");
    let r = e.front.allocate(&sa("bob"), &post_req(&fresh_key())).await;
    assert!(matches!(r, Ok(Outcome::Pending(_))), "bob: {r:?}");
    let ended = seeded.pop().unwrap();
    let mut done = e.fake.claim(OWN, &ended).unwrap();
    done.status = Some(claims::unbound_status(
        &done,
        ClaimPhase::Failed,
        reason::QUEUE_TIMEOUT,
        "",
    ));
    e.fake.put_claim(done);
    let r = e.front.allocate(&alice, &post_req(&fresh_key())).await;
    assert!(
        matches!(r, Ok(Outcome::Pending(_))),
        "after one ended: {r:?}"
    );
}

/// With nobody else waiting, one owner may fill the whole pool.
#[tokio::test]
async fn a_single_owner_may_fill_the_pool_when_nobody_else_waits() {
    let e = env();
    for slot in 0..4 {
        e.warm(slot);
    }
    let ids: Vec<String> = (0..5).map(|i| e.ci_claim(30 - i, "sa:x/a")).collect();
    e.binder.pass(&key()).await;
    let phases: Vec<ClaimPhase> = ids
        .iter()
        .map(|id| phase(&e.fake.status(OWN, id)))
        .collect();
    assert_eq!(
        phases,
        [
            ClaimPhase::Bound,
            ClaimPhase::Bound,
            ClaimPhase::Bound,
            ClaimPhase::Bound,
            ClaimPhase::Pending
        ]
    );
}

/// An owner holding half of `scaling.max` yields to another owner waiting
/// behind it, then takes what is left. A second pass, before the store shows
/// the binds, still counts them.
#[tokio::test]
async fn an_owner_at_the_hold_limit_yields_to_another_waiting_owner() {
    let e = env();
    for slot in 0..3 {
        e.warm(slot);
    }
    let ids: Vec<String> = (0..3).map(|i| e.ci_claim(30 - i, "sa:x/a")).collect();
    let other = e.ci_claim(1, "sa:x/b");
    e.binder.pass(&key()).await;
    let phases: Vec<ClaimPhase> = ids
        .iter()
        .map(|id| phase(&e.fake.status(OWN, id)))
        .collect();
    assert_eq!(
        phases,
        [ClaimPhase::Bound, ClaimPhase::Bound, ClaimPhase::Pending]
    );
    assert_eq!(phase(&e.fake.status(OWN, &other)), ClaimPhase::Bound);
    let third = e.ci_claim(0, "sa:x/c");
    e.warm(3);
    e.binder.pass(&key()).await;
    assert_eq!(phase(&e.fake.status(OWN, &ids[2])), ClaimPhase::Pending);
    assert_eq!(phase(&e.fake.status(OWN, &third)), ClaimPhase::Bound);
}

/// An owner that yields keeps its own claims in order: with A at the limit,
/// the queue A1, B1, A2 and two free workers, B1 and then A1 bind, not A2.
#[tokio::test]
async fn an_owner_that_yields_keeps_its_claims_in_order() {
    let e = env();
    e.warm(0);
    e.warm(1);
    for ago in [60, 59] {
        e.ci_claim(ago, "sa:x/a");
    }
    e.binder.pass(&key()).await;
    let a1 = e.ci_claim(50, "sa:x/a");
    let b1 = e.ci_claim(40, "sa:x/b");
    let a2 = e.ci_claim(30, "sa:x/a");
    e.warm(2);
    e.warm(3);
    e.binder.pass(&key()).await;
    assert_eq!(
        [&a1, &b1, &a2].map(|id| phase(&e.fake.status(OWN, id))),
        [ClaimPhase::Bound, ClaimPhase::Bound, ClaimPhase::Pending]
    );
}

/// An in-cluster claim asking for a longer queue wait than the pool allows
/// fails `InvalidRequest`, as the HTTP API refuses it, instead of being cut.
#[tokio::test]
async fn an_in_cluster_queue_timeout_over_the_max_is_refused() {
    let e = env();
    e.claim(CI, "long", 0, json!({"queueTimeout": "1h"}));
    e.binder.pass(&key()).await;
    let s = e.fake.status(CI, "long");
    assert_eq!(
        (phase(&s), why(&s).as_str()),
        (ClaimPhase::Failed, reason::INVALID_REQUEST)
    );
}

/// A key padded past the claim CRD's `maxLength` would parse and then fail
/// the create; it is a 400, never a 500.
#[tokio::test]
async fn an_oversized_public_key_is_a_bad_request() {
    let e = env();
    let padded = format!("{}\n{}", "x".repeat(2000), *KEY);
    let r = e.front.allocate(&sa("alice"), &post_req(&padded)).await;
    assert!(matches!(r, Err(AllocError::InvalidRequest(_))), "{r:?}");
    assert!(claim_names(&e).is_empty());
}

/// Pool max 2, so the hold limit is 1. A worker that frees goes to another
/// owner waiting behind, not to the older claim of an owner at the limit; a
/// worker nobody else can take still goes to that owner.
#[tokio::test]
async fn a_free_worker_goes_first_to_an_owner_under_the_hold_limit() {
    let mut e = env();
    e.pool.spec.scaling.max = 2;
    e.pools
        .apply_watcher_event(&watcher::Event::Apply(e.pool.clone()));
    e.warm(0);
    let a = e.ci_claim(30, "sa:x/a");
    let b = e.ci_claim(20, "sa:x/a");
    let c = e.ci_claim(10, "sa:x/c");
    e.binder.pass(&key()).await;
    assert_eq!(phase(&e.fake.status(OWN, &a)), ClaimPhase::Bound);
    e.warm(1);
    e.binder.pass(&key()).await;
    assert_eq!(phase(&e.fake.status(OWN, &b)), ClaimPhase::Pending);
    assert_eq!(phase(&e.fake.status(OWN, &c)), ClaimPhase::Bound);
    e.warm(2);
    e.binder.pass(&key()).await;
    assert_eq!(phase(&e.fake.status(OWN, &b)), ClaimPhase::Bound);
}

/// The value of the first sample line starting with `prefix` and containing `label`.
fn sample(text: &str, prefix: &str, label: &str) -> f64 {
    text.lines()
        .find(|l| l.starts_with(prefix) && l.contains(label))
        .and_then(|l| l.rsplit(' ').next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("no {prefix} {label} in:\n{text}"))
}

fn stamp(ago: Duration) -> String {
    (k8s_openapi::jiff::Timestamp::now() - ago)
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/// A claim made 15 ms before its bind measures its wait from `created-at`,
/// not from the whole-second `creationTimestamp` 30 s earlier.
#[tokio::test]
async fn a_bind_measures_from_the_created_at_stamp() {
    let e = env();
    e.warm(0);
    let id = e.ci_claim(30, "sa:x/a");
    let mut c = e.fake.claim(OWN, &id).unwrap();
    c.metadata.annotations = Some(BTreeMap::from([(
        ANN_CREATED_AT.to_owned(),
        stamp(Duration::from_millis(15)),
    )]));
    e.fake.put_claim(c);
    e.binder.pass(&key()).await;
    assert_eq!(phase(&e.fake.status(OWN, &id)), ClaimPhase::Bound);
    let m = crate::runtime::metrics::Metrics::new();
    e.metrics.register(&m);
    let text = m.render();
    let path = "path=\"warm\"";
    let prefix = "buildkit_allocation_duration_seconds";
    assert!((sample(&text, &format!("{prefix}_count"), path) - 1.0).abs() < f64::EPSILON);
    let sum = sample(&text, &format!("{prefix}_sum"), path);
    assert!((0.015..0.1).contains(&sum), "waited {sum} s:\n{text}");
}

/// Without the stamp the wait falls back to `creationTimestamp`.
#[test]
fn a_claim_without_the_stamp_waits_from_its_creation_timestamp() {
    let e = env();
    let mut c = e.claim(OWN, "no-stamp", 30, json!({}));
    let waited = super::bind::waited(&c);
    assert!((30.0..32.0).contains(&waited), "{waited}");
    c.metadata.annotations = Some(BTreeMap::from([(
        ANN_CREATED_AT.to_owned(),
        stamp(Duration::from_millis(15)),
    )]));
    assert!(super::bind::waited(&c) < 0.1);
    c.metadata.annotations = Some(BTreeMap::from([(
        ANN_CREATED_AT.to_owned(),
        "not a time".to_owned(),
    )]));
    assert!(
        super::bind::waited(&c) >= 30.0,
        "an unreadable stamp falls back"
    );
}

/// A release records how long the worker was held, by the release's reason.
#[tokio::test(start_paused = true)]
async fn a_release_observes_how_long_the_worker_was_held() {
    let e = env();
    let name = e.warm(0);
    let id = new_alloc_id().unwrap().to_string();
    let mut pod = e.fake.pod(&name);
    let a = pod.metadata.annotations.as_mut().unwrap();
    a.insert(ANN_ALLOC.into(), id.clone());
    a.insert(ANN_OWNER.into(), "sa:render-verify/alice".into());
    a.insert(
        ANN_ALLOCATED_AT.into(),
        fmt_ts(OffsetDateTime::now_utc() - time::Duration::seconds(10)),
    );
    e.fake.put_pod(pod);
    e.front.release(&sa("alice"), &id).await.unwrap();
    let m = crate::runtime::metrics::Metrics::new();
    e.metrics.register(&m);
    let text = m.render();
    let reason = "reason=\"released\"";
    let prefix = "buildkit_allocation_held_seconds";
    assert!((sample(&text, &format!("{prefix}_count"), reason) - 1.0).abs() < f64::EPSILON);
    let sum = sample(&text, &format!("{prefix}_sum"), reason);
    assert!((9.5..11.5).contains(&sum), "held {sum} s:\n{text}");
}

/// A bind whose status write meets a newer version of the claim (the API
/// stamped `seen-at` between the store read and the write) is not taken for
/// a deleted claim: the pass comes back in a second, adopts the bound pod and
/// writes `Bound`. A queued claim's own later events start no pass, so
/// without the retry it would stay `Pending` with its pod allocated.
#[tokio::test]
async fn a_bind_whose_status_write_conflicts_is_retried() {
    let e = env();
    let id = e.ci_claim(0, "sa:x/a");
    e.binder.pass(&key()).await;
    assert_eq!(phase(&e.fake.status(OWN, &id)), ClaimPhase::Pending);
    let name = e.warm(0);
    e.fake.w.lock().unwrap().status_out.push_back(Write::Stale);
    let next = e.binder.pass(&key()).await;
    assert_eq!(next, Some(Duration::from_secs(1)));
    assert_eq!(phase(&e.fake.status(OWN, &id)), ClaimPhase::Pending);
    assert_eq!(ann(&e.fake.pod(&name), ANN_ALLOC), Some(id.as_str()));
    let c = e.fake.claim(OWN, &id).unwrap();
    assert!(super::leader::claim_trigger(&ClaimEvent::Apply(Arc::new(c))).is_none());
    e.binder.pass(&key()).await;
    let s = e.fake.status(OWN, &id);
    assert_eq!(phase(&s), ClaimPhase::Bound);
    assert_eq!(s.pod.as_deref(), Some(name.as_str()));
}

/// A failure whose status write conflicts is neither counted nor remembered:
/// the next pass fails the claim for real.
#[tokio::test]
async fn a_failure_whose_status_write_conflicts_is_retried() {
    let e = env();
    let name = "b2222222222222222222222222";
    e.claim(
        OWN,
        name,
        0,
        json!({"owner": "sa:x/b", "publicKey": *KEY, "ttl": "3h"}),
    );
    e.fake.w.lock().unwrap().status_out.push_back(Write::Stale);
    let m = crate::runtime::metrics::Metrics::new();
    e.metrics.register(&m);
    assert_eq!(e.binder.pass(&key()).await, Some(Duration::from_secs(1)));
    assert_eq!(e.fake.claim(OWN, name).unwrap().status, None);
    assert!(!m.render().contains("invalid_request"), "counted a failure");
    e.binder.pass(&key()).await;
    let s = e.fake.status(OWN, name);
    assert_eq!(
        (phase(&s), why(&s).as_str()),
        (ClaimPhase::Failed, reason::INVALID_REQUEST)
    );
    assert!(m.render().contains("invalid_request"));
}

/// A pending claim of a namespace the claim watch gave up on is as last
/// listed and may be gone: it binds no worker, and its pool is not counted as
/// waiting for it. The claims of the other namespaces still bind.
#[tokio::test]
async fn claims_of_an_unlisted_namespace_are_left_alone() {
    let mut e = env();
    e.binder = e.binder.with_unlisted(
        [CI].into_iter()
            .collect::<crate::runtime::stores::Unlisted>(),
    );
    let pod = e.warm(0);
    e.claim(CI, "stale", 0, json!({}));
    assert!(e.binder.pools_waiting().is_empty());
    assert_eq!(e.binder.pass(&key()).await, None);
    assert!(
        !e.fake.calls().iter().any(|c| c.starts_with("patch ")),
        "{:?}",
        e.fake.calls()
    );
    assert_eq!(ann(&e.fake.pod(&pod), ANN_ALLOC), Some("free"));
    let id = e.ci_claim(0, "sa:x/a");
    assert_eq!(e.binder.pools_waiting(), [key()]);
    e.binder.pass(&key()).await;
    assert_eq!(phase(&e.fake.status(OWN, &id)), ClaimPhase::Bound);
}

/// A Secret named `uid`, not created for any claim, in the claim namespace.
fn foreign_secret(e: &Env, name: &str, uid: &str) {
    let mut s = Secret::default();
    s.metadata.name = Some(name.into());
    s.metadata.namespace = Some(CI.into());
    s.metadata.uid = Some(uid.into());
    e.fake
        .w
        .lock()
        .unwrap()
        .secrets
        .insert((CI.into(), name.into()), s);
}

fn secret_uid(e: &Env, name: &str) -> Option<String> {
    e.fake
        .w
        .lock()
        .unwrap()
        .secrets
        .get(&(CI.to_owned(), name.to_owned()))
        .and_then(|s| s.metadata.uid.clone())
}

/// Moves the claim's condition back `secs` seconds.
fn age_condition(e: &Env, ns: &str, name: &str, secs: i64) {
    let mut c = e.fake.claim(ns, name).unwrap();
    for x in &mut c.status.as_mut().unwrap().conditions {
        x.last_transition_time =
            Time(x.last_transition_time.0 - k8s_openapi::jiff::SignedDuration::from_secs(secs));
    }
    e.fake.put_claim(c);
}

/// A bound claim's status records the uid of the Secret it created, in the
/// same write that binds it. Nothing else is written to the claim.
#[tokio::test]
async fn a_bound_claim_records_its_secret_uid_in_status() {
    let e = env();
    e.warm(0);
    e.claim(CI, "build", 0, json!({}));
    e.binder.pass(&key()).await;
    let st = e.fake.status(CI, "build");
    assert_eq!(phase(&st), ClaimPhase::Bound);
    assert!(st.secret_uid.is_some());
    assert_eq!(st.secret_uid, secret_uid(&e, "build-buildkit"));
    assert!(
        !e.fake.calls().iter().any(|c| c.starts_with("annotate")),
        "{:?}",
        e.fake.calls()
    );
}

/// A Secret of the claim's name that the claim did not create (no uid
/// recorded) is never deleted. The claim waits `SecretConflict`, and fails
/// once the grace has passed.
#[tokio::test]
async fn a_foreign_secret_is_kept_and_fails_the_claim_after_the_grace() {
    let e = env();
    e.warm(0);
    foreign_secret(&e, "taken-buildkit", "theirs");
    e.claim(CI, "taken", 0, json!({}));
    let next = e.binder.pass(&key()).await;
    let st = e.fake.status(CI, "taken");
    assert_eq!(
        (phase(&st), why(&st).as_str()),
        (ClaimPhase::Pending, reason::SECRET_CONFLICT)
    );
    assert!(
        next.is_some_and(|d| d <= Duration::from_secs(4)),
        "{next:?}"
    );
    // Within the grace it keeps waiting.
    e.binder.pass(&key()).await;
    assert_eq!(phase(&e.fake.status(CI, "taken")), ClaimPhase::Pending);
    age_condition(&e, CI, "taken", 31);
    e.binder.pass(&key()).await;
    let st = e.fake.status(CI, "taken");
    assert_eq!(
        (phase(&st), why(&st).as_str()),
        (ClaimPhase::Failed, reason::SECRET_CONFLICT)
    );
    assert!(st.conditions[0].message.contains("taken-buildkit"));
    assert_eq!(secret_uid(&e, "taken-buildkit").as_deref(), Some("theirs"));
    assert!(
        !e.fake
            .calls()
            .iter()
            .any(|c| c.starts_with("delete_secret")),
        "{:?}",
        e.fake.calls()
    );
}

/// A Secret of an earlier claim of the same name goes (garbage collection)
/// within the grace: the waiting claim then binds.
#[tokio::test]
async fn a_claim_binds_once_an_earlier_claims_secret_is_gone() {
    let e = env();
    e.warm(0);
    foreign_secret(&e, "build-buildkit", "earlier");
    e.claim(CI, "build", 0, json!({}));
    e.binder.pass(&key()).await;
    assert_eq!(why(&e.fake.status(CI, "build")), reason::SECRET_CONFLICT);
    e.fake
        .w
        .lock()
        .unwrap()
        .secrets
        .remove(&(CI.to_owned(), "build-buildkit".to_owned()));
    e.binder.pass(&key()).await;
    assert_eq!(phase(&e.fake.status(CI, "build")), ClaimPhase::Bound);
    assert!(secret_uid(&e, "build-buildkit").is_some_and(|u| u != "earlier"));
}

/// Puts `uid` in the claim's status as the Secret it created.
fn record_in_status(e: &Env, name: &str, uid: &str) {
    let mut c = e.fake.claim(CI, name).unwrap();
    c.status.get_or_insert_default().secret_uid = Some(uid.into());
    e.fake.put_claim(c);
}

/// A Secret whose uid the claim's status records is the claim's own: it is
/// deleted by that uid and created again.
#[tokio::test]
async fn the_secret_recorded_in_status_is_replaced() {
    let e = env();
    e.warm(0);
    foreign_secret(&e, "build-buildkit", "mine");
    e.claim(CI, "build", 0, json!({}));
    record_in_status(&e, "build", "mine");
    e.binder.pass(&key()).await;
    let s = e.fake.status(CI, "build");
    assert_eq!(phase(&s), ClaimPhase::Bound);
    let new = secret_uid(&e, "build-buildkit").unwrap();
    assert_ne!(new, "mine");
    assert_eq!(s.secret_uid.as_deref(), Some(new.as_str()));
    assert!(
        e.fake
            .calls()
            .contains(&"delete_secret build-buildkit mine".to_owned())
    );
    // The Secret holds the key of the certificate in status.
    let crt = e.fake.w.lock().unwrap().secrets[&(CI.to_owned(), "build-buildkit".to_owned())]
        .data
        .clone()
        .unwrap()["tls.crt"]
        .0
        .clone();
    assert_eq!(String::from_utf8(crt).unwrap(), s.certificate.unwrap());
}

/// A uid in status that is not the Secret's (someone replaced it): the uid
/// precondition refuses the delete, the Secret stays, and the claim waits
/// `SecretConflict`.
#[tokio::test]
async fn a_recorded_uid_never_deletes_another_secret() {
    let e = env();
    e.warm(0);
    foreign_secret(&e, "build-buildkit", "theirs");
    e.claim(CI, "build", 0, json!({}));
    record_in_status(&e, "build", "mine");
    e.binder.pass(&key()).await;
    let st = e.fake.status(CI, "build");
    assert_eq!(
        (phase(&st), why(&st).as_str()),
        (ClaimPhase::Pending, reason::SECRET_CONFLICT)
    );
    assert_eq!(secret_uid(&e, "build-buildkit").as_deref(), Some("theirs"));
}

/// The old `secret-uid` annotation is the tenant's to write. Naming the uid
/// of the Secret in the way makes the controller delete nothing.
#[tokio::test]
async fn a_tenant_written_secret_uid_annotation_deletes_nothing() {
    let e = env();
    e.warm(0);
    foreign_secret(&e, "build-buildkit", "theirs");
    let mut c = e.claim(CI, "build", 0, json!({}));
    c.metadata.annotations = Some(BTreeMap::from([(
        "buildkit.smrt-devops.net/secret-uid".to_owned(),
        "theirs".to_owned(),
    )]));
    e.fake.put_claim(c);
    e.binder.pass(&key()).await;
    let st = e.fake.status(CI, "build");
    assert_eq!(
        (phase(&st), why(&st).as_str()),
        (ClaimPhase::Pending, reason::SECRET_CONFLICT)
    );
    assert_eq!(secret_uid(&e, "build-buildkit").as_deref(), Some("theirs"));
    assert!(
        !e.fake
            .calls()
            .iter()
            .any(|c| c.starts_with("delete_secret")),
        "{:?}",
        e.fake.calls()
    );
}

/// A bound status write that surely did not land (here a stale
/// resourceVersion) recorded nothing, so the Secret is deleted at once and
/// the next pass binds with a new one.
#[tokio::test]
async fn an_unrecorded_secret_is_deleted() {
    let e = env();
    e.warm(0);
    e.claim(CI, "build", 0, json!({}));
    e.fake.w.lock().unwrap().status_out.push_back(Write::Stale);
    let next = e.binder.pass(&key()).await;
    assert_eq!(phase(&e.fake.status(CI, "build")), ClaimPhase::Pending);
    assert_eq!(secret_uid(&e, "build-buildkit"), None);
    assert!(
        e.fake
            .calls()
            .iter()
            .any(|c| c.starts_with("delete_secret build-buildkit")),
        "{:?}",
        e.fake.calls()
    );
    assert!(next.is_some());
    e.binder.pass(&key()).await;
    let st = e.fake.status(CI, "build");
    assert_eq!(phase(&st), ClaimPhase::Bound);
    assert_eq!(st.secret_uid, secret_uid(&e, "build-buildkit"));
}

/// After a bound status write with an unknown outcome the status may hold
/// the uid, so the Secret is kept.
#[tokio::test]
async fn a_secret_is_kept_when_the_status_write_may_have_landed() {
    let e = env();
    e.warm(0);
    e.claim(CI, "build", 0, json!({}));
    e.fake
        .w
        .lock()
        .unwrap()
        .status_out
        .push_back(Write::Unknown);
    e.binder.pass(&key()).await;
    assert!(secret_uid(&e, "build-buildkit").is_some());
    assert!(
        !e.fake
            .calls()
            .iter()
            .any(|c| c.starts_with("delete_secret")),
        "{:?}",
        e.fake.calls()
    );
}

/// The front door records the pool's uid on a CI claim. A pool deleted and
/// created again under the same name (another uid) does not serve it: the
/// claim fails `PoolNotFound` once the grace has passed. The same pool binds.
#[tokio::test]
async fn a_claim_made_under_a_replaced_pool_fails() {
    let mut e = env();
    e.warm(0);
    let req: CreateAllocationRequest = serde_json::from_value(json!({
        "namespace": POOL_NS, "pool": POOL, "ttlSeconds": 600, "publicKey": *KEY
    }))
    .unwrap();
    let claim = e.front.claim_for(&sa("alice"), &req).unwrap();
    assert_eq!(
        claims::recorded_uid(&claim, claims::ANN_POOL_UID),
        e.pool.metadata.uid.as_deref()
    );
    let id = claim.metadata.name.clone().unwrap();
    let owner = claim.spec.owner.clone().unwrap();
    let ann = claim.metadata.annotations.clone();
    let put = |e: &Env, name: &str, ago: i64| {
        let mut c = e.claim(OWN, name, ago, json!({"owner": owner, "publicKey": *KEY}));
        c.metadata.annotations.clone_from(&ann);
        e.fake.put_claim(c);
    };
    // Same uid: binds.
    put(&e, &id, 0);
    e.binder.pass(&key()).await;
    assert_eq!(phase(&e.fake.status(OWN, &id)), ClaimPhase::Bound);
    // The pool is created again by someone else.
    e.pool.metadata.uid = Some("9e0c6a4f-0000-4000-8000-000000000001".into());
    e.pools
        .apply_watcher_event(&watcher::Event::Apply(e.pool.clone()));
    e.warm(1);
    let young = new_alloc_id().unwrap().to_string();
    let old = new_alloc_id().unwrap().to_string();
    put(&e, &young, 0);
    put(&e, &old, 40);
    e.binder.pass(&key()).await;
    assert!(
        e.fake.claim(OWN, &young).unwrap().status.is_none(),
        "young: waits for the store"
    );
    let s = e.fake.status(OWN, &old);
    assert_eq!(
        (phase(&s), why(&s).as_str()),
        (ClaimPhase::Failed, reason::POOL_NOT_FOUND)
    );
    // A claim made before the uid was recorded is served as before.
    let legacy = e.ci_claim(0, "sa:x/legacy");
    e.binder.pass(&key()).await;
    assert_eq!(phase(&e.fake.status(OWN, &legacy)), ClaimPhase::Bound);
}

/// An ending claim's Secret is deleted by the uid its status records. A
/// claim bound before status held the uid leaves its Secret alone (garbage
/// collection removes it with the claim), and still ends, even when a tenant
/// wrote the Secret's uid into the old `secret-uid` annotation.
#[tokio::test]
async fn an_ending_claim_deletes_only_its_recorded_secret() {
    let e = env();
    e.warm(0);
    e.warm(1);
    e.claim(CI, "a", 0, json!({}));
    e.claim(CI, "b", 0, json!({}));
    e.binder.pass(&key()).await;
    let a_uid = secret_uid(&e, "a-buildkit").unwrap();
    // `b` as a claim bound before the upgrade: no uid in status.
    let b_uid = secret_uid(&e, "b-buildkit").unwrap();
    let mut b = e.fake.claim(CI, "b").unwrap();
    b.status.as_mut().unwrap().secret_uid = None;
    b.metadata.annotations = Some(BTreeMap::from([(
        "buildkit.smrt-devops.net/secret-uid".to_owned(),
        b_uid,
    )]));
    e.fake.put_claim(b);
    for n in ["a", "b"] {
        let mut c = e.fake.claim(CI, n).unwrap();
        c.status.as_mut().unwrap().expires_at = Some("2020-01-01T00:00:00Z".into());
        e.fake.put_claim(c);
    }
    tidy_at(&e, OffsetDateTime::now_utc()).await;
    assert_eq!(phase(&e.fake.status(CI, "a")), ClaimPhase::Expired);
    assert_eq!(e.fake.status(CI, "a").secret_uid, None);
    assert_eq!(phase(&e.fake.status(CI, "b")), ClaimPhase::Expired);
    assert_eq!(secret_uid(&e, "a-buildkit"), None);
    assert!(secret_uid(&e, "b-buildkit").is_some());
    let calls = e.fake.calls();
    assert!(calls.contains(&format!("delete_secret a-buildkit {a_uid}")));
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with("delete_secret b-buildkit"))
    );
}
