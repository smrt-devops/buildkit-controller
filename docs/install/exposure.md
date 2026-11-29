# Exposure

CI jobs reach the controller through its API port (HTTPS, 8443 on the Service) and, in some modes, its edge port (mTLS, 8444). You pick the mode at install time with `edge.endpoint`, `gateway.*` and `service.type`. This page explains each mode and what it needs from your network. Every value named here is in the [Helm values reference](../reference/helm-values.md).

## Choose a mode

| Mode | Values | Clients that work | Certificate the API presents |
|---|---|---|---|
| Tunnel through a Gateway (default) | `edge.endpoint: ""`, `gateway.api.parentRefs` | GitHub Action 0.4.0 or later, in-cluster claims | The Gateway's own (`gateway.api.mode: terminate`), or the controller's (`passthrough`) |
| `tcp://` through a Gateway with TLS passthrough | `edge.endpoint: tcp://<host>:<port>`, `gateway.api.parentRefs`, `gateway.edge.parentRefs` | GitHub Action, the curl recipe (GitLab CI and other CI systems), in-cluster claims | As for the tunnel |
| LoadBalancer Service | `service.type: LoadBalancer`, usually with a `tcp://` `edge.endpoint` | With a `tcp://` endpoint, every client. With an empty endpoint, the Action and in-cluster claims | The controller's serving certificate |
| In-cluster only | `gateway.enabled: false`, ClusterIP Service | In-cluster claims, and a `kubectl port-forward` for tests | The controller's serving certificate |

In tunnel mode the build connection runs inside a WebSocket at `/v1/tunnel` on the API route. The client still does mTLS with the controller inside the tunnel, so the gateway sees only ciphertext and the controller still checks the client certificate. One hostname and one HTTPS route are enough, even behind a gateway that terminates TLS. The Action runs a local forwarder for this and needs no extra input.

With a `tcp://` endpoint, clients dial the edge port directly. This removes the extra hop, and it needs either a TLS passthrough route or a LoadBalancer.

> [!WARNING]
> GitLab CI, other CI systems and the curl recipe (`docs/ci/buildkit-allocate.sh`) need a `tcp://` `edge.endpoint`. The recipe cannot use a tunnel endpoint: it stops with an error when the controller returns one. With the chart's default (an empty `edge.endpoint`), only the GitHub Action and in-cluster claims can build.

Two more rules follow from the endpoint:

- An Action older than 0.4.0 cannot use a tunnel endpoint. Upgrade the Action in every workflow before you empty `edge.endpoint` on an install that clients already use.
- In-cluster claims dial the Service (`tcp://<fullname>.<namespace>.svc:8444`) when `edge.endpoint` is empty, and `edge.endpoint` when it is set. With a `tcp://` endpoint, pods in the claim namespaces must be able to reach that address. See [In-cluster claims](../ci/in-cluster.md).

The certificates each mode presents, and how clients get the CA, are on [TLS and certificates](tls.md).

## Gateway API (default)

In the Gateway modes the Service is ClusterIP and the chart attaches routes to a Gateway that you already run. The chart renders upstream `gateway.networking.k8s.io/v1` kinds only:

| Route | Kind | Gateway listener it needs | In the standard channel since |
|---|---|---|---|
| API, `gateway.api.mode: terminate` (default) | `HTTPRoute` and `BackendTLSPolicy` | `HTTPS`, `tls.mode: Terminate` | HTTPRoute v1.0.0, BackendTLSPolicy v1.4.0 |
| API, `gateway.api.mode: passthrough` | `TLSRoute` | `TLS`, `tls.mode: Passthrough` | v1.5.0 |
| Edge, only with a `tcp://` `edge.endpoint` | `TLSRoute` | `TLS`, `tls.mode: Passthrough` | v1.5.0 |

The default needs the Gateway API v1.4.0 or later standard-channel CRDs. A `tcp://` endpoint or `passthrough` mode needs v1.5.0 or later for TLSRoute. Install the CRDs before the chart: the chart renders the routes whether or not the cluster serves those kinds, and `helm install` fails at apply time when a CRD is missing.

