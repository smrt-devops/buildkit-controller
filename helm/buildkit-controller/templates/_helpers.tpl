{{- define "bkc.name" -}}
{{- default "buildkit-controller" .Values.nameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "bkc.fullname" -}}
{{- if .Values.fullnameOverride -}}{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" -}}
{{- else -}}{{- include "bkc.name" . -}}{{- end -}}
{{- end -}}

{{/* app.kubernetes.io/name is fixed: worker NetworkPolicies admit pods with this label. */}}
{{- define "bkc.selectorLabels" -}}
app.kubernetes.io/name: buildkit-controller
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{- define "bkc.labels" -}}
{{ include "bkc.selectorLabels" . }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{- end -}}

{{- define "bkc.image" -}}
{{- printf "%s:%s" .Values.image.repository (default .Chart.AppVersion .Values.image.tag) -}}
{{- end -}}

{{/* The config file, built from values. Mounted CA bundles get a fixed path. */}}
{{- define "bkc.config" -}}
{{- $issuers := list -}}
{{- range $i, $iss := .Values.auth.oidc -}}
  {{- $c := omit $iss "caBundleConfigMap" -}}
  {{- if $iss.caBundleConfigMap -}}
    {{- $_ := set $c "caBundleFile" (printf "/etc/buildkit-controller/oidc-ca/%d/%s" $i (default "ca.crt" $iss.caBundleConfigMap.key)) -}}
  {{- end -}}
  {{- $issuers = append $issuers $c -}}
{{- end -}}
{{- $fn := include "bkc.fullname" . -}}
{{- if and .Values.edge.allocationDomain (empty .Values.edge.endpoint) -}}
{{- fail "edge.allocationDomain needs a tcp:// edge.endpoint: with an empty endpoint clients tunnel through the API and each allocation gets its own local port, so there is no per-allocation hostname. Unset edge.allocationDomain, or set edge.endpoint to the edge address." -}}
{{- end -}}
{{- /* Behind a Gateway without PROXY protocol every connection comes from the gateway's
       address, so a per-address handshake cap would evict other clients' handshakes. The
       chart turns it off. The edge route carries edge connections. A tunnel handshake
       counts against the API connection's address, so with a tunnel the API route and
       api.proxyProtocol decide. */ -}}
{{- $plan := include "bkc.gateway" . | fromJson -}}
{{- $perIp := int .Values.edge.maxHandshakesPerIp -}}
{{- if or (and $plan.edgeRefs (not .Values.edge.proxyProtocol.enabled)) (and $plan.tunnel $plan.apiRefs (not .Values.api.proxyProtocol.enabled)) }}{{ $perIp = 0 }}{{ end -}}
{{- $cfg := dict
  "listen" (dict "api" "0.0.0.0:8443" "edge" "0.0.0.0:8444" "ops" (printf "0.0.0.0:%d" (int .Values.metrics.port)))
  "pki" (dict "caSecretName" (printf "%s-ca" $fn))
  "leaderElection" (dict "leaseName" (printf "%s-leader" $fn))
  "edge" (dict
    "endpoint" .Values.edge.endpoint
    "serverName" (required "edge.serverName is required" .Values.edge.serverName)
    "allocationDomain" .Values.edge.allocationDomain
    "extraNames" .Values.edge.extraNames
    "serviceName" $fn
    "tls" (dict "secretName" .Values.edge.tls.secretName)
    "handshakeTimeout" .Values.edge.handshakeTimeout
    "maxConnections" (int .Values.edge.maxConnections)
    "maxHandshakes" (int .Values.edge.maxHandshakes)
    "maxHandshakesPerIp" $perIp)
  "api" (dict
    "maxConnections" (int .Values.api.maxConnections)
    "maxConnectionsPerIp" (int .Values.api.maxConnectionsPerIp))
  "auth" (dict "oidc" $issuers "serviceAccount" .Values.auth.serviceAccount)
  "workerNetwork" .Values.workerNetwork
  "shutdown" (ternary .Values.shutdown (omit .Values.shutdown "drainTimeout") (not (empty .Values.shutdown.drainTimeout)))
  "claims" (dict "namespaces" .Values.claims.namespaces) -}}
{{- if has .Release.Namespace (default (list) .Values.claims.namespaces) -}}
{{- fail (printf "claims.namespaces must not include the release namespace %s: the API's claims live there and the leader trusts their owner and cache fields, so only cluster admins may create claims there" .Release.Namespace) -}}
{{- end -}}
{{- /* With no edge.endpoint, in-cluster claims dial the Service at the edge container port (8444). */ -}}
{{- if and .Values.claims.namespaces (empty .Values.edge.endpoint) (ne (int .Values.service.ports.edge) 8444) -}}
{{- fail (printf "service.ports.edge must be 8444 when claims.namespaces is set and edge.endpoint is empty: in-cluster claims dial tcp://%s.%s.svc:8444, so service.ports.edge %d would name a port the Service does not have. Set edge.endpoint to the edge address, or keep service.ports.edge at 8444." (include "bkc.fullname" .) .Release.Namespace (int .Values.service.ports.edge)) -}}
{{- end -}}
{{- if .Values.cache.enabled -}}
  {{- $_ := set $cfg "registry" (dict "host" (include "bkc.registryHost" .) "tlsSecretName" (printf "%s-registry-tls" $fn)) -}}
{{- end -}}
{{- /* PROXY protocol only when on, so configs without it (and their checksum) stay the same. */ -}}
{{- range $l := list "api" "edge" -}}
  {{- $p := (get $.Values $l).proxyProtocol -}}
  {{- if $p.enabled -}}
    {{- if not $p.trustedCIDRs }}{{ fail (printf "%s.proxyProtocol.trustedCIDRs is required when %s.proxyProtocol.enabled is true: list the gateway's source addresses" $l $l) }}{{ end -}}
    {{- $_ := set (get $cfg $l) "proxyProtocol" (dict "enabled" true "trustedCIDRs" $p.trustedCIDRs "headerTimeout" $p.headerTimeout) -}}
  {{- end -}}
{{- end -}}
{{- /* Scoped: the list. Cluster-wide: no key. */ -}}
{{- with include "bkc.watchNamespaces" . | fromJsonArray -}}
  {{- $_ := set $cfg "watchNamespaces" . -}}
{{- end -}}
{{- toYaml $cfg -}}
{{- end -}}

