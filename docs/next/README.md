# Kitsune docs

Kitsune started as a personal Herdr fork and is distributed as the `kitsune` command.

The [2026-10-22 app boundary decision](../../APP_BOUNDARIES.md) defines a target
general multiplexer with optional Coven-owned agent features. This page describes
current generic operations. Live agent detectors/consumers and all live agent APIs
are globally retired with or without Coven. Compatibility source cleanup remains;
see the [retirement record](../../AGENT_CONTROL_RETIREMENT.md).

The hosted Herdr website, versioned website docs, hosted updater manifests, and plugin marketplace docs do not apply to this fork. Keep durable local documentation in repository docs and keep the bundled API schema in `docs/next/api/`.

## Runtime identity

Kitsune has its own runtime identity and generic terminal runtime.

- `kitsune` is the canonical command.
- Default config, session, socket, and log locations use Kitsune names rather than Herdr names.
- Runtime controls use `KITSUNE_*` environment variables, including pane identity and socket selection.
- Panes launched by Kitsune receive `KITSUNE_ENV`, `KITSUNE_BIN_PATH`, `KITSUNE_WORKSPACE_ID`, `KITSUNE_TAB_ID`, and `KITSUNE_PANE_ID`.
- Primary CLI help/version output is Kitsune-facing.
- Config inspection/reload workflows include `config path` and socket-aware config reload.

Some deeper internal module/type names can remain Herdr-named while the fork is young. This keeps upstream changes easier to inspect and avoids large rename-only diffs until the user-facing product identity is stable.

## Live development handoff

See the [handoff guide](../../HANDOFF.md) for `just handoff`, explicit source API
socket selection, retained executable receipts and manual reattachment. A real
handoff requires operator approval and replaces the selected session's server;
it does not merge into an existing dev session. `--dry-run` prints only a plan,
not a reachability or compatibility result.

## Session recall

Kitsune exposes session recall through the normal keybinding/action system.

- Action name: `session_recall`.
- Default binding: `prefix+shift+s`.
- UI shape: popup terminal that launches the existing session recall TUI.
- Default helper backend: `kitsune`.
- Helper context: `KITSUNE_ENV`, `KITSUNE_BIN_PATH`, `KITSUNE_SOCKET_PATH`, `KITSUNE_CLIENT_SOCKET_PATH`, and active Kitsune workspace/tab/pane variables.

The session recall helper has first-class `kitsune`, `herdr`, and `tmux` backends. Each backend uses its own environment and runtime context; Kitsune does not cross-populate `HERDR_*` variables for recall.

## Generic API Examples

These reference commands require an explicitly selected existing pane/socket;
they were not executed by this documentation refresh.

```sh
kitsune pane read <pane-id> --source recent-unwrapped --lines 120
kitsune pane read <pane-id> --source detection --format text
kitsune pane wait-output <pane-id> --match "expected output" --timeout 120000
kitsune api snapshot
kitsune pane process-info <pane-id>
```

Equivalent JSON API request bodies (send only to the deliberately selected API endpoint):

```json
{"id":"snapshot","method":"session.snapshot","params":{}}
```

```json
{"id":"processes","method":"pane.process_info","params":{"pane_id":"<pane-id>"}}
```

`detection` is generic bottom-buffer text, not viewport or agent classification;
its ANSI format currently also returns plain text. Generic `pane.wait_for_output`
and event streaming work. Output/scroll/workspace subscriptions remain; AgentStatus
subscriptions and mixed agent/generic requests reject atomically before patterns/
probes/streaming. Other previously unsupported `events.wait` matchers are not newly
supported. Do not use retired agent get/list/read/explain or wait as read aliases.

Snapshot inventory is `agents: []` in both modes. Old pane native references,
names/argv and history remain data without readiness or autostart. Generic metadata
reporting accepts tokens only, preserving sequence/TTL/events/revision; mixing
retired presentation fields with tokens rejects the whole request. Explicit generic
notifications remain, not idle-to-finished cues. All 12 live agent methods and CLI
controls/read facades retire globally; four legacy pane hooks retain the old
external error precedence only in external mode. Offline compatibility alone uses
`kitsune agent explain --file <capture-path> --agent <kind> --json`.

## Managed remote attachments

An already-running local Kitsune server can own remote presentation connections
through `attachment open/list/inspect/read/write/resize/close`. For example:

