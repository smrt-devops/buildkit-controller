//! `docs/reference/conditions-and-labels.md`: condition types and reasons,
//! claim phases, the labels and annotations the controller writes, the
//! certificate lifetimes and timers, and the cache trust lists.
//!
//! Every value comes from the real constant. Doc comments are not reachable at
//! run time, so the meaning of each value is written next to it here; a test
//! reads the `reason` modules and the `ANN_*` and `LABEL_*` constants from the
//! source and fails when one of them is missing from the page.

use std::fmt::Write as _;

use anyhow::Result;
use buildkit_controller::alloc::{self, claims};
use buildkit_controller::{pki, reconcile, registry, render as labels};
use buildkit_controller_api::claim::ClaimPhase;
use buildkit_controller_api::v1alpha1::{condition, reason};

use super::{cell, header};

/// Pool condition types.
const POOL_CONDITIONS: &[(&str, &str)] = &[
    (
        condition::READY,
        "The spec and CA are valid and the sandbox objects (worker ServiceAccount and NetworkPolicy) are applied.",
    ),
    (
        condition::DEGRADED,
        "A failure or a create backoff is active.",
    ),
    (
        condition::CA_EXPIRING_SOON,
        "True from 365 days before either CA expires.",
    ),
];

/// Pool condition reasons: (reason, condition, meaning).
const POOL_REASONS: &[(&str, &str, &str)] = &[
    (reason::READY, "Ready=True", "The pool is ready."),
    (
        reason::INVALID_SPEC,
        "Ready=False",
        "The controller's validation refused the spec, for example the time zone or an `allowCIDRs` entry.",
    ),
    (
        reason::TEMPLATE_CONFLICT,
        "Ready=False",
        "The pod template sets a key, name, path or architecture the controller owns.",
    ),
    (
        reason::CA_UNAVAILABLE,
        "Ready=False",
        "The controller has not loaded a valid CA yet.",
    ),
    (
        reason::SANDBOX_PENDING,
        "Ready=False",
        "Applying the worker ServiceAccount or NetworkPolicy failed.",
    ),
    (
        reason::AS_EXPECTED,
        "Degraded=False",
        "No failure and no create backoff.",
    ),
    (
        reason::POD_CREATE_FAILED,
        "Degraded=True",
        "Creating a pod failed.",
    ),
    (
        reason::POD_START_TIMEOUT,
        "Degraded=True",
        "A pod was not Ready within `startTimeout`.",
    ),
    (
        reason::POD_FAILED,
        "Degraded=True",
        "A pod reached phase `Failed` or `Succeeded`.",
    ),
    (
        reason::UNKNOWN_ISSUER,
        "Degraded=True",
        "An `oidc` access rule names an issuer the controller does not know.",
    ),
    (
        reason::HOST_NOT_PERMITTED,
        "Degraded=True",
        "An `allowHosts` name resolves only to refused addresses.",
    ),
    (
        reason::UNRESOLVED_HOST,
        "Degraded=True",
        "An `allowHosts` name failed to resolve.",
    ),
    (
        reason::SLOT_TAKEN,
        "Degraded=True",
        "A slot name is held by a pod the pool does not own.",
    ),
    (
        reason::CA_REPLACED,
        "Degraded=True",
        "The CA Secret was replaced and pods under the old CA remain.",
    ),
    (
        reason::CA_EXPIRING_SOON,
        "CAExpiringSoon=True",
        "Less than 365 days remain on a CA.",
    ),
];

/// Claim condition reasons, all on the `Bound` condition.
const CLAIM_REASONS: &[(&str, &str)] = &[
    (claims::reason::ALLOCATED, "Bound to a worker."),
    (claims::reason::QUEUED, "Waiting in the pool's queue."),
    (
        claims::reason::QUEUE_TIMEOUT,
        "Still `Pending` at its queue timeout.",
    ),
    (
        claims::reason::POOL_NOT_FOUND,
        "The pool is missing, was created again since the claim, or its access rules do not admit the caller.",
    ),
    (
        claims::reason::POOL_NOT_READY,
        "The pool's `Ready` condition is not True.",
    ),
    (claims::reason::CA_UNAVAILABLE, "No valid CA is loaded."),
    (
        claims::reason::INVALID_REQUEST,
        "A TTL, key or cache choice the pool does not allow.",
    ),
    (
        claims::reason::SECRET_CONFLICT,
        "The Secret name is taken by one the claim did not create.",
    ),
    (
        claims::reason::SECRET_REJECTED,
        "The API server refused the Secret for good.",
    ),
    (
        claims::reason::NAMESPACE_NOT_SERVED,
        "The claim's namespace is not in `claims.namespaces`.",
    ),
    (
        claims::reason::WORKER_LOST,
        "The worker pod went away before expiry.",
    ),
    (claims::reason::EXPIRED, "The allocation TTL ran out."),
    (
        claims::reason::IDLE,
        "A delivered allocation had no edge connection for the pool's `scaling.idleTimeout`.",
    ),
];