{{/* The cache registry Service, as workers reach it. */}}
{{- define "bkc.registryHost" -}}
{{- printf "%s-registry.%s.svc:5000" (include "bkc.fullname" .) .Release.Namespace -}}
{{- end -}}

{{/* Labels of the cache registry pod. app.kubernetes.io/name is fixed: worker NetworkPolicies admit it. */}}
{{- define "bkc.registrySelectorLabels" -}}
app.kubernetes.io/name: buildkit-registry
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{/* Total seconds of "1h2m3s"-style durations. */}}
{{- define "bkc.seconds" -}}
{{- $t := 0 -}}
{{- range $m := regexFindAll "[0-9]+[hms]" (toString .) -1 -}}
  {{- $n := int (trimSuffix "h" (trimSuffix "m" (trimSuffix "s" $m))) -}}
  {{- if hasSuffix "h" $m -}}{{- $t = add $t (mul $n 3600) -}}
  {{- else if hasSuffix "m" $m -}}{{- $t = add $t (mul $n 60) -}}
  {{- else -}}{{- $t = add $t $n -}}{{- end -}}
{{- end -}}
{{- $t -}}
{{- end -}}

{{/* Watched namespaces as a JSON list, [] = cluster-wide. */}}
{{- define "bkc.watchNamespaces" -}}
{{- $list := default (list) .Values.watchNamespaces -}}
{{- if has .Release.Namespace $list -}}
{{- fail (printf "watchNamespaces must not include the release namespace %s: it holds the CA Secret, and pool workloads must not run beside it" .Release.Namespace) -}}
{{- end -}}
{{- $list | toJson -}}
{{- end -}}

{{/* Seconds the controller may drain: shutdown.drainTimeout, or when unset the
longest edge connection lifetime (24h maxTTL cap + 5m cert margin = 86700 s). */}}
{{- define "bkc.drainSeconds" -}}
{{- if .Values.shutdown.drainTimeout -}}
{{- include "bkc.seconds" .Values.shutdown.drainTimeout -}}
{{- else -}}
86700
{{- end -}}
{{- end -}}