```sh
kitsune --session <local-session> attachment open <target> \
  --remote-session <remote-session> --expected-incarnation <owner> --cols 100 --rows 30
```

Get the owner from remote discovery first. Open is asynchronous; inspect returns
its state and read returns bounded revisioned base64 ANSI frames, not host-terminal
output. Writes acknowledge local queue acceptance only. Close stops presentation
transport rather than remote workloads. No local pane or workspace is fabricated.

The framed bridge reports checked admission explicitly. The server manager
rejects self-owner aliases and stale owners, enforces bounds, and handles cleanup.
The machine-sidebar/VT presentation and outer-control input boundary are separate
from this API and are not rendered by it yet.

See [Managed remote attachments](../../ATTACHMENTS.md) for the commands, state,
replay, limits, and trust contracts.

## Bounded SSH runtime control

The one-shot control commands use an explicit remote session, not the session
inherited from the containing terminal:

```sh
kitsune remote describe <target> --session <name>
kitsune remote focus-workspace <target> <workspace-id> --session <name> --expected-incarnation <token>
```

`describe` reads runtime metadata. `focus-workspace` changes that remote session's
shared focus using the exact ID/incarnation returned by discovery. Optional
`--binary <program>` selects one remote executable (default `kitsune`); it is not
a shell fragment, does not expand `~`, and cannot contain an env assignment (`=`).
Put `--session` on the remote operation, not before `remote`.

These commands use the remote installation's public CLI. They require
runtime-control contract version 1; outer and remote build/protocol numbers need
not be equal. The remote CLI retains its own local server protocol guard. The
minimum shipping release for the complete machine-spaces feature is not assigned
yet. Existing `--remote` attachment behavior is separate and unchanged.

Control currently requires Linux/macOS locally and a POSIX-compatible remote
command shell with `env -u`. Windows returns unsupported. Authentication is
noninteractive key/agent-only, with strict existing host-key trust; no enrollment,
config generation, known-host update, server start, stop, upgrade, or retry is
performed. SSH user configuration, including ProxyJump/ProxyCommand, remains
trusted connection policy, not a sandbox. Forwarding, LocalCommand, shared control
sockets, host-IP recording, and automatic host-key updates are disabled for control.

Each operation has a 10-second execution budget, 1 MiB stdout and 64 KiB stderr
limits, bounded inventory structure, and Ctrl-C cancellation. Replies must be one
valid, matching JSON envelope on the expected stream with the expected exit code.
Unexpected warnings/noise fail closed rather than being extracted around. A
fully validated API rejection remains definitive even if cancellation arrives
afterward. Other post-spawn focus failures report `remote_outcome_unknown`;
refresh discovery instead of automatically replaying the mutation.

Owned local process-group cleanup and reaping follow execution. Cancellation does
not prove that an already delivered remote mutation was cancelled. This is not a
universal bound on OS reaping or cleanup of deliberately daemonized descendants,
remote execution, or unhandled termination signals.

For managed SSH presentation, cached machine inventories and the outer navigator,
see the [managed attachment contract](../../ATTACHMENTS.md). One-shot control
does not itself attach to a remote terminal or prepare/upgrade its server.

## Runtime discovery and checked workspace focus

Describe a deliberately selected, already running session:

```sh
kitsune --session <name> api describe
```

The JSON response includes `runtime_control.version = 1`, an opaque runtime
`incarnation`, the captured session name (`default` for the default session),
actual build/protocol versions, the focused workspace ID, and a neutral workspace
inventory. The incarnation is stable for that running owner and changes after
restart or handoff; it is not persisted with workspaces.

When a guarded client transport is bound, the same snapshot also advertises
`embedded_attachment: {"version":1}`. This is separate from runtime-control v1
and the older `embedded_app` capability: it promises expected-owner admission
before successful Welcome or client registration. Missing or unsupported
attachment descriptors are not permission to downgrade a guarded attachment.
Ordinary runtime discovery/control can still work without that descriptor.

To change that session's shared workspace focus, use an exact workspace ID and
incarnation returned by discovery:

```sh
kitsune --session <name> api focus-workspace <workspace-id> --expected-incarnation <token>
```

The second command is a mutation and follows normal shared workspace-focus/seen
behavior. The server checks the incarnation and exact ID atomically; it does not
interpret positional aliases or retry against a replacement runtime. Refresh
discovery after `runtime_incarnation_mismatch`; a deleted ID returns
`workspace_not_found`, and an invalid duplicate ID returns `workspace_id_ambiguous`.
Both commands emit normal JSON envelopes and keep the local CLI/server protocol
guard. They never start or replace a server.