/// What a claim phase means. The match fails to compile when a phase is added.
const fn phase_meaning(p: ClaimPhase) -> &'static str {
    match p {
        ClaimPhase::Pending => "Waiting for a worker.",
        ClaimPhase::Bound => {
            "A worker is allocated. The status, and the Secret for a claim without `publicKey`, hold its credentials."
        }
        ClaimPhase::Expired => "Terminal. The allocation's TTL ran out and the Secret is gone.",
        ClaimPhase::Lost => {
            "Terminal. The worker pod went away before expiry and the Secret is gone."
        }
        ClaimPhase::Failed => {
            "Terminal. The claim cannot be served: queue timeout, pool not found or access denied, bad TTL, or a Secret conflict."
        }
    }
}

const PHASES: [ClaimPhase; 5] = [
    ClaimPhase::Pending,
    ClaimPhase::Bound,
    ClaimPhase::Expired,
    ClaimPhase::Lost,
    ClaimPhase::Failed,
];

/// Labels the controller writes: (key, on, meaning).
fn label_rows() -> Vec<(&'static str, &'static str, String)> {
    vec![
        (
            labels::LABEL_MANAGED_BY,
            "worker pods",
            format!("`{}`.", labels::CONTROLLER),
        ),
        (
            labels::LABEL_NAME,
            "worker pods",
            format!(
                "`{}` on workers. The cache registry pod has `{}`, which workers may reach.",
                labels::WORKER_NAME,
                labels::REGISTRY_NAME
            ),
        ),
        (labels::LABEL_POOL, "worker pods", "The pool name.".into()),
        (
            labels::LABEL_STATE,
            "worker pods",
            format!(
                "`{}`, `allocated` or `{}`.",
                labels::FREE,
                labels::DRAINING
            ),
        ),
        (
            labels::LABEL_TEMPLATE_HASH,
            "worker pods",
            "Hash of the pod template the pod was created from. A pod with an old hash is replaced once free.".into(),
        ),
    ]
}

/// Annotations the controller writes: (key, on, meaning).
const ANNOTATIONS: &[(&str, &str, &str)] = &[
    (
        labels::ANN_ALLOC,
        "worker pods",
        "The allocation state and the source of truth for it: `free`, `draining`, or the allocation id.",
    ),
    (
        labels::ANN_OWNER,
        "worker pods",
        "The caller that owns the allocation, checked on release.",
    ),
    (
        labels::ANN_ALLOCATED_AT,
        "worker pods",
        "When the pod was allocated.",
    ),
    (
        labels::ANN_EXPIRES_AT,
        "worker pods",
        "When the allocation expires.",
    ),
    (
        labels::ANN_WORKER_CERT_NOT_AFTER,
        "worker pods",
        "Expiry of the worker's serving certificate.",
    ),
    (
        labels::ANN_INTERNAL_CA,
        "worker pods",
        "Which internal CA issued the worker's certificate.",
    ),
    (
        labels::ANN_WORKER_NONCE,
        "worker pods",
        "The nonce in the worker serving certificate's name.",
    ),
    (
        labels::ANN_CLAIM,
        "worker pods",
        "`<namespace>/<name>` of the claim an allocated pod serves.",
    ),
    (
        labels::ANN_CLAIM_UID,
        "worker pods",
        "The uid of that claim, so a later claim of the same name is told apart.",
    ),
    (
        labels::ANN_SCOPE,
        "worker pods, claims",
        "The cache scope id of the allocation.",
    ),
    (
        labels::ANN_TIER,
        "worker pods, claims",
        "`trusted` or `untrusted`: whether the allocation may write the shared cache.",
    ),
    (
        labels::ANN_BRANCH_SCOPE,
        "worker pods, claims",
        "The branch cache scope id of an untrusted allocation, which it may pull and push.",
    ),
    (
        labels::ANN_CREATED_AT,
        "claims",
        "When the API created the claim (RFC 3339 UTC with milliseconds). Allocation and queue durations count from it.",
    ),
    (
        claims::ANN_SEEN_AT,
        "claims",
        "When the API last answered the claim's caller.",
    ),
    (
        claims::ANN_POOL_UID,
        "claims",
        "The uid of the pool the API checked the caller against. A claim whose pool now has another uid (deleted and created again) fails with `PoolNotFound`.",
    ),
    (
        claims::ANN_SECRET_UID,
        "claims",
        "The uid of the Secret the controller created for an in-cluster claim, the only Secret it deletes for the claim.",
    ),
    (
        claims::ANN_DELIVERED,
        "claims",
        "`true` once the API has answered with the bound allocation.",
    ),
    (
        claims::ANN_DELIVERED_AT,
        "claims",
        "When the API answered with the bound allocation. Only claims that carry it can be released as idle.",
    ),
    (
        claims::ANN_EDGE_SEEN_AT,
        "claims",
        "When a replica last held an edge connection of the allocation, written while it holds one and once more after the last one closes.",
    ),
];

