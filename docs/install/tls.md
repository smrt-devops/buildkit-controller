# TLS and certificates

The controller runs its own two CAs and issues every certificate a build needs. You choose only the serving certificate that clients see on the API and the edge: the controller can issue it itself, or you can give it one. This page covers that choice, the CAs, and what clients must trust in each exposure mode.

## The serving certificate

One serving certificate covers both the API listener and the edge listener.

By default the controller issues it itself from the client CA. It lasts 30 days and is renewed after two thirds of its life, with no restart. Its names are:

- `edge.serverName` (required);
- each `edge.extraNames` entry, as an IP address when it parses as one, else as a DNS name;
- `<fullname>.<release namespace>.svc` and `<fullname>.<release namespace>.svc.cluster.local`.

To use your own certificate, set `edge.tls.secretName` to a `kubernetes.io/tls` Secret in the release namespace. The chart grants the controller read access to that Secret. The controller checks the Secret before it serves it:

- `tls.crt` holds the full chain, leaf first, and `tls.key` holds the matching key.
- The leaf is valid now and is not a CA. Its key usage, if present, includes digital signature, and its extended key usage is server auth or absent.
- The leaf's names cover `edge.serverName`. Clients always send `edge.serverName` as the TLS server name, so that is the only name the certificate needs. It does not need `edge.extraNames` or a wildcard for `edge.allocationDomain`.
- An optional `ca.crt` key holds the CA that clients should use to verify the edge. The controller sends it to clients in each allocation response.

The controller follows the Secret and swaps in a new certificate without a restart. What happens when the Secret is wrong:

| Secret state | At startup | While running |
|---|---|---|
| Missing | The controller waits and stays not ready. | The controller keeps the last good certificate. |
| Invalid | The controller exits with code 2 and names the reason. | The controller keeps the last good certificate, logs a warning and counts a load error. |
| Not valid yet (`notBefore` in the future) | The controller waits and stays not ready. | The controller keeps the last good certificate and switches at `notBefore`. |

### cert-manager

cert-manager writes `tls.crt`, `tls.key` and, for CA-based issuers, `ca.crt`, which is the layout the controller reads. A Certificate in the release namespace:

```yaml
apiVersion: cert-manager.io/v1
kind: Certificate
metadata: {name: bk-serving, namespace: buildkit-system}
spec:
  secretName: bk-serving
  dnsNames: [bk.example.com]   # edge.serverName
  issuerRef: {name: my-issuer, kind: ClusterIssuer}
```

Then set `edge.tls.secretName: bk-serving`. In `gateway.api.mode: terminate`, also tell the Gateway how to verify that certificate: `gateway.api.backendTLS.wellKnownCACertificates: System` for a publicly trusted issuer, or the issuer's CA in `gateway.api.backendTLS.caCertificateRefs`. The default trusts only the controller's own client CA. See [Exposure](exposure.md#api-modes).

## The two CAs

The leader creates the CA Secret `<fullname>-ca` in the release namespace when it first runs (`buildkit-controller-ca` with the default naming). The Secret holds two CAs, each valid for 7305 days (20 years).

The client CA signs:

- allocation certificates, the client certificates that builds present to the edge;
- the self-issued serving certificate;
- the client certificates that workers present to the cache registry.

The internal CA signs:

- each worker's serving certificate;
- the cache registry's serving certificate;
- the client certificate the edge presents to workers.

buildkitd trusts only the internal CA, so an allocation certificate cannot reach a worker directly. Every build goes through the edge. The [security model](../explanation/security-model.md) explains why.

The controller publishes the client CA certificate in the ConfigMap `<fullname>-ca-bundle`, key `ca.crt`, in the release namespace. The Gateway's BackendTLSPolicy reads it by default, and clients read it when they must trust the controller's own serving certificate:

```sh
kubectl -n buildkit-system get configmap buildkit-controller-ca-bundle \
  -o 'jsonpath={.data.ca\.crt}' > bk-ca.pem
```

Rotate the CAs as described in [Lifecycle and maintenance](../operate/lifecycle.md). The pool condition `CAExpiringSoon` turns true 365 days before either CA expires.

## What clients must trust

The API and the build connection are verified separately.

The API certificate depends on the exposure mode:

| Exposure | Certificate on the API | What the client needs |
|---|---|---|
| Gateway, `gateway.api.mode: terminate` (default) | The Gateway listener's certificate | Nothing for a publicly trusted one. For a private CA, that CA. |
| Gateway, `gateway.api.mode: passthrough` | The controller's serving certificate | `bk-ca.pem` from the CA bundle ConfigMap, or nothing for a publicly trusted `edge.tls.secretName` |
| `service.type: LoadBalancer` | The controller's serving certificate | As for passthrough |
| In-cluster, through the Service | The controller's serving certificate | As for passthrough |

Clients take this CA as an input. The GitHub Action uses `ca-cert`, usually from a repository or organisation variable such as `BK_CA` (see [GitHub Actions](../ci/github-actions.md)). The curl recipe uses `API_CA` (see [Other CI systems](../ci/other-ci.md)).

The build connection, through the tunnel or a `tcp://` endpoint, is always mTLS with the controller's serving certificate. It needs no client input. Each allocation response carries the CA to verify it with: the client CA for the self-issued certificate, or the `ca.crt` of `edge.tls.secretName`. The client presents its allocation certificate, and the edge checks it against the client CA.

## Certificate lifetimes

The [timer table](../reference/conditions-and-labels.md#certificate-lifetimes-and-timers) lists every lifetime. The ones that affect operations:

- Worker serving certificates last 30 days and are never renewed. The reconciler retires a free worker pod whose certificate has less than 25 hours left.
- An allocation certificate ends exactly when its allocation expires. The controller binds an allocation only to a pod whose worker certificate lasts at least 5 minutes past that expiry.
- The edge's client certificate to workers lasts 24 hours and is renewed in memory.