An optional `runtime_navigation: {"version":1}` descriptor adds nested tab/pane
inventory and strict `runtime.focus`. For that capability, the CLI accepts:

```sh
kitsune --session <name> api focus-target --expected-incarnation <token> --target '<target-json>'
```

`target` has `kind: "workspace"`, `"tab"` or `"pane"` and exact `workspace_id`,
plus `tab_id` for tabs/panes. A pane additionally requires `pane_id`, `terminal_id`
and `expected_runtime_generation` from discovery. The new method rejects unknown
fields and checks owner, ancestry and live terminal identity before mutation.
The acknowledgement echoes the complete target. It never falls back to legacy
workspace focus. An absent/unknown navigation capability retains workspace-only
compatibility. See `kitsune api schema --json` for the exact request/response types.

These request handlers do not bootstrap workspaces. Existing interactive-loop
default-workspace housekeeping is unchanged; discovery is not a freeze of an
already attached session's ordinary lifecycle. Runtime-control version 1 does not
imply embedded presentation support: `capabilities.embedded_app` remains separate.
This is a local control prerequisite, not an SSH adapter or a deadline-bounded
remote connection manager.

## Machine sidebar foundation

The native workspace section is labeled **Local**. Its heading folds the entire
Local workspace list, including the active row, without switching workspaces or
stopping terminals. Explicit workspace keyboard navigation reveals its Local
destination; rendering alone never unfolds it. Worktree grouping remains inside
the machine section, and the mobile switcher follows the same machine-fold policy.

Rows use runtime-qualified identities and shared geometry for rendering and input.
Clicks and drops revalidate the identities from the last successfully displayed
frame instead of interpreting old coordinates against a changed inventory.

The managed attachment layer supplies connected remote sections and checked
remote activation. The configured goto action opens an outer navigator of Local
and connected SSH targets, even while viewing SSH content; no host discovery or
implicit connection occurs. See the [managed attachment contract](../../ATTACHMENTS.md)
for shortcut ownership, old-peer compatibility and input-fence requirements.

## Server Capabilities

The `ping` result advertises `capabilities.embedded_app`; the same boolean is
projected by `kitsune status server --json` and under `server.capabilities` in
`kitsune status --json`. Only the headless server advertises it as `true`.
Missing `embedded_app` means `false`; a missing capabilities object does not
establish support. The monolithic runtime does not advertise support.

This capability is a prerequisite for explicit embedded-app clients, not a
full multi-machine composition contract. Participating Kitsune binaries must
support the embedded-app mode; there is no legacy launch fallback. Focus remains
shared within the session, not isolated per embedded client. See the
[bundled API schema](api/kitsune-api.schema.json) for the machine-readable field.

To attach to a deliberately selected, already running session without its sidebar:

```sh
kitsune --session <name> client --embedded
```

The embedded client keeps the server's tabs, panes, prefix, and keybindings.
Ordinary clients attached to the same session retain their sidebars; workspace
selection is shared. This command does not start, upgrade, or replace a server.
Explicit embedded attachment may nest into a different session, but attachment
to the containing session itself is rejected. Ordinary nested launches retain
their existing guard. This is the remote-side prerequisite only: grouped machine
navigation and an outer-control keybinding are not implemented yet.

For an attachment derived from discovery, require the exact runtime owner:

```sh
kitsune --session <name> client --embedded --expected-incarnation <token>
```

Use the incarnation from `api describe`. A stale or malformed fence is rejected
before client registration, foreground changes, or default-shell bootstrap; it
never retries unfenced. A matching owner follows normal embedded attachment,
including the usual configured default shell for an empty session. The token is
opaque, nonempty, at most 256 bytes, and cannot contain control characters. Use
`--expected-incarnation=<token>` if it begins with a dash. A fence is valid only
with `--embedded`; existing explicit unfenced embedding remains available.

Incarnation is an ownership/freshness fence, not authentication. Existing socket
permissions still apply. This local entry point does not establish SSH-PTY
ownership, self-SSH safety, or machine-sidebar composition by itself.

## Terminal Navigation

