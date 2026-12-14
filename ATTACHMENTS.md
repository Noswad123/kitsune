# Managed remote attachments

## Overview

Kitsune's server owns remote presentation connections independently of local
workspaces, tabs, panes, and the lifetime of a management CLI process. Attachments
use SSH plus a framed remote client bridge, not a local SSH PTY or a nested
terminal that takes over the physical display.

This contract describes the implemented source, including KIT-0005 work; it is
not a claim of main-branch validation or availability in a shipping release.
Status and acceptance belong to canonical
[KIT-0005](file:///home/jdawson/Projects/darkness/Projects/planning/kitsune/machine-spaces/KIT-0005.md)
(a workstation-local ticket), not this document.

## API / Interfaces

The local server exposes attachment open/connect, list/inspect/read, write/paste,
resize/close, inventory/refresh, focus/focus-status, and release-input through the
JSON API and CLI. Operations on an existing attachment require its exact opaque
ID and generation; focus status additionally requires its operation ID.

- `open` requires an explicit expected remote incarnation; `connect` discovers
  and binds it asynchronously. Both return an opening receipt, not readiness.
- `inventory` reads cached structured runtime metadata without waiting for SSH.
  `refresh` requests a coalesced asynchronous refresh. Inventory exposes revision,
  runtime, age, stale/refreshing flags, and error; it is not inferred from ANSI.
- `focus` queues an exact workspace/owner mutation. `focus-status` reports
  `queued`, `running`, `succeeded`, `failed`, or `superseded`; only pending focus
  is superseded. The manager retains up to 32 terminal focus outcomes.
- `write` queues raw base64 bytes. `paste` atomically queues up to 64 KiB of
  UTF-8 text as structured paste for remote terminal-mode handling.
- `release-input` cancels queued old-epoch input and reserves a coalesced release
  barrier even when the ordinary input mailbox is full. Its API response is local
  acceptance, not a physical-write receipt.
- `close` cancels the presentation connection, not remote workspaces/processes.

### Example usage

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

`--binary` defaults to `kitsune`. For that exact default, each remote command
searches the remote noninteractive `PATH`, then known installation locations:
`$HOME/.local/bin`, Linuxbrew/Homebrew prefixes, and user/system Nix profiles.
The Connect dialog uses the same discovery, so ordinary installations do not
require an absolute binary path even when SSH's `PATH` differs from an interactive
shell. Discovery does not initialize a login shell, install anything, start a
server, or require the local and remote build versions to match.

Any other `--binary` value is one literal remote executable, not a shell fragment;
there is no tilde or variable expansion and no fallback from an explicit override.
Discovery selects one executable and never tries another after executing it,
including after an error or uncertain focus result. The default is resolved for
each command rather than pinned to a pathname; use an explicit absolute path when
multiple installations require a fixed choice. Local `--session` and
`--remote-session` are deliberately different options.

Use returned IDs/generations rather than constructing aliases:

```sh
kitsune --session <local-session> attachment list
kitsune --session <local-session> attachment inspect <id> --generation <generation>
kitsune --session <local-session> attachment read <id> --generation <generation>
kitsune --session <local-session> attachment read <id> --generation <generation> --after <cursor>
kitsune --session <local-session> attachment write <id> --generation <generation> --data-base64 <bytes>
kitsune --session <local-session> attachment paste <id> --generation <generation> --text 'hello'
kitsune --session <local-session> attachment resize <id> --generation <generation> --cols 90 --rows 30
kitsune --session <local-session> attachment release-input <id> --generation <generation>
kitsune --session <local-session> attachment close <id> --generation <generation>
```

Alternatively, discover and bind through the manager, then inspect fresh inventory
before requesting focus (these commands connect and mutate shared remote focus):

```sh
kitsune --session <local-session> attachment connect <target> \
  --remote-session <remote-session> --binary <remote-program>
kitsune --session <local-session> attachment inventory <id> --generation <generation>
kitsune --session <local-session> attachment refresh <id> --generation <generation>
kitsune --session <local-session> attachment focus <id> --generation <generation> \
  --expected-incarnation <owner> --workspace-id <workspace-id>
kitsune --session <local-session> attachment focus-status <id> --generation <generation> \
  --operation-id <operation-id>
```

`connect` defaults the remote session to `default`; `open` requires it explicitly.
Both default to 80×24. Geometry is limited to 1–512 columns and 1–256 rows.
Refresh returns immediately; wait for fresh inventory rather than treating its
response as completion. Take the owner/workspace IDs from that bound inventory
and the operation ID from the focus response.

`write` accepts bytes into a local bounded queue. Success is **not** an
acknowledgement that the remote application applied them. Close/failure may leave
previously accepted input undelivered or partly delivered; do not replay it
automatically. Writes and resizes are rejected once closing begins.

`read` returns JSON with base64 ANSI frames and current status/modes. It does not
decode or print ANSI to the physical terminal. Consumers must parse in an
isolated terminal surface rather than dump decoded bytes to host stdout.

## Data Flow

### Admission, identity, and state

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

### Metadata, focus, and input ordering

Each attachment has a stream worker and a separate bounded control worker.
Control refreshes metadata on a two-second interval after completed work;
inventory is stale at ten seconds, when absent, or when closing/terminal. Focus
requires ready presentation and fresh, error-free inventory with exactly one
matching workspace in the bound owner/session. The control worker revalidates
that identity immediately before the single mutation. Changed owner/session
invalidates the binding rather than rebinding it.

Focus closes the input gate, advances the input epoch, and cancels queued old
input. A partially transmitted record must finish before the fence. With the
optional `attachment_input_fence: {"version": 1}` descriptor, the stream sends
`InputFence` and waits for matching `InputFenceAck` before control issues focus.
This is a remote-consumption/release fence, not merely an empty local mailbox.
Timeout, mismatch, or an unknown focus outcome closes the attachment; focus is
never automatically retried. Acknowledged focus success is not rewritten by a
later inventory refresh failure.

Peers advertising `runtime_navigation: {"version": 1}` additionally publish
workspace/tab/pane hierarchy through `runtime.describe`. The strict `runtime.focus`
method selects an exact workspace, tab, or pane; pane targets also carry the
terminal ID and expected runtime generation. Wrong ancestry, moved/replaced
terminals and owner changes reject before focus. The legacy workspace method is
unchanged; unsupported navigation versions provide workspace-only compatibility.

`attachment.focus_target` accepts `{target, expected_incarnation, focus}` and
returns the existing operation reference. Its `target` is the attachment ID and
generation; `focus` is the strict runtime target. Poll
`attachment.focus_target_status` with that operation reference for the exact
target and outcome. These operations share the same focus queue, input fence,
freshness checks and no-retry policy as legacy `attachment.focus`. They do not
introduce another SSH connection manager or a private TUI-only focus path.

The remote server orders the fence after prior input events and performs checked
release under one absolute two-second budget. Tracked PTY receipts confirm that
all release bytes reached the physical PTY before the deadline, **not** that the
child read them or executed anything. Failure blocks that source until reconnect.
A tracked batch may fail after a partial write: never replay it.

The Unix PTY actor shares a 1 MiB / 1024-entry input budget across queued/pending
writes and terminal responses. Each turn is bounded to 64 commands, 64 write
steps, and 64 KiB written. Abandoning a partial tracked batch, hard/zero writes,
or response-budget overflow poisons PTY input, including responses and handoff.
Recovery requires a fresh PTY/process session, not an attachment reconnect or
replay; this does not make disconnect a command to destroy remote processes.

### Per-client presentation and input

The TUI projects manager inventory into machine groups and selects either
`Native` or `Managed` content per client. Selection, dialogs, outer-control mode,
and isolated terminal parsing are client presentation state, not remote runtime
identity. Remote workspace selection requests shared remote focus; it is not a
private remote workspace view. The connect dialog collects host, remote session,
and binary and uses asynchronous manager connect.
An explicit remote selection reveals that machine's workspace rows, including
reselecting the current destination. Manual folding remains effective through
rendering and inventory refresh until another explicit selection.

Runtime metadata/lifecycle changes publish independently of local PTY dirtiness
and cached-frame availability. They schedule a full presentation refresh even
while Local is selected, so a retained local-terminal update cannot consume a
connection-status change without refreshing the machine groups. Frame-only
updates request presentation work only for clients selecting that attachment,
including background non-embedded App clients; unselected streams remain cached.
Change markers are consumed before projection, while successful frame enqueue
still establishes the displayed input/hit fence.

While Managed content is selected, `[keys] outer_control = "ctrl+/"` enters outer
control. The default accepts legacy `0x1f` ambiguity only on the Managed path;
Native input is not intercepted or renormalized. A second chord sends its literal
original bytes when writable and leaves outer control; Esc leaves without sending
the chord. Outer control permits only explicit safe outer actions, not hidden
Native pane commands. Configuration requires one direct modified chord, not a
prefix/range/plain-text binding; invalid configuration falls back to `ctrl+/`.

The configured **goto** binding is a separate outer-owned exception: it opens
one navigator containing Local and already-connected SSH workspaces, tabs and
panes, without first entering outer controls. For example, `goto = "prefix+f"`
reserves that sequence even while SSH content is selected; the shipped default
remains `prefix+g`. Configured direct goto bindings work too. Other prefix actions
are still forwarded to the remote instance with their original bytes.

While recognizing prefix+goto, the prefix is held until the next meaningful
input, without a chord timeout. A non-goto key forwards the held sequence in
order to its original attachment; prefix-prefix forwards both literally. Paste
does not trigger shortcuts. Blur, changed bindings or a changed selection cancel
held speculative input rather than replaying it into another destination. An
already open outer dialog keeps its own text/input handling.

Navigator entries are captured on opening, labeled by machine/session and
revalidated when accepted. Close and reopen to refresh the listing. Local
selection returns to Native content; remote selection awaits checked focus
before switching presentation. Cancel leaves the prior surface selected. Opening
the navigator does not connect/reconnect hosts or create workspaces. Old peers
show workspace-only navigation with an upgrade hint; pane navigation requires
the capability on the remote producer as well as the local controller.

Input routing checks the displayed selection/geometry and tracks key and pointer
ownership across changes. Structured keyboard input without original bytes fails
visibly rather than being guessed into a remote key. Managed presentation is
desktop-first: mobile-width remote selection fails visibly instead of silently
routing input to hidden Native content.

### Frames and recovery

Every usable cache chain begins with a complete full frame and has contiguous
successors. Reads are nondestructive. A stale cursor explicitly requires reset and
replay from the retained full baseline. Pagination never splits a frame: use
`--max-bytes` if the next complete frame does not fit the requested budget.

The producer renews Terminal-ANSI replay chains before another diff would exceed
128 queued frames or 4 MiB of final ANSI payload, including the full baseline and
inserted graphics bytes. Accounting advances only after successful enqueue. The
next changed semantic frame is emitted as one full replacement; unchanged
screens generate no periodic traffic. Ordinary incremental rendering continues
between full frames, and renewal does not clear the screen.

A same-geometry full frame atomically replaces retained history without leaving
Ready or closing input admission. Delayed readers honestly reset to the newer
baseline. This policy must run in the remote producer server; updating only the
receiver does not repair older producers. Independent image reconstruction is
not implied by full text/style/link/cursor replay or graphics-byte accounting.

Overflow invalidates the chain and requests one full repaint using the latest
accepted geometry. Input stays disabled during recovery. Recovery times out
rather than looping forever. Intermediate resize requests may coalesce; inspect
reports requested and observed geometry separately. This remains the fallback for
older/broken producers and genuine replay loss, not normal chain renewal.

Recovery currently uses the existing same-size resize behavior, which promotes
the remote client and repaints peers. It is not a side-effect-free refresh. Full
ANSI repaints establish visual cursor/style/link state for a fresh consumer.

Accepted geometry does not guarantee that every possible screen fits the frame
limit. An oversized embedded render terminates only that presentation client with
`embedded_frame_too_large` rather than silently retaining stale pixels. The
server, shared workspaces, processes, and ordinary clients remain intact.
Proactive full frames follow the same size-limit policy; a screen built from
legal diffs is not guaranteed to fit a later full repaint.
Ordinary non-embedded clients retain their existing oversized-frame skip policy:
if a required renewal is too large, they keep the last accepted frame until a
full frame fits again. Small subsequent diffs do not bypass the pending renewal.

## Resource and lifecycle bounds

| Resource | Bound |
| --- | --- |
| Active attachments, including opening/closing | 4 stream + up to 4 control workers |
| Decoded input per call | 64 KiB |
| Pending decoded input / messages per attachment | 256 KiB / 128, including partial records |
| Decoded terminal frame | 2 MiB |
| Producer ANSI replay-chain renewal target | 4 MiB / 128 queued frames, including baseline |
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

## Edge Cases

### Trust and compatibility boundaries

Linux/macOS implement streaming; other platforms return unsupported. SSH is
batch/key/agent-only with the existing strict host-trust policy. It does not
prepare/start/stop/upgrade servers or rewrite configuration. Configured
ProxyJump/ProxyCommand remains trusted executable connection policy, not a sandbox.

The bridge never performs clipboard, CWD, title, notification, sound, image, or
input-source actions on the host. Three mode flags are reported for client
mediation. ANSI encoding is not a security boundary: presentation clients still
must isolate terminal parsing and mediate side effects.

Descriptors, not version strings, determine support. Structured paste/release
requires `attachment_control: {"version": 1}`. Interactive Managed selection also
requires `attachment_input_fence: {"version": 1}` so cancellation can be checked;
peers without it display an upgrade-and-reconnect notice and cannot receive
Managed keyboard/paste input. The descriptor remains optional for lower-level
transport: older peers retain raw transport with no new unsolicited stream records.
Without the fence capability, focus is allowed only before any input has been
accepted; afterward it fails explicitly with an upgrade-and-reconnect requirement.
Windows does not advertise checked input-fence support. No compatibility fallback
may claim checked physical release on an unsupported runtime.

There is no automatic host enrollment, remote installation/upgrade, or arbitrary
indirect display-cycle prevention. Disconnect is presentation detachment, not
remote session destruction.

## Related files

See the [bundled API schema](docs/next/api/kitsune-api.schema.json) and
[operation overview](docs/next/README.md#managed-remote-attachments).

- [CLI flags](src/cli/spec.rs) and [request mapping](src/cli/attachment.rs).
- [API types](src/api/schema/attachments.rs) and [App dispatch](src/app/api/attachments.rs).
- [Server-owned manager](src/remote/attachments.rs),
  [control worker](src/remote/attachments/control.rs), and
  [stream records](src/remote/attachment_protocol.rs).
- [Managed presentation](src/app/managed_view.rs),
  [input routing](src/app/input/managed.rs), and [key configuration](src/config/keybinds.rs).
- [Remote bridge](src/client/bridge.rs), [server fences](src/server/headless.rs),
  [tracked-write interface](src/terminal/runtime.rs), and [Unix PTY actor](src/pty/actor/unix.rs).