{{/*
Helm skips crds/ when the CRDs exist: on an upgrade, or on an install over CRDs that an
earlier release left. Against a cluster, fail when a served CRD predates this chart: the
API server would prune the new fields: a pool would silently lose the `exclude` lists of
its access rules and cache writers (admitting callers they were meant to refuse) and its
egress `allowHosts`, and every API claim its publicKey. Offline renders (helm template)
see no CRDs and skip the check.

The probes are the fields added after the first CRD release, the newest last, so any CRD
older than one of them is refused. When a CRD schema gains a field, add a probe to
bkc.crdCheck; `cargo xtask helm-test` fails until the field has been reviewed.
*/}}
{{- define "bkc.crdGuard" -}}
{{- $pools := lookup "apiextensions.k8s.io/v1" "CustomResourceDefinition" "" "buildkitpools.buildkit.smrt-devops.net" -}}
{{- if $pools -}}
  {{- $claims := lookup "apiextensions.k8s.io/v1" "CustomResourceDefinition" "" "buildkitclaims.buildkit.smrt-devops.net" -}}
  {{- include "bkc.crdCheck" (dict "pools" $pools "claims" $claims) -}}
{{- end -}}
{{- end -}}

{{/* Fails unless the served pool and claim CRDs (the dict keys pools and claims) carry every probed field. */}}
{{- define "bkc.crdCheck" -}}
{{- $poolOk := false -}}
{{- range (dig "spec" "versions" list .pools) -}}
  {{- if eq .name "v1alpha1" -}}
    {{- $spec := dig "schema" "openAPIV3Schema" "properties" "spec" "properties" dict . -}}
    {{- $poolOk = and
        (hasKey (dig "access" "properties" "rules" "items" "properties" "oidc" "properties" dict $spec) "exclude")
        (hasKey (dig "network" "properties" "egress" "properties" dict $spec) "allowHosts")
        (hasKey (dig "workers" "properties" "cache" "properties" "writers" "items" "properties" "oidc" "properties" dict $spec) "exclude") -}}
  {{- end -}}
{{- end -}}
{{- $claimOk := false -}}
{{- range (dig "spec" "versions" list .claims) -}}
  {{- if eq .name "v1alpha1" -}}
    {{- $spec := dig "schema" "openAPIV3Schema" "properties" "spec" "properties" dict . -}}
    {{- $claimOk = hasKey $spec "publicKey" -}}
  {{- end -}}
{{- end -}}
{{- if not (and $poolOk $claimOk) -}}
  {{- fail "the BuildKitPool or BuildKitClaim CRD in this cluster is older than this chart. Helm does not upgrade crds/, so apply them first: kubectl apply --server-side --force-conflicts -f helm/buildkit-controller/crds/ (see docs/operations.md, Upgrades)" -}}
{{- end -}}
{{- end -}}

{{/*
The API server refuses any update to a StatefulSet's volumeClaimTemplates, so an upgrade
that moves the registry between the volume and an object store (cache.store.url) cannot
apply. Against a cluster, fail it up front, in both directions, with the way through. Offline
renders (helm template) see no StatefulSet and skip the check.
*/}}
{{- define "bkc.registryStoreGuard" -}}
{{- $name := printf "%s-registry" (include "bkc.fullname" .) -}}
{{- $live := lookup "apps/v1" "StatefulSet" .Release.Namespace $name -}}
{{- if $live -}}
  {{- $hasClaims := gt (len (dig "spec" "volumeClaimTemplates" list $live)) 0 -}}
  {{- $wantClaims := not .Values.cache.store.url -}}
  {{- if ne $hasClaims $wantClaims -}}
    {{- fail (printf "cache.store.url would %s the volumeClaimTemplates of StatefulSet %s, and the API server refuses that update. The cache starts cold after the switch; no data moves. Run:\n  kubectl -n %s delete statefulset %s --cascade=orphan\n  rerun this helm upgrade with the new cache.store.url (empty for the volume)\n  kubectl -n %s delete pvc data-%s-0   # volume to store only, after the new pod is Ready" (ternary "add" "drop" $wantClaims) $name .Release.Namespace $name .Release.Namespace $name) -}}
  {{- end -}}
{{- end -}}
{{- end -}}
