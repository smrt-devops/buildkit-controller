# GitLab CI

A GitLab job authenticates with a GitLab ID token and runs the curl recipe, `docs/ci/buildkit-allocate.sh`, around its build. [Other CI systems](other-ci.md) describes the script in full. This page covers what GitLab adds: the issuer, the pool rules, the job and the cache trust rules.

> [!IMPORTANT]
> The script needs a controller with a `tcp://` `edge.endpoint`, such as the install in [`examples/helm-values-tcp.yaml`](../../examples/helm-values-tcp.yaml). Against the chart's default tunnel endpoint it releases the allocation and stops. See [Exposure](../install/exposure.md).

## 1. Add the GitLab issuer

List the GitLab instance as an OIDC issuer in the chart values, with the audience the jobs will ask for:

```yaml
auth:
  oidc:
    - url: https://gitlab.example.com   # https://gitlab.com for GitLab.com
      audiences: [buildkit-controller]
```

The controller fetches the issuer's signing keys, so it needs HTTPS access to the instance. For an instance with a private CA, add the CA with `caBundle` or `caBundleConfigMap` (see [Helm values](../reference/helm-values.md#auth)).

## 2. Admit the jobs in a pool

A pool admits GitLab jobs with an `oidc` access rule on the token's claims. Match numeric ids such as `namespace_id` or `project_id`, not paths: a group or project path can be renamed and then taken by someone else.

```yaml
{{#include ../../examples/pool-gitlab-oidc.yaml}}
```

The `issuer` must equal the `auth.oidc[].url` byte for byte. Otherwise the rule never matches and the pool shows `Degraded=True/UnknownIssuer`. [Authentication and access rules](../install/authentication.md) covers the rule syntax.

## 3. Run the job

```yaml
build:
  image: docker:27-cli
  id_tokens:
    BK_TOKEN:
      aud: buildkit-controller
  variables:
    API: https://bk.example.com
    POOL: ci/gitlab
  before_script:
    - apk add --no-cache curl jq openssl
    - >-
      curl -fsSLo buildkit-allocate.sh
      https://raw.githubusercontent.com/smrt-devops/buildkit-controller/v0.6.0/docs/ci/buildkit-allocate.sh
  script:
    - >-
      TOKEN="$BK_TOKEN" sh buildkit-allocate.sh
      sh -c 'docker buildx build --builder "$BUILDER" $CACHE_ARGS .'
```

`id_tokens` makes GitLab put a token with the audience `buildkit-controller` into `BK_TOKEN`. The script reads it once and unsets it, so the build command does not see it. Any image works that has a POSIX shell, `curl` 7.55 or later, `jq`, `openssl` and the `docker` CLI with the buildx plugin. The build runs on the worker, so the job needs no Docker daemon of its own for the build.

To push the image, give the job's Docker client credentials for the registry, for example with `docker login` before the script runs. buildx passes them to the worker for the push. Add `--push` and a `-t` tag to the build command.

The token is fixed for the whole job, and the script uses it again to release the allocation at the end. If the release fails with `401` because the token expired, the worker stays held until the pool's `scaling.idleTimeout` passes without a build connection (10 minutes by default) or until its TTL.

## Owners

The controller ties each allocation to an owner. For a GitLab token the owner is the issuer, the token's `sub` and its `pipeline_id`, so every job of one pipeline is one owner and no pipeline can read or release another's allocation. Fair share and the cap of 256 open allocations per pool count per owner, that is per pipeline. See [Limits and quotas](limits.md#who-counts-as-one-owner).

## Cache trust

A GitLab token has no `event_name` claim, so the default trust rule (pushes, schedules and manual runs on a protected ref) never matches it. Without a `spec.workers.cache.writers` rule, no GitLab job writes the shared cache. The example pool above adds one that trusts `push` pipelines on protected refs of one group. Pin both `ref_protected` and `pipeline_source` in every GitLab `writers` rule. A rule on the group alone lets a build of any branch plant layers that the protected branch then reads.

Three pipeline sources never write the shared cache, whatever `writers` says:

- `merge_request_event`, because a merge request pipeline can run a fork's code in the parent project;
- `external_pull_request_event`, for the same reason;
- `parent_pipeline`, because a child pipeline's token does not say what started the parent.

A job that may not write the shared cache writes a branch cache of its own ref instead and reads the shared cache for what that lacks. Merge request, external pull request and child pipelines get a branch cache separate from the push pipelines of the same ref. [GitHub Actions](github-actions.md#what-a-build-may-read-and-write) describes the same model from the GitHub side.
