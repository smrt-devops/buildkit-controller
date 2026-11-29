# Security model

<!-- BRIEF
Reader: security reviewers.
Covers: the threat model and trust boundaries (CI caller, pool author, worker, edge, cache registry, controller),
the two CAs and the worker identity, the allocation owner, what the controller protects and what the operator is
responsible for. SECURITY.md keeps only the reporting policy and links here.
Sources moved below: docs/architecture.md:90-104 (Two CAs, Worker identity, Allocation owner). README.md:82-90 and
SECURITY.md:11-31 hold other copies (leave them; they are trimmed later).
Docs audit rows: docs/architecture.md:96, SECURITY.md:17, SECURITY.md:24, docs/architecture.md:55 ("Workers have no volumes").
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from docs/architecture.md:90-104. -->

## Two CAs

The CA Secret holds two CAs. The client CA signs allocation certificates and the self-issued edge and API serving certificate, and the workers' clientAuth-only registry leaves. The internal CA signs the worker serving certificates, the cache registry's serving certificate and the edge-to-worker client certificate. buildkitd trusts only the internal CA, so an allocation certificate cannot talk to a worker directly.

## Worker identity

Each worker pod has its own serving certificate, issued by the internal CA. Its only name is `<nonce>.<pod>.<pool>.<namespace>.worker.buildkit.internal`, where `<pod>` is the slot name `<pool>-<slot>` and `<nonce>` is 16 random hex characters picked before the pod is created and stored on the pod. Slot names are reused, so the nonce is what tells two pods of one slot apart. The edge dials the worker using the name of the pod it looked up for the allocation. A different pod, or an earlier pod of the same slot, holds a certificate for another name, so the handshake fails and a connection can never be steered to the wrong worker. A pod is never renewed. The reconciler retires a free pod whose certificate has under 25 hours left, and a pod created on demand gets a certificate that lasts until its allocation expires plus 5 minutes.

## Allocation owner

Every allocation records its caller as the owner, and only the same owner can release it early. A service account is `sa:<namespace>/<name>`, plus `#pod=<uid>` when its token is bound to a pod, so pods that share a ServiceAccount are different owners. A claim is `claim:<namespace>/<name>#<uid>`. An OIDC caller is `oidc:<iss>#<sub>`, plus the run claims `run_id`, `run_attempt` and `job_workflow_ref` when the token carries them, as `#run_id=<value>` and so on. `%` and `#` in `iss`, in `sub` and in each value are percent-encoded, with or without run claims, so a `sub` that contains `#run_id=1` cannot match another caller's owner. GitHub Actions tokens carry all three. Their `sub` alone is the same for every run of a repository and ref, and for every `pull_request` run, so without the run claims one run could release another's worker.

The owner is per run attempt, not per job. All jobs of one attempt, such as the legs of a matrix, have the same `run_id`, `run_attempt` and `job_workflow_ref`, so they share one owner, and any of them can release another's allocation if it learns the allocation id. Jobs of one workflow run are in one trust domain, so the controller does not separate them further. A token from the same job, such as the one the Action fetches in its post step, gives the same owner. A re-run attempt is a different owner and cannot release the earlier attempt's worker, which ends at its expiry.


