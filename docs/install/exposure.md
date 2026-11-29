# Exposure

<!-- BRIEF
Reader: platform engineers choosing how CI reaches the controller.
Covers:
- A decision table first: tunnel through a Gateway (default), tcp:// with TLS passthrough, LoadBalancer, in-cluster only;
  which clients each supports (Action, curl script, in-cluster claims), what certificate the API then serves.
- Gateway API setup, the route kinds and versions, the timeouts (25 s, 20 s pings, 60 s), per-address caps behind a
  gateway, implementation extras, PROXY protocol and its trust model.
- Multi-pool builders and edge.allocationDomain (tcp:// only), wildcard DNS.
- Load balancer idle timeouts per provider.
Drop the per-product conformance claims about other gateways or date them (audit row below).
Sources moved below: helm/buildkit-controller/README.md:25-206 (Exposure) and :296-317 (Load balancer idle timeout),
docs/operations.md:92-131 (Exposure, PROXY protocol), :594-599 (Multi-pool builders and allocation domain).
Docs audit rows: docs/operations.md:96, docs/operations.md:595 (port comes from edge.endpoint),
helm/buildkit-controller/README.md:52-53 and :184-188 (helm template and lookup), :132-137 (conformance claims),
helm/buildkit-controller/values.yaml:201, README.md:28, review-docs "Duplication and structure" (Gateway timeouts).
Old line numbers refer to commit 7d3a2a5.
-->

<!-- Moved from helm/buildkit-controller/README.md:25-206. -->

## Exposure

By default clients reach the controller on one port: the API (HTTPS, 8443 on the Service).
The build connection runs inside a WebSocket on the API route (`/v1/tunnel`), so one hostname
and one HTTPS route are enough behind any gateway, including ones that terminate TLS. The
Action runs a local forwarder and needs no extra input. The Service keeps its edge port (mTLS,
8444) for in-cluster clients.

Set `edge.endpoint` to a `tcp://` address to skip the extra hop instead: clients then dial
the edge port directly, which needs a TLS passthrough route or a LoadBalancer Service. The
rest of this section marks what applies to each.

The chart exposes the controller through a Gateway by default. A LoadBalancer Service is the
alternative.

### Gateway API (default)

The Service is ClusterIP, and the chart attaches routes to a Gateway you already run.
It renders upstream `gateway.networking.k8s.io/v1` kinds only:

| Route | Kind | Gateway listener it needs | In the standard channel since |
|---|---|---|---|
| API, `gateway.api.mode: terminate` (default) | `HTTPRoute` and `BackendTLSPolicy` | `HTTPS`, `tls.mode: Terminate` | HTTPRoute v1.0.0, BackendTLSPolicy v1.4.0 |
| API, `gateway.api.mode: passthrough` | `TLSRoute` | `TLS`, `tls.mode: Passthrough` | v1.5.0 |
| Edge, only with a `tcp://` `edge.endpoint` | `TLSRoute` | `TLS`, `tls.mode: Passthrough` | v1.5.0 |

The default (tunnel, `terminate` mode) needs the Gateway API v1.4.0 or later standard-channel CRDs and an
implementation that supports HTTPRoute and BackendTLSPolicy. A `tcp://` endpoint also needs v1.5.0 for the TLSRoute. The chart renders the routes without checking which Gateway API kinds the cluster serves,
so `helm template` needs no extra flags. `helm install` fails at apply time when a CRD is
missing. Install the Gateway API CRDs first.

With a `tcp://` endpoint the edge route is TLS passthrough. The controller authenticates each build by its
client certificate, which a gateway that terminates TLS would never forward, so the
chart has no option to terminate the edge. The TLSRoute matches the SNI
`edge.serverName`, plus `*.<edge.allocationDomain>` when that is set. Point those DNS
names at the Gateway, and set `edge.endpoint` to the address and port of its TLS
listener.

The API has two modes:

- `terminate` (default). The Gateway terminates TLS with its own certificate and the
  `BackendTLSPolicy` makes it re-encrypt to the controller, checking the serving
  certificate against `gateway.api.backendTLS.hostname` (default `edge.serverName`,
  which every serving certificate covers) and the CA bundle ConfigMap the controller
  maintains (`<fullname>-ca-bundle`, key `ca.crt`). With a publicly trusted
  certificate on the Gateway, clients need no CA: leave out the Action's `ca-cert`
  and the recipe's `API_CA`. With a public `edge.tls.secretName`, set
  `gateway.api.backendTLS.wellKnownCACertificates: System`, or list its CA in
  `caCertificateRefs`.
- `passthrough`. A TLSRoute on a passthrough listener; clients see the controller's
  serving certificate, as with a LoadBalancer. Use it where the implementation lacks
  BackendTLSPolicy or HTTPRoute timeouts. With a `tcp://` endpoint, the API TLSRoute
  and the edge TLSRoute match the same SNI, so give them different listeners with `gateway.api.parentRefs`
  and `gateway.edge.parentRefs` (`sectionName`).

Give each route its listener with `sectionName`: `gateway.api.parentRefs` for the
HTTPS listener and, with a `tcp://` endpoint, `gateway.edge.parentRefs` for the TLS passthrough listener. With the default empty endpoint there is no edge route, so `gateway.api.parentRefs` is all a Gateway needs. A
parentRef without `sectionName` (or `port`) attaches the HTTPRoute to every HTTP and
HTTPS listener of that Gateway that admits it. On a shared Gateway with a plain HTTP
listener, the API, and the bearer tokens clients send it, would then also be served in
cleartext, so NOTES.txt warns about it. `gateway.parentRefs` is the default for both
routes when the per-route lists are empty. With a `tcp://` endpoint in passthrough mode, the chart fails to
render when both TLSRoutes could match the same SNI on the same listener.

An Envoy Gateway example. The API is on 443 with a publicly trusted certificate. The `edge`
listener is only for a `tcp://` endpoint:

```yaml
apiVersion: gateway.networking.k8s.io/v1
kind: Gateway
metadata: {name: bk, namespace: gateway-system}
spec:
  gatewayClassName: eg
  listeners:
    - name: api
      protocol: HTTPS
      port: 443
      hostname: bk.example.com
      tls: {mode: Terminate, certificateRefs: [{name: bk-example-com}]}
      allowedRoutes:
        namespaces: {from: Selector, selector: {matchLabels: {kubernetes.io/metadata.name: buildkit-system}}}
    - name: edge
      protocol: TLS
      port: 8444
      hostname: bk.example.com
      tls: {mode: Passthrough}
      allowedRoutes:
        namespaces: {from: Selector, selector: {matchLabels: {kubernetes.io/metadata.name: buildkit-system}}}
```

```yaml
edge: {serverName: bk.example.com}
gateway:
  api: {parentRefs: [{name: bk, namespace: gateway-system, sectionName: api}]}
  envoy: {enabled: true}   # optional, see below
```

For passthrough instead, add `endpoint: "tcp://bk.example.com:8444"` under `edge` and
`edge: {parentRefs: [{name: bk, namespace: gateway-system, sectionName: edge}]}` under `gateway`.

The API URL is then `https://bk.example.com`. `cargo xtask tunnel-verify` runs the default setup on kind, and `cargo xtask e2e` runs the
`tcp://` variant of it (Envoy Gateway v1.9.3, Gateway API v1.6.1 standard channel).

What the default (tunnel, `terminate` mode) needs from a gateway: HTTPRoute v1 and
BackendTLSPolicy v1, WebSocket upgrades on the route, and a request timeout of `0s` that
it honours or ignores (the chart sets it on the `/v1/tunnel` rule). Envoy Gateway is the
tested one. The repo has no test for other products, so check yours against the Gateway
API conformance reports for those features. Kong Operator does not report
BackendTLSPolicy, and NGINX Gateway Fabric and Traefik do not report HTTPRoute request
timeouts; on those, use `gateway.api.mode: passthrough`. A `tcp://` endpoint also needs
TLSRoute passthrough, the `GATEWAY-TLS` conformance profile, which agentgateway, Calico,
Cilium, Envoy Gateway, Istio, kgateway, Kong Operator, NGINX Gateway Fabric, Portus and
Traefik report in v1.5 or v1.6. Where the gateway fits neither, use the LoadBalancer
Service. The
reports are under
[conformance/reports](https://github.com/kubernetes-sigs/gateway-api/tree/main/conformance/reports)
in the Gateway API repository.

#### Timeouts

No API request waits for a worker longer than 25 s: a queued allocation is a
claim that the client polls (`POST /v1/allocations` answers within about 20 s, and
`GET /v1/allocations/{id}?wait=25s` within 25 s). The HTTPRoute sets `timeouts.request`
and `timeouts.backendRequest` to `gateway.api.timeouts` (60s), above that, so the
queue needs no tuning.

The tunnel is the exception. A build can last for hours, so with an empty `edge.endpoint`
the HTTPRoute carries a second rule for the exact path `/v1/tunnel` with both timeouts at
`0s` (none), and the other paths keep `gateway.api.timeouts`. The controller pings a tunnel
every 20 s, so a gateway or load balancer idle timeout above 30 s never cuts a quiet build. In
`passthrough` API mode the chart renders no timeouts and nothing changes. Check the
Gateway's own idle timeouts for long builds too. Envoy Gateway derives the route's idle timeout from the request
timeout unless a ClientTrafficPolicy on the Gateway sets `streamIdleTimeout`;
`gateway.envoy.enabled` covers that case, and the tunnel pings stay under it. TLSRoutes carry no timeout fields: the
gateway's TCP idle timeout applies, which in Envoy is 1 hour by default, and the
controller's TCP keepalives (after 30 s idle, then every 10 s) keep the connection
active on paths that count them.

#### Per-address caps behind a gateway

The controller caps work per client address: `edge.maxHandshakesPerIp` (32 TLS
handshakes in progress, tunnel handshakes included), `api.maxConnectionsPerIp` (128 open API connections) and
`auth.serviceAccount.maxReviewsPerIp` (4 TokenReviews in flight). Behind a gateway
the controller sees the gateway's pod addresses, not the clients', so all clients
share each cap. The handshake cap closes the oldest handshake of an address to make room,
so the chart renders it as 0 behind a Gateway when the address it sees would be the gateway's:
with an edge route and no `edge.proxyProtocol`, or with a tunnel and no `api.proxyProtocol`
(a tunnel handshake counts against the API connection's address). Turn on PROXY protocol so the controller reads the client address
from the gateway: `api.proxyProtocol` and `edge.proxyProtocol` with `trustedCIDRs` set
to the gateway's source addresses (the gateway pods as /32s, or a range only the
gateway uses, never the pod CIDR), plus `gateway.envoy.proxyProtocol: true` on Envoy
Gateway. Only connections from `trustedCIDRs` are parsed, and each must carry a v2
header. The trust model is in
[docs/operations.md](exposure.md#proxy-protocol). Without PROXY protocol,
raise the API caps to the number of jobs that can start at once, or set them to 0 to
turn them off, and enforce per-client limits at the gateway instead.

#### Implementation extras

`gateway.envoy.enabled` renders an Envoy Gateway `BackendTrafficPolicy` for each
route: TCP keepalive and a connect timeout, and on the HTTPRoute a `streamIdleTimeout`
equal to `gateway.api.timeouts.request`. With `gateway.envoy.proxyProtocol: true` it
also sets `proxyProtocol: {version: V2}` on the route of each listener whose
`proxyProtocol` is enabled. The edge route exists only with a `tcp://` `edge.endpoint`. It needs the `gateway.envoyproxy.io/v1alpha1` CRDs.
For other implementations, put their policy objects in `gateway.extraManifests`.
Each entry is an object or a string, and both go through `tpl`.

### LoadBalancer

Set `service.type: LoadBalancer` to expose both ports on the Service directly, with
no Gateway and no `gateway.parentRefs`. Use it where there is no Gateway API
implementation. The edge port is needed only with a `tcp://` endpoint. The controller then serves its own certificate on the API too, so
clients need its CA unless `edge.tls.secretName` is publicly trusted.
`externalTrafficPolicy: Local` (the default) keeps client addresses, which the
per-address caps count. Raise the load balancer's idle timeout as described in
[Load balancer idle timeout](#load-balancer-idle-timeout).

### In-cluster only

`gateway.enabled: false` with the default ClusterIP Service exposes nothing outside
the cluster, for example for `BuildKitClaim` users or a port-forward on kind.


<!-- Moved from docs/operations.md:92-131. -->

## Exposure

By default the chart exposes the controller through a Gateway API Gateway that you run, and its Service is ClusterIP. The API gets an HTTPRoute, and the Gateway re-encrypts to the controller under a BackendTLSPolicy that trusts the controller's CA bundle ConfigMap. Builds run through a tunnel on that route: with `edge.endpoint` empty (the default), the client opens a WebSocket at `/v1/tunnel` on the API and carries the same mTLS byte stream inside it, so the gateway sees only ciphertext and the controller still checks the client certificate. One hostname and one HTTPS route are therefore enough behind any gateway, including ones that terminate TLS. The Service keeps its edge port for in-cluster clients. The Action runs a local forwarder and needs no new inputs. Set `gateway.api.parentRefs` (or `gateway.parentRefs`) to the Gateway's HTTPS listener, with a `sectionName`. Without a `sectionName`, the API route also attaches to any plain HTTP listener that admits it, which would carry bearer tokens in cleartext. The tunnel needs the Gateway API v1.4.0 or later standard-channel CRDs (HTTPRoute and BackendTLSPolicy); a `tcp://` endpoint also needs v1.5.0 for its TLSRoute. `gateway.api.mode: passthrough` turns the API route into a TLSRoute as well. The default needs a gateway with HTTPRoute v1, BackendTLSPolicy v1 and WebSocket upgrades, and one that honours or ignores a request timeout of `0s`; Envoy Gateway is the tested one. A `tcp://` endpoint also needs TLS passthrough. Where the gateway offers neither, set `service.type: LoadBalancer` instead. [the chart README](exposure.md#exposure) has the modes, an Envoy Gateway example and the implementations that support them.

To skip the extra hop of the tunnel, set `edge.endpoint` to a `tcp://` address. The edge then gets a TLSRoute in TLS passthrough (set `gateway.edge.parentRefs` to a passthrough listener), or you expose the Service with a load balancer, and clients dial the edge port directly. The shell recipe `docs/ci/buildkit-allocate.sh` works only in that mode until a client binary ships, and it stops with a clear message when the controller returns a tunnel endpoint. A client older than the tunnel (an Action version before this one) cannot use a tunnel endpoint.

The tunnel needs a gateway that allows long-lived WebSocket upgrades. The chart gives `/v1/tunnel` its own HTTPRoute rule with no request timeout (the other paths keep `gateway.api.timeouts`), and the controller pings every 20 seconds, so any idle timeout above 30 seconds on the path keeps a quiet build open.

Timeouts on the path need no tuning for the queue. A queued allocation is a claim, and no API request stays open longer than 25 seconds (`POST /v1/allocations` answers within about 20 seconds, `GET /v1/allocations/{id}?wait=25s` within 25), so the HTTPRoute's `timeouts.request` and `timeouts.backendRequest` (60 seconds by default, `gateway.api.timeouts`) and every common gateway and load-balancer idle timeout are above it. Only builds matter: a build can be quiet for a long step on its connection. A tunnel is covered by the 20 second pings; a `tcp://` edge connection by TCP keepalive on most paths (see the idle-timeout table in [the chart README](exposure.md#load-balancer-idle-timeout)).

Behind a gateway, the controller sees the gateway's addresses instead of the clients', and the logs show the gateway's pod addresses. The handshake cap per address evicts the oldest handshake of that address, so behind a gateway one client could evict the others. A tunnel handshake counts against the API connection's address. The chart therefore sets `edge.maxHandshakesPerIp` to 0 when the edge route is on a Gateway and `edge.proxyProtocol` is off, and when a tunnel is on a Gateway and `api.proxyProtocol` is off. The API caps (128 connections and 4 TokenReviews in flight per address) apply to every client together. Either turn on PROXY protocol (below) on both the gateway (`gateway.envoy.proxyProtocol`) and the controller (`api.proxyProtocol`, `edge.proxyProtocol`) so the caps count clients again, or raise `api.maxConnectionsPerIp` and `auth.serviceAccount.maxReviewsPerIp` to the number of jobs that start at once, or set them to 0 and limit clients at the gateway.

### PROXY protocol

With PROXY protocol the gateway opens each backend connection with a short binary header that names the client's address. The controller reads version 2 (the binary form; v1 text headers are refused) on each listener where it is on, and uses the client's address for the per-address caps, the TokenReview cap and the `peer` log field. The gateway's own address is logged as `via`.

Turn it on per listener, together with the gateway side:

```yaml
api:
  proxyProtocol: {enabled: true, trustedCIDRs: [10.244.3.17/32, 10.244.5.9/32]}   # the Envoy pods
edge:
  proxyProtocol: {enabled: true, trustedCIDRs: [10.244.3.17/32, 10.244.5.9/32]}   # the Envoy pods
gateway:
  envoy: {enabled: true, proxyProtocol: true}   # Envoy Gateway: BackendTrafficPolicy proxyProtocol V2
```

`gateway.envoy.proxyProtocol` asks Envoy to send the header to each listener whose `proxyProtocol` is on. On another implementation, configure its PROXY protocol v2 option for the controller's Service, for example through `gateway.extraManifests`. `helm install` warns when the chart asks Envoy to send PROXY protocol to a listener that does not read it, or the reverse.

The trust model:

- Only connections from `trustedCIDRs` are parsed. List the gateway's source addresses: the Envoy pods' addresses, or a node or subnet range that only the gateway uses. Never a range that clients or other pods share, because any host in it could then claim any address. Pods in a trusted range that dial the Service directly, without a header, are refused. `0.0.0.0/0` and `::/0` are refused.
- A connection from a trusted address must open with a valid header within `headerTimeout` (5 s), or it is closed. There is no fallback to the gateway's address. The header may be at most 1040 bytes (1024 of addresses and TLVs).
- A connection from any other address is served as itself and never parsed. A client that sends its own header from outside the trusted range only breaks its own TLS handshake.
- A `LOCAL` header (a gateway health check) is accepted and the connection counts as the gateway's address. So is a `PROXY` header with an unspecified address family (`AF_UNSPEC`), which some load balancers send for their own probes. Both count as `local`.

Each header from a trusted source is counted in `buildkit_api_proxy_protocol_headers_total` or `buildkit_edge_proxy_protocol_headers_total` by `result`: `proxied`, `local`, or why the connection was closed (`timeout`, `truncated`, `bad_signature`, `bad_version`, `bad_command`, `oversized`, `short`, `unsupported_family`, `io_error`). `unsupported_family` means an address family other than TCP over IPv4 or IPv6, for example UNIX or UDP. A rising `bad_signature` or `timeout` count usually means the gateway does not send the header, or something else connects from a trusted range. The refused connections are logged at `debug`.

Pod addresses change when the Envoy pods are rescheduled. Pin them to a node pool or subnet and trust that range, or keep the list in sync. Without PROXY protocol, or when the gateway does not send it, everything works as before, and the caps count the gateway's addresses.


<!-- Moved from docs/operations.md:594-599. -->

## Multi-pool builders and allocation domain

A builder that combines several pools, which is what the GitHub Action does with more than one `pools` entry, needs one endpoint per allocation. With the default tunnel there is nothing to set: each allocation gets its own local port. With a `tcp://` `edge.endpoint`, set `edge.allocationDomain` (for example `alloc.bk.example.com`) and create a wildcard DNS record `*.alloc.bk.example.com` that points at the edge address. Endpoints then become `tcp://<alloc-id>.alloc.bk.example.com:8444`. The pools must declare distinct `platforms`. With a single pool you can leave the domain empty. Setting it with an empty `edge.endpoint` fails the render.

The serving certificate does not need to cover those names. Clients always send `edge.serverName` as the TLS server name (the API returns it as the buildx `servername` driver option) and verify the certificate against that one name, so only DNS needs the wildcard.


<!-- Moved from helm/buildkit-controller/README.md:296-317. -->

## Load balancer idle timeout

This applies to `service.type: LoadBalancer`, and to the load balancer in front of a
Gateway. Queued allocations are short polls and need no tuning, but builds can be
quiet for long steps on the edge connection (with a tunnel, the pings every 20 s already keep
it active, so only an idle timeout under 30 s matters). TCP keepalive keeps most
paths open. For a load balancer that ignores keepalives, raise its idle timeout
above your longest quiet step, with `service.annotations` for the chart's Service or on the
Gateway's own Service.

| Cloud | Annotation |
|---|---|
| AWS (NLB, AWS Load Balancer Controller) | `service.beta.kubernetes.io/aws-load-balancer-listener-attributes.TCP-8443: tcp.idle_timeout.seconds=900` and `service.beta.kubernetes.io/aws-load-balancer-listener-attributes.TCP-8444: tcp.idle_timeout.seconds=900` (per listener; use your `service.ports.api` and `service.ports.edge`; 60-6000 s). The in-tree NLB has no such annotation.[^aws-nlb] |
| AWS (classic ELB, in-tree) | `service.beta.kubernetes.io/aws-load-balancer-connection-idle-timeout: "900"` (seconds)[^aws-elb] |
| Azure | `service.beta.kubernetes.io/azure-load-balancer-tcp-idle-timeout: "30"` (minutes, 4-100)[^azure] |
| GCP (passthrough network LB) | none; connection-tracking entries expire 60 s after the last packet and the value can't be changed, so TCP keepalive must fire more often than every 60 s (the controller's default probes after 30 s idle, then every 10 s)[^gcp] |

[^aws-nlb]: AWS Load Balancer Controller, `listener-attributes`: https://github.com/kubernetes-sigs/aws-load-balancer-controller/blob/main/docs/guide/service/annotations.md#listener-attributes ; range: https://docs.aws.amazon.com/elasticloadbalancing/latest/network/update-idle-timeout.html
[^aws-elb]: https://github.com/kubernetes/cloud-provider-aws/blob/master/pkg/providers/v1/aws.go (`ServiceAnnotationLoadBalancerConnectionIdleTimeout`); https://docs.aws.amazon.com/elasticloadbalancing/latest/classic/config-idle-timeout.html
[^azure]: https://github.com/kubernetes-sigs/cloud-provider-azure/blob/master/pkg/provider/azure_loadbalancer.go (idle timeout bounds 4 and 100 minutes)
[^gcp]: https://cloud.google.com/load-balancing/docs/network/ext-netlb-traffic-distribution ("Idle timeout")

