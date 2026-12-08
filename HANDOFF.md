# Live development handoff

## Overview

Live handoff replaces the server of the **selected source session**, preserving
its pane PTYs and intended shell/Djinn process continuity. It is a same-session
upgrade, not a merge into an already-running `kitsune-dev` session. A separate
existing dev session is left untouched, even when the importer is a debug build.

**A real handoff affects a live runtime and disconnects its clients. Obtain
operator approval before running it.** The reproduced handoff failure has a
source fix; that does not mean the fix is built, installed, or applied to the
user's live session. Linux coverage exists for this work; native macOS
qualification and operator acceptance remain separate checks.
This guide is not a new validation or activation claim.

## API / Interfaces

Run the repository's `just handoff` recipe or `scripts/live_handoff_dev.sh`
(a wrapper around `scripts/handoff_dev.py`). The helper requires an absolute
source API socket: explicit `--socket` wins over inherited
`KITSUNE_SOCKET_PATH`. It never guesses a default server. `--socket` selects
the CLI's source endpoint; it does not rewrite the source server's namespace.

| Input | Behavior |
| --- | --- |
| `HANDOFF_ARGS` | Extra helper arguments for `just handoff`, split by the recipe's shell; use the script directly for arguments containing spaces. |
| `BIN=/absolute/path/to/kitsune` | The recipe adds `--no-build --bin PATH`; copies that executable without building. `BIN=kitsune` retains Cargo build mode. |
| `--no-build --bin PATH` | Required pair for an explicit executable when invoking the script directly; no `target/` or PATH search. |
| `--release` | Builds the release profile instead of debug; with `--no-build`, leaves the explicit input path unchanged. |
| `--dry-run` | Prints a plan only: no tool probes, build, signing, writes or API calls; **no reachability or compatibility check**. Socket/argument validation still applies, including checking an explicit executable. |
| `--timeout SECONDS` | Positive finite handoff CLI deadline, default 120 seconds; expiry does not prove the handoff failed. |

Arguments after `--` go to the staged `server live-handoff` CLI, for example
`--expected-protocol` or `--expected-version`. Forwarded `--socket`, `--session`
and `--import-exe` are refused: the helper owns source selection and importer
identity. Do not add `--session` to the reconnect command either.

Build mode uses `cargo build --bin kitsune --locked` with JSON artifact reporting
and optional `--release`. It uses Cargo's **reported executable**, respecting
custom `CARGO_TARGET_DIR` and configured build targets, not a guessed
`target/debug/kitsune`. The shared build helper validates Zig 0.15.2: an explicit
`ZIG` must be valid or fails without fallback; otherwise it tries compatible
`zig` on PATH, then an already-installed Homebrew `zig@0.15` via
`brew --prefix zig@0.15`. Nothing installs or updates a toolchain.

## Data Flow

1. Build or select the executable, then copy it into a unique retained stage:
   `~/.local/libexec/arcana-dev/kitsune/handoff/handoff-<unique>/kitsune`.
   The signing helper ad-hoc signs on macOS (unless explicitly skipped); on Linux
   it is a no-op. The staged executable/directory become read-only, with a
   read-only `receipt.json`. This is a retained immutable copy for runtime use,
   not a security boundary against its owner.
2. **Before sending the request**, print the stage, receipt path and exact
   shell-quoted, connect-only reconnect command. Store that command and the
   source API socket in the receipt. Save them somewhere accessible after the
   client disconnects. The receipt records preparation/routing, not completion.
3. Invoke the staged executable as both CLI and importer:
   `server live-handoff --import-exe <stage>`. The source disconnects clients,
   pauses PTY readers and transfers its snapshot, bounded terminal replay and
   PTY descriptors to the replacement through a private handshake.
4. The importer freezes validated source routing before configuration,
   persistence or logging access. Source API/client sockets, data directory,
   config path, log location and normalized session identity remain source-owned,
   despite the importer's debug defaults. It restores runtimes and binds the
   source endpoints before the ownership commit; the old server then exits
   without deliberately terminating the transferred pane processes.
5. Reattach manually using the **exact printed command** (also in the receipt).
   Its shape is `env -u KITSUNE_CLIENT_SOCKET_PATH KITSUNE_SOCKET_PATH=<source>
   <retained-executable> client`, with each actual argument shell-quoted by the
   helper. `client` is connect-only, with no server autostart. The API override
   selects the corresponding client socket ahead of inherited session defaults.