The generic session navigator remains at `prefix+g` with manual pane labels and
OSC titles, without historical agent-name fallback. Mobile agent counts and menu
agent:shell clauses are removed. Generic process acquisition stays separate: Linux
unclassified foreground cohort and provisional macOS v2 are not native identity;
Windows legacy-agent-aware selection remains rejected by Coven.

## Historical Baseline

The sections below record earlier navigation/provider rollout, not active
instructions. Agent-only status/navigation, live Djinn reports, start/resume and
fallback detection described there are retired. All six fresh legacy installers
on all platforms return `feature_retired` before discovery/version probes/writes;
recommendation/update policy is removed. Status/uninstall and frozen assets remain
for explicit cleanup, not automatic uninstall. Generic Integrations sources/leases/
views are separate. No Coven macOS/Windows replacement qualification is implied.

### Earlier Agent Navigation

The session navigator is the shared surface for workspace, tab, pane, and agent selection.

- Action name: `goto`; default binding: `prefix+g`.
- Action name: `agent_selector`; default binding: `prefix+a`.
- `agent_selector` opens the same navigator directly in agents-only scope.
- `Tab` toggles between the full tree and agents-only scope.
- Search and status filters apply in both scopes.
- Agents-only rows show agent status and workspace/tab/pane context.
- `r` in agents-only scope reuses the pane rename modal and renames the selected pane label, not agent metadata.

## Integrations

[Generic terminal annotations](../../ANNOTATIONS.md) are available through opt-in
`[annotations] sources` and `pane.annotate`/`kitsune pane annotate`. This independent
integration adds expiring plain text only to spare existing pane-border cells;
single-pane layouts have no border. It adds no agent identity or Coven publisher.

Current supported integration targets are:

- `pi`
- `opencode`
- `claude`
- `codex`
- `copilot`
- `djinn`

Djinn is a built-in first-class agent kind. It participates in process detection, integration status, interactive startup through `kitsune agent start --kind djinn`, full lifecycle authority when compatible Djinn builds report pane state with source `kitsune:djinn` and agent label `djinn`, resume planning for reported Djinn session ids through `djinn -s <id>`, and authority release when compatible Djinn builds report chat exit.

Kitsune intentionally does not fetch, compare, or install Djinn versions. Install or update the managed Jamal Arcana tool suite with `arcana update` to keep Kitsune and Djinn on compatible builds. Older or unmanaged Djinn panes continue to fall back to process detection plus the generic known-agent idle behavior when lifecycle reports are unavailable.

## Windows support

Kitsune no longer ships a pinned app-local Microsoft ConPTY runtime. Native Windows builds use the system ConPTY exports from `kernel32.dll`, so Windows support depends on the ConPTY implementation included with Windows 10 October 2018 or newer. Kitsune also keeps the portable-pty patch that avoids probing a bare `conpty.dll` through `PATH`, so it should not load another application's ConPTY DLL by accident.

If pinned ConPTY behavior is needed again, reimplement it as a Kitsune-owned packaging feature: pin the Microsoft package metadata, verify every bundled DLL/host binary by hash, reject reparse points and unexpected files, load by absolute path with constrained DLL search, document the license/notice files, and restore Windows CI coverage that validates both tamper rejection and the selected console host path.

## Completed fork baseline

The completed Kitsune baseline includes:

- Building the `kitsune` binary.
- Showing Kitsune-facing help and version output from the command.
- Running normal sessions against Kitsune-owned config, socket, session, and log paths.
- Launching panes with Kitsune-owned environment variables, including `KITSUNE_BIN_PATH`.
- Opening native Kitsune session recall from the default keybinding.
- Providing a full session navigator and an agents-only selector.
- Carrying only the currently supported integration targets listed above.
- Treating Djinn-native lifecycle reports as authoritative when they are reported through Kitsune's pane agent state API.
- Delegating Kitsune/Djinn install and update compatibility to Arcana instead of embedding version-resolution logic in Kitsune.
- Removing inherited hosted update, website, plugin marketplace, and remote auto-install flows from the active Kitsune surface.
- Using system ConPTY on Windows instead of shipping a pinned app-local ConPTY bundle.

Intentionally deferred work includes source-wide internal Herdr-to-Kitsune renames only where they reduce confusion, further product-surface pruning when specific inherited behavior proves unnecessary, Djinn-side reporting adapter rollout through Arcana-managed builds, and optional Djinn screen detection if stable invariant UI evidence emerges.
