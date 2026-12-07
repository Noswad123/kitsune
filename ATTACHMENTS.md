# Managed remote attachments

Kitsune's server owns remote presentation connections independently of local
workspaces, tabs, panes, and the lifetime of a management CLI process. Attachments
use SSH plus a framed remote client bridge, not a local SSH PTY or a nested
terminal that takes over the physical display.

The management API and CLI are implemented. Rendering these attachments in the
machine-grouped sidebar/content surface is not implemented by this transport.

## Using the management CLI

Select an already-running local server explicitly. First discover the remote
owner using the same remote executable you intend to attach:

```sh
kitsune remote describe <target> --session <remote-session> --binary <remote-program>
```

Take the exact `result.runtime.incarnation` from that response. Opening is an
explicit connection action; it returns an opaque attachment ID and generation
promptly while work continues in the local server:

```sh
kitsune --session <local-session> attachment open <target> \
  --remote-session <remote-session> --expected-incarnation <owner> \
  --binary <remote-program> --cols 100 --rows 30
```

`--binary` defaults to `kitsune`. It is one remote executable, not a shell
fragment; there is no tilde expansion or automatic remote installation. Local
`--session` and `--remote-session` are deliberately different options.

Use returned IDs/generations rather than constructing aliases:

```sh
kitsune --session <local-session> attachment list
kitsune --session <local-session> attachment inspect <id> --generation <generation>
kitsune --session <local-session> attachment read <id> --generation <generation>
kitsune --session <local-session> attachment read <id> --generation <generation> --after <cursor>
kitsune --session <local-session> attachment write <id> --generation <generation> --data-base64 <bytes>
kitsune --session <local-session> attachment resize <id> --generation <generation> --cols 90 --rows 30
kitsune --session <local-session> attachment close <id> --generation <generation>
```

`write` accepts bytes into a local bounded queue. Success is **not** an
acknowledgement that the remote application applied them. Close/failure may leave
previously accepted input undelivered or partly delivered; do not replay it
automatically. Writes and resizes are rejected once closing begins.

`read` returns JSON with base64 ANSI frames and current status/modes. It does not
decode or print ANSI to the physical terminal. Consumers must parse in an
isolated terminal surface rather than dump decoded bytes to host stdout.

## Admission, identity, and state

Open validates fresh bounded discovery and requires runtime-control v1, guarded
`embedded_attachment` v1, and `attachment_stream` v1. It requires the requested
remote incarnation exactly and rejects the local server's own incarnation, even
through another SSH alias. Same-host/different-runtime sessions are not banned.
The local owner comes directly from the App, not inherited routing variables or
a synchronous request to its own API.

The remote helper uses its own installation's binary protocol against its own
server. Outer and remote binary/protocol versions need not be equal. The helper
emits a nonce/owner/session-correlated receipt only after successful guarded ANSI
Welcome. This is its report of checked admission, not a new owner attestation in
Welcome and not agent/application readiness inferred from text.

| State | Meaning |
| --- | --- |
| `opening` | Bounded discovery/connection/admission is pending |
| `awaiting_frame` | Checked receipt received; no usable full baseline yet |
| `ready` | A usable full baseline and replay chain exist; input may be queued |
| `resyncing` | Replay history is invalid; input is rejected until a full baseline returns |
| `closing` | No new input; worker/process cleanup has not finished |
| `closed` / `failed` | Worker completion and local child cleanup/reaping have been observed |

IDs are never reused, and generation fences every operation after open. Failed
opens remain inspectable within bounded terminal-record retention. There is no
automatic retry, replacement-owner fallback, reconnect, persistence, or cold
restore of live attachments.

Admission to an empty remote session keeps normal Kitsune behavior: the usual
configured default shell may be created by interactive housekeeping. Discovery
alone does not bootstrap. Admission can succeed before a later presentation
failure, so a failed presentation is not a promise that no default shell was
created. Detaching does not stop remote workspaces or their processes.

## Frames and recovery

Every usable cache chain begins with a complete full frame and has contiguous
successors. Reads are nondestructive. A stale cursor explicitly requires reset and
replay from the retained full baseline. Pagination never splits a frame: use
`--max-bytes` if the next complete frame does not fit the requested budget.

Overflow invalidates the chain and requests one full repaint using the latest
accepted geometry. Input stays disabled during recovery. Recovery times out
rather than looping forever. Intermediate resize requests may coalesce; inspect
reports requested and observed geometry separately.

Recovery currently uses the existing same-size resize behavior, which promotes
the remote client and repaints peers. It is not a side-effect-free refresh. Full
ANSI repaints establish visual cursor/style/link state for a fresh consumer.

Accepted geometry does not guarantee that every possible screen fits the frame
limit. An oversized embedded render terminates only that presentation client with
`embedded_frame_too_large` rather than silently retaining stale pixels. The
server, shared workspaces, processes, and ordinary clients remain intact.

## Resource and lifecycle bounds

| Resource | Bound |
| --- | --- |
| Active workers, including opening/closing | 4 |
| Decoded input per call | 64 KiB |
| Pending decoded input / messages per attachment | 256 KiB / 128, including partial records |
| Decoded terminal frame | 2 MiB |
| Retained decoded replay chain / frames | 8 MiB / 256 |
| Serialized complete-frame read budget | 1 KiB–4 MiB, plus at most 16 KiB metadata; API envelope/request ID is extra |
| Retained SSH stderr | 64 KiB |
| Terminal metadata retention | 32 records, five minutes; frame/input caches released |
| Discovery / checked-receipt / full-frame recovery | 10 seconds each |
| Helper local connection plus Welcome | 5 seconds total |
| Helper pending output record | 10 seconds, not renewed by trickle writes or heartbeats |
| Heartbeat interval / peer idle limit | 2 seconds / 15 seconds |

Base64, JSON, and temporary serialization copies have additional bounded space;
decoded-byte limits are not exact heap-size limits. These are per-attachment
bounds, not a global bound on the existing API ingress or response backlog.

Cancellation is independent of full input/output queues. API close does not
join an unfinished worker. The manager first rejects new input, then only
publishes terminal state after finished-worker join and process cleanup. App
shutdown cancels and joins owned workers before tearing down local runtimes.

OS reaping can exceed execution deadlines. Local group cleanup cannot promise
immediate remote cleanup after every network failure or cover deliberately
daemonized descendants. The helper exits on EOF/broken pipes and heartbeat/output
expiry rather than leaving a detached stdin reader behind.

## Trust and compatibility boundaries

Linux/macOS implement streaming; other platforms return unsupported. SSH is
batch/key/agent-only with the existing strict host-trust policy. It does not
prepare/start/stop/upgrade servers or rewrite configuration. Configured
ProxyJump/ProxyCommand remains trusted executable connection policy, not a sandbox.

The bridge never performs clipboard, CWD, title, notification, sound, image, or
input-source actions on the host. Three mode flags are reported for later client
mediation. ANSI encoding is not a security boundary: presentation clients still
must isolate terminal parsing and mediate side effects.

The complete feature's minimum shipping release is not assigned yet; a version
number alone must not substitute for the required descriptors. This transport
does not implement sidebar selection, an outer escape/control chord, host
enrollment, or arbitrary indirect display-cycle prevention.

See the [bundled API schema](docs/next/api/kitsune-api.schema.json) and
[operation overview](docs/next/README.md#managed-remote-attachments).
