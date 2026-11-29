# buildkit-controller

buildkit-controller is a Kubernetes controller that gives each CI job its own BuildKit worker. It keeps a pool of warm worker pods, hands one to a job when it asks, and deletes the pod when the job is done. Jobs build on it with buildx's remote driver, from a GitHub Action or a shell script, and get a built-in layer cache with no setup.

A shared, long-lived BuildKit daemon mixes the caches and CPU of unrelated jobs, and a compromised build can reach the builds after it. One builder per job fixes that, but then someone has to keep capacity warm, queue jobs when it runs out, expire forgotten builders, and issue certificates. The controller does that work:

- Each build gets its own worker pod, used once and then deleted.
- A pool keeps `scaling.min` pods warm, or follows a time-of-day schedule, and grows to `scaling.max`. When the pool is full, requests wait in a queue for up to the pool's `queueTimeout`. The queue is first in, first out, except that an owner already holding half of `scaling.max` lets other owners go first.
- The queue is a set of `BuildKitClaim` objects, so it survives restarts. No allocation request stays open longer than 25 seconds; a waiting client polls for its turn.
- One install serves any number of pools, such as amd64, arm64 and per-team pools, in the namespaces listed in `watchNamespaces`.
- Every build connection goes through an mTLS edge. Behind a gateway that terminates TLS, it travels in a WebSocket tunnel on the API's own route, so one hostname is enough.
- The cache keeps each repository apart. Protected-branch builds write the shared cache. Other builds, fork pull requests included, read it and write only a cache of their own branch, which no trusted build reads.

```mermaid
flowchart LR
    CI[CI job] -- "1. POST /v1/allocations" --> API
    subgraph Controller
        API[API :8443]
        Edge[Edge :8444]
        Leader[Leader]
    end
    API -- "2. BuildKitClaim" --> Leader
    Leader -- "3. bind a warm pod" --> W[Worker pod]
    CI -- "4. build over mTLS" --> Edge
    Edge --> W
    W -- "layer cache" --> R[Cache registry]
```

The job sends a token and a public key, the API records the request as a claim, the leader binds the claim to a warm pod and signs a certificate for the job, and the job's build traffic reaches that pod through the edge. [Concepts](concepts.md) defines each part.

## Where to start

| You want to | Read |
|---|---|
| See it work on a laptop | [Try it on kind](get-started/try-on-kind.md) |
| Install it and run a first GitHub Actions build | [First build on a real cluster](get-started/first-build.md) |
| Plan a production install | [Requirements](install/requirements.md), then [Install the chart](install/install.md) and [Designing pools](install/pools.md) |
| Build from GitHub Actions, GitLab or another CI system | [GitHub Actions](ci/github-actions.md), [GitLab CI](ci/gitlab.md), [Other CI systems](ci/other-ci.md) |
| Run it day to day | [Observability](operate/observability.md), [Capacity and scaling](operate/capacity.md), [Troubleshooting](operate/troubleshooting.md) |
| Look up a field, value, metric or API code | [Reference](reference/buildkitpool.md) |
| Review its design and security | [Architecture](explanation/architecture.md), [Security model](explanation/security-model.md) |

## Versions

This site has one copy of the documentation per release, plus `main` for unreleased code. The menu at the top of each page switches between them, and the line at the bottom of each page names the version and commit it was built from. Pages for `main` carry a banner, because they can describe features no release has yet. The [Changelog](project/changelog.md) lists what changed in each release.