### Listeners and parentRefs

Point each route at a listener with a `sectionName`:

- `gateway.api.parentRefs` names the listener for the API: an HTTPS listener in `terminate` mode, a TLS passthrough listener in `passthrough` mode.
- `gateway.edge.parentRefs` names the TLS passthrough listener for the edge. It is used only with a `tcp://` `edge.endpoint`. With an empty endpoint there is no edge route, and the chart ignores the value (NOTES.txt warns).
- `gateway.parentRefs` is the fallback for both lists when they are empty.

The chart fails to render when a route it needs has no parentRefs, unless `service.type` is `LoadBalancer`.

A parentRef without `sectionName` or `port` attaches the HTTPRoute to every HTTP and HTTPS listener of that Gateway that admits it. On a shared Gateway with a plain HTTP listener, the API and the bearer tokens that clients send to it would also be served in cleartext. NOTES.txt warns when a ref has neither field.

The edge route is always TLS passthrough. The controller authenticates each build by its client certificate, and a gateway that terminates TLS would never forward it, so the chart has no option to terminate the edge. The edge TLSRoute matches the SNI `edge.serverName`, plus `*.<edge.allocationDomain>` when that is set. Point those DNS names at the Gateway, and set `edge.endpoint` to the address and port of its TLS listener.

### API modes

`gateway.api.mode` decides how the gateway handles the API's TLS.

In `terminate` mode (the default), the gateway terminates TLS with its own certificate and re-encrypts to the controller under a `BackendTLSPolicy`. The gateway checks the controller's serving certificate against the name `gateway.api.backendTLS.hostname` (default `edge.serverName`) and the CA bundle ConfigMap the controller maintains, `<fullname>-ca-bundle`, key `ca.crt`. With a publicly trusted certificate on the Gateway, clients need no CA: leave out the Action's `ca-cert` and the recipe's `API_CA`. If you set `edge.tls.secretName` to a publicly trusted certificate, set `gateway.api.backendTLS.wellKnownCACertificates: System`. For a certificate from a private CA, list that CA in `gateway.api.backendTLS.caCertificateRefs`. The chart refuses both at once.

In `passthrough` mode the API gets a TLSRoute on a passthrough listener, and clients see the controller's serving certificate, as with a LoadBalancer. Use it where the gateway lacks BackendTLSPolicy or HTTPRoute timeouts. With a `tcp://` endpoint, the API and edge TLSRoutes match the same SNI, so attach them to different listeners. The chart fails to render when both TLSRoutes could match one SNI on one listener, because the gateway could then send edge connections to the API port.

### Example with Envoy Gateway

The API listens on 443 with a publicly trusted certificate. The `edge` listener is needed only with a `tcp://` endpoint.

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

Chart values for the default tunnel mode:

```yaml
edge: {serverName: bk.example.com}
gateway:
  api: {parentRefs: [{name: bk, namespace: gateway-system, sectionName: api}]}
  envoy: {enabled: true}   # optional, see Implementation extras
```

Chart values for a `tcp://` endpoint on the same Gateway:

```yaml
edge:
  serverName: bk.example.com
  endpoint: tcp://bk.example.com:8444
gateway:
  api: {parentRefs: [{name: bk, namespace: gateway-system, sectionName: api}]}
  edge: {parentRefs: [{name: bk, namespace: gateway-system, sectionName: edge}]}
  envoy: {enabled: true}
```

The API URL is then `https://bk.example.com`. `examples/helm-values.yaml` and `examples/helm-values-tcp.yaml` are fuller versions of these two sets.

### What a gateway must support

The default mode needs HTTPRoute v1 and BackendTLSPolicy v1, WebSocket upgrades on the route, and a request timeout of `0s` that the gateway honours or ignores. The chart sets that timeout on the `/v1/tunnel` rule. A `tcp://` endpoint or `passthrough` mode also needs TLSRoute with TLS passthrough.