Do not substitute a bare debug launch, `just run`, or an Arcana source switch
for reattachment: those can select the debug default instead of the source.
An existing Arcana dev bundle may be older and is not necessarily this staged
binary. Changing a launcher/source affects **future launches only**, not a live
server. This helper changes neither Arcana installation nor launcher selection.

## Edge Cases

- **Clients do not reconnect automatically**, including after a failed attempt
  that already disconnected them. Pending API calls, waits, subscriptions,
   client connections and pane-to-pane messages are not preserved. Re-establish
  subscriptions deliberately; inspect outcomes before retrying mutations.
- Shell/Djinn processes are intended to survive PTY transfer, not be restarted
  or automatically resumed as providers. This is not lossless terminal-state
  migration: history replay is bounded to **8 KiB per pane**, and an alternate
  screen/full-screen application may need a redraw. Handoff is bounded to
  **64 panes/PTY file descriptors** per transfer.
- New manifests carry source routing in the existing v1 envelope. Old v1
  manifests without it are accepted only when recognized stable/dev source
  directory ancestry and inherited source environment reconstruct a coherent
  route. Lost explicit-session identity, unknown ancestry, conflicting names or
  unverifiable endpoint ownership **fail closed**, rather than choosing a debug
  default. This is not blanket compatibility with every older binary.
- Known-unused staging failures before launching the handoff CLI clean up their
  stage. Once invocation is attempted, the helper conservatively retains the
  stage on success, errors, timeout or catchable interruption: **ownership may
  be uncertain; do not retry blindly**. Loss of CLI output is not proof that
  the source still owns the runtime or that the importer failed.
- There is **no automatic pruning** of successful or uncertain stages. Manual
  cleanup plan: preserve the receipt/reconnect command, verify the resulting
  source endpoint and running executable independently, and verify that no
  server uses the exact stage before removal. Only then restore owner write
  permission on that stage directory and remove that directory alone. If usage
  cannot be established, retain it and record its exact path for later review;
  do not overwrite, blanket-delete the handoff root, or stop providers as a
  cleanup shortcut.

## Example usage

From the repository inside the attached source session, the inherited
`KITSUNE_SOCKET_PATH` must identify its absolute API socket:

```sh
# Print-only preview; does not establish server reachability or compatibility.
HANDOFF_ARGS='--dry-run' just handoff

# Live mutation: run only after operator approval.
just handoff
```

Outside that session, select the source explicitly (replace the placeholder):

```sh
# Live mutation: each alternative requires operator approval.
HANDOFF_ARGS='--socket /absolute/source-api.sock' just handoff
# Equivalent direct wrapper invocation:
scripts/live_handoff_dev.sh --socket /absolute/source-api.sock
```

Other alternatives, not steps to run consecutively:

```sh
# Build a release importer for an explicitly selected source.
HANDOFF_ARGS='--socket /absolute/source-api.sock --release' just handoff
# Use an already-built executable; the recipe supplies --no-build.
BIN=/absolute/path/to/kitsune HANDOFF_ARGS='--socket /absolute/source-api.sock' just handoff
# Direct script equivalent; quote paths normally when they contain spaces.
scripts/live_handoff_dev.sh --socket /absolute/source-api.sock \
  --no-build --bin /absolute/path/to/kitsune
```

All non-dry-run examples affect the selected live runtime. After an approved
attempt, use the saved receipt and printed reconnect command, not another
handoff invocation, to reattach and inspect the result.

## Related files

- [Build/run entry point](README.md#build-and-run) and [docs index](docs/next/README.md).
- [Recipe](justfile), [shell wrapper](scripts/live_handoff_dev.sh),
  [staging helper](scripts/handoff_dev.py), [build helper](scripts/dev.py),
  [signing helper](scripts/sign_dev_binary.sh).
- [Source routing](src/server/handoff_routing.rs),
  [manifest/handshake](src/server/handoff.rs),
  [server transfer](src/server/headless.rs),
  [runtime transfer types](src/handoff_runtime.rs),
  [client socket selection](src/server/socket_paths.rs),
  [session namespaces](src/session.rs).
