# Invocation correlation and operational health

Core owns this contract and its own implementation. It does not interpret HTTP
invocation headers, gateway routes, SDK conventions, or operator roles. Gateway
adapters and SDK-specific integrations belong in their respective repositories.

## Invocation identity

An **Invocation ID** is a standard hyphenated UUID identifying one invocation
through completion. The HTTP gateway generates one before dispatch; the CLI
generates one at the start of its local invocation. Direct scheduler and Worker
callers must supply `Context.invocation_id`. Core does not generate a missing ID:
missing context, empty IDs and malformed IDs are invalid arguments, rejected
before reservation, artifact resolution or execution. UUIDs are correlation, not
authorization or proof of caller identity. Callers must use a fresh ID for a new
invocation; retries are not automatically deduplicated.

The scheduler preserves the ID and forwards the invocation once, without retry.
The shared Worker validates it independently, including in-process calls. Artifact
resolution is local-first: cache hits do not cause network requests just for
observability. Remote reads propagate the ID as gRPC metadata
`x-noctiforge-invocation-id`; the artifact server validates supplied metadata and
correlates its read operations. Standalone artifact reads/publication need not
belong to an invocation and do not manufacture one.

## One structured log stream

Core applications emit JSON records to stderr. CLI stdout remains exclusively the
invocation result, including when piped as binary data. Records identify their
`component`, `log_kind` (`system` or `guest`), level and operation/event. Every
invocation-related record carries `invocation_id`; digest, selected worker,
duration in milliseconds, outcome and safe failure category are recorded where
applicable. Component identity describes the emitting process, not a permission.

System logs include scheduling, artifact lookup/retrieval, runtime creation and
execution lifecycle. They must not include request/response payloads, context
maps, forwarded headers, credentials, raw upstream errors or function Problem
details. Background registration/expiration events have no Invocation ID unless
there is a genuine causal invocation; never invent an ID merely to fill a field.

Terminal operation events distinguish success, function-level problems, failures
and interrupted observation. Dropping a scheduler/client future does not prove
that remote execution stopped. An abandoned-observation outcome must not be
presented as remote cancellation. Sudden process termination cannot guarantee
emission or durable collection of a final event.

### Guest output

WASI guest stdout/stderr (including standard printing from SDK user code) joins
the same JSON stream with `log_kind=guest` and a `stream` field. No SDK-specific
logging API is required. Guest bytes are data, never trusted structured fields:
they cannot replace host-assigned Invocation ID, component or log kind. Stderr
does not by itself mean the invocation failed.

Capture is bounded independently of request/response envelopes. Defaults are
**64 KiB combined stdout/stderr per invocation**, **8 KiB per record**. Operator
resource policy can configure these limits. Excess output is dropped with a
correlated truncation notice, not an invocation failure. Partial lines are
flushed at invocation termination; reused instances must not retain old IDs or
partial output. Concurrent invocations must have independent attribution and
budgets. Do not inherit host stdout: it would bypass classification and corrupt
CLI result streams.

**Guest text is untrusted and may contain secrets the function prints.** Safe
system logging does not make arbitrary application output safe. Retention,
redaction, collection and authorization are responsibilities of the deployment's
logging infrastructure. Core provides classification and correlation, not a
collector, viewer, log store, or developer/senior access-control model. Filtering
a shared stream is not an access-control boundary.

## Liveness and readiness

Scheduler, Worker and artifact server expose HTTP `GET /healthz` and
`GET /readyz` on a separate management listener. Its configured address is bound
to loopback: query locally, use a local monitoring agent, or arrange an explicit
secured deployment-side proxy/tunnel. Do not expose private business RPCs or
operational diagnostics just to make a status page work.

Configure the listener with `--health-listen 127.0.0.1:<port>` (or `[::1]:<port>`).
Defaults are artifact **51051**, Worker **51052**, scheduler **51053**. A
non-loopback bind address is rejected. For example:

```sh
curl --fail http://127.0.0.1:51052/healthz
curl --fail http://127.0.0.1:51052/readyz
```

A remote status page needs a local agent or secured proxy; loopback endpoints are
intentionally not directly reachable from other hosts. Multiple processes on the
same host need distinct management ports.

- `/healthz`: process liveness. Dependency outages and saturation must not trigger
  restart loops.
- `/readyz`: service readiness. Return 200 when ready, otherwise 503. It is not a
  guarantee that a particular future invocation succeeds.
- Unknown paths return 404. Responses are small and contain no configuration,
  worker inventory, endpoint credentials, or raw diagnostics.
- Shutdown/draining makes readiness false before accepting more work. Probes do
  not execute functions, reserve capacity, fetch/publish artifacts, or repair data.

| Service | Readiness condition | Not a readiness dependency |
| --- | --- | --- |
| Scheduler | Initialized and at least one live worker registration | Spare capacity; HTTP gateway or SDK availability |
| Worker | Local execution service initialized and accepting work | Optional scheduler membership; optional remote artifact reachability; immediate spare capacity |
| Artifact server | Local storage successfully initialized and accepting requests | Repository containing a particular artifact; guarantees about future disk I/O |

An empty scheduler remains live and must still accept worker registration, even
though invocation readiness is false. Do not stop registration/control-plane
traffic because a load balancer removes it from invocation routing. Expired
registrations do not count as live even before periodic cleanup. Registration
leases describe current advertised availability, not proof that every future RPC
can connect. Saturation is overload, handled by existing capacity semantics, not
a reason to restart a healthy process.

A Worker can still execute cached artifacts when the optional remote artifact
server is down, and can accept direct calls when scheduler registration fails.
Readiness must preserve that useful offline/direct-serving behavior.

Artifact storage initialization opens/initializes the actual transactional store;
an empty repository is healthy. This is intentionally a modest contract, not a
periodic test publication or a promise of future storage health. Transactional
publication and single-owner storage rules remain unchanged.

## Qualification boundary

Core tests must cover UUID validation before work, CLI ID creation, scheduler
forwarding/selection, safe failures, artifact correlation, guest capture/budgets
and warm/concurrent isolation, interrupted operations, and probe transitions.
Gateway generation/response headers, invocation/reload logging and gateway probes
require separate work and evidence in `ow1lab/noctiforge-http`. Core-only results
must not be described as completed gateway-to-Core end-to-end qualification.