/// Certificate lifetimes and timers: (name, seconds, meaning).
fn timer_rows() -> Vec<(&'static str, i64, &'static str)> {
    let leaf = pki::LeafValidity::default();
    let plan = reconcile::plan::PlanConfig::default();
    let std = |d: std::time::Duration| i64::try_from(d.as_secs()).unwrap_or(i64::MAX);
    vec![
        (
            "CA validity",
            pki::CA_VALIDITY.whole_seconds(),
            "Lifetime of the client CA and the internal CA.",
        ),
        (
            "CA expiry warning",
            pki::CA_EXPIRY_WARNING.whole_seconds(),
            "`CAExpiringSoon` turns True once less than this remains on a CA.",
        ),
        (
            "Worker serving certificate",
            leaf.worker_serving.whole_seconds(),
            "Validity of a worker pod's serving certificate.",
        ),
        (
            "Edge and API serving certificate",
            leaf.edge_serving.whole_seconds(),
            "Validity of the self-issued serving certificate.",
        ),
        (
            "Edge client certificate",
            leaf.edge_client.whole_seconds(),
            "Validity of the certificate the edge presents to workers.",
        ),
        (
            "Worker certificate minimum left",
            plan.worker_cert_min_left.as_secs(),
            "A free pod is retired when its worker certificate has less than this left.",
        ),
        (
            "Allocation create wait",
            std(alloc::front::CREATE_WAIT),
            "How long `POST /v1/allocations` waits for a worker before it answers 202.",
        ),
        (
            "Longest poll",
            std(alloc::front::MAX_WAIT),
            "The longest `wait` of `GET /v1/allocations/{id}`.",
        ),
        (
            "Lookup miss wait",
            std(alloc::front::MISS_WAIT),
            "How long a lookup by id waits for a claim another replica created a moment ago.",
        ),
        (
            "Pool grace",
            std(claims::POOL_GRACE),
            "How long a new claim waits for its pool, or a rule admitting it, before `PoolNotFound` is final.",
        ),
        (
            "Lost grace",
            std(claims::LOST_GRACE),
            "How long after binding a missing pod is not yet counted as lost.",
        ),
        (
            "Finished claim TTL",
            std(claims::FINISHED_TTL),
            "How long a finished CI claim stays before the leader deletes it.",
        ),
        (
            "Abandon after",
            std(claims::ABANDON_AFTER),
            "A CI claim whose answer was never delivered is deleted when its caller has not asked for it for this long.",
        ),
        (
            "Seen-at refresh",
            std(claims::SEEN_EVERY),
            "The API refreshes `seen-at`, and each replica `edge-seen-at`, at most this often.",
        ),
        (
            "Slot hold",
            plan.slot_hold.as_secs(),
            "How long a pod slot that answered 409 stays held before one retry.",
        ),
        (
            "Slot taken grace",
            plan.slot_taken_grace.as_secs(),
            "A held slot reports `SlotTaken` only once the hold is this old.",
        ),
        (
            "Force delete after",
            plan.force_delete_after.as_secs(),
            "A terminating pod is force-deleted this long after its deletion grace period ends.",
        ),
        (
            "Upload session TTL",
            std(registry::UPLOAD_TTL),
            "Cache registry upload sessions idle this long are deleted. Also the grace of a fresh blob in garbage collection.",
        ),
    ]
}

/// `secs` in the largest whole unit: days from two days up, then hours,
/// minutes and seconds.
fn human(secs: i64) -> String {
    const DAY: i64 = 86_400;
    if secs >= 2 * DAY && secs % DAY == 0 {
        format!("{} d", secs / DAY)
    } else if secs >= 3600 && secs % 3600 == 0 {
        format!("{} h", secs / 3600)
    } else if secs >= 60 && secs % 60 == 0 {
        format!("{} min", secs / 60)
    } else {
        format!("{secs} s")
    }
}