Envoy Gateway is the only tested implementation. `cargo xtask tunnel-verify` runs the tunnel mode behind an Envoy Gateway whose only listener terminates TLS, and `cargo xtask e2e` runs the `tcp://` mode, both with Envoy Gateway v1.9.3 and the Gateway API v1.6.1 standard channel. For any other gateway, check its entry in the Gateway API [conformance reports](https://github.com/kubernetes-sigs/gateway-api/tree/main/conformance/reports) for BackendTLSPolicy, HTTPRoute timeouts and TLSRoute. If it lacks BackendTLSPolicy or HTTPRoute timeouts, use `gateway.api.mode: passthrough`. If it fits neither mode, use a LoadBalancer Service.

### Timeouts

No API request waits longer than 25 s. A queued allocation is a claim that the client polls: `POST /v1/allocations` answers within about 20 s, and `GET /v1/allocations/{id}?wait=25s` within 25 s. The HTTPRoute sets `timeouts.request` and `timeouts.backendRequest` from `gateway.api.timeouts` (60 s each by default), above that bound, so the queue needs no tuning.

A tunnel lasts as long as its build, which can be hours. With an empty `edge.endpoint` the HTTPRoute therefore has a second rule for the exact path `/v1/tunnel` with both timeouts set to `0s` (none). Every other path keeps `gateway.api.timeouts`. The controller pings each tunnel every 20 s, so any idle timeout above 30 s on the path keeps a quiet build open. In `passthrough` mode the chart renders no timeouts.

Check the Gateway's own idle timeouts too. Envoy Gateway derives a route's stream idle timeout from its request timeout, unless a ClientTrafficPolicy on the Gateway sets `streamIdleTimeout`. `gateway.envoy.enabled` sets it on the route (see below), and the tunnel pings stay under it.

TLSRoutes have no timeout fields, so the gateway's TCP idle timeout applies. In Envoy it is 1 hour by default. The controller sets TCP keepalive on every connection it accepts (first probe after 30 s idle, then every 10 s, 3 probes), which keeps the connection active on paths that count keepalives.

### Per-address caps behind a gateway

The controller caps work per client address. The caps and their defaults:

- `edge.maxHandshakesPerIp`: 32 edge TLS handshakes in progress, tunnel handshakes included. Over the cap, the oldest handshake of that address is closed.
- `api.maxConnectionsPerIp`: 128 API connections, under the per-replica `api.maxConnections` (4096).
- `auth.serviceAccount.maxReviewsPerIp`: 4 TokenReviews in flight.

The API listener counts connections that have not sent their first request separately from connections that have. Each cap applies to both groups, so up to twice as many sockets can be open. When a new connection finds its group full, the listener closes the oldest connection that has not sent a request, so stalled connections cannot lock out new clients. A connection that sends no TLS ClientHello within 2 s is closed. A request that finds no free slot for an established connection gets `503` with `Retry-After: 1`.

Behind a gateway, the controller sees the gateway's pod addresses instead of the clients', and so do the logs. Every client then shares each cap. Because the handshake cap evicts other handshakes of the same address, the chart renders `edge.maxHandshakesPerIp` as 0 when the address it would count is the gateway's:

- with an edge route and `edge.proxyProtocol` off;
- with a tunnel on a Gateway and `api.proxyProtocol` off, because a tunnel handshake counts against the API connection's address.

You have two ways to make the caps count clients again:

- Turn on [PROXY protocol](#proxy-protocol) on both the gateway and the controller.
- Raise `api.maxConnectionsPerIp` and `auth.serviceAccount.maxReviewsPerIp` to the number of jobs that can start at once, or set them to 0 to turn them off, and enforce per-client limits at the gateway.

### Implementation extras

`gateway.envoy.enabled` renders an Envoy Gateway `BackendTrafficPolicy` for each route. Each policy sets TCP keepalive (`gateway.envoy.tcpKeepalive`) and a connect timeout (`gateway.envoy.connectTimeout`). The policy for the HTTPRoute also sets `streamIdleTimeout` to `gateway.api.timeouts.request`, which holds even when a ClientTrafficPolicy on the Gateway sets a shorter one. With `gateway.envoy.proxyProtocol: true`, the policy of each route whose listener has `proxyProtocol` enabled also sets `proxyProtocol: {version: V2}`.

The chart renders these policies only when Helm can see the `gateway.envoyproxy.io/v1alpha1` BackendTrafficPolicy kind. `helm install` against a cluster without that CRD renders none, and NOTES.txt warns. `helm template`, Argo CD and Flux render none either, without a warning, unless you pass the kind with `--api-versions`. See [GitOps and air-gapped installs](gitops-and-air-gapped.md).

For other implementations, put their policy objects in `gateway.extraManifests`. Each entry is an object or a string, and both go through `tpl`, so `{{ include "bkc.fullname" . }}` works inside them.

## PROXY protocol

With PROXY protocol, the gateway opens each backend connection with a short binary header that names the client's address. The controller reads version 2, the binary form, and refuses v1 text headers. It then uses the client's address for the per-address caps and the `peer` log field, and logs the gateway's address as `via`.

Turn it on for each listener, together with the gateway side:

```yaml
api:
  proxyProtocol: {enabled: true, trustedCIDRs: [10.244.3.17/32, 10.244.5.9/32]}   # the Envoy pods
edge:
  proxyProtocol: {enabled: true, trustedCIDRs: [10.244.3.17/32, 10.244.5.9/32]}   # the Envoy pods
gateway:
  envoy: {enabled: true, proxyProtocol: true}   # Envoy Gateway: BackendTrafficPolicy proxyProtocol V2
```

`edge.proxyProtocol` matters only with a `tcp://` endpoint. In tunnel mode the gateway sends nothing to the edge listener, and in-cluster claims dial it directly. On another gateway, configure its PROXY protocol v2 option for the controller's Service, for example through `gateway.extraManifests`. NOTES.txt warns when the chart asks Envoy to send PROXY protocol to a listener that does not read it, or the reverse.

The trust model:

- The controller parses headers only on connections from `trustedCIDRs`. List the gateway's source addresses: the Envoy pods as /32s, or a node or subnet range that only the gateway uses. Never list a range that clients or other pods share, because any host in it could then claim any address. The controller refuses a range shorter than /8 for IPv4 or /32 for IPv6, and `trustedCIDRs` must not be empty when `enabled` is true.
- A connection from a trusted address must open with a valid header within `headerTimeout` (5 s by default), or the controller closes it. There is no fallback to the gateway's address, so a pod in a trusted range that dials the Service directly is refused. A header may be at most 1040 bytes, of which 1024 are addresses and TLVs.
- A connection from any other address is served as itself, and its bytes are never parsed as a header. A client outside the trusted range that sends its own header breaks only its own TLS handshake.
- A `LOCAL` header, such as a gateway health check, is accepted, and the connection counts as the gateway's address. So is a `PROXY` header with the `AF_UNSPEC` family, which some load balancers send for their own probes. Both count as `local` in the metrics.

The controller counts each header from a trusted source in `buildkit_api_proxy_protocol_headers_total` or `buildkit_edge_proxy_protocol_headers_total`, by `result`. `proxied` and `local` were accepted, and the other values name the reason the connection was closed. The [metrics reference](../reference/metrics.md#controller-metrics) lists them. A rising `bad_signature` or `timeout` count usually means the gateway does not send the header, or something else connects from a trusted range. The controller logs refused connections at `debug`.

Envoy pod addresses change when the pods are rescheduled. Pin the pods to a node pool or subnet and trust that range, or keep the list in sync. Without PROXY protocol, everything works, and the caps count the gateway's addresses.

## LoadBalancer

Set `service.type: LoadBalancer` to expose both ports on the Service, with no Gateway. The chart then needs no `gateway.*.parentRefs`. Use it where you have no Gateway API implementation, or one that fits neither Gateway mode.

The controller serves its own certificate on the API, so clients need its CA unless `edge.tls.secretName` holds a publicly trusted certificate. The edge port matters only with a `tcp://` endpoint: set `edge.endpoint` to the load balancer's DNS name and `service.ports.edge`. `externalTrafficPolicy: Local` (the chart default) keeps client addresses, which the per-address caps count. Raise the load balancer's idle timeout as described in [Load balancer idle timeout](#load-balancer-idle-timeout).

## In-cluster only

`gateway.enabled: false` with the default ClusterIP Service exposes nothing outside the cluster. Use it when only `BuildKitClaim` users build, or for a port-forward on kind.

## Multi-pool builders and allocation domain

A builder that combines several pools needs one endpoint per allocation. The GitHub Action builds one when `pools` has more than one entry. Each pool must report its `platforms`, and no two pools may report the same platform.

With the default tunnel there is nothing to set: each allocation gets its own local port. With a `tcp://` endpoint, set `edge.allocationDomain`, for example `alloc.bk.example.com`, and create a wildcard DNS record `*.alloc.bk.example.com` that points at the edge address. Endpoints then become `tcp://<alloc-id>.alloc.bk.example.com:<port>`, where the port is the one in `edge.endpoint`. With a single pool you can leave the domain empty. The chart fails to render when `edge.allocationDomain` is set and `edge.endpoint` is empty.

The serving certificate does not need to cover the wildcard. Clients always send `edge.serverName` as the TLS server name (the API returns it as the buildx `servername` driver option) and verify the certificate against that one name. Only DNS needs the wildcard. The edge TLSRoute matches `*.<edge.allocationDomain>` as well as `edge.serverName`.

## Load balancer idle timeout

This applies to `service.type: LoadBalancer`, and to a load balancer in front of a Gateway. Queued allocations are short polls and need no tuning. A build can be quiet for a long step on its connection. A tunnel is pinged every 20 s, so only an idle timeout under 30 s cuts it. A `tcp://` edge connection relies on TCP keepalive, which keeps most paths open. For a load balancer that ignores keepalives, raise its idle timeout above your longest quiet step, with `service.annotations` on the chart's Service or on the Gateway's own Service.

| Cloud | Annotation |
|---|---|
| AWS (NLB, AWS Load Balancer Controller) | `service.beta.kubernetes.io/aws-load-balancer-listener-attributes.TCP-8443: tcp.idle_timeout.seconds=900` and `service.beta.kubernetes.io/aws-load-balancer-listener-attributes.TCP-8444: tcp.idle_timeout.seconds=900`, one per listener. Use your `service.ports.api` and `service.ports.edge`. The range is 60 to 6000 s. The in-tree NLB has no such annotation.[^aws-nlb] |
| AWS (classic ELB, in-tree) | `service.beta.kubernetes.io/aws-load-balancer-connection-idle-timeout: "900"`, in seconds.[^aws-elb] |
| Azure | `service.beta.kubernetes.io/azure-load-balancer-tcp-idle-timeout: "30"`, in minutes, 4 to 100.[^azure] |
| GCP (passthrough network load balancer) | None. Connection-tracking entries expire 60 s after the last packet, and the value cannot be changed. TCP keepalive must fire more often than every 60 s; the controller's first probe comes after 30 s idle, then every 10 s.[^gcp] |

[^aws-nlb]: AWS Load Balancer Controller, `listener-attributes`: <https://github.com/kubernetes-sigs/aws-load-balancer-controller/blob/main/docs/guide/service/annotations.md#listener-attributes>. Range: <https://docs.aws.amazon.com/elasticloadbalancing/latest/network/update-idle-timeout.html>.
[^aws-elb]: <https://github.com/kubernetes/cloud-provider-aws/blob/master/pkg/providers/v1/aws.go> (`ServiceAnnotationLoadBalancerConnectionIdleTimeout`), and <https://docs.aws.amazon.com/elasticloadbalancing/latest/classic/config-idle-timeout.html>.
[^azure]: <https://github.com/kubernetes-sigs/cloud-provider-azure/blob/master/pkg/provider/azure_loadbalancer.go> (idle timeout bounds of 4 and 100 minutes).
[^gcp]: <https://cloud.google.com/load-balancing/docs/network/ext-netlb-traffic-distribution> ("Idle timeout").