fn list(values: &[&str]) -> String {
    values
        .iter()
        .map(|v| format!("`{v}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The page as it should be.
pub(crate) fn render() -> Result<String> {
    let mut out = header(
        "Conditions, labels and timers",
        "the constants in `crates/server`",
    );

    out.push_str("\n## Pool conditions\n\n| Type | Meaning |\n|---|---|\n");
    for (t, m) in POOL_CONDITIONS {
        writeln!(out, "| `{t}` | {} |", cell(m))?;
    }
    out.push_str(
        "\n### Pool condition reasons\n\n| Reason | Set with | Meaning |\n|---|---|---|\n",
    );
    for (r, c, m) in POOL_REASONS {
        writeln!(out, "| `{r}` | `{c}` | {} |", cell(m))?;
    }

    writeln!(
        out,
        "\n## Claim phases\n\nA claim carries one condition, `{}`.\n\n| Phase | Meaning |\n|---|---|",
        claims::COND_BOUND
    )?;
    for p in PHASES {
        writeln!(out, "| `{}` | {} |", p.as_str(), cell(phase_meaning(p)))?;
    }
    out.push_str("\n### Claim condition reasons\n\n| Reason | Meaning |\n|---|---|\n");
    for (r, m) in CLAIM_REASONS {
        writeln!(out, "| `{r}` | {} |", cell(m))?;
    }

    out.push_str("\n## Labels\n\n| Label | On | Meaning |\n|---|---|---|\n");
    for (k, on, m) in label_rows() {
        writeln!(out, "| `{k}` | {on} | {} |", cell(&m))?;
    }
    out.push_str("\n## Annotations\n\n| Annotation | On | Meaning |\n|---|---|---|\n");
    for (k, on, m) in ANNOTATIONS {
        writeln!(out, "| `{k}` | {on} | {} |", cell(m))?;
    }

    out.push_str(
        "\n## Certificate lifetimes and timers\n\n| Timer | Value | Meaning |\n|---|---|---|\n",
    );
    for (name, secs, m) in timer_rows() {
        writeln!(out, "| {name} | {} | {} |", human(secs), cell(m))?;
    }

    writeln!(
        out,
        "\n## Cache trust lists\n\n\
         - GitHub events whose builds may write the shared cache by default, when the token's \
         `ref_protected` claim is also true: {}.\n\
         - GitHub events whose builds never write the cache, whatever `cache.writers` says: {}.\n\
         - GitLab `pipeline_source` values whose builds never write the cache: {}.",
        list(&alloc::TRUSTED_EVENTS),
        list(&alloc::READ_ONLY_EVENTS),
        list(&alloc::READ_ONLY_PIPELINE_SOURCES),
    )?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The string values of `pub const NAME: &str = "value";` lines in `text`
    /// whose name starts with one of `prefixes`, or all of them for `&[""]`.
    fn str_consts(text: &str, prefixes: &[&str]) -> Vec<String> {
        text.lines()
            .filter_map(|l| {
                let rest = l.trim().strip_prefix("pub const ")?;
                let (name, rest) = rest.split_once(": &str = \"")?;
                prefixes.iter().any(|p| name.starts_with(p)).then_some(())?;
                Some(rest.strip_suffix("\";")?.to_owned())
            })
            .collect()
    }

    /// The text of the `pub mod reason { ... }` block of `text`.
    fn reason_block(text: &str) -> &str {
        let start = text.find("pub mod reason {").unwrap();
        let end = start + text[start..].find("\n}").unwrap();
        &text[start..end]
    }

    fn source(rel: &str) -> String {
        std::fs::read_to_string(crate::root().join(rel)).unwrap()
    }

    #[test]
    fn str_consts_reads_only_matching_string_consts() {
        let text = "pub const ANN_A: &str = \"a/b\";\n    pub const LABEL_X: &str = \"x\";\n\
                    pub const N: u32 = 3;\nconst ANN_P: &str = \"p\";\n";
        assert_eq!(str_consts(text, &["ANN_", "LABEL_"]), ["a/b", "x"]);
    }

    #[test]
    fn every_reason_label_and_annotation_in_the_source_is_on_the_page() {
        let page = render().unwrap();
        let mut want = str_consts(reason_block(&source("crates/api/src/v1alpha1.rs")), &[""]);
        want.extend(str_consts(
            reason_block(&source("crates/server/src/alloc/claims.rs")),
            &[""],
        ));
        want.extend(str_consts(
            &source("crates/server/src/render/mod.rs"),
            &["ANN_", "LABEL_"],
        ));
        want.extend(str_consts(
            &source("crates/server/src/alloc/claims.rs"),
            &["ANN_"],
        ));
        assert!(want.len() > 40, "{want:?}");
        for v in want {
            assert!(
                page.contains(&format!("`{v}`")),
                "{v} missing from the page"
            );
        }
    }

    #[test]
    fn durations_use_the_largest_whole_unit() {
        assert_eq!(human(7305 * 86_400), "7305 d");
        assert_eq!(human(25 * 3600), "25 h");
        assert_eq!(human(24 * 3600), "24 h");
        assert_eq!(human(600), "10 min");
        assert_eq!(human(20), "20 s");
        assert_eq!(human(90), "90 s");
    }
}
